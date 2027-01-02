//! Stage 2 real-hardware power bridge for Odin 3 Armada (`org.armada.Power`)
//! and battery charge-limit control (`com.steampowered.SteamOSManager1`).
//!
//! This module is intentionally pure and portable across Linux ARM64 and Windows:
//! - Validated, zero-shell-interpolation [`ArgvCommand`] builders for `busctl --system`.
//! - Pure parsers for `busctl get-property` replies.
//! - Battery charge-limit policy (`60%..=100%`, default `80%`) and read-only sysfs probe.
//! - Compile-time and runtime safety guards forbidding any write to
//!   [`FORBIDDEN_NPU_PREFIX`] (`/run/vela-npu/power`).

use std::fmt;
#[cfg(any(test, target_os = "linux"))]
use std::io::Read;
#[cfg(any(test, target_os = "linux"))]
use std::path::{Component, Path};
use std::path::PathBuf;
#[cfg(any(test, target_os = "linux"))]
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub(crate) mod managed_limit;

/// Executable used for validated system D-Bus property/method calls.
pub const BUSCTL_PROGRAM: &str = "busctl";

/// Armada power D-Bus service name (accessible to group `wheel` on Odin 3).
pub const ARMADA_SERVICE: &str = "org.armada.Power";
/// Armada power D-Bus object path.
pub const ARMADA_OBJECT_PATH: &str = "/org/armada/Power";
/// Armada power D-Bus interface name.
pub const ARMADA_INTERFACE: &str = "org.armada.Power1";

/// SteamOS Manager D-Bus service name.
#[cfg(any(test, target_os = "linux"))]
pub const STEAMOS_MANAGER_SERVICE: &str = "com.steampowered.SteamOSManager1";
/// SteamOS Manager D-Bus object path.
#[cfg(any(test, target_os = "linux"))]
pub const STEAMOS_MANAGER_OBJECT_PATH: &str = "/com/steampowered/SteamOSManager1";
/// SteamOS Manager D-Bus interface name.
#[cfg(any(test, target_os = "linux"))]
pub const STEAMOS_MANAGER_INTERFACE: &str = "com.steampowered.SteamOSManager1";

/// Hard read-only NPU power directory prefix. Writing anywhere under this
/// prefix is strictly forbidden; verified endpoints are separate fixed files.
pub const FORBIDDEN_NPU_PREFIX: &str = "/run/vela-npu/power";

/// Transaction boundary for a verified mode-only endpoint. It deliberately has
/// no path, arbitrary bytes, shell/RPC, or general-purpose write entry point.
pub(crate) mod npu_mode {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Mode { Auto, Eco, Perf }

    impl Mode {
        fn as_str(self) -> &'static str { match self { Self::Auto => "auto", Self::Eco => "eco", Self::Perf => "perf" } }
        /// Exact Vela API values; do not interpret these as an arbitrary file ABI.
        pub(crate) fn parse(token: &str) -> Option<Self> {
            match token { "auto" => Some(Self::Auto), "eco" => Some(Self::Eco), "perf" | "performance" => Some(Self::Perf), _ => None }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Error { NoVerifiedEndpoint, Cancelled, Stale, Unverified, RestoreUnverified }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Snapshot { mode: Mode, revision: u64 }

    /// Private, capability-based interface. An implementation MUST hold the same
    /// verified endpoint for its lifetime, reject aliases and ABA, and either
    /// replace the exact expected revision atomically or leave it untouched.
    /// An inode number, a path supplied by a plugin or an advisory lock alone
    /// cannot meet this contract. Only a specifically reviewed backend can implement it.
    trait BoundEndpoint: Send {
        fn snapshot(&mut self) -> Result<Snapshot, Error>;
        fn compare_replace(&mut self, expected: Snapshot, value: Mode) -> Result<Snapshot, Error>;
    }

    /// On a desktop build this board capability is provided by the native system
    /// module, not by the renderer, a manifest or a Loader message.
    #[cfg(all(target_os = "linux", not(test)))]
    mod system_endpoint {
        use super::{BoundEndpoint, Error, Mode, Snapshot};
        use std::{ffi::{CStr, CString}, fs::{File, OpenOptions}, io, os::{
            fd::{AsRawFd, FromRawFd}, unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
        }, path::{Component, Path, PathBuf}};

        const VELA: &str = "/run/vela-npu/diag/power_mode";
        const ODIN: &str = "/run/odin3-npu-governor/config.bin";
        // Linux fcntl UAPI, used only for tmpfs regular files. A cooperative
        // flock is not sufficient to exclude a writer that ignores our lock.
        const SETSIG: libc::c_int = 10;
        const SETLEASE: libc::c_int = 1024;
        const GETLEASE: libc::c_int = 1025;

        fn denied() -> io::Error { io::Error::from(io::ErrorKind::PermissionDenied) }

        fn child(dir: &File, name: &CStr, flags: i32) -> io::Result<File> {
            // Owned parent descriptor; one nonempty name, never a slash or "..".
            let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY) };
            if fd == -1 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd) }) }
        }

        fn render_gid() -> Option<u32> {
            let mut buf = [0u8; 8192];
            let mut group = std::mem::MaybeUninit::<libc::group>::uninit();
            let mut result = std::ptr::null_mut();
            let rc = unsafe { libc::getgrnam_r(c"render".as_ptr(), group.as_mut_ptr(),
                buf.as_mut_ptr().cast(), buf.len(), &mut result) };
            (rc == 0 && !result.is_null()).then(|| unsafe { (*result).gr_gid })
        }

        fn same(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
            a.dev() == b.dev() && a.ino() == b.ino()
        }

        struct Target { file: File, path: PathBuf, user: Option<u32> }
        impl Target {
            fn open_pinned(path: &Path, user: Option<u32>, flags: i32) -> io::Result<Self> {
                use std::os::unix::ffi::OsStrExt;
                if !path.is_absolute() || path.as_os_str().as_bytes().split(|&b| b == b'/')
                    .any(|s| s == b"." || s == b"..") || super::super::is_forbidden_npu_path(path) {
                    return Err(denied());
                }
                let mut dir = OpenOptions::new().read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open("/")?;
                let mut parts = path.components().skip(1).peekable();
                let render = render_gid();
                while let Some(Component::Normal(part)) = parts.next() {
                    let name = CString::new(part.as_bytes()).map_err(|_| denied())?;
                    let leaf = parts.peek().is_none();
                    let pin = child(&dir, &name, libc::O_PATH | if leaf {0} else {libc::O_DIRECTORY})?;
                    let m = pin.metadata()?;
                    // Unlike Vela's dedicated render-group capability, every
                    // ancestor of the read-only root governor file must itself
                    // be root-owned and not group/world writable.
                    if path == Path::new(ODIN) && (m.uid() != 0 || m.gid() != 0 || m.mode() & 0o022 != 0) {
                        return Err(denied());
                    }
                    if m.uid() != 0 && Some(m.uid()) != user || m.mode() & 0o002 != 0
                        || (m.mode() & 0o020 != 0 && !(m.uid() == 0 && render == Some(m.gid()) && user.is_none()))
                    { return Err(denied()); }
                    if !leaf { dir = pin; continue; }
                    if !m.is_file() || m.nlink() != 1 { return Err(denied()); }
                    if flags == libc::O_PATH {
                        return Ok(Self {file: pin, path: path.to_owned(), user});
                    }
                    let file = child(&dir, &name, flags)?;
                    let actual = file.metadata()?;
                    if !actual.is_file() || actual.nlink() != 1 || !same(&m, &actual)
                        || actual.mode() != m.mode() || actual.uid() != m.uid() || actual.gid() != m.gid() { return Err(denied()); }
                    return Ok(Self {file, path: path.to_owned(), user});
                }
                Err(denied())
            }
            fn named(&self) -> Result<(), Error> {
                let named = Self::open_pinned(&self.path, self.user, libc::O_PATH).map_err(|_| Error::Stale)?;
                let m = self.file.metadata().map_err(|_| Error::Stale)?;
                if !same(&m, &named.file.metadata().map_err(|_| Error::Stale)?) { return Err(Error::Stale); }
                Ok(())
            }
            fn bytes<const N:usize>(&self) -> Result<Vec<u8>, Error> {
                self.named()?;
                let mut buf = [0u8; N];
                let n = self.file.read_at(&mut buf, 0).map_err(|_| Error::Unverified)?;
                if n == N || self.file.metadata().map_err(|_| Error::Unverified)?.len() != n as u64 {
                    return Err(Error::Unverified);
                }
                Ok(buf[..n].to_vec())
            }
        }

        pub(super) fn governor_snapshot() -> Result<[u8; 128], Error> {
            // This binary is root:root; never elevate, open writable or accept
            // an RPC-supplied path. A valid magic alone is not a mutation receipt.
            let t = Target::open_pinned(Path::new(ODIN), None, libc::O_RDONLY).map_err(|_| Error::NoVerifiedEndpoint)?;
            let verify_owner = || {
                let m = t.file.metadata().map_err(|_| Error::Unverified)?;
                if m.uid() != 0 || m.gid() != 0 || m.mode() & 0o022 != 0 || m.nlink() != 1 {
                    return Err(Error::Unverified);
                }
                t.named()?;
                Ok((m.dev(), m.ino(), m.uid(), m.gid(), m.mode(), m.len()))
            };
            let read = || -> Result<[u8; 128], Error> {
                t.bytes::<129>()?.try_into().map_err(|_| Error::Unverified)
            };
            let identity = verify_owner()?;
            super::bounded_governor_observation(|| {
                // All attempts retain the original file descriptor. Loss of
                // pathname/owner/inode is terminal, never retried or reopened.
                if verify_owner().map_err(|_| Error::Unverified)? != identity { return Err(Error::Unverified); }
                let first = read().map_err(|_| Error::Unverified)?;
                let before = super::UpnoConfig::decode(&first)?;
                let second = read().map_err(|_| Error::Unverified)?;
                let after = super::UpnoConfig::decode(&second)?;
                if verify_owner().map_err(|_| Error::Unverified)? != identity { return Err(Error::Unverified); }
                if before.seq != after.seq || super::verify_governor_readback(&first, &second)? {
                    return Err(Error::Stale);
                }
                Ok(second)
            }, std::thread::sleep)
        }

        fn candidates() -> Vec<(PathBuf, Option<u32>)> {
            let mut paths = vec![(PathBuf::from(VELA), None)];
            let uid = unsafe { libc::geteuid() };
            // An arbitrary XDG_RUNTIME_DIR is not a hardware capability.
            let runtime = PathBuf::from(format!("/run/user/{uid}"));
            if uid != 0 && std::env::var_os("XDG_RUNTIME_DIR").as_deref() == Some(runtime.as_os_str()) {
                paths.push((runtime.join("vela-npu/diag/power_mode"), Some(uid)));
                paths.push((runtime.join("vela-npu/power_mode"), Some(uid)));
            }
            paths
        }

        fn mode(bytes: &[u8]) -> Result<Mode, Error> {
            // One optional LF, no whitespace trimming, NUL or extra records.
            match bytes.strip_suffix(b"\n").unwrap_or(bytes) {
                b"auto" => Ok(Mode::Auto), b"eco" => Ok(Mode::Eco), b"perf" => Ok(Mode::Perf),
                _ => Err(Error::Unverified),
            }
        }

        struct Vela { target: Target, original: Vec<u8>, last: Vec<u8>, revision: u64 }
        impl Vela {
            fn lease(&self) -> Result<(),Error> {
                if unsafe { libc::fcntl(self.target.file.as_raw_fd(), GETLEASE) } != libc::F_WRLCK as libc::c_int {
                    return Err(Error::Stale);
                }
                self.target.named()
            }
            fn replace(&self, bytes: &[u8]) -> Result<(),Error> {
                self.lease()?;
                if self.target.file.write_at(bytes, 0).map_err(|_| Error::Unverified)? != bytes.len() {
                    return Err(Error::Unverified);
                }
                self.lease()?;
                self.target.file.set_len(bytes.len() as u64).map_err(|_| Error::Unverified)?;
                self.lease()?;
                if self.target.bytes::<16>()? != bytes { return Err(Error::Unverified); }
                Ok(())
            }
        }
        impl BoundEndpoint for Vela {
            fn snapshot(&mut self) -> Result<Snapshot,Error> {
                self.lease()?;
                if self.target.bytes::<16>()? != self.last { return Err(Error::Stale); }
                Ok(Snapshot {mode: mode(&self.last)?, revision: self.revision})
            }
            fn compare_replace(&mut self, expected: Snapshot, requested: Mode) -> Result<Snapshot,Error> {
                if self.snapshot()? != expected { return Err(Error::Stale); }
                let revision = self.revision.checked_add(1).ok_or(Error::Unverified)?;
                let mut next = if mode(&self.original)? == requested { self.original.clone() } else {
                    let mut b = requested.as_str().as_bytes().to_vec();
                    if self.original.ends_with(b"\n") { b.push(b'\n'); }
                    b
                };
                if self.replace(&next).is_err() {
                    // On a broken lease or swapped path, do not clobber an independent change.
                    self.lease().map_err(|_| Error::RestoreUnverified)?;
                    self.replace(&self.last).map_err(|_| Error::RestoreUnverified)?;
                    return Err(Error::Unverified);
                }
                self.revision = revision;
                std::mem::swap(&mut next, &mut self.last);
                self.snapshot().map_err(|_| Error::RestoreUnverified)
            }
        }

        pub(super) fn bind() -> Result<Box<dyn BoundEndpoint>,Error> {
            let uid = unsafe { libc::geteuid() };
            if uid == 0 { return Err(Error::NoVerifiedEndpoint); } // no elevated desktop writer
            for (path, user) in candidates() {
                let t = match Target::open_pinned(&path, user, libc::O_RDWR) {
                    Ok(t) => t,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(_) => return Err(Error::NoVerifiedEndpoint),
                };
                // A write lease excludes existing/arriving conflicting opens. Do not
                // substitute flock, chmod, ownership changes, or an elevated helper.
                // SIGURG has an ignored default disposition, unlike default SIGIO.
                let fd = t.file.as_raw_fd();
                let mut sig = std::mem::MaybeUninit::<libc::sigaction>::uninit();
                if unsafe { libc::sigaction(libc::SIGURG, std::ptr::null(), sig.as_mut_ptr()) } != 0
                    || !matches!(unsafe {sig.assume_init()}.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN)
                    || unsafe {libc::fcntl(fd, SETSIG, libc::SIGURG)} < 0
                    || unsafe {libc::fcntl(fd, SETLEASE, libc::F_WRLCK as libc::c_int)} < 0 { return Err(Error::NoVerifiedEndpoint); }
                let original = t.bytes::<16>()?;
                mode(&original)?;
                let mut endpoint = Vela {target:t, last:original.clone(), original, revision:0};
                endpoint.snapshot()?;
                return Ok(Box::new(endpoint));
            }
            Err(Error::NoVerifiedEndpoint)
        }
    }

    fn verified_system_endpoint() -> Result<Box<dyn BoundEndpoint>, Error> {
        #[cfg(all(target_os = "linux", not(test)))]
        { system_endpoint::bind() }
        #[cfg(any(not(target_os = "linux"), test))]
        { Err(Error::NoVerifiedEndpoint) }
    }

    fn governor_words(bytes: &[u8]) -> Option<[u32;32]> {
        let data: &[u8;128] = bytes.try_into().ok()?;
        let words = std::array::from_fn(|i| u32::from_le_bytes(data[i*4..i*4+4].try_into().unwrap()));
        (words[0] == 0x4F4E5055).then_some(words)
    }

    /// Retry only a moving seqlock. Authority, metadata and semantic failures
    /// are terminal. This takes only a reader and never replays an operation.
    #[cfg(any(test, target_os = "linux"))]
    fn bounded_governor_observation<T>(mut observe: impl FnMut() -> Result<T, Error>,
                                       mut wait: impl FnMut(std::time::Duration)) -> Result<T, Error> {
        for attempt in 0..3 {
            match observe() {
                Err(Error::Stale) if attempt < 2 => wait(std::time::Duration::from_millis(50)),
                result => return result,
            }
        }
        Err(Error::Stale)
    }

    /// Little-endian v1 fields plus every reserved word. No unaligned native casts.
    #[cfg(any(test, target_os = "linux"))]
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct UpnoConfig {
        magic: u32, version: u32, seq: u32, mode: u32, preset_id: u32,
        dcvs_enable: u32, power_mode: u32, sleep_disable: u32,
        sleep_latency_us: u32, rpc_latency_us: u32, hmx_timeout_us: u32,
        core_min: u32, core_target: u32, core_max: u32,
        bus_min: u32, bus_target: u32, bus_max: u32, auto_target_pct: u32,
        reserved: [u32; 14],
    }

    #[cfg(any(test, target_os = "linux"))]
    impl UpnoConfig {
        fn decode(raw: &[u8; 128]) -> Result<Self, Error> {
            let w = governor_words(raw).ok_or(Error::Unverified)?;
            if w[1] != 1 { return Err(Error::Unverified); }
            if w[2] & 1 != 0 { return Err(Error::Stale); }
            if w[3] > 2 || w[4] > 7 || w[6] & !0x1d != 0 || w[7] > 1 {
                return Err(Error::Unverified);
            }
            Ok(Self {
                magic: w[0], version: w[1], seq: w[2], mode: w[3], preset_id: w[4],
                dcvs_enable: w[5], power_mode: w[6], sleep_disable: w[7],
                sleep_latency_us: w[8], rpc_latency_us: w[9], hmx_timeout_us: w[10],
                core_min: w[11], core_target: w[12], core_max: w[13],
                bus_min: w[14], bus_target: w[15], bus_max: w[16], auto_target_pct: w[17],
                reserved: std::array::from_fn(|i| w[i + 18]),
            })
        }
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(crate) struct ExpectedUpnoFields {
        pub(crate) preset_id: u8, pub(crate) power_mode: Option<u8>,
        pub(crate) core_max: Option<u8>, pub(crate) bus_max: Option<u8>,
        pub(crate) sleep_disable: Option<bool>,
    }

    /// A semantic observation. Neither matching fields nor an increased sequence
    /// identifies the writer or authorizes a Loader RPC.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn verify_profile_readback(before: &UpnoConfig, after: &UpnoConfig,
                                          expected: &ExpectedUpnoFields) -> Result<(), Error> {
        if after.seq <= before.seq { return Err(Error::Stale); }
        if expected.preset_id > 7 || after.preset_id != u32::from(expected.preset_id)
            || expected.power_mode.is_some_and(|n| n == 0 || n & !0x1d != 0 || after.power_mode != u32::from(n))
            || expected.core_max.is_some_and(|n| !(0x10..=0xa0).contains(&n) || after.core_max != u32::from(n))
            || expected.bus_max.is_some_and(|n| !(0x10..=0xa0).contains(&n) || after.bus_max != u32::from(n))
            || expected.sleep_disable.is_some_and(|b| after.sleep_disable != u32::from(b))
        { Err(Error::Unverified) } else { Ok(()) }
    }

    /// Strict observation of pinned 0.1.1's deterministic, low-power/default
    /// presets only (`eco`, `saver`, `balanced`, and `auto`).
    /// None means a read-only preflight; Some requires an advancing sequence
    /// and matching fields (`auto` verifies `mode == 2`, `preset_id == 3`,
    /// `power_mode == 1`, `sleep_disable == 0`, and valid `core_max`/`bus_max`
    /// corners within `0x10..=0xA0`). Neither is authority to request a privileged RPC.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn check_fixed_profile_observation(before: &[u8; 128], after: Option<&[u8; 128]>,
                                       fields: [u32; 5]) -> Result<(), Error> {
        let first = UpnoConfig::decode(before)?;
        let next = first.seq.checked_add(2).ok_or(Error::Stale)?;
        if !matches!(
            fields,
            [0, 0x50, 0x40, 8, 0]
                | [1, 0x70, 0x60, 4, 0]
                | [2, 0x80, 0x70, 1, 0]
                | [3, 0, 0, 1, 0]
        ) {
            return Err(Error::Unverified);
        }
        let Some(last) = after else { return Ok(()) };
        let [preset_id, core_max, bus_max, power_mode, sleep_disable] = fields;
        let last = UpnoConfig::decode(last)?;
        if last.seq != next { return Err(Error::Stale); } // skipped update cannot be attributed
        if preset_id == 3
            && (last.mode != 2
                || !(0x10..=0xa0).contains(&last.core_max)
                || !(0x10..=0xa0).contains(&last.bus_max))
        {
            return Err(Error::Unverified);
        }
        verify_profile_readback(&first, &last, &ExpectedUpnoFields {
            preset_id: preset_id as u8,
            power_mode: Some(power_mode as u8),
            core_max: (core_max != 0).then_some(core_max as u8),
            bus_max: (bus_max != 0).then_some(bus_max as u8),
            sleep_disable: Some(sleep_disable != 0),
        })
    }

    /// For a single snapshot the expected preset is the first read, never a
    /// caller-supplied write acknowledgement. A changed preset is not stable.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn verify_governor_readback(before: &[u8; 128], after: &[u8; 128]) -> Result<bool, Error> {
        let first = UpnoConfig::decode(before)?;
        let last = UpnoConfig::decode(after)?;
        if first.seq == last.seq {
            return if before == after { Ok(false) } else { Err(Error::Stale) };
        }
        let expected = ExpectedUpnoFields { preset_id: first.preset_id as u8, power_mode: None,
            core_max: None, bus_max: None, sleep_disable: None };
        verify_profile_readback(&first, &last, &expected)?;
        Ok(before != after)
    }


    /// Called only by the native adapter after explicit per-call approval.
    /// This production action retains a verified success; diagnostic Review
    /// retains its original ApplyAndRestore semantics.
    pub(crate) fn set_confirmed(token: &str) -> Result<(),Error> {
        let requested = Mode::parse(token).ok_or(Error::Unverified)?;
        let mut endpoint = verified_system_endpoint()?;
        let before = endpoint.snapshot()?;
        if before.mode == requested { return Ok(()); }
        let installed = endpoint.compare_replace(before, requested)?;
        if installed.mode != requested || installed.revision <= before.revision { return Err(Error::Unverified); }
        if endpoint.snapshot() != Ok(installed) {
            endpoint.compare_replace(installed, before.mode).map_err(|_| Error::RestoreUnverified)?;
            return Err(Error::Unverified);
        }
        Ok(())
    }

    // The standalone memory-only Decky checker includes the real process guard
    // but intentionally omits this board module. The native binding exists only
    // in the product; the Loader's fallback never opens a file or a connection.
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    impl crate::bigpicture::system::process_guard::ProcessContext {
        pub(crate) fn native_npu_adapter() -> Option<(
            fn(&str) -> Result<(), std::io::ErrorKind>,
            fn() -> Result<[u8; 128], std::io::ErrorKind>,
            fn(&[u8; 128], Option<&[u8; 128]>, [u32; 5]) -> Result<(), std::io::ErrorKind>,
        )> {
            use std::io::ErrorKind;
            fn error_kind(error: Error) -> ErrorKind {
                match error {
                    Error::NoVerifiedEndpoint => ErrorKind::NotFound,
                    Error::Cancelled | Error::Stale => ErrorKind::WouldBlock,
                    Error::Unverified => ErrorKind::InvalidData,
                    Error::RestoreUnverified => ErrorKind::Other,
                }
            }
            Some((|mode| set_confirmed(mode).map_err(error_kind),
                  || system_endpoint::governor_snapshot().map_err(error_kind),
                  |before, after, fields| check_fixed_profile_observation(before, after, fields).map_err(error_kind)))
        }
    }

    #[must_use]
    pub(crate) struct Review {
        endpoint: Box<dyn BoundEndpoint>,
        before: Snapshot,
        requested: Mode,
    }

    pub(crate) fn prepare(requested: Mode) -> Result<Review, Error> {
        Review::for_endpoint(verified_system_endpoint()?, requested)
    }

    /// The native confirmation UI must show both values, offer Cancel by
    /// default and obtain a new decision for this exact (non-cloneable) review.
    #[derive(Default)]
    pub(crate) enum Decision { #[default] Cancel, ApplyAndRestore }

    impl Review {
        fn for_endpoint(mut endpoint: Box<dyn BoundEndpoint>, requested: Mode) -> Result<Self, Error> {
            let before = endpoint.snapshot()?;
            Ok(Self { endpoint, before, requested })
        }

        pub(crate) fn values(&self) -> (Mode, Mode) { (self.before.mode, self.requested) }

        pub(crate) fn decide(mut self, decision: Decision) -> Result<Applied, Error> {
            if !matches!(decision, Decision::ApplyAndRestore) { return Err(Error::Cancelled); }
            if self.endpoint.snapshot()? != self.before { return Err(Error::Stale); }
            if self.before.mode == self.requested {
                return Ok(Applied { endpoint: self.endpoint, original: self.before.mode, owned: Some(self.before) });
            }
            let installed = self.endpoint.compare_replace(self.before, self.requested)?;
            if installed.mode != self.requested || installed.revision <= self.before.revision {
                // A malformed receipt confers no ownership of any revision.
                return Err(Error::RestoreUnverified);
            }
            let mut applied = Applied { endpoint: self.endpoint, original: self.before.mode, owned: Some(installed) };
            if applied.endpoint.snapshot() != Ok(installed) {
                // Try only the exact revision just installed; never overwrite a third-party change.
                applied.restore_inner()?;
                return Err(Error::Unverified);
            }
            Ok(applied)
        }
    }

    #[must_use = "call restore to receive a verified rollback result"]
    pub(crate) struct Applied {
        endpoint: Box<dyn BoundEndpoint>,
        original: Mode,
        owned: Option<Snapshot>,
    }

    impl Applied {
        fn restore_inner(&mut self) -> Result<(), Error> {
            let Some(owned) = self.owned.take() else { return Ok(()); };
            if owned.mode == self.original {
                return if self.endpoint.snapshot()? == owned { Ok(()) } else { Err(Error::Stale) };
            }
            let restored = self.endpoint.compare_replace(owned, self.original)?;
            if restored.mode != self.original || restored.revision <= owned.revision
                || self.endpoint.snapshot() != Ok(restored)
            { return Err(Error::RestoreUnverified); }
            Ok(())
        }
        pub(crate) fn restore(mut self) -> Result<(), Error> { self.restore_inner() }
    }

    impl Drop for Applied {
        fn drop(&mut self) {
            // Best-effort recovery for an abandoned native review is NOT a success receipt.
            let _ = self.restore_inner();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs::File;
        use std::io::{Read, Seek, SeekFrom, Write};
        use std::sync::{Arc, Mutex};

        // An anonymous file handle cannot be redirected by renaming a path or
        // inserting a link. This fixture has no path argument and never uses /run.
        #[derive(Clone)]
        struct Fixture(Arc<Mutex<(File, u64)>>);
        impl Fixture {
            fn encoded(mode: Mode) -> &'static [u8] {
                match mode { Mode::Auto => b"auto", Mode::Eco => b"eco", Mode::Perf => b"perf" }
            }
            fn file(mode: Mode) -> Result<File, Error> {
                let mut f = tempfile::tempfile().map_err(|_| Error::Unverified)?;
                f.write_all(Self::encoded(mode)).map_err(|_| Error::Unverified)?;
                Ok(f)
            }
            fn new() -> Self { Self(Arc::new(Mutex::new((Self::file(Mode::Auto).unwrap(), 0)))) }
            fn read(state: &mut (File, u64)) -> Result<Snapshot, Error> {
                state.0.seek(SeekFrom::Start(0)).map_err(|_| Error::Unverified)?;
                let mut raw = String::new();
                (&mut state.0).take(5).read_to_string(&mut raw).map_err(|_| Error::Unverified)?;
                Ok(Snapshot { mode: Mode::parse(&raw).ok_or(Error::Unverified)?, revision: state.1 })
            }
        }
        impl BoundEndpoint for Fixture {
            fn snapshot(&mut self) -> Result<Snapshot, Error> {
                let mut locked = self.0.lock().map_err(|_| Error::Unverified)?;
                Self::read(&mut locked)
            }
            fn compare_replace(&mut self, expected: Snapshot, value: Mode) -> Result<Snapshot, Error> {
                let mut locked = self.0.lock().map_err(|_| Error::Unverified)?;
                if Self::read(&mut locked)? != expected { return Err(Error::Stale); }
                let revision = expected.revision.checked_add(1).ok_or(Error::Unverified)?;
                *locked = (Self::file(value)?, revision);
                Self::read(&mut locked)
            }
        }

        #[test]
        fn closed_endpoint_exact_enum_and_default_cancel() {
            // Test only the fixture; never open a live power endpoint in unit tests.
            assert_eq!(Mode::parse("performance"), Some(Mode::Perf));
            for bad in ["", "eco ", "../perf", "0", "AUTO"] {
                assert_eq!(Mode::parse(bad), None);
            }
            let mut backend = Fixture::new();
            let review = Review::for_endpoint(Box::new(backend.clone()), Mode::Eco).unwrap();
            assert_eq!(review.values(), (Mode::Auto, Mode::Eco));
            assert!(matches!(review.decide(Decision::default()), Err(Error::Cancelled)));
            assert_eq!(backend.snapshot().unwrap().revision, 0);
        }

        #[test]
        fn explicit_apply_readback_and_restore_on_bound_files() {
            let mut backend = Fixture::new();
            let pending = Review::for_endpoint(Box::new(backend.clone()), Mode::Perf).unwrap();
            let applied = pending.decide(Decision::ApplyAndRestore).unwrap();
            assert_eq!(backend.snapshot().unwrap(), Snapshot { mode: Mode::Perf, revision: 1 });
            applied.restore().unwrap();
            assert_eq!(backend.snapshot().unwrap(), Snapshot { mode: Mode::Auto, revision: 2 });
        }

        #[test]
        fn governor_snapshot_is_exact_little_endian_and_length() {
            let mut data = [0u8;128];
            data[..4].copy_from_slice(b"UPNO");
            data[124..].copy_from_slice(&0x12345678u32.to_le_bytes());
            assert_eq!(governor_words(&data).unwrap()[31], 0x12345678);
            assert!(governor_words(&data[..127]).is_none());
            assert!(governor_words(&[0;129]).is_none());
            data[..4].reverse();
            assert!(governor_words(&data).is_none());
        }

        #[test]
        fn governor_readback_rejects_either_bad_header_and_observes_opaque_bytes() {
            let mut before = [0u8; 128];
            before[..4].copy_from_slice(b"UPNO");
            before[4] = 1;
            let mut after = before;
            assert_eq!(verify_governor_readback(&before, &after), Ok(false));
            after[127] = 1; // unchanged seqlock cannot describe changed bytes
            assert_eq!(verify_governor_readback(&before, &after), Err(Error::Stale));
            after[8] = 2; // an advanced snapshot is still not a mutation receipt
            assert_eq!(verify_governor_readback(&before, &after), Ok(true));
            let mut bad = after;
            bad[..4].reverse();
            assert_eq!(verify_governor_readback(&bad, &after), Err(Error::Unverified));
            assert_eq!(verify_governor_readback(&before, &bad), Err(Error::Unverified));
        }

        #[test]
        fn upno_seqlock_rejects_torn_or_wrong_semantics() {
            let mut bytes = [0u8; 128];
            bytes[..4].copy_from_slice(b"UPNO"); bytes[4] = 1;
            bytes[8] = 8; bytes[16] = 3;
            let old = UpnoConfig::decode(&bytes).unwrap();
            bytes[8] = 9;
            assert_eq!(UpnoConfig::decode(&bytes), Err(Error::Stale));
            bytes[8] = 10; bytes[16] = 6; bytes[24] = 0x11;
            bytes[28] = 1; bytes[52] = 0x80; bytes[64] = 0x60;
            let new = UpnoConfig::decode(&bytes).unwrap();
            let expected = ExpectedUpnoFields { preset_id: 6, power_mode: Some(0x11),
                core_max: Some(0x80), bus_max: Some(0x60), sleep_disable: Some(true) };
            assert_eq!(verify_profile_readback(&old, &new, &expected), Ok(()));
            for offset in [16, 24, 28, 52, 64] {
                let mut bad = bytes; bad[offset] = 0;
                let other = UpnoConfig::decode(&bad).unwrap();
                assert_eq!(verify_profile_readback(&old, &other, &expected), Err(Error::Unverified));
            }
            for seq in [6u8, 8] {
                bytes[8] = seq;
                let stale = UpnoConfig::decode(&bytes).unwrap();
                assert_eq!(verify_profile_readback(&old, &stale, &expected), Err(Error::Stale));
            }
            bytes[4] = 2;
            assert_eq!(UpnoConfig::decode(&bytes), Err(Error::Unverified));
        }

        #[test]
        fn seqlock_observation_retries_reads_only_and_has_a_hard_bound() {
            let mut reads = 0;
            let mut waits = Vec::new();
            let mut observe = || { reads += 1; if reads < 3 { Err(Error::Stale) } else { Ok(42) } };
            assert_eq!(bounded_governor_observation(&mut observe, |t| waits.push(t.as_millis())), Ok(42));
            assert_eq!((reads, &waits[..]), (3, &[50, 50][..]));

            let mut reads = 0;
            let mut waits = 0;
            assert_eq!(bounded_governor_observation(|| { reads += 1; Err::<(),_>(Error::Stale) },
                |_| waits += 1), Err(Error::Stale));
            assert_eq!((reads, waits), (3, 2));
            let res = bounded_governor_observation(|| Err::<(),_>(Error::Unverified), |_| panic!("must not retry"));
            assert_eq!(res, Err(Error::Unverified));
        }

        #[test]
        fn fixed_profile_observation_requires_every_field_and_one_complete_update() {
            fn snapshot(seq: u32, f: [u32;5]) -> [u8;128] {
                let mut out = [0;128];
                out[..4].copy_from_slice(b"UPNO");
                for (i, v) in [(1,1), (2,seq), (3,1), (4,f[0]), (13,f[1]), (16,f[2]), (6,f[3]), (7,f[4])] {
                    out[i*4..i*4+4].copy_from_slice(&v.to_le_bytes());
                }
                out
            }
            let eco = [0,0x50,0x40,8,0];
            let saver = [1,0x70,0x60,4,0];
            let balanced = [2,0x80,0x70,1,0];
            let before = snapshot(8, balanced);
            for f in [eco, saver, balanced] {
                assert_eq!(check_fixed_profile_observation(&before, None, f), Ok(()));
                assert_eq!(check_fixed_profile_observation(&before, Some(&snapshot(10,f)), f), Ok(()));
                for changed in 0..5 {
                    let mut wrong = f; wrong[changed] ^= 1;
                    assert!(check_fixed_profile_observation(&before, Some(&snapshot(10,wrong)), f).is_err());
                }
                for s in [0,6,8,9,11,12] {
                    assert!(check_fixed_profile_observation(&before, Some(&snapshot(s,f)), f).is_err());
                }
            }
            for mut invalid in [snapshot(9,eco), snapshot(u32::MAX-1,eco)] {
                assert!(check_fixed_profile_observation(&invalid, None, eco).is_err());
                invalid[0] ^= 0xff;
                assert!(check_fixed_profile_observation(&invalid, None, eco).is_err());
            }
            assert!(check_fixed_profile_observation(&before, None, [2,0x80,0x70,8,0]).is_err());
            assert!(check_fixed_profile_observation(&before, None, [7,0x80,0x70,1,0]).is_err());
            // Verify eco (preset_id=0) -> auto (preset_id=3, mode=2, corners in 0x10..=0xA0) round-trip.
            let auto_contract = [3, 0, 0, 1, 0];
            let eco_before = snapshot(1670, eco);
            assert_eq!(check_fixed_profile_observation(&eco_before, None, auto_contract), Ok(()));
            let mut auto_after = snapshot(1672, [3, 0xa0, 0x90, 1, 0]);
            auto_after[12..16].copy_from_slice(&2u32.to_le_bytes()); // mode = 2
            assert_eq!(check_fixed_profile_observation(&eco_before, Some(&auto_after), auto_contract), Ok(()));
            // Wrong mode (mode=1 instead of 2) or out-of-range corner must be rejected.
            let auto_bad_mode = snapshot(1672, [3, 0xa0, 0x90, 1, 0]);
            assert!(check_fixed_profile_observation(&eco_before, Some(&auto_bad_mode), auto_contract).is_err());
            let mut auto_bad_corner = auto_after;
            auto_bad_corner[13*4..13*4+4].copy_from_slice(&0x0fu32.to_le_bytes());
            assert!(check_fixed_profile_observation(&eco_before, Some(&auto_bad_corner), auto_contract).is_err());
        }

        #[test]
        fn stale_review_and_foreign_change_are_never_overwritten() {
            let mut backend = Fixture::new();
            let review = || Review::for_endpoint(Box::new(backend.clone()), Mode::Eco).unwrap();
            let older = review();
            let newer = review().decide(Decision::ApplyAndRestore).unwrap();
            assert!(matches!(older.decide(Decision::ApplyAndRestore), Err(Error::Stale)));
            let prior = backend.snapshot().unwrap();
            backend.compare_replace(prior, Mode::Perf).unwrap();
            assert_eq!(newer.restore(), Err(Error::Stale));
            assert_eq!(backend.snapshot().unwrap().mode, Mode::Perf);
        }
    }
}

/// Sentinel value disabling battery charge limiting in `SetMaxChargeLevel`.
pub const CHARGE_LIMIT_DISABLED: i32 = 0;

/// Linux sysfs root directory for read-only battery charge-control probing.
#[cfg(any(test, target_os = "linux"))]
pub const SYSFS_POWER_SUPPLY_DIR: &str = "/sys/class/power_supply";
/// Standard Linux kernel battery charge-limit threshold attribute (read-only probe).
#[cfg(any(test, target_os = "linux"))]
pub const CHARGE_CONTROL_END_THRESHOLD_ATTR: &str = "charge_control_end_threshold";
/// Minimum selectable battery charge limit percentage in Settings -> Power (`60%`).
pub(crate) const CHARGE_LIMIT_MIN_PCT: u8 = 60;
/// Maximum selectable battery charge limit percentage (`100%` = full charge).
pub(crate) const CHARGE_LIMIT_MAX_PCT: u8 = 100;
/// Default battery charge limit percentage when enabled (`80%`).
pub(crate) const CHARGE_LIMIT_DEFAULT_PCT: u8 = 80;

/// Cap for reading small sysfs text files.
#[cfg(any(test, target_os = "linux"))]
const MAX_SYSFS_FILE_BYTES: usize = 256;

const fn bytes_start_with(haystack: &[u8], prefix: &[u8]) -> bool {
    if haystack.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if haystack[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

// Compile-time invariants ensuring our constants never point at the forbidden NPU prefix.
const _: () = {
    assert!(!FORBIDDEN_NPU_PREFIX.is_empty());
    assert!(bytes_start_with(
        FORBIDDEN_NPU_PREFIX.as_bytes(),
        b"/run/vela-npu/power"
    ));
    assert!(!bytes_start_with(
        ARMADA_OBJECT_PATH.as_bytes(),
        FORBIDDEN_NPU_PREFIX.as_bytes()
    ));
    #[cfg(any(test, target_os = "linux"))]
    {
        assert!(!bytes_start_with(
            STEAMOS_MANAGER_OBJECT_PATH.as_bytes(),
            FORBIDDEN_NPU_PREFIX.as_bytes()
        ));
        assert!(!bytes_start_with(
            SYSFS_POWER_SUPPLY_DIR.as_bytes(),
            FORBIDDEN_NPU_PREFIX.as_bytes()
        ));
    }
    assert!(CHARGE_LIMIT_MIN_PCT < CHARGE_LIMIT_MAX_PCT);
};

/// Errors produced by Armada power command validation, parsing, or safety guards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArmadaPowerError {
    /// Attempted to write to or target a path under [`FORBIDDEN_NPU_PREFIX`].
    ForbiddenNpuWrite { path: String },
    /// Invalid or unsafe argv command (empty program, shell binary, or control chars).
    InvalidCommand { reason: String },
    /// Malformed `busctl get-property` output.
    #[cfg(any(test, target_os = "linux"))]
    BusctlParse { expected: &'static str, raw: String },
    /// Unknown D-Bus enum token.
    #[cfg(any(test, target_os = "linux"))]
    UnknownEnumValue { kind: &'static str, value: String },
}

impl fmt::Display for ArmadaPowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ForbiddenNpuWrite { path } => {
                write!(
                    f,
                    "write forbidden under read-only NPU power prefix ({FORBIDDEN_NPU_PREFIX}): {path}"
                )
            }
            Self::InvalidCommand { reason } => write!(f, "invalid argv command: {reason}"),
            #[cfg(any(test, target_os = "linux"))]
            Self::BusctlParse { expected, raw } => {
                write!(f, "failed to parse busctl {expected} from {raw:?}")
            }
            #[cfg(any(test, target_os = "linux"))]
            Self::UnknownEnumValue { kind, value } => {
                write!(f, "unknown {kind} value: {value:?}")
            }
        }
    }
}

impl std::error::Error for ArmadaPowerError {}

/// Lexically normalize a path string into `/` separated POSIX-like form so
/// traversal tricks (e.g. `/run/vela-npu/foo/../power/limit` or backslashes)
/// cannot evade the [`FORBIDDEN_NPU_PREFIX`] guard.
fn normalize_posix_lexical(raw: &str) -> String {
    let slash_norm = raw.replace('\\', "/");
    let absolute = slash_norm.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();

    for segment in slash_norm.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }

    if absolute {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

/// Returns `true` if `path` refers to [`FORBIDDEN_NPU_PREFIX`] or any entry inside it.
#[cfg(any(test, target_os = "linux"))]
pub fn is_forbidden_npu_path(path: &Path) -> bool {
    let mut reconstructed = String::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                has_root = true;
                reconstructed.push('/');
            }
            Component::Prefix(p) => {
                reconstructed.push_str(&p.as_os_str().to_string_lossy());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !reconstructed.ends_with('/') && !reconstructed.is_empty() {
                    reconstructed.push('/');
                }
                reconstructed.push_str("..");
            }
            Component::Normal(s) => {
                if !reconstructed.ends_with('/') && !reconstructed.is_empty() {
                    reconstructed.push('/');
                }
                reconstructed.push_str(&s.to_string_lossy());
            }
        }
    }
    let raw = if has_root || !reconstructed.is_empty() {
        reconstructed
    } else {
        path.to_string_lossy().into_owned()
    };
    is_forbidden_npu_str(&raw)
}

/// Returns `true` if a raw path/argument string targets [`FORBIDDEN_NPU_PREFIX`].
pub fn is_forbidden_npu_str(raw: &str) -> bool {
    let norm = normalize_posix_lexical(raw.trim()).to_ascii_lowercase();
    let prefix = FORBIDDEN_NPU_PREFIX
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if norm == prefix {
        return true;
    }
    if let Some(rest) = norm.strip_prefix(prefix.as_str()) {
        if is_npu_path_boundary(rest) {
            return true;
        }
    }
    // Also catch embedded references such as `--path=/run/vela-npu/power/foo`
    // or quoted `"/run/vela-npu/power"` while avoiding false positives on
    // sibling names like `power_status`.
    let mut search = norm.as_str();
    while let Some(idx) = search.find(prefix.as_str()) {
        let after = &search[idx + prefix.len()..];
        if is_npu_path_boundary(after) {
            return true;
        }
        search = after;
    }
    false
}

fn is_npu_path_boundary(after: &str) -> bool {
    match after.chars().next() {
        None => true,
        Some(c) => {
            c == '/'
                || c.is_ascii_whitespace()
                || matches!(c, '"' | '\'' | ':' | '=' | ';' | ',' | ')' | ']')
        }
    }
}

/// Runtime safety guard that MUST be checked before any filesystem write
/// related to Odin 3 power management.
#[cfg(test)]
pub fn assert_path_writable_not_npu(path: &Path) -> Result<(), ArmadaPowerError> {
    if is_forbidden_npu_path(path) {
        return Err(ArmadaPowerError::ForbiddenNpuWrite {
            path: path.to_string_lossy().into_owned(),
        });
    }
    Ok(())
}

/// Armada `org.armada.Power1.Profile` power profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArmadaPowerProfile {
    Eco,
    #[default]
    Balanced,
    Performance,
}

impl ArmadaPowerProfile {
    pub const ALL: [Self; 3] = [Self::Eco, Self::Balanced, Self::Performance];

    pub const fn as_dbus_str(self) -> &'static str {
        match self {
            Self::Eco => "Eco",
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
        }
    }

    #[cfg(any(test, target_os = "linux"))]
    pub fn parse_dbus(value: &str) -> Result<Self, ArmadaPowerError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "eco" => Ok(Self::Eco),
            "balanced" => Ok(Self::Balanced),
            "performance" => Ok(Self::Performance),
            other => Err(ArmadaPowerError::UnknownEnumValue {
                kind: "ArmadaPowerProfile",
                value: other.to_string(),
            }),
        }
    }

    pub const fn label_en(self) -> &'static str {
        self.catalog_label(i18n::Lang::English)
    }

    pub const fn label_zh_cn(self) -> &'static str {
        self.catalog_label(i18n::Lang::SimplifiedChinese)
    }

    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::English => self.label_en(),
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            other => self.catalog_label(other),
        }
    }

    // The existing const_label adapter resolves fixed_label(lang, key) at
    // compile time; render loops do not scan TOML or mutate the active locale.
    const fn catalog_label(self, lang: i18n::Lang) -> &'static str {
        use super::accessibility::const_label;
        match self {
            Self::Eco => const_label!(lang, t!("Eco")),
            Self::Balanced => const_label!(lang, t!("Balanced|power_profile")),
            Self::Performance => const_label!(lang, t!("Performance")),
        }
    }
}

/// Armada `org.armada.Power1.CpuScalingGovernor` value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CpuGovernor {
    Conservative,
    Ondemand,
    Userspace,
    Performance,
    #[default]
    Schedutil,
}

impl CpuGovernor {
    #[cfg(any(test, target_os = "linux"))]
    pub fn parse_dbus(value: &str) -> Result<Self, ArmadaPowerError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "conservative" => Ok(Self::Conservative),
            "ondemand" => Ok(Self::Ondemand),
            "userspace" => Ok(Self::Userspace),
            "performance" => Ok(Self::Performance),
            "schedutil" => Ok(Self::Schedutil),
            other => Err(ArmadaPowerError::UnknownEnumValue {
                kind: "CpuGovernor",
                value: other.to_string(),
            }),
        }
    }

    /// Kernel policy identifiers are not localized power-profile display names.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Ondemand => "ondemand",
            Self::Userspace => "userspace",
            Self::Performance => "performance",
            Self::Schedutil => "schedutil",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        self.label_en()
    }

    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Current provider and physical device instance, not a display label or a
/// persisted capability. Unique D-Bus name is scoped to its bus ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GpuGeneration {
    bus: Option<(String, String)>,
    device: (u64, u64),
    devfreq: (u64, u64),
}

#[cfg(any(test, target_os = "linux"))]
impl GpuGeneration {
    // A coherent kernel sample without a D-Bus identity is an unavailable
    // observation, not proof that a leased provider was replaced. Keep the
    // lease dormant for this same physical endpoint; only an exact returning
    // bus/unique-name AND fresh pair can unlock its existing guards.
    fn awaits_provider(&self, observed: &Self) -> bool {
        self.bus.is_some() && observed.bus.is_none()
            && self.device == observed.device && self.devfreq == observed.devfreq
    }
}

/// Kernel Hz, provider target MHz and write admission are different facts.
/// Available OPPs do NOT prove the managed service permits those values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GpuCapability {
    pub(crate) generation: GpuGeneration,
    pub(crate) available_hz: Vec<u64>,
    pub(crate) current_hz: Option<u64>,
    pub(crate) min_hz: Option<u64>,
    pub(crate) max_hz: Option<u64>,
    // None until the verified, same-generation Power1 contract and the
    // live GPU OPP table match. The kernel snapshot alone is telemetry.
    control: Option<managed_limit::GpuControl>,
}

impl GpuCapability {
    /// Valid discrete provider targets in MHz, whether requestable or not.
    pub(crate) fn manual_targets_mhz(&self) -> Option<&[u16]> {
        let targets = self.control.as_ref()?.legal_mhz.as_slice();
        (!targets.is_empty() && targets.windows(2).all(|w| w[0] < w[1])
            && targets.iter().all(|&mhz| mhz != 0 && self.available_hz.binary_search(&(u64::from(mhz)*1_000_000)).is_ok()))
            .then_some(targets)
    }
    /// Targets eligible for an explicit managed request, not a permission
    /// grant. Only Set acknowledgement plus bound readback confirms a write.
    pub(crate) fn writable_targets(&self) -> Option<&[u16]> {
        self.generation.bus.as_ref()?;
        self.control.as_ref()?.requestable.then_some(())?;
        // Current kernel min/max may reflect the configured mode/policy.
        // They do not replace the verified provider's legal OPP range.
        self.manual_targets_mhz()
    }
    pub(crate) fn permits(&self, mhz: u16) -> bool {
        self.writable_targets().is_some_and(|set| set.binary_search(&mhz).is_ok())
    }
    #[cfg(any(test, target_os = "linux"))]
    fn provider_bounds_mhz(&self) -> Option<(u16, u16)> {
        // A verified set contains both endpoints. Kernel min/max are
        // measured limits, not the signed provider's admissible bounds.
        let set = self.manual_targets_mhz()?;
        Some((*set.first()?, *set.last()?))
    }
    #[cfg(any(test, target_os = "linux"))]
    fn blocked_target(&self, mhz: u16) -> GpuPolicyState {
        if self.manual_targets_mhz().is_some_and(|set| set.binary_search(&mhz).is_err()) {
            GpuPolicyState::NotLegal
        } else {
            GpuPolicyState::AuthorizationUnknown
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture(targets: &[u16], generation: u64, writable: bool) -> Self {
        Self { generation: GpuGeneration { bus: Some(("fixture-bus".into(), ":1.7".into())),
                device: (1, generation), devfreq: (2, generation) },
            available_hz: targets.iter().map(|&m| u64::from(m)*1_000_000).collect(),
            current_hz: targets.first().map(|&m| u64::from(m)*1_000_000),
            min_hz: None, max_hz: None,
            control: Some(managed_limit::GpuControl { legal_mhz: targets.to_vec(), requestable: writable }) }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GpuPolicyState {
    #[default] Unknown,
    AuthorizationUnknown, NotLegal, Pending, ExternalChange, DeviceChanged, Failed, ConfirmedTarget, Released,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GpuSetGuard {
    generation: GpuGeneration,
    opps_hz: Vec<u64>,
    provider_bounds_mhz: (u16, u16),
    original_target: u16,
    target: u16,
    expected: GpuTuningSnapshot,
}

#[cfg(any(test, target_os = "linux"))]
impl GpuSetGuard {
    fn same_opps(&self, cap: &GpuCapability) -> bool {
        self.generation == cap.generation && self.opps_hz == cap.available_hz
    }
    fn permits_on(&self, cap: &GpuCapability) -> bool {
        self.same_opps(cap)
            && cap.provider_bounds_mhz() == Some(self.provider_bounds_mhz)
            && [self.original_target, self.expected.target, self.target].into_iter()
                .all(|target| cap.permits(target))
    }
}

/// Read-only & active configuration telemetry snapshot from `org.armada.Power1`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ArmadaPowerTelemetry {
    pub fan_rpm: Option<u32>,
    pub temperature_c: Option<f32>,
    pub profile: Option<ArmadaPowerProfile>,
    pub governor: Option<CpuGovernor>,
    #[serde(default)] pub gpu_manual: Option<bool>,
    /// ManualGpuClock is the daemon's configured target, never cur_freq.
    #[serde(default)] pub gpu_clock_mhz: Option<u16>,
    #[serde(skip)] pub(crate) gpu_capability: Option<GpuCapability>,
    #[serde(default)] pub cpu_lavd: Option<bool>,
    /// Number of active low-power download leases; None means unsupported/unknown.
    #[serde(default)] pub download_leases: Option<u32>,
    /// Kernel readback, not the user's desired charge-limit policy.
    #[serde(default)] pub charge_threshold_pct: Option<u8>,
}

/// Raw `busctl get-property` outputs for assembling [`ArmadaPowerTelemetry`].
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, Default)]
pub struct ArmadaBusctlRawOutputs<'a> {
    pub fan_rpm: Option<&'a str>,
    pub temperature: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub governor: Option<&'a str>,
}

#[cfg(any(test, target_os = "linux"))]
impl ArmadaPowerTelemetry {
    /// Parse a telemetry snapshot from raw `busctl get-property` outputs.
    pub fn from_busctl_outputs(raw: &ArmadaBusctlRawOutputs<'_>) -> Result<Self, ArmadaPowerError> {
        let fan_rpm = match raw.fan_rpm {
            Some(s) => Some(parse_busctl_u32(s)?),
            None => None,
        };
        // A missing, malformed or out-of-range sensor is not temperature
        // evidence and must not erase a separately readable profile or fan.
        // Power1.Temperature is already Celsius, never inferred from clocks.
        let temperature_c = raw.temperature
            .and_then(|s| parse_busctl_f32(s).ok())
            .filter(|c| (0.0..=200.0).contains(c));
        let profile = match raw.profile {
            Some(s) => Some(ArmadaPowerProfile::parse_dbus(&parse_busctl_string(s)?)?),
            None => None,
        };
        let governor = match raw.governor {
            Some(s) => Some(CpuGovernor::parse_dbus(&parse_busctl_string(s)?)?),
            None => None,
        };

        Ok(Self {
            fan_rpm,
            temperature_c,
            profile,
            governor,
            ..Self::default()
        })
    }
}

#[cfg(any(test, target_os = "linux"))]
fn read_small_text(path: &Path, max_bytes: usize) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(128));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Validated, zero-shell-interpolation command descriptor (`argv` vector).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgvCommand {
    pub program: String,
    pub args: Vec<String>,
    /// A serialized argv or plugin cannot manufacture device authorization.
    #[serde(skip)] gpu_set_guard: Option<GpuSetGuard>,
    #[serde(skip)] gpu_read_generation: Option<GpuGeneration>,
    #[serde(skip)] charge_guard: Option<ChargeCommandGuard>,
}

impl ArgvCommand {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            gpu_set_guard: None,
            gpu_read_generation: None,
            charge_guard: None,
        }
    }

    /// Validate that this command uses no shell wrapper, contains no NUL/newline
    /// control characters, and never targets [`FORBIDDEN_NPU_PREFIX`].
    pub fn validate(&self) -> Result<(), ArmadaPowerError> {
        let prog = self.program.trim();
        if prog.is_empty() {
            return Err(ArmadaPowerError::InvalidCommand {
                reason: "program must not be empty".to_string(),
            });
        }
        if prog.chars().any(char::is_control) {
            return Err(ArmadaPowerError::InvalidCommand {
                reason: "program contains forbidden control character".to_string(),
            });
        }
        let prog_basename = PathBuf::from(prog)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(prog)
            .to_ascii_lowercase();
        if matches!(
            prog_basename.as_str(),
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "ash"
                | "ksh"
                | "csh"
                | "tcsh"
                | "fish"
                | "busybox"
                | "cmd"
                | "cmd.exe"
                | "powershell"
                | "pwsh"
        ) {
            return Err(ArmadaPowerError::InvalidCommand {
                reason: format!("shell invocation is forbidden: {prog_basename}"),
            });
        }
        if is_forbidden_npu_str(prog) {
            return Err(ArmadaPowerError::ForbiddenNpuWrite {
                path: prog.to_string(),
            });
        }
        for arg in &self.args {
            if arg.chars().any(char::is_control) {
                return Err(ArmadaPowerError::InvalidCommand {
                    reason: "argument contains forbidden control character".to_string(),
                });
            }
            if is_forbidden_npu_str(arg) {
                return Err(ArmadaPowerError::ForbiddenNpuWrite { path: arg.clone() });
            }
        }
        Ok(())
    }

    /// Only the typed backends built in this module may be materialized.
    /// The NPU preset/profile readouts are telemetry; there is no verified NPU
    /// write operation here. A plugin, a path or a confirmation cannot add one.
    #[cfg(any(test, target_os = "linux"))]
    fn has_known_dbus_contract(&self) -> bool {
        let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        match args.as_slice() {
            ["--system", "get-property", ARMADA_SERVICE, ARMADA_OBJECT_PATH, ARMADA_INTERFACE, prop] =>
                [ArmadaProperty::Profile, ArmadaProperty::CpuScalingGovernor, ArmadaProperty::FanRpm, ArmadaProperty::Temperature]
                    .iter().any(|p| p.as_dbus_name() == *prop),
            ["--system", "set-property", ARMADA_SERVICE, ARMADA_OBJECT_PATH, ARMADA_INTERFACE, "Profile", "s", value] =>
                ArmadaPowerProfile::ALL.iter().any(|v| v.as_dbus_str() == *value),
            ["--system", "call", STEAMOS_MANAGER_SERVICE, STEAMOS_MANAGER_OBJECT_PATH, STEAMOS_MANAGER_INTERFACE,
             "SetMaxChargeLevel", "i", value] =>
                cfg!(test) && valid_charge_level(value),
            ["--system", "--timeout=2s", "introspect", svc, path, iface] =>
                self.charge_guard.as_ref().is_some_and(|g|g.level.is_none()
                    && g.generation.owner==*svc && valid_unique_owner(svc)
                    && *path==STEAMOS_MANAGER_OBJECT_PATH && *iface==STEAMOS_MANAGER_INTERFACE)
                || (*path == ARMADA_OBJECT_PATH && *iface == ARMADA_INTERFACE && self.has_gpu_read_owner(svc)),
            ["--system", "--timeout=2s", "call", svc, path, iface, "SetMaxChargeLevel", "i", value] =>
                self.charge_guard.as_ref().is_some_and(|g|g.generation.owner==*svc && valid_unique_owner(svc)
                    && *path==STEAMOS_MANAGER_OBJECT_PATH && *iface==STEAMOS_MANAGER_INTERFACE
                    && valid_charge_level(value) && g.level.is_some_and(|v|v.to_string()==*value)),
            ["--user", "--timeout=2s", "call", STEAMOS_MANAGER_SERVICE, STEAMOS_MANAGER_OBJECT_PATH,
             LOW_POWER_IFACE, "EnterDownloadMode", "s", DOWNLOAD_CLIENT] |
            ["--user", "--timeout=2s", "call", STEAMOS_MANAGER_SERVICE, STEAMOS_MANAGER_OBJECT_PATH,
             LOW_POWER_IFACE, "ListDownloadModeHandles"] => true,
            [bus, "--timeout=2s", "get-property", svc, path, iface, prop] =>
                TuneProperty::CpuScheduler.destination() == [*bus, *svc, *path, *iface, *prop]
                || (*bus == "--system" && *path == ARMADA_OBJECT_PATH && *iface == ARMADA_INTERFACE
                    && matches!(*prop, "ManualGpuClock" | "GpuPerformanceLevel" |
                        managed_limit::GPU_MODES | managed_limit::GPU_CLOCK_MIN | managed_limit::GPU_CLOCK_MAX)
                    && self.has_gpu_read_owner(svc)),
            ["--system", "--timeout=2s", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
                "org.freedesktop.DBus", "GetId"] |
            ["--system", "--timeout=2s", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
                "org.freedesktop.DBus", "GetNameOwner", "s", ARMADA_SERVICE | STEAMOS_MANAGER_SERVICE] => true,
            [bus, "--timeout=2s", "set-property", svc, path, iface, prop, sig, value] =>
                (TuneProperty::CpuScheduler.destination() == [*bus, *svc, *path, *iface, *prop]
                    && TuneProperty::CpuScheduler.accepts(sig, value))
                || self.gpu_set_guard.as_ref().is_some_and(|guard| {
                    guard.generation.bus.as_ref().is_some_and(|(_, owner)| owner == *svc && valid_unique_owner(owner))
                    && *bus == "--system" && *path == ARMADA_OBJECT_PATH && *iface == ARMADA_INTERFACE
                    && match *prop {
                        "ManualGpuClock" => *sig == "u" && guard.expected.signature == "u"
                            && guard.expected.manual && TuneProperty::GpuClock.accepts(sig, value)
                            && value.parse::<u16>().ok() == Some(guard.target)
                            && guard.target != guard.expected.target,
                        "GpuPerformanceLevel" => TuneProperty::GpuLevel.accepts(sig, value)
                            && (*value == "manual") != guard.expected.manual
                            && guard.target == guard.expected.target,
                        _ => false,
                    }
                }),
            _ => false,
        }
    }

    #[cfg(any(test, target_os = "linux"))]
    fn has_gpu_read_owner(&self, service: &str) -> bool {
        self.gpu_read_generation.as_ref().and_then(|g| g.bus.as_ref())
            .is_some_and(|(_, owner)| owner == service && valid_unique_owner(owner))
    }

    /// Materialize a validated [`std::process::Command`] without shell interpolation.
    #[cfg(any(test, target_os = "linux"))]
    pub fn to_std_command(&self) -> Result<Command, ArmadaPowerError> {
        self.validate()?;
        if self.program != BUSCTL_PROGRAM || !self.has_known_dbus_contract() {
            return Err(ArmadaPowerError::InvalidCommand {
                reason: "power command does not match a typed backend operation".into(),
            });
        }
        let mut cmd = Command::new(BUSCTL_PROGRAM);
        cmd.args(&self.args);
        Ok(cmd)
    }
}

/// Live property names queried on `org.armada.Power1`.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArmadaProperty {
    Profile,
    CpuScalingGovernor,
    FanRpm,
    Temperature,
}

#[cfg(any(test, target_os = "linux"))]
impl ArmadaProperty {
    pub const fn as_dbus_name(self) -> &'static str {
        match self {
            Self::Profile => "Profile",
            Self::CpuScalingGovernor => "CpuScalingGovernor",
            Self::FanRpm => "FanRpm",
            Self::Temperature => "Temperature",
        }
    }
}

/// Build `busctl --system get-property org.armada.Power /org/armada/Power org.armada.Power1 <prop>`.
#[cfg(any(test, target_os = "linux"))]
pub fn cmd_get_armada_property(property: ArmadaProperty) -> ArgvCommand {
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "get-property".to_string(),
            ARMADA_SERVICE.to_string(),
            ARMADA_OBJECT_PATH.to_string(),
            ARMADA_INTERFACE.to_string(),
            property.as_dbus_name().to_string(),
        ],
    )
}

#[cfg(not(test))]
static LAST_REQUESTED_PROFILE: AtomicU64 = AtomicU64::new(0);

// The production worker and UI share the cache. Synchronous fixtures instead
// get their own cache so parallel tests cannot overwrite each other's requests.
#[cfg(test)]
std::thread_local! {
    static LAST_REQUESTED_PROFILE: AtomicU64 = const { AtomicU64::new(0) };
}

fn with_last_requested_profile<R>(access: impl FnOnce(&AtomicU64) -> R) -> R {
    #[cfg(not(test))]
    {
        access(&LAST_REQUESTED_PROFILE)
    }
    #[cfg(test)]
    {
        LAST_REQUESTED_PROFILE.with(access)
    }
}

// Low two bits hold the profile code; the remaining bits are a request
// generation. Updating them together prevents a delayed automatic receipt
// from replacing a newer explicit request, even if that request has the
// same value as the previous one.
const PROFILE_CODE_MASK: u64 = 3;

fn next_profile_word(before: u64, profile: ArmadaPowerProfile) -> u64 {
    let code = match profile {
        ArmadaPowerProfile::Eco => 1,
        ArmadaPowerProfile::Balanced => 2,
        ArmadaPowerProfile::Performance => 3,
    };
    (before & !PROFILE_CODE_MASK).wrapping_add(PROFILE_CODE_MASK + 1) | code
}

fn record_last_requested_profile(profile: ArmadaPowerProfile) {
    with_last_requested_profile(|slot| {
        let _ = slot.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |before| Some(next_profile_word(before, profile)));
    });
}

#[cfg(any(test, target_os = "linux"))]
fn profile_request_stamp() -> u64 {
    with_last_requested_profile(|slot| slot.load(Ordering::Acquire))
}

#[cfg(any(test, target_os = "linux"))]
fn record_owned_profile_if_unchanged(stamp: u64, profile: ArmadaPowerProfile) {
    with_last_requested_profile(|slot| {
        let _ = slot.compare_exchange(stamp, next_profile_word(stamp, profile),
            Ordering::AcqRel, Ordering::Acquire);
    });
}


/// Returns the most recently requested [`ArmadaPowerProfile`] recorded whenever
/// [`cmd_set_profile`] was built, if any.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn last_requested_profile() -> Option<ArmadaPowerProfile> {
    match with_last_requested_profile(|slot| slot.load(Ordering::Acquire)) & PROFILE_CODE_MASK {
        1 => Some(ArmadaPowerProfile::Eco),
        2 => Some(ArmadaPowerProfile::Balanced),
        3 => Some(ArmadaPowerProfile::Performance),
        _ => None,
    }
}

/// Build a validated post-wake Armada profile re-assertion command when the live
/// `org.armada.Power1.Profile` drifted across `s2idle`. Strictly rejects any
/// command targeting [`FORBIDDEN_NPU_PREFIX`] (`/run/vela-npu/power`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn plan_post_wake_profile_reassert(
    pre_sleep: Option<ArmadaPowerProfile>,
    live: Option<ArmadaPowerProfile>,
) -> Result<Option<ArgvCommand>, ArmadaPowerError> {
    let Some(expected) = pre_sleep else {
        return Ok(None);
    };
    if live == Some(expected) {
        return Ok(None);
    }
    let cmd = cmd_set_profile(expected);
    cmd.validate()?;
    Ok(Some(cmd))
}

/// Build `busctl --system set-property` for `org.armada.Power1.Profile`.
pub fn cmd_set_profile(profile: ArmadaPowerProfile) -> ArgvCommand {
    record_last_requested_profile(profile);
    profile_command(profile)
}

// Construction alone is not evidence the property changed. The lifecycle
// worker records its request for post-wake handling only after live readback.
fn profile_command(profile: ArmadaPowerProfile) -> ArgvCommand {
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "set-property".to_string(),
            ARMADA_SERVICE.to_string(),
            ARMADA_OBJECT_PATH.to_string(),
            ARMADA_INTERFACE.to_string(),
            "Profile".to_string(),
            "s".to_string(),
            profile.as_dbus_str().to_string(),
        ],
    )
}

/// One work ticket can issue at most one profile Set. A timed-out or
/// delayed provider may still apply it; the second poll only observes.
#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
struct ProfileDispatch {
    attempted: bool,
}

#[cfg(any(test, target_os = "linux"))]
impl ProfileDispatch {
    fn send(&mut self, current: bool, write: impl FnOnce() -> bool) -> bool {
        if self.attempted || !current { return false; }
        self.attempted = true;
        write()
    }
}

/// Baseline belongs to the *whole* run of per-game presets, not to the
/// most recently entered game. Keep it across an unavailable or ambiguous
/// write. The two ownership hints distinguish a failed transition from an
/// unrelated user change; they are never substituted for a live sample.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Default)]
struct GamePowerState {
    pre_game_baseline: Option<ArmadaPowerProfile>,
    last_owned: Option<ArmadaPowerProfile>,
    pending: Option<ArmadaPowerProfile>,
}

#[cfg(any(test, target_os = "linux"))]
impl GamePowerState {
    fn plan(&self, per_game: Option<ArmadaPowerProfile>, global: Option<ArmadaPowerProfile>) -> (&'static str, Option<ArmadaPowerProfile>) {
        if per_game.is_some() { ("override", per_game) }
        else if self.pre_game_baseline.is_some() { ("restore", global.or(self.pre_game_baseline)) }
        else { ("idle", None) }
    }

    fn reconcile(
        &mut self,
        per_game: Option<ArmadaPowerProfile>,
        global: Option<ArmadaPowerProfile>,
        mut read: impl FnMut() -> Option<ArmadaPowerProfile>,
        mut write: impl FnMut(ArmadaPowerProfile) -> bool,
    ) -> Result<(&'static str, Option<ArmadaPowerProfile>), &'static str> {
        let Some(target) = self.plan(per_game, global).1 else {
            return Ok(("idle", None));
        };
        let live = read().ok_or("live Profile unavailable; no write")?;
        let reason = if per_game.is_some() {
            self.pre_game_baseline.get_or_insert(live);
            "game_override"
        } else if global.is_some() {
            "global"
        } else {
            // A system/user change outside the last owned/requested profile
            // takes precedence over our fallback. Never undo someone else's work.
            if Some(live) != self.last_owned && Some(live) != self.pending && live != target {
                *self = Self::default();
                return Ok(("external_change", Some(live)));
            }
            "pre_game_restore"
        };
        if live != target {
            // A prior call may have taken effect despite a negative receipt.
            // Keep the now-observed old target until the new one is confirmed.
            if self.pending == Some(live) { self.last_owned = Some(live); }
            self.pending = Some(target);
            if !write(target) || read() != Some(target) {
                return Err("Profile change not confirmed; retaining baseline");
            }
        }
        if per_game.is_some() {
            self.last_owned = Some(target);
            self.pending = None;
        } else {
            *self = Self::default();
        }
        Ok((reason, Some(target)))
    }

    // A queued QAM edit is an intent from one wake epoch, not a fresh
    // lifecycle transition. A slow first read can return after resume.
    // Reject that observation before adopting a baseline or issuing a Set.
    // If retirement races an unsubmitted setter, keep the prior owner exactly;
    // an already attempted Set retains its ambiguous/restoration witness.
    fn reconcile_edit(
        &mut self,
        per_game: Option<ArmadaPowerProfile>,
        global: Option<ArmadaPowerProfile>,
        dispatch: &mut ProfileDispatch,
        current: &dyn Fn() -> bool,
        mut read: impl FnMut() -> Option<ArmadaPowerProfile>,
        mut write: impl FnMut(ArmadaPowerProfile, &mut ProfileDispatch, &dyn Fn() -> bool) -> bool,
    ) -> Result<(&'static str, Option<ArmadaPowerProfile>), &'static str> {
        if !current() { return Err("game power edit retired"); }
        let before = *self;
        let attempted_before = dispatch.attempted;
        let result = self.reconcile(per_game, global, || {
            if !current() { return None; }
            let live = read();
            if current() { live } else { None }
        }, |target| {
            current() && write(target, dispatch, current)
        });
        if !current() {
            if dispatch.attempted == attempted_before {
                // No additional Set was admitted on this attempt. Do not
                // claim pending ownership of a value that was never sent.
                *self = before;
            }
            return Err("game power edit retired");
        }
        result
    }
}

#[cfg(target_os = "linux")]
fn live_game_power_profile() -> Option<ArmadaPowerProfile> {
    let raw = output(Ok(cmd_get_armada_property(ArmadaProperty::Profile)))?;
    ArmadaPowerProfile::parse_dbus(&parse_busctl_string(&raw).ok()?).ok()
}

#[cfg(target_os = "linux")]
fn game_power_preset(value: client::perf_profile::PowerProfilePreset) -> ArmadaPowerProfile {
    use client::perf_profile::PowerProfilePreset as Preset;
    match value {
        Preset::Eco => ArmadaPowerProfile::Eco,
        Preset::Balanced => ArmadaPowerProfile::Balanced,
        Preset::Performance => ArmadaPowerProfile::Performance,
    }
}

#[cfg(target_os = "linux")]
type GameTargets = (Option<ArmadaPowerProfile>, Option<ArmadaPowerProfile>);

#[cfg(target_os = "linux")]
fn game_targets(store: &client::perf_profile::ProfileStore, game: Option<u32>) -> GameTargets {
    let per_game = game.and_then(|id| store.per_game.get(&id)).filter(|entry| entry.enabled)
        .and_then(|entry| entry.profile.armada_power_profile).map(game_power_preset);
    (per_game, store.global.armada_power_profile.map(game_power_preset))
}

#[cfg(target_os = "linux")]
pub(crate) fn queue_game_power_transition(active: Option<u32>, revision: u64) {
    queue_game_power(active.filter(|id| *id != 0), None, revision);
}

/// A live QAM edit uses the same baseline owner as launches and restores. A
/// stale detail-page edit must never create a new foreground game transition.
#[cfg(target_os = "linux")]
pub(crate) fn queue_game_power_edit(game: u32, store: &client::perf_profile::ProfileStore, revision: u64) {
    if game != 0 { queue_game_power(Some(game), Some(game_targets(store, Some(game))), revision); }
}

/// Evidence for one foreground transition, never a prediction from preferences.
/// A fresh ticket clears the prior display even on a same-game relaunch.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GamePowerReadout {
    pub(crate) requested_profile: Option<ArmadaPowerProfile>,
    pub(crate) active_profile: Option<ArmadaPowerProfile>,
    pub(crate) baseline_profile: Option<ArmadaPowerProfile>,
}

#[cfg(any(target_os = "linux", test))]
const GAME_PROFILE_VALID: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy)]
struct ProfileReadbackScope {
    revision: u64,
    issued: std::time::Instant,
    wake: u64,
    ac: Option<bool>,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct TransitionJournal {
    game: Option<u32>,
    generation: u64,
    request_stamp: u64,
    scope: Option<ProfileReadbackScope>,
    receipt: Option<GamePowerReadout>,
}

#[cfg(any(target_os = "linux", test))]
impl TransitionJournal {
    fn advance(&mut self, game: Option<u32>, scope: ProfileReadbackScope) -> (Option<u32>, u64) {
        let previous = self.game;
        self.game = game;
        self.generation = self.generation.wrapping_add(1);
        self.request_stamp = profile_request_stamp();
        self.scope = Some(scope);
        self.receipt = None;
        (previous, self.generation)
    }

    fn retire_readback_for(&mut self, game: Option<u32>) {
        if self.game == game {
            self.scope = None;
            self.receipt = None;
        }
    }

    fn publish(&mut self, game: Option<u32>, generation: u64, receipt: GamePowerReadout) -> bool {
        if (self.game, self.generation) != (game, generation) { return false; }
        // Preserve the worker's ownership and existing restoration decisions;
        // a retired transition no longer supplies a UI observation.
        if self.scope.is_some() { self.receipt = Some(receipt); }
        true
    }

    // The caller holds the journal lock throughout receipt and cache
    // publication. A new game ticket cannot slip between its current check
    // and the cache update; explicit manual requests use the independent CAS
    // stamp. Scope retirement still leaves worker/restoration ownership intact.
    fn publish_current(&mut self, game: Option<u32>, generation: u64,
        edit_wake: Option<u64>, live_wake: u64, receipt: GamePowerReadout,
        confirmed: Option<ArmadaPowerProfile>) -> bool {
        if !self.work_current(game, generation, edit_wake, live_wake) {
            return false;
        }
        if !self.publish(game, generation, receipt) { return false; }
        if self.scope.is_some() && let Some(profile) = confirmed {
            record_owned_profile_if_unchanged(self.request_stamp, profile);
        }
        true
    }

    fn work_current(&self, game: Option<u32>, generation: u64, edit_wake: Option<u64>,
        live_wake: u64) -> bool {
        (self.game, self.generation) == (game, generation)
            && edit_wake.is_none_or(|wake| wake == live_wake)
    }

    fn observe_playing(&mut self, game: Option<u32>, revision: u64) {
        if self.scope.is_some_and(|scope| self.game != game || scope.revision != revision) {
            // Only the display lease is retired. A worker already admitted
            // for this AppID retains its original write/restoration ownership.
            self.retire_readback_for(self.game);
        }
    }

    fn for_game(&mut self, game: Option<u32>, revision: u64, wake: u64, ac: Option<bool>,
        now: std::time::Instant) -> Option<GamePowerReadout> {
        let scope = self.scope?;
        if self.game != game {
            return None;
        }
        if scope.revision != revision || scope.wake != wake || scope.ac != ac {
            // A playing revision, input-source edge (including loss of
            // evidence), or wake retires the display only. A later equal value must not
            // resurrect this ticket. Existing worker ownership is untouched.
            self.retire_readback_for(game);
            return None;
        }
        self.receipt.filter(|_| now.checked_duration_since(scope.issued)
            .is_some_and(|age| age < GAME_PROFILE_VALID))
    }
}

#[cfg(target_os = "linux")]
static GAME_TRANSITIONS: std::sync::Mutex<TransitionJournal> = std::sync::Mutex::new(
    TransitionJournal { game: None, generation: 0, request_stamp: 0, scope: None, receipt: None });

#[cfg(target_os = "linux")]
fn game_profile_wake_epoch() -> u64 {
    #[cfg(target_arch = "aarch64")]
    { crate::odin_resume::recovery::global_wake_epoch() }
    // Other Linux targets do not own the Odin suspend monitor.
    #[cfg(not(target_arch = "aarch64"))]
    { 0 }
}

/// Copy only the already accepted battery worker publication. This does not
/// probe hardware, renew a sample, or infer the source from charge direction.
pub(crate) fn observed_profile_ac_source() -> Option<bool> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    {
        let pack = super::SystemStatus::latest_qam_battery_readback()?;
        (!pack.fault).then_some(pack.ac).flatten()
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
    { None }
}

#[cfg(target_os = "linux")]
pub(crate) fn observe_game_power_readback(game: Option<u32>, revision: u64) {
    GAME_TRANSITIONS.lock().unwrap_or_else(|e| e.into_inner())
        .observe_playing(game.filter(|id| *id != 0), revision);
}

#[cfg(target_os = "linux")]
pub(crate) fn game_power_readout(game: Option<u32>, revision: u64) -> Option<GamePowerReadout> {
    let ac = observed_profile_ac_source();
    GAME_TRANSITIONS.try_lock().ok()?.for_game(game,
        revision, game_profile_wake_epoch(), ac, std::time::Instant::now())
}

#[cfg(target_os = "linux")]
fn queue_game_power(game: Option<u32>, edit: Option<GameTargets>, revision: u64) {
    use std::sync::{OnceLock, mpsc};
    type Work = (Option<u32>, Option<u32>, u64, Option<GameTargets>, Option<u64>);
    static QUEUE: OnceLock<Option<mpsc::Sender<Work>>> = OnceLock::new();
    let (from, ticket, edit_wake) = {
        let mut journal = GAME_TRANSITIONS.lock().unwrap_or_else(|e| e.into_inner());
        if edit.is_some() && journal.game != game { return; }
        // Bound the entire request, including queue time. A callback after
        // suspend does not make a pre-wake or late observation fresh.
        let wake = game_profile_wake_epoch();
        let (from, ticket) = journal.advance(game, ProfileReadbackScope {
            revision, issued: std::time::Instant::now(), wake, ac: observed_profile_ac_source(),
        });
        // Only explicit queued edits expire across wake. Lifecycle transfers
        // and restorations still use their existing game/ticket ownership.
        (from, ticket, edit.is_some().then_some(wake))
    };
    let sender = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Work>();
        std::thread::Builder::new().name("aurora-game-profile".into()).spawn(move || {
            let mut state = GamePowerState::default();
            while let Ok((previous, game, ticket, edit, edit_wake)) = rx.recv() {
                let current = || {
                    let j = GAME_TRANSITIONS.lock().unwrap_or_else(|e| e.into_inner());
                    j.work_current(game, ticket, edit_wake, game_profile_wake_epoch())
                };
                let publish = |receipt, confirmed| {
                    let mut j = GAME_TRANSITIONS.lock().unwrap_or_else(|e| e.into_inner());
                    j.publish_current(game, ticket, edit_wake, game_profile_wake_epoch(), receipt, confirmed)
                };
                if !current() { continue; }
                let (per_game, global) = edit.unwrap_or_else(|| {
                    let (store, _) = client::perf_profile::load_from_path(&client::perf_profile::default_profiles_path());
                    game_targets(&store, game)
                });
                let mut dispatch = ProfileDispatch::default();
                for attempt in 0..2 {
                    if !current() { break; }
                    let (reason, requested) = state.plan(per_game, global);
                    let before = state.pre_game_baseline;
                    let write = |target, dispatch: &mut ProfileDispatch, current: &dyn Fn() -> bool| {
                        // Construct the command without recording or sending it,
                        // and check the same ticket + edit wake immediately
                        // before the sole actual invocation.
                        let Ok(mut cmd) = profile_command(target).to_std_command() else { return false; };
                        dispatch.send(current(), || cmd.status().ok().is_some_and(|s| s.success()))
                    };
                    let result = if edit_wake.is_some() {
                        state.reconcile_edit(per_game, global, &mut dispatch, &current,
                            live_game_power_profile, write)
                    } else {
                        state.reconcile(per_game, global, live_game_power_profile, |target| {
                            dispatch.send(current(), || profile_command(target).to_std_command().ok()
                                .and_then(|mut cmd| cmd.status().ok()).is_some_and(|s| s.success()))
                        })
                    };
                    if !current() { break; }
                    let baseline = before.or(state.pre_game_baseline);
                    match result {
                        Ok((detail, observed)) => {
                            let requested = if detail == "external_change" { None } else { requested };
                            // Idle plans need no write but still deserve an actual readback, not a default.
                            let active_profile = observed.or_else(live_game_power_profile);
                            let confirmed = requested.and(observed);
                            if !publish(GamePowerReadout {
                                requested_profile: requested, active_profile, baseline_profile: baseline,
                            }, confirmed) { break; }
                            tracing::info!(from_app = ?previous, to_app = ?game, reason = detail, plan = reason, ?requested,
                                ?active_profile, baseline_profile = ?baseline, remaining_baseline = ?state.pre_game_baseline, "game power transition");
                            break;
                        }
                        Err(detail) => {
                            let active_profile = live_game_power_profile();
                            if !publish(GamePowerReadout {
                                requested_profile: requested, active_profile, baseline_profile: baseline,
                            }, None) { break; }
                            tracing::warn!(from_app = ?previous, to_app = ?game, reason = "unconfirmed", plan = reason, detail, ?requested,
                                ?active_profile, baseline_profile = ?baseline, attempt = attempt + 1,
                                "game power transition unconfirmed");
                            if attempt == 0 { std::thread::sleep(std::time::Duration::from_millis(150)); }
                        }
                    }
                }
            }
        }).map_err(|err| tracing::warn!(%err, "could not start game profile worker")).ok()?;
        Some(tx)
    });
    if let Some(tx) = sender && tx.send((from, game, ticket, edit, edit_wake)).is_err() {
        tracing::warn!("game profile worker stopped");
    }
}

#[cfg(test)]
mod game_transition_tests {
    use super::{ArmadaPowerProfile as P, GamePowerState, ProfileDispatch};
    use std::cell::Cell;

    #[test]
    fn w26b_stale_transition_cannot_overwrite_readback_of_b_or_relaunch() {
        use super::{GamePowerReadout, ProfileReadbackScope, TransitionJournal};
        let mut j = TransitionJournal::default();
        let issued = std::time::Instant::now();
        let scope = ProfileReadbackScope { revision: 1, issued, wake: 3, ac: None };
        let (_, a) = j.advance(Some(1), scope);
        let receipt = GamePowerReadout {
            requested_profile: Some(P::Eco), active_profile: Some(P::Eco), baseline_profile: Some(P::Balanced),
        };
        assert!(j.publish(Some(1), a, receipt));
        let (_, b) = j.advance(Some(2), scope);
        assert_eq!(j.for_game(Some(1), 1, 3, None, issued), None);
        assert_eq!(j.for_game(Some(2), 1, 3, None, issued), None);
        assert!(!j.publish(Some(1), a, receipt));
        let failed = GamePowerReadout { active_profile: None, ..receipt };
        assert!(j.publish(Some(2), b, failed));
        assert_eq!(j.for_game(Some(2), 1, 3, None, issued), Some(failed));
        let (_, next) = j.advance(Some(2), scope);
        assert!(!j.publish(Some(2), b, receipt));
        assert!(j.publish(Some(2), next, receipt));
        j.advance(None, scope);
        assert_eq!(j.for_game(None, 1, 3, None, issued), None);
    }

    #[test]
    fn w52_profile_readback_cannot_survive_scope_retirement_or_delayed_wake() {
        use super::{GAME_PROFILE_VALID, GamePowerReadout, ProfileReadbackScope, TransitionJournal};
        use std::time::{Duration, Instant};

        let issued = Instant::now();
        let scope = ProfileReadbackScope { revision: 1, issued, wake: 3, ac: None };
        let mut j = TransitionJournal::default();
        let (_, first) = j.advance(Some(7), scope);
        let old = GamePowerReadout {
            requested_profile: Some(P::Eco), active_profile: Some(P::Eco), baseline_profile: None,
        };
        assert!(j.publish(Some(7), first, old));
        assert_eq!(j.for_game(Some(7), 1, 3, None, issued + Duration::from_secs(1)), Some(old));
        assert_eq!(j.for_game(Some(7), 1, 3, None, issued + GAME_PROFILE_VALID), None);
        j.retire_readback_for(Some(8));
        assert_eq!(j.for_game(Some(7), 1, 3, None, issued), Some(old));
        assert_eq!(j.for_game(Some(7), 1, 4, None, issued + Duration::from_secs(1)), None);
        assert_eq!(j.for_game(Some(7), 1, 3, None, issued), None); // no wake rollback
        j.retire_readback_for(Some(7));
        assert!(j.publish(Some(7), first, old)); // writer unchanged; receipt cannot return
        assert_eq!(j.for_game(Some(7), 1, 3, None, issued), None);
        let after = issued + Duration::from_secs(1);
        let (_, next) = j.advance(Some(7), ProfileReadbackScope { revision: 1, issued: after, wake: 4, ac: None });
        assert!(!j.publish(Some(7), first, old));
        let fresh = GamePowerReadout { active_profile: Some(P::Balanced), ..old };
        assert!(j.publish(Some(7), next, fresh));
        assert_eq!(j.for_game(Some(7), 1, 4, None, issued), None);
        assert_eq!(j.for_game(Some(7), 1, 4, None, after), Some(fresh));
    }

    #[test]
    fn qam_profile_keeps_request_and_actual_separate_and_never_replays_after_power_edge() {
        use super::{GamePowerReadout, ProfileReadbackScope, TransitionJournal};
        let issued = std::time::Instant::now();
        let receipt = GamePowerReadout {
            requested_profile: Some(P::Performance),
            active_profile: Some(P::Eco),
            baseline_profile: Some(P::Balanced),
        };
        for from in [None, Some(false), Some(true)] {
            for to in [None, Some(false), Some(true)] {
                let mut j = TransitionJournal::default();
                let (_, first) = j.advance(Some(7), ProfileReadbackScope { revision: 1, issued, wake: 3, ac: from });
                assert!(j.publish(Some(7), first, receipt));
                assert_eq!(j.for_game(Some(8), 1, 3, to, issued), None);
                let got = j.for_game(Some(7), 1, 3, from, issued).unwrap();
                assert_eq!((got.requested_profile, got.active_profile), (Some(P::Performance), Some(P::Eco)));
                assert_eq!(j.for_game(Some(7), 1, 3, to, issued), (from == to).then_some(receipt));
                assert!(j.publish(Some(7), first, receipt)); // existing ownership still current
                assert_eq!(j.for_game(Some(7), 1, 3, from, issued), (from == to).then_some(receipt));
                let (_, next) = j.advance(Some(7), ProfileReadbackScope { revision: 1, issued, wake: 4, ac: to });
                assert!(!j.publish(Some(7), first, receipt)); // newer ticket
                assert!(j.publish(Some(7), next, receipt));
                assert_eq!(j.for_game(Some(7), 1, 4, to, issued), Some(receipt));
            }
        }
    }


    #[test]
    fn m48j_no_empty_frame_relaunch_retires_only_readback() {
        use super::{GamePowerReadout, ProfileReadbackScope, TransitionJournal};
        let mut state = client::State::default();
        state.apply(&client::Event::GameStarted { app_id: 7 });
        let game = state.playing;
        let first_revision = state.playing_revision;
        let issued = std::time::Instant::now();
        for observe_before_render in [true, false] {
            let mut j = TransitionJournal::default();
            let (_, ticket) = j.advance(game, ProfileReadbackScope {
                revision: first_revision, issued, wake: 3, ac: None,
            });
            let old = GamePowerReadout {
                requested_profile: Some(P::Eco), active_profile: Some(P::Eco), baseline_profile: Some(P::Balanced),
            };
            assert!(j.publish(game, ticket, old));
            j.observe_playing(game, first_revision);
            assert_eq!(j.for_game(game, first_revision, 3, None, issued), Some(old));
            assert!(j.work_current(game, ticket, None, 3));
            // The watcher consumes both lifecycle events before the next app
            // frame: AppID remains 7, but the actual State generation differs.
            let mut next = state.clone();
            next.apply(&client::Event::GameStopped { app_id: 7 });
            next.apply(&client::Event::GameStarted { app_id: 7 });
            assert_eq!(next.playing, game);
            assert_ne!(next.playing_revision, first_revision);
            let revision = next.playing_revision;
            if observe_before_render {
                j.observe_playing(game, revision);
                // QAM closed: a late completion still owns its old worker,
                // not a current readback. No new worker/ticket is created.
                assert!(j.publish(game, ticket, old));
            }
            assert_eq!(j.for_game(game, revision, 3, None, issued), None);
            assert!(j.work_current(game, ticket, None, 3), "display retirement does not transfer writer ownership");
            assert!(j.publish(game, ticket, old));
            assert_eq!(j.for_game(game, revision, 3, None, issued), None);
            assert_eq!(j.for_game(game, first_revision, 3, None, issued), None);
            let (_, fresh) = j.advance(game, ProfileReadbackScope { revision, issued, wake: 3, ac: None });
            assert!(!j.publish(game, ticket, old));
            assert_eq!(j.for_game(game, revision, 3, None, issued), None);
            let current = GamePowerReadout { active_profile: Some(P::Balanced), ..old };
            assert!(j.publish(game, fresh, current));
            assert_eq!(j.for_game(game, revision, 3, None, issued), Some(current));
            assert!(j.work_current(game, fresh, None, 3));
        }
    }

    #[test]
    fn override_switch_and_exit_use_one_baseline() {
        let mut state = GamePowerState::default();
        let live = Cell::new(P::Balanced);
        let writes = Cell::new(0);
        for (game, global, result, baseline) in [
            (Some(P::Performance), None, P::Performance, Some(P::Balanced)),
            (Some(P::Eco), None, P::Eco, Some(P::Balanced)),
            (None, None, P::Balanced, None),
            (None, None, P::Balanced, None),
        ] {
            state.reconcile(game, global, || Some(live.get()), |p| {
                live.set(p); writes.set(writes.get() + 1); true
            }).unwrap();
            assert_eq!((live.get(), state.pre_game_baseline), (result, baseline));
        }
        assert_eq!(writes.get(), 3, "exit after a no-override game is idle");
    }

    #[test]
    fn cold_home_a_home_b_home_override_or_global_does_not_drift_the_baseline() {
        for b in [Some(P::Balanced), None] {
            let mut state = GamePowerState::default();
            let live = Cell::new(P::Balanced);
            let writes = Cell::new(0);
            for (from, to, game, global, reason, target, expected, baseline) in [
                (None, None, None, Some(P::Eco), "idle", None, P::Balanced, None),
                (None, Some(210970), Some(P::Performance), None, "override", Some(P::Performance), P::Performance, Some(P::Balanced)),
                (Some(210970), None, None, None, "restore", Some(P::Balanced), P::Balanced, None),
                (None, Some(730), b, Some(P::Performance), if b.is_some() { "override" } else { "idle" },
                 b, b.unwrap_or(P::Eco), b.map(|_| P::Eco)),
                (Some(730), None, None, None, if b.is_some() { "restore" } else { "idle" },
                 b.map(|_| P::Eco), P::Eco, None),
            ] {
                if to == Some(730) { live.set(P::Eco); } // user changed the real Home baseline
                assert_eq!(state.plan(game, global), (reason, target), "{from:?}->{to:?}");
                state.reconcile(game, global,
                    || { assert_ne!(reason, "idle"); Some(live.get()) },
                    |p| { writes.set(writes.get() + 1); live.set(p); true }).unwrap();
                assert_eq!((live.get(), state.pre_game_baseline), (expected, baseline));
            }
            assert_eq!(writes.get(), if b.is_some() { 4 } else { 2 });
        }
    }

    #[test]
    fn per_game_then_no_override_prefers_global_when_set() {
        let mut state = GamePowerState::default();
        let live = Cell::new(P::Balanced);
        for (game, expected) in [(Some(P::Performance), P::Performance), (None, P::Eco)] {
            state.reconcile(game, Some(P::Eco), || Some(live.get()),
                |p| { live.set(p); true }).unwrap();
            assert_eq!(live.get(), expected);
        }
        assert_eq!(state.pre_game_baseline, None);
    }

    #[test]
    fn unknown_profile_blocks_first_write_and_failed_restore_keeps_snapshot() {
        let mut state = GamePowerState::default();
        assert!(state.reconcile(Some(P::Performance), None, || None, |_| panic!()).is_err());
        assert_eq!(state.pre_game_baseline, None);
        let live = Cell::new(P::Balanced);
        state.reconcile(Some(P::Performance), None, || Some(live.get()),
            |p| { live.set(p); true }).unwrap();
        assert!(state.reconcile(None, None, || Some(live.get()), |_| true).is_err());
        assert_eq!(state.pre_game_baseline, Some(P::Balanced));
        state.reconcile(None, None, || Some(live.get()), |p| { live.set(p); true }).unwrap();
        assert_eq!(live.get(), P::Balanced);
        assert_eq!(state.pre_game_baseline, None);
    }

    #[test]
    fn w51_one_profile_dispatch_per_ticket_and_late_live_readback() {
        let mut state = GamePowerState::default();
        let mut dispatch = ProfileDispatch::default();
        let live = Cell::new(P::Balanced);
        let writes = Cell::new(0);
        // An unavailable read has not attempted a write.
        assert!(state.reconcile(Some(P::Performance), None, || None,
            |_| panic!("no observed baseline")).is_err());
        // First attempt is acknowledged, but the provider has not yet
        // published the new profile. A second poll cannot reissue the Set.
        for _ in 0..2 {
            assert!(state.reconcile(Some(P::Performance), None, || Some(live.get()), |_| {
                dispatch.send(true, || { writes.set(writes.get()+1); true })
            }).is_err());
        }
        assert_eq!(writes.get(), 1);
        assert_eq!(state.pre_game_baseline, Some(P::Balanced));
        live.set(P::Performance); // delayed same-ticket observed result
        assert_eq!(state.reconcile(Some(P::Performance), None, || Some(live.get()),
            |_| panic!("matching readback needs no Set")), Ok(("game_override", Some(P::Performance))));
        assert_eq!(writes.get(), 1);
        // A separate explicit game exit gets a fresh dispatch, so the
        // original restore path remains available rather than being lost.
        let mut exit = ProfileDispatch::default();
        assert_eq!(state.reconcile(None, None, || Some(live.get()), |p|
            exit.send(true, || { live.set(p); writes.set(writes.get()+1); true })),
            Ok(("pre_game_restore", Some(P::Balanced))));
        assert_eq!(writes.get(), 2);
        assert_eq!(state.pre_game_baseline, None);
        assert!(!ProfileDispatch::default().send(false, || panic!("stale ticket")));
    }

    #[test]
    fn w52_queued_game_edit_retires_after_wake_without_owning_an_unsubmitted_set() {
        use super::{ProfileReadbackScope, TransitionJournal};
        let issued = std::time::Instant::now();
        for blocked_read in [true, false] {
            // A real earlier override established the restoration pair.
            // The next explicit edit is from the same game but old wake.
            let mut state = GamePowerState::default();
            let live = Cell::new(P::Balanced);
            let writes = Cell::new(0);
            state.reconcile(Some(P::Performance), None, || Some(live.get()), |target| {
                writes.set(writes.get() + 1);
                live.set(target);
                true
            }).unwrap();
            let mut journal = TransitionJournal::default();
            let scope = ProfileReadbackScope { revision: 1, issued, wake: 3, ac: None };
            let (_, ticket) = journal.advance(Some(7), scope);
            let wake = Cell::new(3);
            let current = || journal.work_current(Some(7), ticket, Some(scope.wake), wake.get());
            assert!(current());
            assert!(!journal.work_current(Some(7), ticket, Some(3), 4),
                "an old queued edit is skipped even before its first read");
            assert!(journal.work_current(Some(7), ticket, None, 4),
                "normal lifecycle transitions are not wake-bound edits");
            let mut dispatch = ProfileDispatch::default();
            let result = state.reconcile_edit(Some(P::Eco), None, &mut dispatch, &current,
                || {
                    let observed = live.get();
                    if blocked_read { wake.set(4); } // fake wake while first read was blocked
                    Some(observed)
                }, |target, dispatch, allowed| {
                    assert!(!blocked_read, "a retired read must not reach the setter");
                    wake.set(4); // fake wake at final admission, before invoking the setter
                    dispatch.send(allowed(), || {
                        writes.set(writes.get() + 1);
                        live.set(target);
                        true
                    })
                });
            assert_eq!(result, Err("game power edit retired"));
            assert!(!dispatch.attempted && !current());
            assert_eq!(writes.get(), 1, "the stale edit performs zero writes");
            assert_eq!((live.get(), state.pre_game_baseline, state.last_owned, state.pending),
                (P::Performance, Some(P::Balanced), Some(P::Performance), None));

            let (_, fresh) = journal.advance(Some(7), ProfileReadbackScope { revision: 1, issued, wake: 4, ac: None });
            assert!(journal.work_current(Some(7), fresh, Some(4), 4));
            assert!(!journal.work_current(Some(7), ticket, Some(3), 4));
            let (_, exit) = journal.advance(None, ProfileReadbackScope { revision: 1, issued, wake: 4, ac: None });
            assert!(journal.work_current(None, exit, None, 5));
            let mut restore = ProfileDispatch::default();
            assert_eq!(state.reconcile(None, None, || Some(live.get()), |target|
                restore.send(true, || {
                    writes.set(writes.get() + 1);
                    live.set(target);
                    true
                })), Ok(("pre_game_restore", Some(P::Balanced))));
            assert_eq!((writes.get(), live.get(), state.pre_game_baseline), (2, P::Balanced, None));
        }
    }

    #[test]
    fn w52_cold_queued_edit_cannot_create_a_baseline_after_wake() {
        use super::{ProfileReadbackScope, TransitionJournal};
        let mut state = GamePowerState::default();
        let mut dispatch = ProfileDispatch::default();
        let mut journal = TransitionJournal::default();
        let (_, ticket) = journal.advance(Some(7), ProfileReadbackScope {
            revision: 1, issued: std::time::Instant::now(), wake: 3, ac: None,
        });
        let wake = Cell::new(3);
        let current = || journal.work_current(Some(7), ticket, Some(3), wake.get());
        assert_eq!(state.reconcile_edit(Some(P::Eco), None, &mut dispatch, &current,
            || { wake.set(4); Some(P::Balanced) },
            |_, _, _| panic!("retired first observation cannot Set")),
            Err("game power edit retired"));
        assert!(!dispatch.attempted);
        assert_eq!((state.pre_game_baseline, state.last_owned, state.pending), (None, None, None));
        assert_eq!(state.plan(None, None), ("idle", None));
    }

    #[test]
    fn w52_already_dispatched_edit_keeps_original_restoration_pair_across_wake() {
        use super::{ProfileReadbackScope, TransitionJournal};
        let mut state = GamePowerState::default();
        let live = Cell::new(P::Balanced);
        let writes = Cell::new(0);
        state.reconcile(Some(P::Performance), None, || Some(live.get()), |target| {
            writes.set(writes.get() + 1);
            live.set(target);
            true
        }).unwrap();
        let issued = std::time::Instant::now();
        let mut journal = TransitionJournal::default();
        let (_, ticket) = journal.advance(Some(7), ProfileReadbackScope { revision: 1, issued, wake: 3, ac: None });
        let wake = Cell::new(3);
        let current = || journal.work_current(Some(7), ticket, Some(3), wake.get());
        let mut dispatch = ProfileDispatch::default();
        let result = state.reconcile_edit(Some(P::Eco), None, &mut dispatch, &current,
            || Some(live.get()), |target, dispatch, allowed| {
                dispatch.send(allowed(), || {
                    writes.set(writes.get() + 1);
                    live.set(target);
                    wake.set(4); // the actual admitted write may have applied before wake
                    true
                })
            });
        assert_eq!(result, Err("game power edit retired"));
        assert!(dispatch.attempted);
        assert_eq!((writes.get(), live.get(), state.pre_game_baseline, state.pending),
            (2, P::Eco, Some(P::Balanced), Some(P::Eco)));
        assert_eq!(state.reconcile_edit(Some(P::Eco), None, &mut dispatch, &current,
            || panic!("retired edit cannot read again"), |_, _, _| panic!("no repeated write")),
            Err("game power edit retired"));
        let (_, exit) = journal.advance(None, ProfileReadbackScope { revision: 1, issued, wake: 4, ac: None });
        assert!(journal.work_current(None, exit, None, 4));
        assert_eq!(state.reconcile(None, None, || Some(live.get()), |target| {
            writes.set(writes.get() + 1);
            live.set(target);
            true
        }), Ok(("pre_game_restore", Some(P::Balanced))));
        assert_eq!((writes.get(), live.get(), state.pre_game_baseline), (3, P::Balanced, None));
    }

    #[test]
    fn m50q_aba_and_manual_request_fence_late_profile_cache_receipts() {
        use super::{record_last_requested_profile, last_requested_profile,
            GamePowerReadout, ProfileReadbackScope, TransitionJournal};
        let mut j = TransitionJournal::default();
        let issued = std::time::Instant::now();
        let scope = |revision| ProfileReadbackScope { revision, issued, wake: 3, ac: None };
        let receipt = |profile| GamePowerReadout {
            requested_profile: Some(profile), active_profile: Some(profile),
            baseline_profile: Some(P::Balanced),
        };

        record_last_requested_profile(P::Balanced);
        let (_, a) = j.advance(Some(7), scope(1));
        // A manual request is a newer intent even before a new game ticket.
        record_last_requested_profile(P::Performance);
        assert!(j.publish_current(Some(7), a, None, 3, receipt(P::Eco), Some(P::Eco)));
        assert_eq!(last_requested_profile(), Some(P::Performance));
        assert_eq!(j.for_game(Some(7), 1, 3, None, issued), Some(receipt(P::Eco)),
            "measured readout stays independent of the request cache");

        let (_, b) = j.advance(Some(8), scope(2));
        assert!(j.publish_current(Some(8), b, None, 3, receipt(P::Balanced), Some(P::Balanced)));
        assert_eq!(last_requested_profile(), Some(P::Balanced));
        let (_, again) = j.advance(Some(7), scope(3));
        assert!(!j.publish_current(Some(7), a, None, 3, receipt(P::Eco), Some(P::Eco)));
        assert!(!j.publish_current(Some(8), b, None, 3, receipt(P::Performance), Some(P::Performance)));
        assert_eq!(last_requested_profile(), Some(P::Balanced));
        assert_eq!(j.for_game(Some(7), 3, 3, None, issued), None);

        // Same-value manual selection must still retire the worker's cache
        // permission. Value equality alone would allow an ABA overwrite.
        record_last_requested_profile(P::Balanced);
        assert!(j.publish_current(Some(7), again, Some(3), 3, receipt(P::Eco), Some(P::Eco)));
        assert_eq!(last_requested_profile(), Some(P::Balanced));
        assert_eq!(j.for_game(Some(7), 3, 3, None, issued), Some(receipt(P::Eco)));
        assert!(!j.publish_current(Some(7), again, Some(3), 4, receipt(P::Eco), Some(P::Eco)));

        let (_, same) = j.advance(Some(7), scope(4));
        j.observe_playing(Some(7), 5);
        assert!(j.work_current(Some(7), same, None, 3), "only display evidence retires");
        assert!(j.publish_current(Some(7), same, None, 3, receipt(P::Eco), Some(P::Eco)));
        assert_eq!(last_requested_profile(), Some(P::Balanced));
        assert_eq!(j.for_game(Some(7), 5, 3, None, issued), None);

        let (_, exit) = j.advance(None, scope(6));
        record_last_requested_profile(P::Performance);
        assert!(j.publish_current(None, exit, None, 3, receipt(P::Balanced), Some(P::Balanced)));
        assert_eq!(last_requested_profile(), Some(P::Performance), "late exit restore may not relabel a manual selection");
        let (_, fresh) = j.advance(Some(7), scope(7));
        assert!(j.publish_current(Some(7), fresh, None, 3, receipt(P::Eco), Some(P::Eco)));
        assert_eq!(last_requested_profile(), Some(P::Eco), "fresh owned confirmation may update");
    }

    #[test]
    fn leave_external_manual_change_in_place_if_no_global() {
        let mut state = GamePowerState::default();
        let live = Cell::new(P::Balanced);
        state.reconcile(Some(P::Performance), None, || Some(live.get()),
            |p| { live.set(p); true }).unwrap();
        live.set(P::Eco);
        assert_eq!(state.reconcile(None, None, || Some(live.get()), |_| panic!()),
            Ok(("external_change", Some(P::Eco))));
        assert_eq!(state.pre_game_baseline, None);
    }
}

/// Typed runtime contracts. SteamOS Manager's public API is on the user bus;
/// the Armada board service is on the system bus. No privileged fallback.
#[cfg(any(test, target_os = "linux"))]
const CPU_SCHED_IFACE: &str = "com.steampowered.SteamOSManager1.CpuScheduler1";
#[cfg(any(test, target_os = "linux"))]
const LOW_POWER_IFACE: &str = "com.steampowered.SteamOSManager1.LowPowerMode1";
#[cfg(any(test, target_os = "linux"))]
const DOWNLOAD_CLIENT: &str = "Aurora";

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug)]
pub(crate) enum TuneProperty { GpuLevel, GpuClock, CpuScheduler }

#[cfg(any(test, target_os = "linux"))]
fn checked_busctl(args: &[&str]) -> Result<ArgvCommand, ArmadaPowerError> {
    let cmd = ArgvCommand::new(BUSCTL_PROGRAM, args.iter().map(|s| (*s).to_owned()).collect());
    cmd.validate()?;
    Ok(cmd)
}

#[cfg(any(test, target_os = "linux"))]
impl TuneProperty {
    fn destination(self) -> [&'static str; 5] {
        match self {
            Self::GpuLevel => ["--system", ARMADA_SERVICE, ARMADA_OBJECT_PATH, ARMADA_INTERFACE, "GpuPerformanceLevel"],
            Self::GpuClock => ["--system", ARMADA_SERVICE, ARMADA_OBJECT_PATH, ARMADA_INTERFACE, "ManualGpuClock"],
            Self::CpuScheduler => ["--user", STEAMOS_MANAGER_SERVICE, STEAMOS_MANAGER_OBJECT_PATH, CPU_SCHED_IFACE, "CpuScheduler"],
        }
    }

    fn get(self) -> Result<ArgvCommand, ArmadaPowerError> {
        let [bus, svc, path, iface, prop] = self.destination();
        checked_busctl(&[bus, "--timeout=2s", "get-property", svc, path, iface, prop])
    }

    fn accepts(self, sig: &str, value: &str) -> bool {
        match self {
            Self::GpuLevel => sig == "s" && matches!(value, "auto" | "manual"),
            Self::CpuScheduler => sig == "s" && matches!(value, "none" | "lavd"),
            // Numeric syntax is not hardware admission. The private guard
            // and runtime generation/authorized exact OPP are checked later.
            Self::GpuClock => matches!(sig, "q" | "u" | "i" | "t") && value.parse::<u16>()
                .is_ok_and(|v| v != 0 && v.to_string() == value),
        }
    }

    fn set(self, sig: &str, value: &str) -> Result<ArgvCommand, ArmadaPowerError> {
        if !self.accepts(sig, value) { return Err(ArmadaPowerError::InvalidCommand { reason: "unsupported hardware property value".into() }); }
        let [bus, svc, path, iface, prop] = self.destination();
        checked_busctl(&[bus, "--timeout=2s", "set-property", svc, path, iface, prop, sig, value])
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn cmd_enter_download_mode() -> Result<ArgvCommand, ArmadaPowerError> {
    checked_busctl(&["--user", "--timeout=2s", "call", STEAMOS_MANAGER_SERVICE, STEAMOS_MANAGER_OBJECT_PATH,
        LOW_POWER_IFACE, "EnterDownloadMode", "s", DOWNLOAD_CLIENT])
}

/// The handle, not a successful command exit, owns the low-power request.
/// Never invoked by readout/rendering. The caller drops the FD to release the lease.
#[cfg(target_os = "linux")]
pub(crate) async fn acquire_download_mode() -> Option<zbus::zvariant::OwnedFd> {
    cmd_enter_download_mode().ok()?;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let conn = zbus::Connection::session().await.ok()?;
        let reply = conn.call_method(Some(STEAMOS_MANAGER_SERVICE), STEAMOS_MANAGER_OBJECT_PATH,
            Some(LOW_POWER_IFACE), "EnterDownloadMode", &(DOWNLOAD_CLIENT,)).await.ok()?;
        reply.body().deserialize::<zbus::zvariant::OwnedFd>().ok()
    }).await.ok().flatten()
}

#[cfg(target_os = "linux")]
fn output(cmd: Result<ArgvCommand, ArmadaPowerError>) -> Option<String> {
    let out = cmd.ok()?.to_std_command().ok()?.output().ok()?;
    if !out.status.success() || out.stdout.len() > 65536 { return None; }
    String::from_utf8(out.stdout).ok()
}

#[cfg(any(test, target_os = "linux"))]
fn parse_clock(raw: &str) -> Option<(&str, u16)> {
    let mut words = strip_busctl_variant_prefix(raw).split_ascii_whitespace();
    let sig = words.next()?;
    if !matches!(sig, "q" | "u" | "i" | "t") { return None; }
    let value = words.next()?.parse().ok()?;
    words.next().is_none().then_some((sig, value))
}

#[cfg(any(test, target_os = "linux"))]
fn valid_unique_owner(raw: &str) -> bool {
    raw.strip_prefix(':').is_some_and(|tail| {
        let mut parts = tail.split('.');
        matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None)
            if !a.is_empty() && !b.is_empty() && a.bytes().all(|v| v.is_ascii_digit())
                && b.bytes().all(|v| v.is_ascii_digit()) && tail.len() <= 48)
    })
}

#[cfg(any(test, target_os = "linux"))]
fn parse_gpu_hz_set(raw: &str) -> Option<Vec<u64>> {
    let mut values: Vec<u64> = raw.split_ascii_whitespace().map(str::parse::<u64>).collect::<Result<_,_>>().ok()?;
    if values.is_empty() || values.len() > 128 || values.iter().any(|&v| v == 0 || v > u64::from(u16::MAX)*1_000_000) { return None; }
    values.sort_unstable();
    if values.windows(2).any(|w| w[0] == w[1]) { return None; }
    Some(values)
}

#[cfg(target_os = "linux")]
fn gpu_bus_generation() -> Option<(String, String)> {
    let read = |args: &[&str]| parse_busctl_string(&output(checked_busctl(args))?).ok();
    let id = || read(&["--system", "--timeout=2s", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
        "org.freedesktop.DBus", "GetId"]);
    let owner = || read(&["--system", "--timeout=2s", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus",
        "org.freedesktop.DBus", "GetNameOwner", "s", ARMADA_SERVICE]);
    let bus = id()?;
    let unique = owner()?;
    if !valid_unique_owner(&unique) || bus.len() != 32 || !bus.bytes().all(|v| v.is_ascii_hexdigit())
        || id()? != bus || owner()? != unique { return None; }
    Some((bus, unique))
}

#[cfg(target_os = "linux")]
fn gpu_devfreq_readback(bus: Option<(String, String)>) -> Option<GpuCapability> {
    use std::{fs, os::unix::{fs::MetadataExt, io::{AsRawFd, FromRawFd}}};
    fn bounded_at(dir: &fs::File, leaf: &std::ffi::CStr, max: usize) -> Option<Vec<u8>> {
        let fd = unsafe { libc::openat(dir.as_raw_fd(), leaf.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK) };
        if fd < 0 { return None; }
        let file = unsafe { fs::File::from_raw_fd(fd) };
        let mut bytes = Vec::new();
        file.take((max + 1) as u64).read_to_end(&mut bytes).ok()?;
        (bytes.len() <= max).then_some(bytes)
    }
    let key = |file: &fs::File| file.metadata().ok().map(|m| (m.dev(), m.ino()));
    let mut found = None;
    let entries = fs::read_dir("/sys/class/devfreq").ok()?;
    for (index, entry) in entries.take(129).enumerate() {
        if index == 128 { return None; }
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue; };
        // Only an Adreno GPU-class endpoint with matching DT identity. Do
        // not scan or open other accelerator/NPU devices or arbitrary paths.
        if !(name.ends_with(".gpu") || name == "kgsl-3d0") { continue; }
        if !name.bytes().all(|v| v.is_ascii_alphanumeric() || matches!(v, b'.' | b'-' | b'_')) { continue; }
        let df = entry.path().canonicalize().ok()?;
        let device_path = df.join("device").canonicalize().ok()?;
        if !df.starts_with("/sys/devices") || !device_path.starts_with("/sys/devices")
            || !df.starts_with(&device_path) { continue; }
        let dt = device_path.join("of_node").canonicalize().ok()?;
        if !dt.starts_with("/sys/firmware/devicetree/base") { continue; }
        let dt_file = fs::File::open(&dt).ok()?;
        let compatible = bounded_at(&dt_file, c"compatible", 4096)?;
        if !compatible.split(|v| *v == 0).any(|v| v == b"qcom,adreno" || v == b"qcom,kgsl-3d0") { continue; }
        let dir = fs::File::open(&df).ok()?;
        let device = fs::File::open(&device_path).ok()?;
        if !dir.metadata().ok()?.is_dir() || !device.metadata().ok()?.is_dir() { continue; }
        let df_key = key(&dir)?;
        let device_key = key(&device)?;
        let frequencies = || parse_gpu_hz_set(std::str::from_utf8(&bounded_at(&dir, c"available_frequencies", 8192)?).ok()?);
        let hz = |leaf| std::str::from_utf8(&bounded_at(&dir, leaf, 64)?).ok()?.trim().parse::<u64>().ok();
        let available_hz = frequencies()?;
        let min_hz = hz(c"min_freq").filter(|&v| v > 0);
        let max_hz = hz(c"max_freq").filter(|&v| v > 0);
        let current_hz = hz(c"cur_freq");
        // Race-safe same endpoint: device/path remap or OPP change means no
        // coherent snapshot. Read-only means never open writable sysfs files.
        if frequencies()? != available_hz || hz(c"min_freq").filter(|&v| v > 0) != min_hz
            || hz(c"max_freq").filter(|&v| v > 0) != max_hz
            || entry.path().canonicalize().ok()? != df || df.join("device").canonicalize().ok()? != device_path
            || key(&fs::File::open(&df).ok()?)? != df_key || key(&fs::File::open(&device_path).ok()?)? != device_key
            || min_hz.zip(max_hz).is_some_and(|(lo,hi)| lo > hi) { return None; }
        if found.is_some() { return None; } // never guess among two GPUs
        found = Some(GpuCapability { generation: GpuGeneration { bus: bus.clone(), device: device_key, devfreq: df_key },
            available_hz, current_hz, min_hz, max_hz, control: None });
    }
    found
}

/// Physical GPU clock only, using the same Adreno endpoint and inode/OPP
/// witnesses as the control panel. No provider or manual-target query.
#[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
pub(crate) fn measured_hud_gpu_clock_hz() -> Option<u64> {
    gpu_devfreq_readback(None)?.current_hz.filter(|&hz| hz <= u64::from(u16::MAX) * 1_000_000)
}

#[cfg(target_os = "linux")]
fn read_gpu_capability() -> Option<GpuCapability> {
    read_managed_gpu().map(|(capability, _)| capability)
}

#[cfg(any(test, target_os = "linux"))]
fn gpu_bound_read(generation: &GpuGeneration, property: Option<&str>) -> Result<ArgvCommand, ArmadaPowerError> {
    let (_, owner) = generation.bus.as_ref().ok_or_else(|| ArmadaPowerError::InvalidCommand {
        reason: "GPU provider identity unavailable".into()
    })?;
    let mut cmd = match property {
        Some(name) => checked_busctl(&["--system", "--timeout=2s", "get-property", owner,
            ARMADA_OBJECT_PATH, ARMADA_INTERFACE, name])?,
        None => checked_busctl(&["--system", "--timeout=2s", "introspect", owner,
            ARMADA_OBJECT_PATH, ARMADA_INTERFACE])?,
    };
    cmd.gpu_read_generation = Some(generation.clone());
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn read_managed_gpu() -> Option<(GpuCapability, Option<GpuTuningSnapshot>)> {
    let bus = gpu_bus_generation();
    let begin = gpu_devfreq_readback(bus.clone())?;
    // Read the same pair on either side of the contract, not twice before it.
    let provider = read_gpu_contract_snapshot(&begin, &mut |request| TuningIo::from_output(output(request)));
    let mut end = gpu_devfreq_readback(bus.clone())?;
    if end.generation != begin.generation || end.available_hz != begin.available_hz
        || gpu_bus_generation() != bus { return None; }
    // Linux physical frequency is still available without a bus owner.
    // Provider state is never published as MHz without a verified contract.
    let (control, pair) = provider.unzip();
    end.control = control;
    Some((end, pair))
}

#[cfg(target_os = "linux")]
fn gpu_generation_is_current(generation: &GpuGeneration) -> bool {
    let bus = gpu_bus_generation();
    bus.is_some() && generation.bus == bus
        && gpu_devfreq_readback(bus).is_some_and(|sample| &sample.generation == generation)
}

// busctl renders a{su} as: number-of-entries, then quoted name + count per entry.
#[cfg(any(test, target_os = "linux"))]
fn lease_count(raw: &str) -> Option<u32> {
    let entries = raw.trim().strip_prefix("a{su} ")?;
    let (n, mut rest) = entries.split_once(char::is_whitespace).unwrap_or((entries, ""));
    let n = n.parse::<usize>().ok().filter(|n| *n <= 1024)?;
    let mut total: u32 = 0;
    for _ in 0..n {
        let (_, after) = parse_quoted_token(rest.trim_start())?;
        let after = after.trim_start();
        let (count, tail) = after.split_once(char::is_whitespace).unwrap_or((after, ""));
        total = total.checked_add(count.parse().ok()?)?;
        rest = tail;
    }
    rest.trim().is_empty().then_some(total)
}

#[cfg(target_os = "linux")]
pub(crate) fn read_tuning(tel: &mut ArmadaPowerTelemetry) {
    let (capability, gpu) = read_managed_gpu().map_or((None, None), |(cap, gpu)| (Some(cap), gpu));
    tel.gpu_capability = capability;
    tel.gpu_manual = gpu.map(|snapshot| snapshot.manual);
    tel.gpu_clock_mhz = gpu.map(|snapshot| snapshot.target);
    tel.cpu_lavd = read_cpu_tuning(&mut |request| TuningIo::from_output(output(request)));
    tel.download_leases = output(checked_busctl(&["--user", "--timeout=2s", "call", STEAMOS_MANAGER_SERVICE,
        STEAMOS_MANAGER_OBJECT_PATH, LOW_POWER_IFACE, "ListDownloadModeHandles"])).and_then(|s| lease_count(&s));
}

#[cfg(any(target_os = "linux", test))]
enum TuningIo {
    Reply(String),
    Failed,
    // The owner changed or a command never passed local validation. Unlike
    // a transport error, this must not create a pending attempted value.
    NotSent,
    // A definitive structured provider error: not a timeout or an
    // ambiguous daemon failure. No pending attempted value is created.
    Refused,
    // A fresh pre-write observation disagreed with the lease. Do not
    // reacquire or roll back over the new owner of the setting.
    StateChanged,
}

#[cfg(any(target_os = "linux", test))]
impl TuningIo {
    fn from_output(output: Option<String>) -> Self {
        output.map_or(Self::Failed, Self::Reply)
    }
    fn data(self) -> Option<String> {
        match self { Self::Reply(value) => Some(value), Self::Failed | Self::NotSent | Self::Refused | Self::StateChanged => None }
    }
    fn ack(self) -> Option<bool> {
        match self { Self::Reply(_) => Some(true), Self::Failed => Some(false), Self::NotSent | Self::Refused | Self::StateChanged => None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GpuTuningSnapshot {
    manual: bool,
    signature: &'static str,
    target: u16,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug)]
struct TuningLease<T> {
    original: T,
    held: T,
    // A setter timeout or unavailable readback is ambiguous. A known
    // attempted value can be inspected later, never blindly written again.
    pending: Option<T>,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaseReadback { Held, Pending, Drift }

#[cfg(any(target_os = "linux", test))]
impl<T: Copy + Eq> TuningLease<T> {
    fn new(original: T) -> Self { Self { original, held: original, pending: None } }
    fn observe(&mut self, value: T) -> LeaseReadback {
        if self.pending == Some(value) {
            self.held = value;
            self.pending = None;
            LeaseReadback::Held
        } else if self.held == value {
            if self.pending.is_some() { LeaseReadback::Pending } else { LeaseReadback::Held }
        } else { LeaseReadback::Drift }
    }

    /// At most two real post-write property observations, both off the UI
    /// thread. A readback matching the attempted state resolves the lease;
    /// an unrelated value revokes it immediately. A timeout/unknown result
    /// never authorizes a second write on its own.
    fn post_write(&mut self, target: T, ack: bool, mut read: impl FnMut() -> Option<T>) -> LeaseReadback {
        self.pending = Some(target);
        for _ in 0..2 {
            if let Some(actual) = read() {
                match self.observe(actual) {
                    LeaseReadback::Held => return if ack { LeaseReadback::Held } else { LeaseReadback::Pending },
                    LeaseReadback::Drift => return LeaseReadback::Drift,
                    LeaseReadback::Pending => {},
                }
            }
        }
        // Two old readings still cannot disprove a delayed setter. Keep the
        // pending candidate until exact target, provider cancellation, or
        // proven unrelated drift. Never reissue/rollback by counting reads.
        LeaseReadback::Pending
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TuningOwner { account: u64, login: u64, app: u32, revision: u64 }

#[cfg(any(target_os = "linux", test))]
impl TuningOwner {
    fn active(self) -> bool {
        self.account != 0 && self.login != 0 && self.app != 0 && self.revision != 0
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TuningResult { gpu: bool, cpu: bool }

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct AppliedTuning {
    gpu: Option<TuningLease<GpuTuningSnapshot>>,
    scheduler: Option<TuningLease<bool>>,
    gpu_revoked: Option<u16>,
    gpu_failed: Option<u16>,
    // A rejected acquisition may still owe the previous pair its own restore.
    // The lease, including any ambiguous setter, keeps its original generation.
    gpu_failure_restore: bool,
    scheduler_revoked: Option<bool>,
    // Separate owners: an unresolved GPU restore never suppresses a safe
    // scheduler restore or creates a scheduler lease for the wrong game.
    gpu_owner: Option<TuningOwner>,
    scheduler_owner: Option<TuningOwner>,
    gpu_capability: Option<GpuCapability>,
    gpu_lease_generation: Option<GpuGeneration>,
    // A pre-existing matching pair is observable but not owned. Keep
    // that distinction on periodic rechecks: later external changes
    // cannot silently convert it into a game lease.
    gpu_unowned_match: Option<(GpuGeneration, GpuTuningSnapshot)>,
    gpu_state: GpuPolicyState,
}

#[cfg(any(target_os = "linux", test))]
fn read_gpu_pair_once(generation: &GpuGeneration,
    execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> Option<GpuTuningSnapshot> {
    let (_, owner) = generation.bus.as_ref()?;
    if !valid_unique_owner(owner) { return None; }
    let mut read = |name| execute(gpu_bound_read(generation, Some(name))).data();
    let manual = match parse_busctl_string(&read("GpuPerformanceLevel")?).ok()?.as_str() {
        "auto" => false, "manual" => true, _ => return None,
    };
    let raw = read("ManualGpuClock")?;
    let ("u", target) = parse_clock(&raw)? else { return None; };
    (target != 0).then_some(GpuTuningSnapshot { manual, signature: "u", target })
}

#[cfg(any(target_os = "linux", test))]
fn read_gpu_tuning_bound(capability: &GpuCapability,
    execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> Option<GpuTuningSnapshot> {
    let first = read_gpu_pair_once(&capability.generation, execute)?;
    (read_gpu_pair_once(&capability.generation, execute)? == first).then_some(first)
}

#[cfg(any(target_os = "linux", test))]
fn read_gpu_contract_snapshot(capability: &GpuCapability,
    execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo)
    -> Option<(managed_limit::GpuControl, GpuTuningSnapshot)> {
    let first = read_gpu_pair_once(&capability.generation, execute)?;
    let mut read = |property| execute(gpu_bound_read(&capability.generation, property)).data();
    let control = managed_limit::GpuControl::verified(
        &read(None)?, &read(Some(managed_limit::GPU_MODES))?,
        &read(Some(managed_limit::GPU_CLOCK_MIN))?, &read(Some(managed_limit::GPU_CLOCK_MAX))?,
        first.target, &capability.available_hz,
    )?;
    // The service may change mode/clock without replacing its D-Bus owner
    // or device. A split sample is not an observed target or a writable cap.
    // Kernel Hz telemetry remains independent. No extra Get or Set is needed.
    let last = read_gpu_pair_once(&capability.generation, execute)?;
    (first == last).then_some((control, last))
}

#[cfg(any(target_os = "linux", test))]
fn read_cpu_tuning(execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo)
    -> Option<bool> {
    match parse_busctl_string(&execute(TuneProperty::CpuScheduler.get()).data()?).ok()?.as_str() {
        "lavd" => Some(true), "none" => Some(false), _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn cpu_tuning_token(value: bool) -> &'static str { if value { "lavd" } else { "none" } }

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GpuTransition { Held, Pending, Drift, NotSent, Refused }

#[cfg(any(target_os = "linux", test))]
fn transition_gpu(
    lease: &mut TuningLease<GpuTuningSnapshot>, next: GpuTuningSnapshot, capability: &GpuCapability,
    execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo,
) -> GpuTransition {
    let before = lease.held;
    if before == next { return GpuTransition::Held; }
    // Each command changes exactly one property. Never combine a mode and
    // target guess or mutate an unverified signature.
    let command = if before.signature != next.signature { return GpuTransition::Drift; }
        else if before.manual != next.manual && before.target == next.target {
            TuneProperty::GpuLevel.set("s", if next.manual { "manual" } else { "auto" })
        } else if before.manual && next.manual && before.target != next.target {
            TuneProperty::GpuClock.set(before.signature, &next.target.to_string())
        } else { return GpuTransition::Drift; };
    let Some(provider_bounds_mhz) = capability.provider_bounds_mhz() else { return GpuTransition::NotSent; };
    let guard = GpuSetGuard {
        generation: capability.generation.clone(), opps_hz: capability.available_hz.clone(),
        provider_bounds_mhz, original_target: lease.original.target, target: next.target, expected: before,
    };
    if !guard.permits_on(capability) { return GpuTransition::NotSent; }
    let command = command.and_then(|mut cmd| {
        let (_, owner) = capability.generation.bus.as_ref().ok_or(ArmadaPowerError::InvalidCommand { reason: "GPU provider identity unavailable".into() })?;
        if !valid_unique_owner(owner) { return Err(ArmadaPowerError::InvalidCommand { reason: "GPU provider changed".into() }); }
        cmd.args[3] = owner.clone(); // never retarget a replaced well-known name
        cmd.gpu_set_guard = Some(guard);
        Ok(cmd)
    });
    let ack = match execute(command) {
        TuningIo::StateChanged => return GpuTransition::Drift,
        TuningIo::NotSent => return GpuTransition::NotSent,
        TuningIo::Refused => return GpuTransition::Refused,
        TuningIo::Reply(_) => true,
        TuningIo::Failed => false,
    };
    match lease.post_write(next, ack, || read_gpu_tuning_bound(capability, execute)) {
        LeaseReadback::Held => GpuTransition::Held,
        LeaseReadback::Pending => GpuTransition::Pending,
        LeaseReadback::Drift => GpuTransition::Drift,
    }
}

#[cfg(target_os = "linux")]
async fn gpu_pair_on_connection(props: &zbus::Proxy<'_>) -> Option<GpuTuningSnapshot> {
    use zbus::{proxy::MethodFlags, zvariant::OwnedValue};
    let level: OwnedValue = props.call_with_flags("Get", MethodFlags::NoAutoStart.into(),
        &(ARMADA_INTERFACE, "GpuPerformanceLevel")).await.ok()??;
    let manual = match <&str>::try_from(&level).ok()? {
        "auto" => false,
        "manual" => true,
        _ => return None,
    };
    let clock: OwnedValue = props.call_with_flags("Get", MethodFlags::NoAutoStart.into(),
        &(ARMADA_INTERFACE, "ManualGpuClock")).await.ok()??;
    let target = u16::try_from(u32::try_from(clock).ok()?).ok()?;
    (target != 0).then_some(GpuTuningSnapshot { manual, signature: "u", target })
}

#[cfg(target_os = "linux")]
async fn gpu_bounds_on_connection(props: &zbus::Proxy<'_>) -> Option<(u16, u16)> {
    use zbus::{proxy::MethodFlags, zvariant::OwnedValue};
    let min: OwnedValue = props.call_with_flags("Get", MethodFlags::NoAutoStart.into(),
        &(ARMADA_INTERFACE, managed_limit::GPU_CLOCK_MIN)).await.ok()??;
    let max: OwnedValue = props.call_with_flags("Get", MethodFlags::NoAutoStart.into(),
        &(ARMADA_INTERFACE, managed_limit::GPU_CLOCK_MAX)).await.ok()??;
    Some((u16::try_from(u32::try_from(min).ok()?).ok()?,
          u16::try_from(u32::try_from(max).ok()?).ok()?))
}

#[cfg(target_os = "linux")]
fn send_owned_gpu_set(cmd: &ArgvCommand, guard: &GpuSetGuard, current: impl FnOnce() -> bool) -> TuningIo {
    use std::{cell::Cell, time::Duration};
    use zbus::{Connection, Proxy, proxy::{CacheProperties, MethodFlags}, zvariant::Value};
    const BUS: &str = "org.freedesktop.DBus";
    const PROPS: &str = "org.freedesktop.DBus.Properties";
    const TIMEOUT: Duration = Duration::from_secs(2);
    if cmd.program != BUSCTL_PROGRAM || cmd.validate().is_err() || !cmd.has_known_dbus_contract()
        || !read_gpu_capability().is_some_and(|fresh| guard.permits_on(&fresh)) {
        return TuningIo::NotSent;
    }
    let Some((bus_id, owner)) = &guard.generation.bus else { return TuningIo::NotSent; };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return TuningIo::NotSent;
    };
    let attempted = Cell::new(false);
    let attempted_ref = &attempted;
    let outcome = rt.block_on(async move {
        tokio::time::timeout(TIMEOUT, async move {
            let conn = Connection::system().await.ok()?;
            let dbus = zbus::proxy::Builder::<Proxy>::new(&conn)
                .destination(BUS).ok()?.path("/org/freedesktop/DBus").ok()?
                .interface(BUS).ok()?.cache_properties(CacheProperties::No).build().await.ok()?;
            let flags = MethodFlags::NoAutoStart;
            let actual_id: String = dbus.call_with_flags("GetId", flags.into(), &()).await.ok()??;
            let actual_owner: String = dbus.call_with_flags("GetNameOwner", flags.into(),
                &(ARMADA_SERVICE,)).await.ok()??;
            if &actual_id != bus_id || &actual_owner != owner { return Some(TuningIo::NotSent); }
            let props = zbus::proxy::Builder::<Proxy>::new(&conn)
                .destination(owner.as_str()).ok()?.path(ARMADA_OBJECT_PATH).ok()?
                .interface(PROPS).ok()?.cache_properties(CacheProperties::No).build().await.ok()?;
            let first = gpu_pair_on_connection(&props).await?;
            let same_bounds = gpu_bounds_on_connection(&props).await == Some(guard.provider_bounds_mhz);
            let second = gpu_pair_on_connection(&props).await?;
            if !prewrite_gpu_pair_matches(guard, first, second) { return Some(TuningIo::StateChanged); }
            if !same_bounds { return Some(TuningIo::NotSent); }
            let still_owner: String = dbus.call_with_flags("GetNameOwner", flags.into(),
                &(ARMADA_SERVICE,)).await.ok()??;
            if &still_owner != owner
                || !gpu_devfreq_readback(guard.generation.bus.clone())
                    .is_some_and(|cap| guard.same_opps(&cap))
                || !current() { return Some(TuningIo::NotSent); }
            let (next, value) = match cmd.args[6].as_str() {
                "ManualGpuClock" => (
                    GpuTuningSnapshot { target: guard.target, ..guard.expected },
                    Value::from(u32::from(guard.target)),
                ),
                "GpuPerformanceLevel" => (
                    GpuTuningSnapshot { manual: cmd.args[8] == "manual", ..guard.expected },
                    Value::from(cmd.args[8].as_str()),
                ),
                _ => return Some(TuningIo::NotSent),
            };
            // Ask the existing daemon under the current UID, without file
            // writes, activation, or interactive authorization. A stable
            // unique destination on this connection cannot target a new bus.
            attempted_ref.set(true);
            let result: Result<Option<()>, zbus::Error> = props.call_with_flags("Set", flags.into(),
                &(ARMADA_INTERFACE, cmd.args[6].as_str(), value)).await;
            Some(match result {
                Ok(Some(())) => {
                    // Confirm on the actual Set connection and unique owner,
                    // not a later process on a new bus. Readback failure or a
                    // delayed implementation is ambiguous, never another Set.
                    let bounds_after = gpu_bounds_on_connection(&props).await;
                    let matched = gpu_pair_on_connection(&props).await == Some(next);
                    let owner_after: Option<String> = dbus.call_with_flags("GetNameOwner", flags.into(),
                        &(ARMADA_SERVICE,)).await.ok().flatten();
                    if matched && bounds_after == Some(guard.provider_bounds_mhz)
                        && owner_after.as_deref() == Some(owner.as_str())
                        && gpu_devfreq_readback(guard.generation.bus.clone())
                            .is_some_and(|cap| guard.same_opps(&cap)) {
                        TuningIo::Reply(String::new())
                    } else {
                        TuningIo::Failed
                    }
                }
                Err(zbus::Error::MethodError(name, _, _)) if definitive_gpu_refusal(name.as_str())
                    => TuningIo::Refused,
                _ => TuningIo::Failed,
            })
        }).await
    });
    match outcome {
        Ok(Some(result)) => result,
        _ if attempted.get() => TuningIo::Failed,
        _ => TuningIo::NotSent,
    }
}

#[cfg(any(test, target_os = "linux"))]
fn prewrite_gpu_pair_matches(guard: &GpuSetGuard, first: GpuTuningSnapshot, second: GpuTuningSnapshot) -> bool {
    first == guard.expected && second == guard.expected
}

#[cfg(any(test, target_os = "linux"))]
fn definitive_gpu_refusal(name: &str) -> bool {
    // Reject based on structured D-Bus error names, not localized stderr.
    // A timeout or an unspecified daemon failure remains ambiguous.
    matches!(name, "org.freedesktop.DBus.Error.AccessDenied" |
        "org.freedesktop.DBus.Error.AuthFailed" |
        "org.freedesktop.DBus.Error.PropertyReadOnly" |
        "org.freedesktop.DBus.Error.UnknownProperty" |
        "org.freedesktop.DBus.Error.NameHasNoOwner" |
        "org.freedesktop.DBus.Error.ServiceUnknown")
}

#[cfg(any(target_os = "linux", test))]
fn transition_cpu(
    lease: &mut TuningLease<bool>, next: bool,
    execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo,
) -> LeaseReadback {
    if lease.held == next { return LeaseReadback::Held; }
    let Some(ack) = execute(TuneProperty::CpuScheduler.set("s", cpu_tuning_token(next))).ack()
        else { return LeaseReadback::Pending };
    lease.post_write(next, ack, || read_cpu_tuning(execute))
}

#[cfg(any(target_os = "linux", test))]
impl AppliedTuning {
    #[cfg(test)]
    fn with_fixture() -> Self {
        Self { gpu_capability: Some(GpuCapability::fixture(&[320, 410, 500, 600, 610, 700, 750, 800, 900, 1150], 1, true)), ..Self::default() }
    }
    fn release_gpu(&mut self,
        execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        self.gpu_unowned_match = None;
        let restored = self.restore_gpu_lease(execute);
        if self.gpu.is_none() {
            self.gpu_failure_restore = false;
        } else if self.gpu_failure_restore {
            // Do not expose a retry of the rejected request while its restore
            // still lacks proof. Device change/drift retire the lease instead.
            self.gpu_state = GpuPolicyState::Pending;
        }
        restored
    }

    // Restore the actual original target while still manual, then restore
    // the actual original mode (including a manual baseline). Every step
    // verifies the complete held pair; never unconditionally force auto.
    fn restore_gpu_lease(&mut self,
        execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        let Some(mut lease) = self.gpu.take() else { self.gpu_state = GpuPolicyState::Released; self.gpu_lease_generation = None; return true };
        let Some(capability) = self.gpu_capability.clone() else { self.gpu = Some(lease); self.gpu_state = GpuPolicyState::Unknown; return false };
        if self.gpu_lease_generation.as_ref().is_some_and(|g| g.awaits_provider(&capability.generation)) {
            self.gpu = Some(lease);
            self.gpu_state = if lease.pending.is_some() { GpuPolicyState::Pending } else { GpuPolicyState::AuthorizationUnknown };
            return false;
        }
        if self.gpu_lease_generation.as_ref() != Some(&capability.generation) {
            // Never restore an old device/daemon onto a new generation.
            self.gpu_lease_generation = None;
            self.gpu_state = GpuPolicyState::DeviceChanged;
            return false;
        }
        // A readonly but still verified contract can prove a previously
        // attempted restore. Never let lost write permission hide readback.
        if capability.manual_targets_mhz().is_none() {
            self.gpu = Some(lease);
            self.gpu_state = if lease.pending.is_some() { GpuPolicyState::Pending } else { GpuPolicyState::AuthorizationUnknown };
            return false;
        }
        let Some(actual) = read_gpu_tuning_bound(&capability, execute) else { self.gpu = Some(lease); self.gpu_state = GpuPolicyState::Pending; return false };
        match lease.observe(actual) {
            LeaseReadback::Pending => { self.gpu = Some(lease); self.gpu_state = GpuPolicyState::Pending; return false; }
            LeaseReadback::Drift => { self.gpu_state = GpuPolicyState::ExternalChange; self.gpu_lease_generation = None; return false; },
            LeaseReadback::Held => {}
        }
        let original = lease.original;
        if lease.held != original {
            if let Some(blocked) = [original.target, lease.held.target].into_iter().find(|&mhz| !capability.permits(mhz)) {
                self.gpu = Some(lease);
                self.gpu_state = capability.blocked_target(blocked);
                return false;
            }
            let target = GpuTuningSnapshot { target: original.target, ..lease.held };
            for next in [target, original] {
                match transition_gpu(&mut lease, next, &capability, execute) {
                    GpuTransition::Held => {}
                    outcome @ (GpuTransition::Pending | GpuTransition::NotSent | GpuTransition::Refused) => {
                        self.gpu = Some(lease);
                        self.gpu_state = if outcome == GpuTransition::Refused { GpuPolicyState::Failed } else { GpuPolicyState::Pending };
                        return false;
                    }
                    GpuTransition::Drift => {
                        self.gpu_state = GpuPolicyState::ExternalChange;
                        self.gpu_lease_generation = None;
                        return false;
                    }
                }
            }
        }
        let restored = lease.held == original;
        self.gpu_state = if restored { GpuPolicyState::Released } else { GpuPolicyState::Failed };
        if restored { self.gpu_lease_generation = None; }
        restored
    }

    fn reconcile_gpu_failure_restore(&mut self, want: u16,
        execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        if self.release_gpu(execute) { return true; }
        if self.gpu.is_none() {
            // Lost scope is not a successful restore and must not reopen
            // the setter. Preserve DeviceChanged/ExternalChange this pass.
            self.gpu_failed = None;
            self.gpu_revoked = Some(want);
        }
        false
    }

    fn keep_unconfirmed_gpu_set(&mut self, want: u16, lease: TuningLease<GpuTuningSnapshot>, acquired: bool,
        outcome: GpuTransition,
        execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        self.gpu = Some(lease);
        match outcome {
            GpuTransition::Refused => {
                self.gpu_failed = Some(want);
                if acquired {
                    self.gpu_failure_restore = true;
                    if !self.reconcile_gpu_failure_restore(want, execute) { return false; }
                }
                self.gpu_state = GpuPolicyState::Failed;
            }
            GpuTransition::NotSent => {
                // Nothing was sent: never adopt a later matching value as
                // ours, and never misreport a stale local guard as denial.
                if lease.held == lease.original && lease.pending.is_none() {
                    self.gpu = None;
                    self.gpu_lease_generation = None;
                }
                self.gpu_state = GpuPolicyState::Unknown;
            }
            _ => self.gpu_state = GpuPolicyState::Pending,
        }
        false
    }

    fn reconcile_gpu(&mut self, desired: Option<u16>, takeover: Option<(u16, u16)>,
        execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        let Some(want) = desired else {
            self.gpu_revoked = None;
            let restored = self.release_gpu(execute);
            if !self.gpu_failure_restore { self.gpu_failed = None; }
            return restored;
        };
        // Keep reading back the old restore, even for a suppressed or changed
        // target. An ambiguous setter remains single-shot via lease.pending.
        if self.gpu_failure_restore && !self.reconcile_gpu_failure_restore(want, execute) {
            return false;
        }
        let Some(capability) = self.gpu_capability.clone() else { self.gpu_state = if self.gpu.as_ref().is_some_and(|lease| lease.pending.is_some()) { GpuPolicyState::Pending } else { GpuPolicyState::Unknown }; return false };
        if self.gpu.as_ref().is_some_and(|_| self.gpu_lease_generation.as_ref()
            .is_some_and(|g| g.awaits_provider(&capability.generation)))
            || self.gpu_unowned_match.as_ref().is_some_and(|(g, _)| g.awaits_provider(&capability.generation)) {
            self.gpu_state = if self.gpu.as_ref().is_some_and(|lease| lease.pending.is_some()) {
                GpuPolicyState::Pending
            } else { GpuPolicyState::AuthorizationUnknown };
            return false;
        }
        if self.gpu.is_some() && self.gpu_lease_generation.as_ref() != Some(&capability.generation) {
            self.gpu = None;
            self.gpu_lease_generation = None;
            self.gpu_revoked = Some(want);
            self.gpu_state = GpuPolicyState::DeviceChanged;
            return false;
        }
        if self.gpu_unowned_match.as_ref().is_some_and(|(generation, _)| *generation != capability.generation) {
            self.gpu_unowned_match = None;
            self.gpu_revoked = Some(want);
            self.gpu_state = GpuPolicyState::DeviceChanged;
            return false;
        }
        let blocked = [Some(want), self.gpu.as_ref().map(|lease| lease.original.target)]
            .into_iter().flatten().find(|&mhz| !capability.permits(mhz));
        if let Some(blocked) = blocked {
            // Stop the old override when a replacement target is invalid.
            // An unresolved old Set still gets only reads, and a restore
            // can only use the old exact pair under today's legal steps.
            if self.gpu.is_some() && !self.release_gpu(execute) {
                if self.gpu.is_none() { self.gpu_revoked = Some(want); }
                return false;
            }
            self.gpu_state = capability.blocked_target(blocked);
            return false;
        }
        if self.gpu_failed == Some(want) { self.gpu_state = GpuPolicyState::Failed; return false; }
        self.gpu_failed = None;
        if self.gpu_revoked == Some(want) && takeover.is_none() { self.gpu_state = GpuPolicyState::ExternalChange; return false; }
        self.gpu_revoked = None;
        let Some(actual) = read_gpu_tuning_bound(&capability, execute) else { self.gpu_state = if self.gpu.is_some() { GpuPolicyState::Pending } else { GpuPolicyState::Unknown }; return false };
        if self.gpu_unowned_match.as_ref().is_some_and(|(_, old)| *old != actual) {
            self.gpu_unowned_match = None;
            self.gpu_revoked = Some(want);
            self.gpu_state = GpuPolicyState::ExternalChange;
            return false;
        }
        if self.gpu.is_none() && !capability.permits(actual.target) { self.gpu_state = GpuPolicyState::NotLegal; return false; }
        let acquired = self.gpu.is_none();
        let mut lease = if let Some(mut existing) = self.gpu.take() {
            match existing.observe(actual) {
                LeaseReadback::Held => existing,
                LeaseReadback::Pending => { self.gpu = Some(existing); self.gpu_state = GpuPolicyState::Pending; return false; }
                LeaseReadback::Drift => { self.gpu_revoked = Some(want); self.gpu_lease_generation = None; self.gpu_state = GpuPolicyState::ExternalChange; return false; }
            }
        } else {
            // A saved explicit game policy authorizes a temporary override
            // of a *known* original pair. If already equal, there is no
            // write and no ownership to falsely claim on exit.
            if actual.manual && actual.target == want {
                self.gpu_unowned_match = Some((capability.generation.clone(), actual));
                self.gpu_state = GpuPolicyState::ConfirmedTarget;
                return true;
            }
            // A saved clock preference is not consent to replace someone
            // else's manual mode. Only the current user's explicit takeover
            // of this observed target for this exact desired target permits it.
            if actual.manual && takeover != Some((actual.target, want)) { self.gpu_state = GpuPolicyState::ExternalChange; return false; }
            self.gpu_unowned_match = None;
            self.gpu_lease_generation = Some(capability.generation.clone());
            TuningLease::new(actual)
        };
        if !lease.held.manual {
            let next = GpuTuningSnapshot { manual: true, ..lease.held };
            match transition_gpu(&mut lease, next, &capability, execute) {
                GpuTransition::Held => {}
                outcome @ (GpuTransition::Pending | GpuTransition::NotSent | GpuTransition::Refused) =>
                    return self.keep_unconfirmed_gpu_set(want, lease, acquired, outcome, execute),
                GpuTransition::Drift => {
                    self.gpu_revoked = Some(want);
                    self.gpu_lease_generation = None;
                    self.gpu_state = GpuPolicyState::ExternalChange;
                    return false;
                }
            }
        }
        let next = GpuTuningSnapshot { target: want, ..lease.held };
        match transition_gpu(&mut lease, next, &capability, execute) {
            GpuTransition::Held => {
                self.gpu = Some(lease);
                self.gpu_state = GpuPolicyState::ConfirmedTarget;
                true
            }
            outcome @ (GpuTransition::Pending | GpuTransition::NotSent | GpuTransition::Refused) =>
                self.keep_unconfirmed_gpu_set(want, lease, acquired, outcome, execute),
            GpuTransition::Drift => {
                self.gpu_revoked = Some(want);
                self.gpu_lease_generation = None;
                self.gpu_state = GpuPolicyState::ExternalChange;
                false
            }
        }
    }

    fn reconcile_scheduler(&mut self, desired: Option<bool>,
        execute: &mut impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        if desired.is_none() { self.scheduler_revoked = None; }
        if let Some(want) = desired {
            if self.scheduler_revoked == Some(want) { return false; }
            self.scheduler_revoked = None;
            let Some(actual) = read_cpu_tuning(execute) else { return false };
            let mut lease = if let Some(mut existing) = self.scheduler.take() {
                match existing.observe(actual) {
                    LeaseReadback::Held => existing,
                    LeaseReadback::Pending => { self.scheduler = Some(existing); return false; }
                    LeaseReadback::Drift => { self.scheduler_revoked = Some(want); return false; }
                }
            } else {
                if actual == want { return true; }
                TuningLease::new(actual)
            };
            match transition_cpu(&mut lease, want, execute) {
                LeaseReadback::Held => { self.scheduler = Some(lease); true }
                LeaseReadback::Pending => { self.scheduler = Some(lease); false }
                LeaseReadback::Drift => { self.scheduler_revoked = Some(want); false }
            }
        } else if let Some(mut lease) = self.scheduler.take() {
            let Some(actual) = read_cpu_tuning(execute) else { self.scheduler = Some(lease); return false };
            match lease.observe(actual) {
                LeaseReadback::Held => {}
                LeaseReadback::Pending => { self.scheduler = Some(lease); return false; }
                LeaseReadback::Drift => return false,
            }
            let original = lease.original;
            match transition_cpu(&mut lease, original, execute) {
                LeaseReadback::Held => true,
                LeaseReadback::Pending => { self.scheduler = Some(lease); false }
                LeaseReadback::Drift => false,
            }
        } else { true }
    }

    #[cfg(test)]
    fn reconcile(&mut self, clock: Option<u16>, lavd: Option<bool>,
        mut execute: impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        let gpu = self.reconcile_gpu(clock, None, &mut execute);
        let scheduler = self.reconcile_scheduler(lavd, &mut execute);
        gpu && scheduler
    }

    fn reconcile_for_context(&mut self, owner: TuningOwner, clock: Option<u16>, lavd: Option<bool>,
        takeover: Option<(u16, u16)>,
        mut execute: impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> TuningResult {
        let (clock, lavd) = if owner.active() { (clock, lavd) } else { (None, None) };
        let mut gpu_ok = true;
        if self.gpu_owner != Some(owner) {
            self.gpu_revoked = None;
            gpu_ok = self.release_gpu(&mut execute);
            if !self.gpu_failure_restore { self.gpu_failed = None; }
            if self.gpu.is_none() {
                self.gpu_owner = Some(owner);
                if !gpu_ok { self.gpu_revoked = clock; }
            }
        }
        let mut cpu_ok = true;
        if self.scheduler_owner != Some(owner) {
            self.scheduler_revoked = None;
            cpu_ok = self.reconcile_scheduler(None, &mut execute);
            if self.scheduler.is_none() {
                self.scheduler_owner = Some(owner);
                if !cpu_ok { self.scheduler_revoked = lavd; }
            }
        }
        if gpu_ok && self.gpu_owner == Some(owner) {
            gpu_ok = self.reconcile_gpu(clock, takeover, &mut execute);
        }
        if cpu_ok && self.scheduler_owner == Some(owner) {
            cpu_ok = self.reconcile_scheduler(lavd, &mut execute);
        }
        TuningResult { gpu: gpu_ok, cpu: cpu_ok }
    }

    #[cfg(test)]
    fn reconcile_for_game(&mut self, game: u32, clock: Option<u16>, lavd: Option<bool>,
        takeover: Option<(u16, u16)>,
        execute: impl FnMut(Result<ArgvCommand, ArmadaPowerError>) -> TuningIo) -> bool {
        let r = self.reconcile_for_context(TuningOwner { account: 1, login: 1, app: game, revision: 1 }, clock, lavd, takeover, execute);
        r.gpu && r.cpu
    }
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TuningScope {
    owner: TuningOwner,
    wake: u64,
}

#[cfg(any(test, target_os = "linux"))]
type TuningStore = client::perf_profile::ProfileStore;
#[cfg(any(test, target_os = "linux"))]
type TuningChoice = (Option<u16>, Option<bool>);

#[cfg(any(test, target_os = "linux"))]
fn tuning_choice(store: &TuningStore, owner: TuningOwner) -> TuningChoice {
    if !owner.active() { return (None, None); }
    let p = store.active_profile(Some(owner.app));
    (p.manual_gpu_clock_mhz, p.cpu_lavd)
}

#[cfg(any(test, target_os = "linux"))]
fn has_hardware_policy(store: &TuningStore) -> bool {
    let opted_in = |p: &client::perf_profile::PerformanceProfile| p.manual_gpu_clock_mhz.is_some() || p.cpu_lavd.is_some();
    opted_in(&store.global) || store.per_game.values().any(|e| e.enabled && opted_in(&e.profile))
}

// A complete, verified durable profile is not a current-frame admission.
// A running game keeps its chosen policy while another view saves a future
// global/per-title edit. A new authenticated launch chooses the durable
// policy, never an older admission; every setter still needs fresh backend
// capability, ownership and readback. A wake discards unconfirmed live choice.
#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
struct TuningPolicies {
    saved: Option<TuningStore>,
    launch: Option<(TuningOwner, TuningChoice)>,
    admission: Option<(TuningScope, TuningChoice)>,
}

#[cfg(any(test, target_os = "linux"))]
impl TuningPolicies {
    fn observe(&mut self, scope: TuningScope) {
        if !scope.owner.active() {
            self.launch = None;
            self.admission = None;
            return;
        }
        if self.launch.is_none_or(|(owner, _)| owner != scope.owner) {
            self.launch = Some((scope.owner, self.saved.as_ref().map_or((None, None),
                |store| tuning_choice(store, scope.owner))));
        }
        if self.admission.is_some_and(|(owner, _)| owner != scope) {
            self.admission = None;
        }
    }

    fn desired(&self, scope: TuningScope, actual: u32) -> TuningChoice {
        if !scope.owner.active() || scope.owner.app != actual { return (None, None); }
        self.admission.filter(|(owner, _)| *owner == scope).map(|(_, choice)| choice)
            .or_else(|| self.launch.filter(|(owner, _)| *owner == scope.owner).map(|(_, choice)| choice))
            .unwrap_or((None, None))
    }

    fn install_saved(&mut self, scope: TuningScope, store: &TuningStore, bootstrap: bool) {
        if bootstrap && self.saved.is_some() { return; }
        self.observe(scope);
        let first_boot = bootstrap && self.saved.is_none();
        let verified = tuning_choice(store, scope.owner);
        self.saved = Some(store.clone());
        if first_boot {
            // The initial disk read is an existing saved policy, not a new
            // inactive edit. It may initialize a current genuine game.
            if let Some((_, policy)) = self.launch.as_mut() { *policy = verified; }
        } else if let Some((_, selected)) = self.admission.filter(|(owner, _)| *owner == scope)
            && let Some((_, policy)) = self.launch.as_mut()
        {
            // Only the matching, actually admitted selection can become this
            // launch's confirmed policy. A deferred global change does not.
            if selected.0 == verified.0 { policy.0 = selected.0; }
            if selected.1 == verified.1 { policy.1 = selected.1; }
        }
    }

    fn admit(&mut self, scope: TuningScope, selected: TuningChoice) {
        self.observe(scope);
        if !scope.owner.active() { return; }
        let verified = self.saved.as_ref().map_or((None, None), |saved| tuning_choice(saved, scope.owner));
        if let Some((_, policy)) = self.launch.as_mut() {
            // An explicit withdrawal remains withdrawn even if the save
            // fails or a wake beats its readback. An unconfirmed Some is
            // scoped to this wake only; never replay it after retirement.
            if selected.0.is_none() || selected.0 == verified.0 { policy.0 = selected.0; }
            if selected.1.is_none() || selected.1 == verified.1 { policy.1 = selected.1; }
        }
        self.admission = Some((scope, selected));
    }

    fn needs_worker(&self, scope: TuningScope) -> bool {
        let active = self.desired(scope, scope.owner.app);
        self.saved.as_ref().is_some_and(has_hardware_policy) || active.0.is_some() || active.1.is_some()
    }
}

#[cfg(test)]
pub(in crate::bigpicture) fn confirmed_tuning_store_for_test(store: &TuningStore) -> TuningStore {
    let mut policies = TuningPolicies::default();
    policies.install_saved(TuningScope::default(), store, true);
    policies.saved.unwrap()
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
struct TuningContext {
    owner: TuningOwner,
    policies: TuningPolicies,
    wake: u64,
    takeover: Option<(u64, u16, u16, GpuGeneration)>,
    result: Option<TuningResult>,
    gpu_state: Option<(GpuGeneration, GpuPolicyState)> ,
    gpu_retry: Option<(u64, GpuGeneration)> ,
}
#[cfg(any(test, target_os = "linux"))]
impl TuningContext {
    fn scope(&self) -> TuningScope {
        TuningScope { owner: self.owner, wake: self.wake }
    }

    fn on_wake(&mut self) {
        // A still-owned lease keeps its original pair in AppliedTuning.
        // Only the pre-wake readback and transient user tickets are retired.
        self.wake = self.wake.wrapping_add(1);
        let scope = self.scope();
        self.policies.observe(scope);
        self.takeover = None;
        self.result = None;
        self.gpu_state = None;
        self.gpu_retry = None;
    }

    fn publish(&mut self, scope: TuningScope, active_app: u32, result: TuningResult,
        gpu: Option<(GpuGeneration, GpuPolicyState)>) {
        if self.scope() != scope { return; }
        self.result = (scope.owner.active() && active_app == scope.owner.app).then_some(result);
        self.gpu_state = self.result.and(gpu);
    }
}

#[cfg(target_os = "linux")]
static TUNING_CONTEXT: std::sync::LazyLock<std::sync::Mutex<TuningContext>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(TuningContext::default()));

/// Root calls on actual State updates, independent of QAM visibility.
/// Same AppID but changed launch revision or account retires both old leases.
#[cfg(target_os = "linux")]
pub(crate) fn observe_tuning_context(account: u64, login: u64, app: Option<u32>, revision: u64) {
    let owner = TuningOwner { account, login, app: app.unwrap_or(0), revision };
    let same_app_new_owner = if let Ok(mut context) = TUNING_CONTEXT.lock() && context.owner != owner {
        let same_app = context.owner.app == owner.app;
        context.owner = owner;
        let scope = context.scope();
        context.policies.observe(scope);
        context.takeover = None;
        context.result = None;
        context.gpu_state = None;
        context.gpu_retry = None;
        same_app
    } else { false };
    // sync_active_game_app_id has already advanced the lifecycle ticket on an
    // AppID change. A same-App relaunch/relogin needs a display-only fence.
    if same_app_new_owner && let Ok(mut transitions) = GAME_TRANSITIONS.lock() {
        transitions.retire_readback_for(app.filter(|id| *id != 0));
    }
}
/// Existing confirmed Odin wake hook. No device I/O or additional writer here.
#[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
pub(super) fn invalidate_tuning_on_wake() {
    if let Ok(mut context) = TUNING_CONTEXT.lock() {
        context.on_wake();
    }
}

#[cfg(target_os = "linux")]
fn current_tuning_scope() -> Option<TuningScope> {
    TUNING_CONTEXT.lock().ok().map(|c| c.scope())
}
#[cfg(target_os = "linux")]
pub(crate) fn authorize_manual_takeover(account: u64, login: u64, app: u32, revision: u64, observed: u16, requested: u16, capability: &GpuCapability) -> bool {
    if account == 0 || login == 0 || app == 0 || revision == 0 || observed == requested
        || !capability.permits(observed) || !capability.permits(requested) { return false; }
    let Ok(mut context) = TUNING_CONTEXT.lock() else { return false; };
    if context.owner != (TuningOwner { account, login, app, revision })
        || client::pads::active_game_app_id() != app
        || context.policies.desired(context.scope(), app).0 != Some(requested) { return false; }
    context.takeover = Some((TUNING_POLICY_SEQ.load(std::sync::atomic::Ordering::Acquire), observed, requested, capability.generation.clone()));
    context.result = None;
    true
}

#[cfg(target_os = "linux")]
fn record_tuning_result(scope: TuningScope, policy: u64, result: TuningResult,
    gpu: Option<(GpuGeneration, GpuPolicyState)>) {
    if let Ok(mut context) = TUNING_CONTEXT.lock()
        && TUNING_POLICY_SEQ.load(std::sync::atomic::Ordering::Acquire) == policy {
        context.publish(scope, client::pads::active_game_app_id(), result, gpu);
    }
}
#[cfg(target_os = "linux")]
pub(crate) fn tuning_results(account: u64, login: u64, app: u32, revision: u64) -> Option<(bool, bool)> {
    let c = TUNING_CONTEXT.lock().ok()?;
    if c.owner != (TuningOwner { account, login, app, revision }) { return None; }
    c.result.map(|r| (r.gpu, r.cpu))
}

#[cfg(target_os = "linux")]
pub(crate) fn tuning_gpu_state(account: u64, login: u64, app: u32, revision: u64, generation: &GpuGeneration) -> Option<GpuPolicyState> {
    let c = TUNING_CONTEXT.lock().ok()?;
    if c.owner != (TuningOwner { account, login, app, revision }) { return None; }
    c.gpu_state.as_ref().and_then(|(g, state)| (g == generation).then_some(*state))
}

#[cfg(target_os = "linux")]
pub(crate) fn retry_gpu_target(account: u64, login: u64, app: u32, revision: u64, capability: &GpuCapability) -> bool {
    let Ok(mut context) = TUNING_CONTEXT.lock() else { return false };
    if context.owner != (TuningOwner { account, login, app, revision }) || !context.owner.active()
        || client::pads::active_game_app_id() != app || capability.writable_targets().is_none()
        || context.gpu_state.as_ref() != Some(&(capability.generation.clone(), GpuPolicyState::Failed)) { return false; }
    context.gpu_retry = Some((TUNING_POLICY_SEQ.load(Ordering::Acquire), capability.generation.clone()));
    context.gpu_state = None;
    context.result = None;
    true
}

#[cfg(target_os = "linux")]
static TUNING_TX: std::sync::OnceLock<Option<std::sync::mpsc::Sender<()>>> = std::sync::OnceLock::new();
#[cfg(target_os = "linux")]
static TUNING_POLICY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(target_os = "linux")]
fn tuning_publication_allowed() -> bool {
    std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1") && client::store::preview_root().is_none()
}

#[cfg(target_os = "linux")]
fn retire_tuning_policy_result(context: &mut TuningContext) {
    TUNING_POLICY_SEQ.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    context.takeover = None;
    context.result = None;
    context.gpu_state = None;
    context.gpu_retry = None;
}

/// Initial load of genuine on-disk profiles; later idle wake/load cannot
/// replace an already verified newer save in this process.
#[cfg(target_os = "linux")]
pub(crate) fn sync_hardware_profiles(store: &TuningStore) {
    publish_verified_hardware_profiles(store, true);
}

/// Only a successful whole-store verified save may replace the durable
/// policy. Its readback may finish after the drawer closes.
#[cfg(target_os = "linux")]
pub(crate) fn confirm_saved_hardware_profiles(store: &TuningStore) {
    publish_verified_hardware_profiles(store, false);
}

#[cfg(target_os = "linux")]
fn publish_verified_hardware_profiles(store: &TuningStore, bootstrap: bool) {
    if !tuning_publication_allowed() { return; }
    let needed = {
        let Ok(mut context) = TUNING_CONTEXT.lock() else { return; };
        let scope = context.scope();
        let actual = client::pads::active_game_app_id();
        let before = context.policies.desired(scope, actual);
        context.policies.install_saved(scope, store, bootstrap);
        if context.policies.desired(scope, actual) != before {
            retire_tuning_policy_result(&mut context);
        }
        context.policies.needs_worker(scope)
    };
    wake_tuning_worker(needed);
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub(crate) struct TuningSelection {
    scope: TuningScope,
    pub(crate) selected: (Option<u16>, Option<bool>),
    policy: u64,
}

#[cfg(target_os = "linux")]
pub(crate) fn live_hardware_selection(account: u64, login: u64, app: u32, revision: u64) -> Option<TuningSelection> {
    let owner = TuningOwner { account, login, app, revision };
    let context = TUNING_CONTEXT.lock().ok()?;
    if !owner.active() || context.owner != owner || client::pads::active_game_app_id() != app {
        return None;
    }
    let scope = context.scope();
    Some(TuningSelection { scope, selected: context.policies.desired(scope, app),
        policy: TUNING_POLICY_SEQ.load(Ordering::Acquire) })
}

/// Live UI admissions are short-lived exact-context selections, not proof of
/// hardware success, and cannot overwrite any future saved profile.
#[cfg(target_os = "linux")]
pub(crate) fn admit_hardware_selection(before: TuningSelection, selected: (Option<u16>, Option<bool>), reconcile_scope: bool) -> bool {
    if !tuning_publication_allowed() { return false; }
    let needed = {
        let Ok(mut context) = TUNING_CONTEXT.lock() else { return false; };
        let scope = context.scope();
        let actual = client::pads::active_game_app_id();
        if !scope.owner.active() || scope != before.scope || actual != scope.owner.app
            || TUNING_POLICY_SEQ.load(Ordering::Acquire) != before.policy
            || context.policies.desired(scope, actual) != before.selected { return false; }
        context.policies.admit(scope, selected);
        if reconcile_scope || before.selected != selected { retire_tuning_policy_result(&mut context); }
        context.policies.needs_worker(scope)
    };
    wake_tuning_worker(needed);
    true
}

// One serialized writer, independent of QAM lifetime. The channel is only a
// wake signal; both policy components are read from the single locked
// context snapshot, so differently ordered save/admission wakes cannot drop
// one another or restore an old global profile.
#[cfg(target_os = "linux")]
fn wake_tuning_worker(needed: bool) {
    if let Some(existing) = TUNING_TX.get() {
        if let Some(tx) = existing { let _ = tx.send(()); }
        return;
    }
    if !needed { return; }
    let tx = TUNING_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new().name("aurora-game-power".into()).spawn(move || {
            if rx.recv().is_err() { return; }
            let mut applied = AppliedTuning::default();
            let mut last = None;
            let mut retry = std::time::Instant::now();
            loop {
                while rx.try_recv().is_ok() {}
                let actual = client::pads::active_game_app_id();
                let (scope, desired, policy, needed, takeover, user_retry) = TUNING_CONTEXT.lock().map_or(
                    (TuningScope::default(), (None, None), 0, false, None, None), |mut c| {
                        let scope = c.scope();
                        let policy = TUNING_POLICY_SEQ.load(Ordering::Acquire);
                        let permit = c.takeover.take().and_then(|(seq, observed, requested, generation)|
                            (seq == policy).then_some((observed, requested, generation)));
                        let retry = c.gpu_retry.take().and_then(|(seq, generation)| (seq == policy).then_some(generation));
                        (scope, c.policies.desired(scope, actual), policy, c.policies.needs_worker(scope), permit, retry)
                    });
                let owner = scope.owner;
                let id = owner.app;
                // A confirmed wake requires a fresh observation even if the
                // AppID, daemon, and OPP table did not change.
                let request = (scope, desired, policy);
                if last != Some(request) || takeover.is_some() || user_retry.is_some() || std::time::Instant::now() >= retry {
                    applied.gpu_capability = read_gpu_capability();
                    let takeover = takeover.and_then(|(from, to, generation)| applied.gpu_capability.as_ref()
                        .filter(|cap| cap.generation == generation && cap.permits(from) && cap.permits(to)).map(|_| (from,to)));
                    if user_retry.is_some_and(|generation| applied.gpu_capability.as_ref().is_some_and(|cap| cap.generation == generation)
                        && !applied.gpu_failure_restore
                        && applied.gpu.as_ref().is_none_or(|lease| lease.pending.is_none()) && applied.gpu_state == GpuPolicyState::Failed) {
                        applied.gpu_revoked = None;
                        applied.gpu_failed = None;
                    }
                    let result = applied.reconcile_for_context(owner, desired.0, desired.1, takeover, |request| {
                        let Ok(cmd) = request else { return TuningIo::NotSent };
                        // Retire stale work before every setter, including a
                        // same-AppID restart or a wake during a readback.
                        let current = || current_tuning_scope() == Some(scope)
                            && client::pads::active_game_app_id() == id
                            && TUNING_POLICY_SEQ.load(std::sync::atomic::Ordering::Acquire) == policy;
                        if cmd.args.get(2).is_some_and(|op| op == "set-property") && !current() {
                            return TuningIo::NotSent;
                        }
                        if let Some(guard) = &cmd.gpu_set_guard {
                            return send_owned_gpu_set(&cmd, guard, current);
                        }
                        if let Some(generation) = &cmd.gpu_read_generation
                            && !gpu_generation_is_current(generation) {
                            return TuningIo::NotSent;
                        }
                        TuningIo::from_output(output(Ok(cmd)))
                    });
                    record_tuning_result(scope, policy, result, applied.gpu_capability.as_ref().map(|cap| (cap.generation.clone(), applied.gpu_state)));
                    last = Some(request);
                    // A successful target is a readback, not a day-long
                    // lease on the OPP table, authorization, or mode. Use
                    // the existing retry cadence while a game requests a
                    // GPU override; a held matching pair sends no Set.
                    retry = std::time::Instant::now() + std::time::Duration::from_secs(
                        if desired.0.is_none() && result.gpu && result.cpu { 86400 } else { 15 });
                }
                if applied.gpu.is_none() && applied.scheduler.is_none() && !needed {
                    match rx.recv() { Ok(()) => continue, Err(_) => break }
                }
                match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {},
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        // Cleanup still requires exact held state. The worker
                        // is retiring, so no new game policy can be acquired.
                        applied.gpu_capability = read_gpu_capability();
                        applied.reconcile_for_context(TuningOwner::default(), None, None, None, |request| {
                            let Ok(cmd) = request else { return TuningIo::NotSent };
                            if let Some(guard) = &cmd.gpu_set_guard {
                                // This worker is retiring: only release_gpu can
                                // generate a command from its exact held pair.
                                return send_owned_gpu_set(&cmd, guard, || true);
                            }
                            if let Some(generation) = &cmd.gpu_read_generation
                                && !gpu_generation_is_current(generation) {
                                return TuningIo::NotSent;
                            }
                            TuningIo::from_output(output(Ok(cmd)))
                        });
                        break;
                    }
                }
            }
        }).map_err(|err| {
            if let Some(scope) = current_tuning_scope() {
                record_tuning_result(scope, TUNING_POLICY_SEQ.load(Ordering::Acquire),
                    TuningResult { gpu: false, cpu: false }, None);
            }
            tracing::warn!("could not start game power worker: {err}");
        }).ok()?;
        Some(tx)
    });
    if let Some(tx) = tx { let _ = tx.send(()); }
}

// ============================================================================
// Hardware Battery Charge Limit Policy & Read-Only Kernel Probe
// ============================================================================

/// Clamp a requested battery charge limit threshold to `60..=100%`.
pub(crate) const fn clamp_charge_limit_pct(pct: u8) -> u8 {
    if pct < CHARGE_LIMIT_MIN_PCT {
        CHARGE_LIMIT_MIN_PCT
    } else if pct > CHARGE_LIMIT_MAX_PCT {
        CHARGE_LIMIT_MAX_PCT
    } else {
        pct
    }
}

/// User-facing battery charge limit policy (`60%..=100%`, default `80%`, `charge_limit.json`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ChargeLimitPolicy {
    pub enabled: bool,
    pub threshold_pct: u8,
}

impl Default for ChargeLimitPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_pct: CHARGE_LIMIT_DEFAULT_PCT,
        }
    }
}

impl ChargeLimitPolicy {
    /// Return a sanitized copy with `threshold_pct` clamped to `60..=100`.
    pub(crate) const fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            threshold_pct: clamp_charge_limit_pct(self.threshold_pct),
        }
    }

    /// Update the threshold percentage, clamping cleanly to `60..=100`.
    pub(crate) fn set_threshold_pct(&mut self, pct: u8) {
        self.threshold_pct = clamp_charge_limit_pct(pct);
    }

    /// Convert to `com.steampowered.SteamOSManager1.SetMaxChargeLevel(i32)` value
    /// (`0` when disabled or `100%`, otherwise `60..=99`).
    pub(crate) const fn effective_dbus_level(self) -> i32 {
        if !self.enabled {
            return 0;
        }
        let clamped = clamp_charge_limit_pct(self.threshold_pct);
        if clamped >= CHARGE_LIMIT_MAX_PCT {
            0
        } else {
            clamped as i32
        }
    }

    /// The kernel reports the full-charge percentage for the disabled sentinel.
    pub(crate) const fn expected_readback_pct(self) -> u8 {
        let level = self.effective_dbus_level();
        if level == CHARGE_LIMIT_DISABLED { CHARGE_LIMIT_MAX_PCT } else { level as u8 }
    }
}

/// Read-only hardware capability snapshot for kernel `charge_control_end_threshold`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChargeLimitSupport {
    pub supported: bool,
    pub current_threshold_pct: Option<u8>,
    #[cfg(test)]
    pub supply_name: Option<String>,
}

impl ChargeLimitSupport {
    pub(crate) const fn unsupported() -> Self {
        Self {
            supported: false,
            current_threshold_pct: None,
            #[cfg(test)]
            supply_name: None,
        }
    }
}

/// Probe a `/sys/class/power_supply`-compatible directory read-only for a primary
/// battery exposing `charge_control_end_threshold`. Strictly forbids [`FORBIDDEN_NPU_PREFIX`].
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn probe_charge_control_from_dir(power_supply_root: &Path) -> ChargeLimitSupport {
    if is_forbidden_npu_path(power_supply_root) {
        return ChargeLimitSupport::unsupported();
    }
    let Ok(entries) = std::fs::read_dir(power_supply_root) else {
        return ChargeLimitSupport::unsupported();
    };
    let mut best: Option<(u8, String, u8)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || is_forbidden_npu_path(&dir) {
            continue;
        }
        let kind = read_small_text(&dir.join("type"), MAX_SYSFS_FILE_BYTES)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if kind != "battery" {
            continue;
        }
        if let Some(scope) = read_small_text(&dir.join("scope"), MAX_SYSFS_FILE_BYTES)
            && scope.trim().eq_ignore_ascii_case("device")
        {
            continue;
        }
        if let Some(present) = read_small_text(&dir.join("present"), MAX_SYSFS_FILE_BYTES)
            && present.trim() == "0"
        {
            continue;
        }
        let Some(raw_thresh) =
            read_small_text(&dir.join(CHARGE_CONTROL_END_THRESHOLD_ATTR), MAX_SYSFS_FILE_BYTES)
        else {
            continue;
        };
        let Ok(parsed) = raw_thresh.trim().parse::<u16>() else {
            continue;
        };
        if parsed == 0 || parsed > 100 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        let priority = if lower == "battery" || lower.contains("qcom-battmgr") {
            3
        } else if lower.starts_with("bat") {
            2
        } else {
            1
        };
        // Unlike a user-selected policy, hardware readback must never be clamped.
        if best.as_ref().is_none_or(|(p, n, _)| priority > *p || (priority == *p && name < *n)) {
            best = Some((priority, name, parsed as u8));
        }
    }
    match best {
        Some((_, _supply_name, _pct)) => ChargeLimitSupport {
            supported: true,
            current_threshold_pct: Some(_pct),
            #[cfg(test)]
            supply_name: Some(_supply_name),
        },
        None => ChargeLimitSupport::unsupported(),
    }
}

/// Probe `/sys/class/power_supply` read-only on Linux for `charge_control_end_threshold`.
pub(crate) fn probe_system_charge_limit() -> ChargeLimitSupport {
    #[cfg(target_os = "linux")]
    {
        probe_charge_control_from_dir(Path::new(SYSFS_POWER_SUPPLY_DIR))
    }
    #[cfg(not(target_os = "linux"))]
    {
        ChargeLimitSupport::unsupported()
    }
}

/// Charge readback identity is the battery/threshold and available presence
/// inodes plus the unique provider on the actual system bus, not a display name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChargeGeneration {
    supply:(u64,u64), attribute:(u64,u64), present_attribute:Option<(u64,u64)>, bus:String, owner:String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChargeCapability {
    pub(crate) generation:ChargeGeneration,
    pub(crate) threshold_pct:u8,
}
#[cfg(test)]
impl ChargeCapability {
    pub(crate) fn for_test(generation: u64, threshold_pct: u8) -> Self {
        Self {
            generation: ChargeGeneration {
                supply: (1, generation), attribute: (2, generation),
                present_attribute: Some((3, generation)),
                bus: "0123456789abcdef0123456789abcdef".into(), owner: ":1.7".into(),
            },
            threshold_pct,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChargeProbe {
    Unknown, Unsupported, ReadOnly(u8), Writable(ChargeCapability),
}

/// Passive, value-only report from a repeated unique pinned battery and
/// an independently observed input source. No provider discovery, request,
/// configuration draft or protection reason is implied by this reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActiveChargeReadback {
    pub(crate) threshold_pct: u8,
    pub(crate) status: super::hardware_info::BatteryStatus,
    pub(crate) ac: Option<bool>,
}

#[cfg(any(test, target_os = "linux"))]
fn verified_active_charge(
    mut read: impl FnMut() -> (ChargeKernelProbe, super::hardware_info::BatteryStatus),
    mut input: impl FnMut() -> Option<bool>,
) -> Option<ActiveChargeReadback> {
    use super::hardware_info::BatteryStatus;
    let ac_before = input();
    let (ChargeKernelProbe::Measured(before), first) = read() else { return None; };
    let (ChargeKernelProbe::Measured(after), last) = read() else { return None; };
    let ac_after = input();
    if before != after || matches!((ac_before, ac_after), (Some(a), Some(b)) if a != b) {
        return None;
    }
    let ac = if ac_before == ac_after { ac_after } else { None };
    let status = if first == last { last } else { BatteryStatus::Unknown };
    let status = if status == BatteryStatus::Charging && ac == Some(false) {
        BatteryStatus::Unknown
    } else { status };
    Some(ActiveChargeReadback { threshold_pct: after.pct, status, ac })
}

/// Call only from the existing battery background worker. Both input-source
/// samples bracket the same two read-only pinned kernel observations. The
/// supported ABI here provides no explicit protection/stop reason.
#[cfg(target_os = "linux")]
pub(crate) fn probe_active_charge_readback(input: impl FnMut() -> Option<bool>) -> Option<ActiveChargeReadback> {
    verified_active_charge(|| read_charge_kernel(true), input)
}

/// Settings-only status. It is not a reason for stopping or proof of a
/// threshold being applied, and never participates in the write decision.
#[derive(Clone)]
pub(crate) struct ChargeSettingsProbe {
    pub(crate) capability: ChargeProbe,
    pub(crate) status: super::hardware_info::BatteryStatus,
}

impl ChargeSettingsProbe {
    pub(crate) fn without_status(capability: ChargeProbe) -> Self {
        Self { capability, status: super::hardware_info::BatteryStatus::Unknown }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChargeCommandGuard { generation:ChargeGeneration, level:Option<i32> }
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChargeRequest {
    pub(crate) ticket:u64, pub(crate) before:ChargeCapability, pub(crate) policy:ChargeLimitPolicy,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChargeResult { Stale, Applied(u8), AlreadyObserved(u8), Unconfirmed(Option<u8>) }
#[cfg(any(test,target_os="linux"))]
fn valid_charge_level(value:&str)->bool {
    value=="0"||value.parse::<u8>().is_ok_and(|v|(CHARGE_LIMIT_MIN_PCT..CHARGE_LIMIT_MAX_PCT).contains(&v)&&v.to_string()==value)
}
#[cfg(any(test,target_os="linux"))]
fn charge_guarded_command(generation:&ChargeGeneration,level:Option<i32>)->ArgvCommand {
    let mut args=vec!["--system".into(),"--timeout=2s".into()];
    if let Some(v)=level{
        args.extend(["call".into(),generation.owner.clone(),STEAMOS_MANAGER_OBJECT_PATH.into(),STEAMOS_MANAGER_INTERFACE.into(),"SetMaxChargeLevel".into(),"i".into(),v.to_string()]);
    }else{
        args.extend(["introspect".into(),generation.owner.clone(),STEAMOS_MANAGER_OBJECT_PATH.into(),STEAMOS_MANAGER_INTERFACE.into()]);
    }
    let mut cmd=ArgvCommand::new(BUSCTL_PROGRAM,args);
    cmd.charge_guard=Some(ChargeCommandGuard{generation:generation.clone(),level});
    cmd
}
#[cfg(any(test,target_os="linux"))]
fn advertises_charge_method(text:&str)->bool {
    text.lines().any(|line|{
        let mut w=line.split_ascii_whitespace();
        matches!((w.next(),w.next(),w.next(),w.next()),
            (Some(".SetMaxChargeLevel"|"SetMaxChargeLevel"),Some("method"),Some("i"),Some("-")))
    })
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChargeKernelSample {
    supply:(u64,u64), attribute:(u64,u64), present_attribute:Option<(u64,u64)>, pct:u8,
}
#[cfg(any(test, target_os = "linux"))]
enum ChargeKernelProbe { Unknown, Unsupported, Measured(ChargeKernelSample) }

// Missing attributes and an absent battery are different observations. Keep
// the raw value and inode together so a transient read failure or replacement
// cannot acquire a hardware percentage or certify lack of kernel support.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChargeKernelObservation {
    supply: (u64, u64),
    present: Option<(String, (u64, u64))>,
    threshold: Option<(String, (u64, u64))>,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, PartialEq, Eq)]
enum ChargeKernelCandidate {
    Absent,
    Present(Option<ChargeKernelSample>),
}

#[cfg(any(test, target_os = "linux"))]
fn confirmed_charge_kernel_candidate(
    first: &ChargeKernelObservation,
    last: &ChargeKernelObservation,
) -> Option<ChargeKernelCandidate> {
    if first != last {
        return None;
    }
    match last.present.as_ref().map(|(raw, _)| raw.trim()) {
        Some("0") => {
            return last.threshold.is_none().then_some(ChargeKernelCandidate::Absent);
        }
        Some("1") | None => {}
        _ => return None,
    }
    let Some((raw, attribute)) = &last.threshold else {
        return Some(ChargeKernelCandidate::Present(None));
    };
    let pct = raw.trim().parse::<u8>().ok().filter(|p| (1..=100).contains(p))?;
    Some(ChargeKernelCandidate::Present(Some(ChargeKernelSample {
        supply: last.supply,
        attribute: *attribute,
        // An unchanged threshold inode and value do not identify a pack
        // across replacement of the separately observed presence attribute.
        present_attribute: last.present.as_ref().map(|(_, inode)| *inode),
        pct,
    })))
}

#[cfg(any(test, target_os = "linux"))]
fn read_only_charge_if_still_observed(before: &ChargeKernelSample, now: ChargeKernelProbe) -> ChargeProbe {
    // Capability discovery may block while a battery disappears, is replaced,
    // or stops answering. A failed provider call cannot certify the first sample.
    match now {
        ChargeKernelProbe::Measured(current) if current == *before => ChargeProbe::ReadOnly(current.pct),
        _ => ChargeProbe::Unknown,
    }
}
#[cfg(any(test, target_os = "linux"))]
fn stable_charge_status(first: Option<&(String, (u64, u64))>,
    last: Option<&(String, (u64, u64))>) -> super::hardware_info::BatteryStatus {
    use super::hardware_info::BatteryStatus;
    match (first, last) {
        (Some(before), Some(after)) if before == after => BatteryStatus::parse(&after.0),
        _ => BatteryStatus::Unknown,
    }
}

#[cfg(target_os="linux")]
fn read_charge_kernel(with_status: bool) -> (ChargeKernelProbe, super::hardware_info::BatteryStatus) {
    use super::hardware_info::BatteryStatus;
    use std::{fs,io::{Read,ErrorKind},os::unix::{fs::MetadataExt,io::{AsRawFd,FromRawFd}}};
    fn read_at(dir:&fs::File,name:&std::ffi::CStr)->std::io::Result<(String,(u64,u64))>{
        let fd=unsafe{libc::openat(dir.as_raw_fd(),name.as_ptr(),libc::O_RDONLY|libc::O_NOFOLLOW|libc::O_CLOEXEC|libc::O_NONBLOCK)};
        if fd<0{return Err(std::io::Error::last_os_error());}
        let file=unsafe{fs::File::from_raw_fd(fd)};let meta=file.metadata()?;
        if !meta.is_file(){return Err(std::io::Error::new(ErrorKind::InvalidData,"not an attribute"));}
        let mut data=Vec::new();file.take((MAX_SYSFS_FILE_BYTES+1)as u64).read_to_end(&mut data)?;
        if data.len()>MAX_SYSFS_FILE_BYTES{return Err(std::io::Error::new(ErrorKind::InvalidData,"attribute too long"));}
        Ok((String::from_utf8(data).map_err(|_|std::io::Error::new(ErrorKind::InvalidData,"invalid attribute"))?,(meta.dev(),meta.ino())))
    }
    let scan=||->Option<(Option<ChargeKernelSample>,BatteryStatus)>{
        let mut found=None;let mut primary=0usize;
        let mut status = BatteryStatus::Unknown;
        for (i,entry) in fs::read_dir(SYSFS_POWER_SUPPLY_DIR).ok()?.take(129).enumerate(){
            if i>=128{return None;}
            let entry=entry.ok()?;let path=entry.path().canonicalize().ok()?;
            if !path.starts_with("/sys/devices")||is_forbidden_npu_path(&path){return None;}
            let dir=fs::File::open(&path).ok()?;let meta=dir.metadata().ok()?;
            if !meta.is_dir(){return None;}
            let key=(meta.dev(),meta.ino());
            if !read_at(&dir,c"type").ok()?.0.trim().eq_ignore_ascii_case("battery"){continue;}
            match read_at(&dir,c"scope"){
                Ok((s,_))if s.trim().eq_ignore_ascii_case("device")=>continue,
                Ok((s,_))if s.trim().eq_ignore_ascii_case("system")=>{},
                Err(e)if e.kind()==ErrorKind::NotFound=>{
                    let name=entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if !(name=="battery"||name.contains("qcom-battmgr")||name.starts_with("bat")){return None;}
                },
                _=>return None,
            }
            let read_optional = |name: &std::ffi::CStr| match read_at(&dir, name) {
                Ok(value) => Some(Some(value)),
                Err(e) if e.kind() == ErrorKind::NotFound => Some(None),
                _ => None,
            };
            let present = read_optional(c"present")?;
            let absent = match present.as_ref().map(|(raw, _)| raw.trim()) {
                Some("0") => true,
                Some("1") | None => false,
                _ => return None,
            };
            let threshold = || {
                if absent { Some(None) } else { read_optional(c"charge_control_end_threshold") }
            };
            let first = ChargeKernelObservation { supply: key, present, threshold: threshold()? };
            // Bracket the paired status/threshold reads with pinned presence.
            // Status is optional and cannot grant or veto the write capability.
            let read_status = || {
                if with_status && !absent { read_at(&dir,c"status").ok() } else { None }
            };
            let first_status = read_status();
            let last_threshold = threshold()?;
            let last_status = read_status();
            let mut last = ChargeKernelObservation {
                supply: key,
                threshold: last_threshold,
                present: read_optional(c"present")?,
            };
            // Recheck the named supply after the repeated pinned read, even
            // when the attribute is missing or the battery reports absent.
            if entry.path().canonicalize().ok()? != path { return None; }
            let again = fs::metadata(&path).ok()?;
            last.supply = (again.dev(), again.ino());
            match confirmed_charge_kernel_candidate(&first, &last)? {
                ChargeKernelCandidate::Absent => continue,
                ChargeKernelCandidate::Present(sample) => {
                    primary += 1;
                    if primary != 1 { return None; } // native call has no per-device selector.
                    found = sample;
                    status = stable_charge_status(first_status.as_ref(), last_status.as_ref());
                }
            }
        }
        if primary==0{return None;} // absent battery is not evidence of kernel support.
        Some((found,status))
    };
    match scan() {
        None => (ChargeKernelProbe::Unknown, BatteryStatus::Unknown),
        Some((None, status)) => (ChargeKernelProbe::Unsupported, status),
        Some((Some(sample), status)) => (ChargeKernelProbe::Measured(sample), status),
    }
}
#[cfg(target_os="linux")]
fn charge_bus_generation()->Option<(String,String)> {
    let read=|args:&[&str]|parse_busctl_string(&output(checked_busctl(args))?).ok();
    let id=||read(&["--system","--timeout=2s","call","org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetId"]);
    let owner=||read(&["--system","--timeout=2s","call","org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner","s",STEAMOS_MANAGER_SERVICE]);
    let bus=id()?;let service=owner()?;
    if !valid_unique_owner(&service)||bus.len()!=32||!bus.bytes().all(|v|v.is_ascii_hexdigit())||id()?!=bus||owner()?!=service{return None;}
    Some((bus,service))
}
pub(crate) fn probe_charge_capability() -> ChargeProbe {
    probe_charge_snapshot(false).capability
}

// QAM only needs an observation. Use the same pinned, unique kernel
// evidence as Settings Power, without discovering or invoking its writer.
#[cfg(target_os = "linux")]
pub(crate) fn probe_verified_charge_threshold_pct() -> Option<u8> {
    verified_charge_threshold_pct(|| read_charge_kernel(false).0)
}

#[cfg(any(test, target_os = "linux"))]
fn verified_charge_threshold_pct(mut read: impl FnMut() -> ChargeKernelProbe) -> Option<u8> {
    let ChargeKernelProbe::Measured(first) = read() else {
        return None;
    };
    match read_only_charge_if_still_observed(&first, read()) {
        ChargeProbe::ReadOnly(pct) => Some(pct),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn probe_charge_settings() -> ChargeSettingsProbe {
    probe_charge_snapshot(true)
}

fn probe_charge_snapshot(with_status: bool) -> ChargeSettingsProbe {
    #[cfg(target_os="linux")]
    {
        use super::hardware_info::BatteryStatus;
        let unknown = || ChargeSettingsProbe::without_status(ChargeProbe::Unknown);
        let (first, first_status) = read_charge_kernel(with_status);
        let sample = match first {
            ChargeKernelProbe::Unknown => return unknown(),
            ChargeKernelProbe::Unsupported => return ChargeSettingsProbe {
                capability: ChargeProbe::Unsupported, status: first_status,
            },
            ChargeKernelProbe::Measured(s) => s,
        };
        // Only publish status when it agrees on both sides of capability
        // discovery on the same pinned battery. A phase change is not a
        // failed threshold read and does not make the preference writable.
        let stable_status = |last| if last == first_status { last } else { BatteryStatus::Unknown };
        let readonly = || {
            let (last, status) = read_charge_kernel(with_status);
            match read_only_charge_if_still_observed(&sample, last) {
                capability @ ChargeProbe::ReadOnly(_) =>
                    ChargeSettingsProbe { capability, status: stable_status(status) },
                _ => unknown(),
            }
        };
        let Some((bus, owner)) = charge_bus_generation() else { return readonly(); };
        let generation = ChargeGeneration {
            supply: sample.supply, attribute: sample.attribute,
            present_attribute: sample.present_attribute, bus, owner,
        };
        if !output(Ok(charge_guarded_command(&generation, None))).is_some_and(|s| advertises_charge_method(&s)) {
            return readonly();
        }
        if charge_bus_generation()!=Some((generation.bus.clone(),generation.owner.clone())) { return unknown(); }
        let (last, status) = read_charge_kernel(with_status);
        if !matches!(last,ChargeKernelProbe::Measured(s)if s==sample) { return unknown(); }
        ChargeSettingsProbe {
            capability: ChargeProbe::Writable(ChargeCapability { generation, threshold_pct: sample.pct }),
            status: stable_status(status),
        }
    }
    #[cfg(not(target_os="linux"))]
    {
        let _ = with_status;
        ChargeSettingsProbe::without_status(ChargeProbe::Unsupported)
    }
}

/// Bounded read-only settle parameters after an accepted `SetMaxChargeLevel`.
/// Never replays the write; only re-reads the same pinned battery generation.
#[cfg(target_os = "linux")]
const CHARGE_READBACK_SETTLE_RETRIES: usize = 2;
#[cfg(target_os = "linux")]
const CHARGE_READBACK_SETTLE_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// Request must match current hardware before dispatch. Method return alone is
/// never success: a fresh readback on the same provider and device is required.
/// If the write was accepted (`accepted == true`) but kernel readback has not
/// settled yet on the same pinned generation, performs at most `extra_readbacks`
/// read-only re-probes without ever replaying `write`.
#[cfg(any(test,target_os="linux"))]
fn run_charge_transaction_with_readback_settle(
    request: &ChargeRequest,
    mut probe: impl FnMut() -> ChargeProbe,
    mut current: impl FnMut() -> bool,
    write: impl FnOnce(&ChargeGeneration, i32) -> bool,
    extra_readbacks: usize,
    mut wait: impl FnMut(),
) -> ChargeResult {
    if request.ticket == 0 || !current() {
        return ChargeResult::Stale;
    }
    if probe() != ChargeProbe::Writable(request.before.clone()) || !current() {
        return ChargeResult::Stale;
    }
    let level = request.policy.effective_dbus_level();
    let expected = request.policy.expected_readback_pct();
    let already = request.before.threshold_pct == expected;
    let accepted = if already { true } else { write(&request.before.generation, level) };
    let mut read_same_gen = || match probe() {
        ChargeProbe::Writable(c) if c.generation == request.before.generation => Some(c.threshold_pct),
        _ => None,
    };
    let mut observed = read_same_gen();
    if !current() {
        return ChargeResult::Stale;
    }
    if accepted && !already && observed.is_some() && observed != Some(expected) {
        for _ in 0..extra_readbacks {
            wait();
            if !current() {
                return ChargeResult::Stale;
            }
            observed = read_same_gen();
            if !current() {
                return ChargeResult::Stale;
            }
            if observed.is_none() || observed == Some(expected) {
                break;
            }
        }
    }
    if accepted && observed == Some(expected) {
        if already {
            ChargeResult::AlreadyObserved(expected)
        } else {
            ChargeResult::Applied(expected)
        }
    } else {
        ChargeResult::Unconfirmed(observed)
    }
}

/// Request must match current hardware before dispatch. Method return alone is
/// never success: a fresh readback on the same provider and device is required.
#[cfg(test)]
fn run_charge_transaction(request:&ChargeRequest,probe:impl FnMut()->ChargeProbe,current:impl FnMut()->bool,write:impl FnOnce(&ChargeGeneration,i32)->bool)->ChargeResult {
    run_charge_transaction_with_readback_settle(request, probe, current, write, 0, || {})
}
#[cfg(target_os="linux")]
static CHARGE_DEVICE_SERIAL:std::sync::Mutex<()>=std::sync::Mutex::new(());
#[cfg(target_os="linux")]
pub(crate) fn apply_charge_request_blocking(request:&ChargeRequest,current:impl FnMut()->bool)->ChargeResult {
    let _guard=CHARGE_DEVICE_SERIAL.lock().unwrap_or_else(|p|p.into_inner());
    run_charge_transaction_with_readback_settle(
        request,
        probe_charge_capability,
        current,
        |generation, level| {
            charge_guarded_command(generation, Some(level))
                .to_std_command()
                .ok()
                .and_then(|mut cmd| cmd.status().ok())
                .is_some_and(|s| s.success())
        },
        CHARGE_READBACK_SETTLE_RETRIES,
        || std::thread::sleep(CHARGE_READBACK_SETTLE_DELAY),
    )
}

/// Build a validated `SetMaxChargeLevel` command for the handheld battery charge-limit UI.
/// Never touches [`FORBIDDEN_NPU_PREFIX`].
#[cfg(test)]
pub fn cmd_set_hardware_charge_limit(
    enabled: bool,
    threshold_pct: u8,
) -> Result<ArgvCommand, ArmadaPowerError> {
    let level = if enabled {
        let clamped = clamp_charge_limit_pct(threshold_pct);
        if clamped >= CHARGE_LIMIT_MAX_PCT {
            CHARGE_LIMIT_DISABLED
        } else {
            i32::from(clamped)
        }
    } else {
        CHARGE_LIMIT_DISABLED
    };
    let cmd = ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "call".to_string(),
            STEAMOS_MANAGER_SERVICE.to_string(),
            STEAMOS_MANAGER_OBJECT_PATH.to_string(),
            STEAMOS_MANAGER_INTERFACE.to_string(),
            "SetMaxChargeLevel".to_string(),
            "i".to_string(),
            level.to_string(),
        ],
    );
    cmd.validate()?;
    Ok(cmd)
}

/// Persisted battery charge limit policy filename under `client::store::config_dir()`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) const CHARGE_LIMIT_FILENAME: &str = "charge_limit.json";

/// Load a persisted [`ChargeLimitPolicy`] from `path`, refusing symlinks, oversized
/// files, or any path under [`FORBIDDEN_NPU_PREFIX`].
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn load_charge_limit_policy_from_path(path: &Path) -> Option<ChargeLimitPolicy> {
    if is_forbidden_npu_path(path) {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 16 * 1024 {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<ChargeLimitPolicy>(&raw)
        .ok()
        .map(ChargeLimitPolicy::sanitized)
}

/// Apply persisted `charge_limit.json` to `com.steampowered.SteamOSManager1` on cold boot
/// or post-wake if the host battery exposes `charge_control_end_threshold`.
/// Strictly read-only on `/run/vela-npu/power/`.
#[cfg(target_os = "linux")]
pub(crate) fn apply_persisted_charge_limit_blocking() -> bool {
    // Existing cold-boot/post-wake power reconciliation entry point. Restore
    // opted-in game profiles independently of battery charge-limit support.
    if TUNING_TX.get().is_none() {
        let (profiles, status) = client::perf_profile::load_from_path(&client::perf_profile::default_profiles_path());
        if status != client::perf_profile::LoadStatus::CorruptFallback {
            sync_hardware_profiles(&profiles);
        }
    }
    let path = client::store::config_dir().join(CHARGE_LIMIT_FILENAME);
    let Some(policy) = load_charge_limit_policy_from_path(&path) else {
        return false;
    };
    let ChargeProbe::Writable(before)=probe_charge_capability()else{return false;};
    let request=ChargeRequest{ticket:1,before,policy};
    matches!(apply_charge_request_blocking(&request,||load_charge_limit_policy_from_path(&path)==Some(policy)),ChargeResult::Applied(_)|ChargeResult::AlreadyObserved(_))
}

/// Strip an optional D-Bus variant prefix (`v `) returned by `Properties.Get`.
#[cfg(any(test, target_os = "linux"))]
fn strip_busctl_variant_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("v ") {
        rest.trim_start()
    } else {
        trimmed
    }
}

/// Parse a `busctl get-property` string reply such as `s "Balanced"` or `v s "Balanced"`.
#[cfg(any(test, target_os = "linux"))]
pub fn parse_busctl_string(raw: &str) -> Result<String, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let rest = trimmed
        .strip_prefix("s ")
        .ok_or_else(|| ArmadaPowerError::BusctlParse {
            expected: "string (s \"...\")",
            raw: raw.to_string(),
        })?
        .trim();

    let (parsed, tail) = parse_quoted_token(rest).ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "quoted string",
        raw: raw.to_string(),
    })?;
    if !tail.trim().is_empty() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "single quoted string",
            raw: raw.to_string(),
        });
    }
    Ok(parsed)
}

/// Parse a `busctl get-property` unsigned integer reply (`u`, `y`, `q`, `t`).
#[cfg(any(test, target_os = "linux"))]
pub fn parse_busctl_u32(raw: &str) -> Result<u32, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let mut parts = trimmed.split_whitespace();
    let sig = parts.next();
    let val = parts.next();
    if !matches!(sig, Some("u" | "y" | "q" | "t")) || parts.next().is_some() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "unsigned integer (u <n>)",
            raw: raw.to_string(),
        });
    }
    let val = val.ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "unsigned integer (u <n>)",
        raw: raw.to_string(),
    })?;
    val.parse::<u32>()
        .map_err(|_| ArmadaPowerError::BusctlParse {
            expected: "u32",
            raw: raw.to_string(),
        })
}

/// Parse a `busctl get-property` numeric temperature/float reply (`d`, `i`, `u`, `n`, `q`).
#[cfg(any(test, target_os = "linux"))]
pub fn parse_busctl_f32(raw: &str) -> Result<f32, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let mut parts = trimmed.split_whitespace();
    let sig = parts.next();
    let val = parts.next();
    if !matches!(sig, Some("d" | "i" | "u" | "n" | "q")) || parts.next().is_some() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "numeric value (d/i/u <n>)",
            raw: raw.to_string(),
        });
    }
    let val = val.ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "f32",
        raw: raw.to_string(),
    })?;
    let parsed = match sig {
        Some("d") => val.parse::<f64>().ok().map(|v| v as f32),
        Some("i") => val.parse::<i32>().ok().map(|v| v as f32),
        Some("u") => val.parse::<u32>().ok().map(|v| v as f32),
        Some("n") => val.parse::<i16>().ok().map(f32::from),
        Some("q") => val.parse::<u16>().ok().map(f32::from),
        _ => None,
    }.ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "typed finite numeric value",
        raw: raw.to_string(),
    })?;
    if !parsed.is_finite() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "finite f32",
            raw: raw.to_string(),
        });
    }
    Ok(parsed)
}

#[cfg(any(test, target_os = "linux"))]
fn parse_quoted_token(input: &str) -> Option<(String, &str)> {
    let mut chars = input.char_indices();
    let (_, first) = chars.next()?;
    if first != '"' {
        return None;
    }

    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => out.push(other),
            }
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => {
                let next_idx = idx + ch.len_utf8();
                return Some((out, &input[next_idx..]));
            }
            other => out.push(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // Exact in-memory bus simulation. Successful command status is distinct
    // from property state and an external actor may change a property.
    #[derive(Default)]
    struct FakeTuningBus {
        manual: bool,
        clock: u16,
        lavd: bool,
        fail_clock: bool,
        ignore_clock: bool,
        ignore_cpu: bool,
        obscure_clock: bool,
        obscure_cpu: bool,
        hide_after_clock_set: bool,
        clock_gets: usize,
        cpu_gets: usize,
        writes: Vec<(String, String)>,
    }
    impl FakeTuningBus {
        fn execute(&mut self, request: Result<ArgvCommand, ArmadaPowerError>) -> TuningIo {
            TuningIo::from_output(self.execute_raw(request))
        }
        fn execute_raw(&mut self, request: Result<ArgvCommand, ArmadaPowerError>) -> Option<String> {
            let cmd = request.ok()?;
            let prop = &cmd.args[6];
            if cmd.args[2] == "get-property" {
                return match prop.as_str() {
                    "GpuPerformanceLevel" => Some(format!("s \"{}\"", if self.manual {"manual"} else {"auto"})),
                    "ManualGpuClock" => {
                        self.clock_gets += 1;
                        (!self.obscure_clock).then(|| format!("u {}", self.clock))
                    }
                    "CpuScheduler" => {
                        self.cpu_gets += 1;
                        (!self.obscure_cpu).then(|| format!("s \"{}\"", cpu_tuning_token(self.lavd)))
                    },
                    _ => None,
                };
            }
            let value = cmd.args.last()?.clone();
            self.writes.push((prop.clone(), value.clone()));
            match prop.as_str() {
                "GpuPerformanceLevel" => self.manual = value == "manual",
                "ManualGpuClock" if self.fail_clock => return None,
                "ManualGpuClock" if !self.ignore_clock => {
                    self.clock = value.parse().ok()?;
                    if self.hide_after_clock_set { self.obscure_clock = true; }
                }
                "ManualGpuClock" => {}
                "CpuScheduler" if !self.ignore_cpu => self.lavd = value == "lavd",
                "CpuScheduler" => {},
                _ => return None,
            }
            Some(String::new())
        }
    }

    #[test]
    fn w40_gpu_contract_brackets_mode_and_clock_without_more_reads_or_any_write() {
        let cap = GpuCapability::fixture(&[160, 222, 734, 1100], 1, true);
        let contract = concat!(
            ".AvailableGpuPerformanceLevels property as 2 \"auto\" \"manual\" const\n",
            ".GpuPerformanceLevel property s \"auto\" emits-change writable\n",
            ".ManualGpuClock property u 222 emits-change writable\n",
            ".ManualGpuClockMin property u 160 const\n.ManualGpuClockMax property u 1100 const\n",
        );
        for (mode, clock, accepted) in [
            ("auto", "u 222", true), ("manual", "u 222", false),
            ("auto", "u 734", false), ("auto", "q 222", false),
        ] {
            let (mut during_contract, mut calls) = (false, 0);
            let sample = read_gpu_contract_snapshot(&cap, &mut |request| {
                let cmd = request.expect("bound offline read");
                assert_eq!(cmd.args[3], ":1.7");
                assert!(cmd.gpu_set_guard.is_none());
                calls += 1;
                let value = match (cmd.args[2].as_str(), cmd.args.get(6).map(String::as_str)) {
                    ("get-property", Some("GpuPerformanceLevel")) => {
                        let level = if during_contract { mode } else { "auto" };
                        return TuningIo::Reply(format!("s \"{level}\""));
                    }
                    ("get-property", Some("ManualGpuClock")) => if during_contract { clock } else { "u 222" },
                    ("introspect", None) => { during_contract = true; contract },
                    ("get-property", Some(managed_limit::GPU_MODES)) => r#"as 2 "auto" "manual""#,
                    ("get-property", Some(managed_limit::GPU_CLOCK_MIN)) => "u 160",
                    ("get-property", Some(managed_limit::GPU_CLOCK_MAX)) => "u 1100",
                    _ => panic!("unexpected operation"),
                };
                TuningIo::Reply(value.to_owned())
            });
            assert_eq!(calls, 8);
            assert_eq!(sample.is_some(), accepted, "{mode}, {clock}");
            if let Some((control, actual)) = sample {
                assert!(control.requestable);
                assert_eq!(control.legal_mhz, [160, 222, 734, 1100]);
                assert!(!actual.manual);
                assert_eq!(actual.target, 222);
            }
        }
    }

    #[test]
    fn owned_tuning_enter_exit_and_failed_clock_rollback() {
        let mut applied = AppliedTuning::with_fixture();
        let mut bus = FakeTuningBus { clock: 320, ..Default::default() };
        assert!(applied.reconcile(None, None, |r| bus.execute(r)));
        assert!(applied.reconcile(Some(600), Some(true), |r| bus.execute(r)));
        assert!(applied.reconcile(Some(600), Some(true), |r| bus.execute(r)));
        assert!(applied.reconcile(None, None, |r| bus.execute(r)));
        bus.fail_clock = true;
        assert!(!applied.reconcile(Some(900), None, |r| bus.execute(r)));
        assert_eq!(bus.writes.iter().map(|(p, v)| (p.as_str(), v.as_str())).collect::<Vec<_>>(), vec![
            ("GpuPerformanceLevel","manual"),("ManualGpuClock","600"),("CpuScheduler","lavd"),
            ("ManualGpuClock","320"),("GpuPerformanceLevel","auto"),("CpuScheduler","none"),
            ("GpuPerformanceLevel","manual"),("ManualGpuClock","900")]);
        assert!(applied.gpu.as_ref().unwrap().pending.is_some());
        assert!(bus.manual);
        let n=bus.writes.len();
        assert!(!applied.reconcile(None,None,|r|bus.execute(r)));
        assert_eq!(bus.writes.len(),n);
        bus.fail_clock=false; bus.clock=900;
        assert!(applied.reconcile(None,None,|r|bus.execute(r)));
        assert!(!bus.manual);
    }

    #[test]
    fn managed_tuning_restores_manual_baseline_and_refuses_external_drift() {
        let mut applied = AppliedTuning::with_fixture();
        let mut bus = FakeTuningBus { manual: true, clock: 500, lavd: true, ..Default::default() };
        // Existing manual baseline and scheduler are distinct. An explicitly
        // enabled game policy may temporarily set them and must restore both.
        assert!(!applied.reconcile_gpu(Some(600), None, &mut |r| bus.execute(r)));
        assert!(bus.writes.is_empty());
        assert!(applied.reconcile_gpu(Some(600), Some((500, 600)), &mut |r| bus.execute(r)));
        assert!(applied.reconcile_scheduler(Some(false), &mut |r| bus.execute(r)));
        assert!(applied.reconcile(Some(750), Some(false), |r| bus.execute(r)));
        assert!(applied.reconcile(None, None, |r| bus.execute(r)));
        assert!(bus.manual);
        assert_eq!(bus.clock, 500);
        assert!(bus.lavd);
        assert_eq!(bus.writes.iter().map(|(p,v)| (p.as_str(),v.as_str())).collect::<Vec<_>>(), [
            ("ManualGpuClock","600"),("CpuScheduler","none"),("ManualGpuClock","750"),
            ("ManualGpuClock","500"),("CpuScheduler","lavd")]);
        // No mutation means no acquired lease or restore.
        let n = bus.writes.len();
        assert!(applied.reconcile(Some(500), Some(true), |r| bus.execute(r)));
        assert!(applied.reconcile(None, None, |r| bus.execute(r)));
        assert_eq!(bus.writes.len(), n);
        bus.manual = false;
        bus.ignore_clock = true;
        assert!(!applied.reconcile(Some(600), None, |r| bus.execute(r)));
        assert!(bus.manual); // old target readings cannot retire attempted clock
        assert!(applied.gpu.as_ref().unwrap().pending.is_some());
        bus.ignore_clock = false; bus.clock=600; // delayed exact readback
        assert!(applied.reconcile(None,None,|r|bus.execute(r)));
        assert!(!bus.manual);
        bus.lavd = false;
        assert!(applied.reconcile(Some(600), Some(true), |r| bus.execute(r)));
        bus.clock = 700;
        bus.lavd = false;
        let n = bus.writes.len();
        assert!(!applied.reconcile(Some(600), Some(true), |r| bus.execute(r)));
        assert!(!applied.reconcile(Some(600), Some(true), |r| bus.execute(r)));
        assert!(applied.reconcile(None, None, |r| bus.execute(r)));
        assert_eq!(bus.writes.len(), n);
        assert!(bus.manual);
        assert_eq!(bus.clock, 700);
        assert!(!bus.lavd);
    }

    #[test]
    fn uiw10_game_handoff_restores_both_properties_even_when_next_request_is_identical() {
        let mut applied = AppliedTuning::with_fixture();
        let mut bus = FakeTuningBus { manual: true, clock: 410, lavd: false, ..Default::default() };
        assert!(applied.reconcile_for_game(11, Some(610), Some(true), Some((410, 610)), |r| bus.execute(r)));
        let n = bus.writes.len();
        assert!(applied.reconcile_for_game(22, Some(610), Some(true), Some((410, 610)), |r| bus.execute(r)));
        assert_eq!(bus.writes[n..].iter().map(|(p,v)| (p.as_str(),v.as_str())).collect::<Vec<_>>(), [
            ("ManualGpuClock","410"),("CpuScheduler","none"),("ManualGpuClock","610"),("CpuScheduler","lavd")
        ]);
        assert!(applied.reconcile_for_game(0, Some(900), Some(true), None, |r| bus.execute(r)));
        assert!(bus.manual);
        assert_eq!(bus.clock, 410);
        assert!(!bus.lavd);
    }

    #[test]
    fn w52_verified_global_tuning_is_future_policy_not_inactive_live_admission() {
        let owner = TuningOwner { account: 7, login: 3, app: 11, revision: 1 };
        let a = TuningScope { owner, wake: 1 };
        let idle = TuningScope { owner: TuningOwner { app: 0, ..owner }, wake: 1 };
        let b = TuningScope { owner: TuningOwner { app: 22, revision: 2, ..owner }, wake: 1 };
        let mut baseline = TuningStore::default();
        baseline.global.manual_gpu_clock_mhz = Some(501);
        baseline.global.cpu_lavd = Some(true);
        let mut next = baseline.clone();
        next.global.manual_gpu_clock_mhz = Some(616);
        next.global.cpu_lavd = Some(false);

        let mut stopped = TuningPolicies::default();
        stopped.install_saved(idle, &baseline, true);
        stopped.install_saved(idle, &next, false);
        assert_eq!(stopped.saved.as_ref(), Some(&next));
        assert_eq!(stopped.desired(idle, 0), (None, None));
        assert_eq!(stopped.desired(idle, b.owner.app), (None, None));
        assert!(stopped.admission.is_none());
        stopped.observe(b);
        assert_eq!(stopped.desired(b, b.owner.app), (Some(616), Some(false)));
        assert_eq!(stopped.desired(b, 0), (None, None));
        assert_eq!(stopped.desired(b, a.owner.app), (None, None));

        // Initial no-policy -> first durable selection must start the worker
        // even though an inactive edit has absolutely no live target.
        let mut first = TuningPolicies::default();
        first.install_saved(idle, &TuningStore::default(), true);
        assert!(!first.needs_worker(idle));
        first.install_saved(idle, &next, false);
        assert!(first.needs_worker(idle));
        assert_eq!(first.desired(idle, b.owner.app), (None, None));
        first.observe(b);
        assert_eq!(first.desired(b, b.owner.app), (Some(616), Some(false)));

        // Current game A remains on its actual launch selection through a
        // deferred global edit (including a wake); new B reads the Saved C2.
        let mut active = TuningPolicies::default();
        active.install_saved(a, &baseline, true);
        assert_eq!(active.desired(a, owner.app), (Some(501), Some(true)));
        active.install_saved(a, &next, false);
        assert_eq!(active.desired(a, owner.app), (Some(501), Some(true)));
        let woken = TuningScope { wake: 2, ..a };
        active.observe(woken);
        assert_eq!(active.desired(woken, owner.app), (Some(501), Some(true)));
        let b = TuningScope { wake: 2, ..b };
        active.observe(b);
        assert_eq!(active.desired(b, b.owner.app), (Some(616), Some(false)));

        // A new per-game saved policy does not replace the global entry or
        // the other running game's policy. No UI selection inherited.
        let mut per_game = next.clone();
        assert!(per_game.set_per_game_enabled(owner.app, true));
        per_game.update_active(Some(owner.app), |p| {
            p.manual_gpu_clock_mhz = Some(501);
            p.cpu_lavd = Some(true);
        });
        active.install_saved(b, &per_game, false);
        assert_eq!(active.desired(b, b.owner.app), (Some(616), Some(false)));
        let relaunched = TuningScope { owner: TuningOwner { revision: 3, ..owner }, wake: 2 };
        active.observe(relaunched);
        assert_eq!(active.desired(relaunched, owner.app), (Some(501), Some(true)));
        assert_eq!(active.saved.as_ref().unwrap().global, next.global);

        // A transient admitted Some can act in this wake only unless the
        // matching store is actually verified. Failed/unknown save is no
        // publication. Explicit removal is fail closed even if not saved.
        active.admit(relaunched, (Some(616), Some(false)));
        assert_eq!(active.desired(relaunched, owner.app), (Some(616), Some(false)));
        let wake3 = TuningScope { wake: 3, ..relaunched };
        active.observe(wake3);
        assert_eq!(active.desired(wake3, owner.app), (Some(501), Some(true)));
        active.admit(wake3, (Some(616), Some(false)));
        let mut verified = per_game.clone();
        verified.update_active(Some(owner.app), |p| {
            p.manual_gpu_clock_mhz = Some(616); p.cpu_lavd = Some(false);
        });
        active.install_saved(wake3, &verified, false);
        let wake4 = TuningScope { wake: 4, ..wake3 };
        active.observe(wake4);
        assert_eq!(active.desired(wake4, owner.app), (Some(616), Some(false)));
        active.admit(wake4, (None, None));
        let wake5 = TuningScope { wake: 5, ..wake4 };
        active.observe(wake5);
        assert_eq!(active.desired(wake5, owner.app), (None, None));
        let relogin = TuningScope { owner: TuningOwner { login: 4, ..wake5.owner }, ..wake5 };
        active.observe(relogin);
        assert!(active.admission.is_none());
        assert_eq!(active.desired(relogin, owner.app), (Some(616), Some(false)));
        let unauth = TuningScope { owner: TuningOwner { login: 0, ..relogin.owner }, ..relogin };
        active.observe(unauth);
        assert_eq!(active.desired(unauth, owner.app), (None, None));
        assert!(active.admission.is_none() && active.launch.is_none());
    }

    #[test]
    fn w52_next_saved_gpu_policy_still_requires_fresh_legal_owned_backend() {
        let scope = TuningScope {
            owner: TuningOwner { account: 7, login: 3, app: 22, revision: 2 }, wake: 1,
        };
        let mut policies = TuningPolicies::default();
        let mut saved = TuningStore::default();
        saved.global.manual_gpu_clock_mhz = Some(616);
        policies.install_saved(TuningScope::default(), &saved, false);
        policies.observe(scope);
        let desired = policies.desired(scope, scope.owner.app);
        assert_eq!(desired, (Some(616), None));
        // Pure synthetic replies. No actual bus, device, file or process.
        for (cap, manual) in [
            (None, false),
            (Some(GpuCapability::fixture(&[410, 501], 1, true)), false),
            (Some(GpuCapability::fixture(&[410, 501, 616], 1, false)), false),
            (Some(GpuCapability::fixture(&[410, 501, 616], 1, true)), true),
        ] {
            let mut applied = AppliedTuning { gpu_capability: cap, ..Default::default() };
            let mut bus = FakeTuningBus { clock: 410, manual, ..Default::default() };
            let result = applied.reconcile_for_context(scope.owner, desired.0, desired.1, None,
                |r| bus.execute(r));
            assert!(!result.gpu);
            assert!(bus.writes.is_empty());
            assert_eq!((bus.clock, bus.manual), (410, manual));
        }
        let mut applied = AppliedTuning { gpu_capability: Some(GpuCapability::fixture(&[410, 501, 616], 1, true)),
            ..Default::default() };
        let mut bus = FakeTuningBus { clock: 410, ..Default::default() };
        assert!(applied.reconcile_for_context(scope.owner, desired.0, desired.1, None,
            |r| bus.execute(r)).gpu);
        assert!(bus.manual);
        assert_eq!(bus.clock, 616);
        let writes = bus.writes.len();
        assert!(bus.writes.iter().all(|(key, value)| key != "ManualGpuClock" || value != "501"));
        let lost = TuningScope { owner: TuningOwner { login: 0, ..scope.owner }, ..scope };
        policies.observe(lost);
        let retired = policies.desired(lost, scope.owner.app);
        assert_eq!(retired, (None, None));
        assert!(applied.reconcile_for_context(lost.owner, retired.0, retired.1, None,
            |r| bus.execute(r)).gpu);
        assert_eq!((bus.manual, bus.clock), (false, 410));
        assert_eq!(bus.writes.len() - writes, 2, "only owned baseline restore");
    }

    #[test]
    fn w12_same_app_restart_retires_manual_lease_and_reports_independent_results() {
        let mut applied = AppliedTuning::with_fixture();
        let mut bus = FakeTuningBus { manual: true, clock: 410, ..Default::default() };
        let a = TuningOwner { account: 7, login: 1, app: 11, revision: 1 };
        let b = TuningOwner { revision: 2, ..a };
        let first = applied.reconcile_for_context(a, Some(610), Some(true), Some((410,610)), |r| bus.execute(r));
        assert_eq!(first, TuningResult { gpu: true, cpu: true });
        let second = applied.reconcile_for_context(b, Some(610), Some(true), None, |r| bus.execute(r));
        assert_eq!(second, TuningResult { gpu: false, cpu: true });
        assert_eq!(bus.clock, 410);
        assert!(bus.lavd && bus.manual);
        let third = applied.reconcile_for_context(b, Some(610), Some(true), Some((410,610)), |r| bus.execute(r));
        assert_eq!(third, TuningResult { gpu: true, cpu: true });
        assert_eq!(bus.clock, 610);
    }

    #[test]
    fn w47_wake_retires_receipt_and_tickets_without_losing_the_owned_restore_pair() {
        let owner = TuningOwner { account: 7, login: 1, app: 11, revision: 1 };
        let mut context = TuningContext { owner, ..Default::default() };
        let mut applied = AppliedTuning::with_fixture();
        let generation = applied.gpu_capability.as_ref().unwrap().generation.clone();
        let mut bus = FakeTuningBus { clock: 410, ..Default::default() };

        let before = context.scope();
        let applied_result = applied.reconcile_for_context(owner, Some(610), None, None, |r| bus.execute(r));
        assert!(applied_result.gpu && bus.manual && bus.clock == 610);
        context.publish(before, owner.app, applied_result, Some((generation.clone(), GpuPolicyState::ConfirmedTarget)));
        assert!(context.gpu_state.is_some());
        context.takeover = Some((1, 410, 610, generation.clone()));
        context.gpu_retry = Some((1, generation.clone()));

        context.on_wake();
        let after = context.scope();
        assert_eq!(after.owner, before.owner);
        assert_ne!(after, before);
        assert!(context.takeover.is_none() && context.gpu_retry.is_none());
        context.publish(before, owner.app, applied_result, Some((generation.clone(), GpuPolicyState::ConfirmedTarget)));
        assert!(context.result.is_none() && context.gpu_state.is_none());

        // The fresh scope still has to reconcile the same real pair. A
        // matching sample sends no setter; the old receipt was not reused.
        let writes = bus.writes.len();
        let fresh = applied.reconcile_for_context(owner, Some(610), None, None, |r| bus.execute(r));
        assert!(fresh.gpu);
        assert_eq!(bus.writes.len(), writes);
        context.publish(after, owner.app, fresh, Some((generation, GpuPolicyState::ConfirmedTarget)));
        context.publish(before, owner.app, TuningResult { gpu: false, cpu: false }, None);
        assert_eq!(context.result, Some(fresh));

        // Actual game exit still restores the captured target and original
        // Auto mode, with the existing full readback and provider checks.
        let exited = TuningOwner { app: 0, revision: 2, ..owner };
        assert!(applied.reconcile_for_context(exited, None, None, None, |r| bus.execute(r)).gpu);
        assert_eq!((bus.manual, bus.clock), (false, 410));
        assert!(applied.gpu.is_none());
    }

    #[test]
    fn uiw10_pending_readback_blocks_repeat_write_but_not_independent_cpu_restore() {
        let mut applied = AppliedTuning::with_fixture();
        let mut bus = FakeTuningBus { manual: true, clock: 410, hide_after_clock_set: true, ..Default::default() };
        assert!(!applied.reconcile_for_game(11, Some(610), Some(true), Some((410, 610)), |r| bus.execute(r)));
        let writes = bus.writes.len();
        let gets = bus.clock_gets;
        assert!(!applied.reconcile_for_game(11, Some(610), Some(true), Some((410, 610)), |r| bus.execute(r)));
        assert_eq!(bus.writes.len(), writes);
        assert_eq!(bus.clock_gets - gets, 1); // one unavailable initial snapshot, no further write
        assert!(!applied.reconcile_for_game(0, None, None, None, |r| bus.execute(r)));
        assert!(!bus.lavd); // independent scheduler restored
        bus.hide_after_clock_set = false;
        bus.obscure_clock = false;
        assert!(applied.reconcile_for_game(0, None, None, None, |r| bus.execute(r)));
        assert_eq!(bus.clock, 410);
        assert!(bus.manual);
    }

    #[test]
    fn uiw10_unknown_baseline_and_ignored_cpu_write_never_confirm_or_force_mode() {
        let mut applied = AppliedTuning::with_fixture();
        let mut bus = FakeTuningBus { clock: 0, ignore_cpu: true, ..Default::default() };
        assert!(!applied.reconcile(Some(600), Some(true), |r| bus.execute(r)));
        assert!(!bus.manual);
        assert_eq!(bus.writes, [("CpuScheduler".to_owned(), "lavd".to_owned())]);
        assert_eq!(bus.cpu_gets, 3); // initial snapshot plus two bounded readbacks
        assert!(!applied.reconcile(None, None, |r| bus.execute(r)));
        assert!(!bus.lavd);
        bus.ignore_cpu=false; bus.lavd=true;
        assert!(applied.reconcile(None,None,|r|bus.execute(r)));
        assert!(!bus.lavd);
    }

    #[test]
    fn uiw10_cancelled_setter_cannot_adopt_another_owners_matching_target() {
        let original = GpuTuningSnapshot { manual: true, signature: "u", target: 500 };
        let attempted = GpuTuningSnapshot { target: 800, ..original };
        let mut lease = TuningLease::new(original);
        assert_eq!(transition_gpu(&mut lease, attempted, &GpuCapability::fixture(&[500,800], 1, true), &mut |_| TuningIo::NotSent), GpuTransition::NotSent);
        assert_eq!(lease.held, original);
        assert!(lease.pending.is_none());
        assert_eq!(lease.observe(attempted), LeaseReadback::Drift);
        let mut cpu = TuningLease::new(false);
        assert_eq!(transition_cpu(&mut cpu, true, &mut |_| TuningIo::NotSent), LeaseReadback::Pending);
        assert_eq!(cpu.held, false);
        assert!(cpu.pending.is_none());
        assert_eq!(cpu.observe(true), LeaseReadback::Drift);
    }

    #[test]
    fn w14_gpu_sparse_hz_and_read_only_never_authorizes_a_write() {
        assert_eq!(parse_gpu_hz_set("1150000000 345000000 724000000"), Some(vec![345000000,724000000,1150000000]));
        assert_eq!(parse_gpu_hz_set("345000000 345000000"), None);
        assert_eq!(parse_gpu_hz_set("0 1"), None);
        let mut applied = AppliedTuning::default();
        applied.gpu_capability = Some(GpuCapability::fixture(&[345,724,1150], 2, false));
        let mut bus = FakeTuningBus { clock: 345, ..Default::default() };
        assert!(!applied.reconcile(Some(724), Some(true), |r| bus.execute(r)));
        assert_eq!(applied.gpu_state, GpuPolicyState::AuthorizationUnknown);
        assert_eq!(bus.writes, [("CpuScheduler".to_owned(), "lavd".to_owned())]);
        applied.gpu_capability = Some(GpuCapability::fixture(&[345,724,1150], 2, true));
        assert!(!applied.reconcile(Some(725), Some(true), |r| bus.execute(r)));
        assert_eq!(applied.gpu_state, GpuPolicyState::NotLegal);
        assert!(applied.reconcile(Some(1150), Some(true), |r| bus.execute(r)));
        assert_eq!(bus.clock, 1150);
    }

    #[test]
    fn w14_gpu_generation_change_retires_old_lease_without_writing_new_device() {
        let mut applied = AppliedTuning::default();
        applied.gpu_capability = Some(GpuCapability::fixture(&[345,724,1150], 2, true));
        let mut bus = FakeTuningBus { clock: 345, ..Default::default() };
        assert!(applied.reconcile(Some(724), Some(true), |r| bus.execute(r)));
        let old_writes = bus.writes.len();
        applied.gpu_capability = Some(GpuCapability::fixture(&[345,724,1150], 3, true));
        assert!(!applied.reconcile(Some(724), Some(false), |r| bus.execute(r)));
        assert_eq!(applied.gpu_state, GpuPolicyState::DeviceChanged);
        assert_eq!(bus.writes[old_writes..], [("CpuScheduler".to_owned(), "none".to_owned())]);
        assert!(applied.gpu.is_none());
    }


    // read_managed_gpu can return same-device kernel telemetry with no
    // provider identity. The fake captures requests, never executes a bus.
    fn m51w_offline_capability(cap: &GpuCapability) -> GpuCapability {
        let mut offline = cap.clone();
        offline.generation.bus = None;
        offline.control = None;
        offline
    }

    #[test]
    fn m51w_auto_release_during_provider_gap_restores_only_exact_returning_pair() {
        let (mut tuning, mut bus, owner) = gpu_restore_fixture();
        let cap = tuning.gpu_capability.clone().unwrap();
        assert!(bus.reconcile(&mut tuning, owner, Some(900)));
        assert_eq!((bus.bus.manual, bus.bus.clock), (true, 900));
        let gets = bus.bus.clock_gets;
        let writes = bus.bus.writes.len();
        tuning.gpu_capability = Some(m51w_offline_capability(&cap));
        for _ in 0..2 {
            assert!(!bus.reconcile(&mut tuning, owner, None));
            assert_eq!(tuning.gpu_state, GpuPolicyState::AuthorizationUnknown);
            assert_eq!(tuning.gpu.unwrap().original.target, 1100);
            assert_eq!(tuning.gpu_lease_generation.as_ref(), Some(&cap.generation));
        }
        assert_eq!((bus.bus.clock_gets, bus.bus.writes.len()), (gets, writes));
        tuning.gpu_capability = Some(cap);
        // Positive setter ACK is not effect: our existing delayed bus returns
        // an ambiguous result, then old pair readings, then an exact target.
        assert!(!bus.reconcile(&mut tuning, owner, None));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
        assert_eq!(bus.auto_attempts, 1);
        assert_eq!((bus.bus.manual, bus.bus.clock), (true, 1100));
        bus.advance_to(30);
        assert!(!bus.reconcile(&mut tuning, owner, None));
        assert_eq!(bus.auto_attempts, 1);
        bus.advance_to(45);
        assert!(bus.reconcile(&mut tuning, owner, None));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Released);
        assert_eq!(bus.auto_attempts, 1);
        assert_eq!((bus.bus.manual, bus.bus.clock), (false, 1100));
    }

    #[test]
    fn m51w_pending_restore_survives_provider_gap_but_old_values_do_not_confirm() {
        let (mut tuning, mut bus, owner) = gpu_restore_fixture();
        let cap = tuning.gpu_capability.clone().unwrap();
        assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
        assert!(tuning.gpu_failure_restore);
        assert_eq!(bus.auto_attempts, 1);
        tuning.gpu_capability = Some(m51w_offline_capability(&cap));
        let n = bus.bus.writes.len();
        for target in [Some(900), None] {
            assert!(!bus.reconcile(&mut tuning, owner, target));
            assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
            assert!(tuning.gpu_failure_restore);
            assert!(tuning.gpu.unwrap().pending.is_some());
        }
        assert_eq!(bus.bus.writes.len(), n);
        tuning.gpu_capability = Some(cap);
        bus.advance_to(30);
        assert!(!bus.reconcile(&mut tuning, owner, None));
        assert_eq!(bus.auto_attempts, 1);
        bus.advance_to(45);
        assert!(bus.reconcile(&mut tuning, owner, None));
        assert_eq!((bus.bus.manual, bus.bus.clock, bus.auto_attempts), (false, 1100, 1));
    }

    #[test]
    fn m51w_active_and_unowned_pairs_survive_gap_without_reacquiring_foreign_state() {
        for owned in [true, false] {
            let cap = GpuCapability::fixture(&[160, 734, 900, 1100], 1, true);
            let mut tuning = AppliedTuning { gpu_capability: Some(cap.clone()), ..Default::default() };
            let mut bus = FakeTuningBus { manual: !owned, clock: if owned { 1100 } else { 734 }, ..Default::default() };
            assert!(tuning.reconcile_gpu(Some(734), None, &mut |r| bus.execute(r)));
            assert_eq!(tuning.gpu.is_some(), owned);
            tuning.gpu_capability = Some(m51w_offline_capability(&cap));
            let (n, gets) = (bus.writes.len(), bus.clock_gets);
            assert!(!tuning.reconcile_gpu(Some(734), None, &mut |r| bus.execute(r)));
            assert_eq!(tuning.gpu_state, GpuPolicyState::AuthorizationUnknown);
            assert_eq!(tuning.gpu.is_some(), owned);
            assert_eq!(tuning.gpu_unowned_match.is_some(), !owned);
            assert_eq!((bus.writes.len(), bus.clock_gets), (n, gets));
            tuning.gpu_capability = Some(cap);
            bus.manual = false; // another actor changed the previously held pair
            assert!(!tuning.reconcile_gpu(Some(734), None, &mut |r| bus.execute(r)));
            assert_eq!(tuning.gpu_state, GpuPolicyState::ExternalChange);
            assert_eq!(bus.writes.len(), n);
        }
    }

    #[test]
    fn m51w_new_bus_or_device_cannot_inherit_a_dormant_lease() {
        for kind in 0..3 {
            let cap = GpuCapability::fixture(&[1, 734, u16::MAX], 1, true);
            let mut tuning = AppliedTuning { gpu_capability: Some(cap.clone()), ..Default::default() };
            let mut bus = FakeTuningBus { clock: 1, ..Default::default() };
            assert!(tuning.reconcile_gpu(Some(u16::MAX), None, &mut |r| bus.execute(r)));
            let n = bus.writes.len();
            tuning.gpu_capability = Some(m51w_offline_capability(&cap));
            assert!(!tuning.reconcile_gpu(Some(u16::MAX), None, &mut |r| bus.execute(r)));
            assert!(tuning.gpu.is_some());
            let mut changed = cap;
            match kind {
                0 => changed.generation.bus.as_mut().unwrap().0 = "different-bus".to_owned(),
                1 => changed.generation.bus.as_mut().unwrap().1 = ":1.8".to_owned(),
                _ => { changed.generation.devfreq.1 += 1; changed = m51w_offline_capability(&changed); }
            }
            tuning.gpu_capability = Some(changed);
            assert!(!tuning.reconcile_gpu(None, None, &mut |r| bus.execute(r)));
            assert_eq!(tuning.gpu_state, GpuPolicyState::DeviceChanged);
            assert!(tuning.gpu.is_none());
            assert_eq!(bus.writes.len(), n);
        }
        assert!(parse_clock("u 65536").is_none());
        assert_eq!(parse_clock("u 65535"), Some(("u", u16::MAX)));
        assert!(!GpuCapability::fixture(&[1, u16::MAX], 1, true).permits(0));
    }

    #[test]
    fn m51w_acknowledged_mode_restore_not_effect_until_bound_pair_changes() {
        let cap = GpuCapability::fixture(&[1, 734, u16::MAX], 1, true);
        let mut tuning = AppliedTuning { gpu_capability: Some(cap.clone()), ..Default::default() };
        let mut bus = FakeTuningBus { clock: 1, ..Default::default() };
        assert!(tuning.reconcile_gpu(Some(u16::MAX), None, &mut |r| bus.execute(r)));
        let mut auto_attempts = 0;
        let mut reconcile = |t: &mut AppliedTuning, bus: &mut FakeTuningBus| t.reconcile_gpu(None, None, &mut |r| {
            if let Ok(cmd) = &r
                && cmd.args[2] == "set-property" && cmd.args[6] == "GpuPerformanceLevel"
                && cmd.args.last().is_some_and(|v| v == "auto") {
                auto_attempts += 1;
                return TuningIo::Reply(String::new()); // accepted only; still manual
            }
            bus.execute(r)
        });
        assert!(!reconcile(&mut tuning, &mut bus));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
        assert_eq!((bus.manual, bus.clock), (true, 1));
        tuning.gpu_capability = Some(m51w_offline_capability(&cap));
        assert!(!reconcile(&mut tuning, &mut bus));
        tuning.gpu_capability = Some(cap);
        assert!(!reconcile(&mut tuning, &mut bus));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
        bus.manual = false;
        assert!(reconcile(&mut tuning, &mut bus));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Released);
        assert_eq!(auto_attempts, 1);
    }


    #[test]
    fn m51w_reconnect_with_narrowed_or_readonly_contract_never_restores_unproved_target() {
        let cap = GpuCapability::fixture(&[1, 734, u16::MAX], 1, true);
        let mut tuning = AppliedTuning { gpu_capability: Some(cap.clone()), ..Default::default() };
        let mut bus = FakeTuningBus { clock: 1, ..Default::default() };
        assert!(tuning.reconcile_gpu(Some(u16::MAX), None, &mut |r| bus.execute(r)));
        let n = bus.writes.len();
        tuning.gpu_capability = Some(m51w_offline_capability(&cap));
        assert!(!tuning.reconcile_gpu(None, None, &mut |r| bus.execute(r)));
        for (steps, writable, expected) in [
            (&[734, u16::MAX][..], true, GpuPolicyState::NotLegal),
            (&[1, 734, u16::MAX][..], false, GpuPolicyState::AuthorizationUnknown),
        ] {
            tuning.gpu_capability = Some(GpuCapability::fixture(steps, 1, writable));
            assert!(!tuning.reconcile_gpu(None, None, &mut |r| bus.execute(r)));
            assert_eq!(tuning.gpu_state, expected);
            assert_eq!(tuning.gpu.unwrap().original.target, 1);
            assert_eq!(bus.writes.len(), n);
        }
        tuning.gpu_capability = Some(cap);
        assert!(tuning.reconcile_gpu(None, None, &mut |r| bus.execute(r)));
        assert_eq!((bus.manual, bus.clock), (false, 1));
        assert_eq!(&bus.writes[n..], [
            ("ManualGpuClock".to_owned(), "1".to_owned()),
            ("GpuPerformanceLevel".to_owned(), "auto".to_owned()),
        ]);
    }

    #[test]
    fn w14_two_old_values_never_unlock_pending_attempt() {
        let mut lease = TuningLease::new(345u16);
        assert_eq!(lease.post_write(724, false, || Some(345)), LeaseReadback::Pending);
        assert_eq!((lease.held, lease.pending), (345, Some(724)));
        assert_eq!(lease.observe(345), LeaseReadback::Pending);
        assert_eq!(lease.observe(724), LeaseReadback::Held);
        assert_eq!((lease.held, lease.pending), (724, None));
    }

    #[test]
    fn w18_configured_auto_target_is_not_physical_frequency() {
        const OPP: [u16; 14] = [160, 222, 342, 389, 443, 525, 607, 660, 734, 832, 900, 967, 1050, 1100];
        let mut cap = GpuCapability::fixture(&OPP, 1, true);
        cap.min_hz = Some(160_000_000);
        cap.max_hz = Some(160_000_000); // telemetry, not provider legal range
        let mut bus = FakeTuningBus { clock: 1100, ..Default::default() };
        let pair = read_gpu_tuning_bound(&cap, &mut |cmd| bus.execute(cmd)).unwrap();
        assert!(!pair.manual);
        assert_eq!(pair.target, 1100);
        assert_eq!(cap.current_hz, Some(160_000_000));
        assert_eq!(cap.manual_targets_mhz(), Some(OPP.as_slice()));
        assert!(cap.permits(1100));
        assert!(!cap.permits(1099));
        let mut applied = AppliedTuning { gpu_capability: Some(cap), ..Default::default() };
        assert!(applied.reconcile(Some(734), None, |cmd| bus.execute(cmd)));
        assert!(applied.reconcile(None, None, |cmd| bus.execute(cmd)));
        assert!(!bus.manual);
        assert_eq!(bus.clock, 1100);
        assert_eq!(bus.writes, [
            ("GpuPerformanceLevel".to_owned(), "manual".to_owned()),
            ("ManualGpuClock".to_owned(), "734".to_owned()),
            ("ManualGpuClock".to_owned(), "1100".to_owned()),
            ("GpuPerformanceLevel".to_owned(), "auto".to_owned()),
        ]);
    }

    #[test]
    fn w18_definite_gpu_permission_refusal_reverts_only_owned_mode_and_never_blindly_retries() {
        let mut applied = AppliedTuning {
            gpu_capability: Some(GpuCapability::fixture(&[160, 734, 1100], 1, true)),
            ..Default::default()
        };
        let mut bus = FakeTuningBus { clock: 1100, ..Default::default() };
        let mut clock_attempts = 0;
        let mut execute = |request: Result<ArgvCommand, ArmadaPowerError>| {
            if request.as_ref().is_ok_and(|cmd| cmd.gpu_set_guard.is_some() && cmd.args[6] == "ManualGpuClock") {
                clock_attempts += 1;
                TuningIo::Refused // structured AccessDenied or other definite refusal
            } else {
                bus.execute(request)
            }
        };
        assert!(!applied.reconcile_gpu(Some(734), None, &mut execute));
        assert_eq!(applied.gpu_state, GpuPolicyState::Failed);
        assert!(!applied.reconcile_gpu(Some(734), None, &mut execute));
        assert_eq!(clock_attempts, 1);
        assert!(applied.gpu.is_none());
        assert!(!bus.manual);
        assert_eq!(bus.clock, 1100);
        assert_eq!(bus.writes, [
            ("GpuPerformanceLevel".to_owned(), "manual".to_owned()),
            ("GpuPerformanceLevel".to_owned(), "auto".to_owned()),
        ]);
        assert!(definitive_gpu_refusal("org.freedesktop.DBus.Error.AccessDenied"));
        assert!(!definitive_gpu_refusal("org.freedesktop.DBus.Error.NoReply"));
    }

    #[derive(Default)]
    struct DelayedGpuRestoreBus {
        bus: FakeTuningBus,
        now_secs: u64,
        auto_visible_at: Option<u64>,
        refused_targets: usize,
        auto_attempts: usize,
    }

    impl DelayedGpuRestoreBus {
        fn advance_to(&mut self, secs: u64) {
            self.now_secs = secs;
            if self.auto_visible_at.is_some_and(|t| t <= secs) {
                self.bus.manual = false;
                self.auto_visible_at = None;
            }
        }

        fn execute(&mut self, request: Result<ArgvCommand, ArmadaPowerError>) -> TuningIo {
            if let Ok(cmd) = &request
                && cmd.gpu_set_guard.is_some()
                && cmd.args[2] == "set-property"
            {
                match (cmd.args[6].as_str(), cmd.args.last().map(String::as_str)) {
                    ("ManualGpuClock", Some("734")) => {
                        self.refused_targets += 1;
                        return TuningIo::Refused;
                    }
                    ("GpuPerformanceLevel", Some("auto")) => {
                        self.auto_attempts += 1;
                        self.auto_visible_at = Some(self.now_secs + 45);
                        return TuningIo::Failed; // ambiguous transport result, not a rejection
                    }
                    _ => {}
                }
            }
            self.bus.execute(request)
        }

        fn reconcile(&mut self, tuning: &mut AppliedTuning, owner: TuningOwner, clock: Option<u16>) -> bool {
            tuning.reconcile_for_context(owner, clock, None, None, |r| self.execute(r)).gpu
        }
    }

    fn gpu_restore_fixture() -> (AppliedTuning, DelayedGpuRestoreBus, TuningOwner) {
        let tuning = AppliedTuning {
            gpu_capability: Some(GpuCapability::fixture(&[160, 734, 900, 1100], 1, true)),
            ..Default::default()
        };
        let bus = DelayedGpuRestoreBus { bus: FakeTuningBus { clock: 1100, ..Default::default() }, ..Default::default() };
        (tuning, bus, TuningOwner { account: 7, login: 1, app: 11, revision: 1 })
    }

    #[test]
    fn w35_refused_gpu_target_keeps_reading_back_its_single_shot_auto_restore() {
        let (mut tuning, mut bus, owner) = gpu_restore_fixture();
        assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
        assert!(tuning.gpu_failure_restore);
        assert_eq!(tuning.gpu_failed, Some(734));
        assert_eq!(tuning.gpu.unwrap().pending, Some(GpuTuningSnapshot { manual: false, signature: "u", target: 1100 }));
        assert_eq!((bus.refused_targets, bus.auto_attempts), (1, 1));

        // No readback, then a repeated old pair, then a changed request: none
        // grants a second write or lets a new target take this lease.
        for (secs, obscure, target) in [(15, true, 734), (30, false, 734), (44, false, 900)] {
            bus.advance_to(secs);
            bus.bus.obscure_clock = obscure;
            let gets = bus.bus.clock_gets;
            assert!(!bus.reconcile(&mut tuning, owner, Some(target)));
            assert!(bus.bus.clock_gets > gets);
            assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
            assert_eq!((bus.refused_targets, bus.auto_attempts), (1, 1));
            assert_eq!(bus.bus.writes.len(), 1); // confirmed initial manual mode only
        }

        bus.advance_to(45);
        assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Failed);
        assert!(tuning.gpu.is_none() && !tuning.gpu_failure_restore);
        assert!(tuning.gpu_lease_generation.is_none());
        assert_eq!((bus.bus.manual, bus.bus.clock), (false, 1100));
        let gets = bus.bus.clock_gets;
        assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
        assert_eq!(bus.bus.clock_gets, gets);
        assert_eq!((bus.refused_targets, bus.auto_attempts), (1, 1));
    }

    #[test]
    fn w35_gpu_failure_restore_rejects_changed_generation_and_foreign_pair() {
        for changed_generation in [false, true] {
            let (mut tuning, mut bus, owner) = gpu_restore_fixture();
            assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
            if changed_generation {
                tuning.gpu_capability = Some(GpuCapability::fixture(&[160, 734, 900, 1100], 2, true));
                bus.advance_to(45); // exact pair under the wrong generation is insufficient
            } else {
                bus.bus.clock = 900; // simulated external drift
            }
            let gets = bus.bus.clock_gets;
            assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
            let expected = if changed_generation { GpuPolicyState::DeviceChanged } else { GpuPolicyState::ExternalChange };
            assert_eq!(tuning.gpu_state, expected);
            assert!(tuning.gpu.is_none() && !tuning.gpu_failure_restore);
            if changed_generation { assert_eq!(bus.bus.clock_gets, gets); }
            assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
            assert_eq!((bus.refused_targets, bus.auto_attempts, bus.bus.writes.len()), (1, 1, 1));
        }
    }

    #[test]
    fn w35_gpu_failure_restore_survives_disable_and_owner_handoff() {
        for next in [None, Some(900)] {
            let (mut tuning, mut bus, first) = gpu_restore_fixture();
            assert!(!bus.reconcile(&mut tuning, first, Some(734)));
            let owner = if next.is_some() { TuningOwner { revision: 2, ..first } } else { first };
            bus.advance_to(30);
            assert!(!bus.reconcile(&mut tuning, owner, next));
            assert_eq!(tuning.gpu_owner, Some(first));
            assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
            assert!(tuning.gpu_failure_restore);
            assert_eq!(tuning.gpu_failed, Some(734));
            assert_eq!(bus.bus.writes.len(), 1);
            bus.advance_to(45);
            assert!(bus.reconcile(&mut tuning, owner, next));
            assert_eq!(tuning.gpu_owner, Some(owner));
            assert!(!tuning.gpu_failure_restore);
            assert_eq!((bus.refused_targets, bus.auto_attempts), (1, 1));
            if let Some(target) = next {
                assert_eq!(tuning.gpu_state, GpuPolicyState::ConfirmedTarget);
                assert_eq!((bus.bus.manual, bus.bus.clock), (true, target));
            } else {
                assert_eq!(tuning.gpu_state, GpuPolicyState::Released);
                assert_eq!((bus.bus.manual, bus.bus.clock), (false, 1100));
            }
        }
    }

    #[test]
    fn w18_final_pair_drift_blocks_clock_set_and_rollback_of_external_manual_state() {
        let mut applied = AppliedTuning {
            gpu_capability: Some(GpuCapability::fixture(&[160, 734, 1050, 1100], 1, true)),
            ..Default::default()
        };
        let mut bus = FakeTuningBus { clock: 1100, ..Default::default() };
        assert!(!applied.reconcile_gpu(Some(734), None, &mut |request| {
            if let Ok(cmd) = &request
                && let Some(guard) = &cmd.gpu_set_guard
                && cmd.args[6] == "ManualGpuClock" {
                let before = GpuTuningSnapshot { manual: bus.manual, signature: "u", target: bus.clock };
                bus.clock = 1050; // simulated competing owner after initial observation
                let after = GpuTuningSnapshot { target: bus.clock, ..before };
                assert!(!prewrite_gpu_pair_matches(guard, before, after));
                return TuningIo::StateChanged;
            }
            bus.execute(request)
        }));
        assert_eq!(applied.gpu_state, GpuPolicyState::ExternalChange);
        assert!(applied.reconcile(None, None, |cmd| bus.execute(cmd)));
        assert_eq!(bus.writes, [("GpuPerformanceLevel".to_owned(), "manual".to_owned())]);
        assert!(bus.manual);
        assert_eq!(bus.clock, 1050);
    }

    #[test]
    fn w38_narrowed_range_releases_owned_pair_for_unavailable_next_step() {
        let mut tuning = AppliedTuning {
            gpu_capability: Some(GpuCapability::fixture(&[160, 734, 900, 1100], 1, true)),
            ..Default::default()
        };
        let mut bus = FakeTuningBus { clock: 1100, ..Default::default() };
        assert!(tuning.reconcile_gpu(Some(734), None, &mut |cmd| bus.execute(cmd)));
        let n = bus.writes.len();
        tuning.gpu_capability = Some(GpuCapability::fixture(&[734, 1100], 1, true));
        assert!(!tuning.reconcile_gpu(Some(900), None, &mut |cmd| bus.execute(cmd)));
        assert_eq!(tuning.gpu_state, GpuPolicyState::NotLegal);
        assert_eq!((bus.manual, bus.clock), (false, 1100));
        assert_eq!(&bus.writes[n..], [
            ("ManualGpuClock".to_owned(), "1100".to_owned()),
            ("GpuPerformanceLevel".to_owned(), "auto".to_owned()),
        ]);
        assert!(tuning.gpu.is_none());
    }

    #[test]
    fn w38_original_step_removed_never_adopts_an_unrestorable_target() {
        let mut tuning = AppliedTuning {
            gpu_capability: Some(GpuCapability::fixture(&[160, 734, 900, 1100], 1, true)),
            ..Default::default()
        };
        let mut bus = FakeTuningBus { clock: 1100, ..Default::default() };
        assert!(tuning.reconcile_gpu(Some(734), None, &mut |cmd| bus.execute(cmd)));
        let n = bus.writes.len();
        tuning.gpu_capability = Some(GpuCapability::fixture(&[160, 734, 900], 1, true));
        assert!(!tuning.reconcile_gpu(Some(900), None, &mut |cmd| bus.execute(cmd)));
        assert_eq!(tuning.gpu_state, GpuPolicyState::NotLegal);
        assert_eq!(bus.writes.len(), n);
        assert_eq!(tuning.gpu.unwrap().original.target, 1100);
        assert_eq!((bus.manual, bus.clock), (true, 734));
        tuning.gpu_capability = Some(GpuCapability::fixture(&[160, 734, 900, 1100], 1, true));
        assert!(tuning.reconcile_gpu(None, None, &mut |cmd| bus.execute(cmd)));
        assert_eq!((bus.manual, bus.clock), (false, 1100));
    }

    #[test]
    fn w38_readonly_range_keeps_observing_a_single_shot_restore() {
        let (mut tuning, mut bus, owner) = gpu_restore_fixture();
        assert!(!bus.reconcile(&mut tuning, owner, Some(734)));
        tuning.gpu_capability = Some(GpuCapability::fixture(&[900, 1100], 1, false));
        bus.advance_to(30);
        assert!(!bus.reconcile(&mut tuning, owner, None));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Pending);
        assert!(tuning.gpu.is_some());
        bus.advance_to(45);
        assert!(bus.reconcile(&mut tuning, owner, None));
        assert_eq!(tuning.gpu_state, GpuPolicyState::Released);
        assert!(tuning.gpu.is_none());
        assert_eq!((bus.refused_targets, bus.auto_attempts), (1, 1));
        assert_eq!((bus.bus.manual, bus.bus.clock), (false, 1100));
    }

    #[test]
    fn w38_periodic_readback_does_not_take_over_a_changed_unowned_match() {
        let mut tuning = AppliedTuning {
            gpu_capability: Some(GpuCapability::fixture(&[160, 734, 1100], 1, true)),
            ..Default::default()
        };
        let mut bus = FakeTuningBus { manual: true, clock: 734, ..Default::default() };
        assert!(tuning.reconcile_gpu(Some(734), None, &mut |cmd| bus.execute(cmd)));
        assert!(tuning.gpu.is_none());
        bus.manual = false;
        for _ in 0..2 {
            assert!(!tuning.reconcile_gpu(Some(734), None, &mut |cmd| bus.execute(cmd)));
            assert_eq!(tuning.gpu_state, GpuPolicyState::ExternalChange);
        }
        assert!(bus.writes.is_empty());
    }

    #[test]
    fn w38_write_guard_pins_provider_range_and_discrete_opps_not_thermal_telemetry() {
        let mut cap = GpuCapability::fixture(&[160, 734, 900, 1100], 1, true);
        let guard = GpuSetGuard {
            generation: cap.generation.clone(), opps_hz: cap.available_hz.clone(),
            provider_bounds_mhz: (160, 1100), target: 900, original_target: 1100,
            expected: GpuTuningSnapshot { manual: true, signature: "u", target: 734 },
        };
        cap.current_hz = Some(160_000_000);
        cap.max_hz = Some(160_000_000);
        assert!(guard.permits_on(&cap));
        let mut narrowed = cap.clone();
        narrowed.control.as_mut().unwrap().legal_mhz.remove(0);
        assert!(narrowed.permits(734) && narrowed.permits(900) && narrowed.permits(1100));
        assert!(!guard.permits_on(&narrowed));
        cap.available_hz.insert(2, 850_500_000);
        assert!(!guard.permits_on(&cap));
    }

    #[test]
    fn w18_signed_gpu_reads_are_pinned_and_no_well_known_gpu_call_is_admitted() {
        let cap = GpuCapability::fixture(&[160, 1100], 1, true);
        let mut bound = gpu_bound_read(&cap.generation, Some(managed_limit::GPU_MODES)).unwrap();
        assert_eq!(bound.args[3], ":1.7");
        assert!(bound.to_std_command().is_ok());
        bound.args[3] = ARMADA_SERVICE.into();
        assert!(bound.to_std_command().is_err());
        assert!(gpu_bound_read(&cap.generation, Some("UnknownMember")).unwrap().to_std_command().is_err());
        assert!(TuneProperty::GpuLevel.get().unwrap().to_std_command().is_err());
        assert!(gpu_bound_read(&cap.generation, None).unwrap().to_std_command().is_ok());
    }

    #[test]
    fn hardware_contracts_are_typed_and_bounded() {
        assert!(TuneProperty::GpuClock.set("u", "0").is_err());
        // A syntactically valid clock is not a permission or a valid step.
        assert!(TuneProperty::GpuClock.set("u", "1150").unwrap().to_std_command().is_err());
        assert!(TuneProperty::GpuClock.set("u", "159").unwrap().to_std_command().is_err());
        assert!(TuneProperty::GpuClock.set("s", "800").is_err());
        assert_eq!(TuneProperty::GpuClock.set("u", "160").unwrap().args.last().unwrap(), "160");
        assert_eq!(TuneProperty::GpuLevel.set("s", "auto").unwrap().args[0], "--system");
        assert_eq!(TuneProperty::CpuScheduler.set("s", "lavd").unwrap().args[0], "--user");
        assert!(TuneProperty::CpuScheduler.set("s", "/run/vela-npu/power/test").is_err());
        let lease = cmd_enter_download_mode().unwrap();
        assert_eq!(lease.args.last().unwrap(), "Aurora");
        assert_eq!(lease_count(r#"a{su} 2 "Aurora" 1 "other client" 2"#), Some(3));
        assert_eq!(lease_count("a{su} 0"), Some(0));
        assert_eq!(lease_count("a{su} 2"), None);
        assert_eq!(parse_clock("u 600"), Some(("u", 600)));
    }
    #[test]
    fn busctl_command_generation_armada_and_charge_limit() {
        let cmd = cmd_set_profile(ArmadaPowerProfile::Performance);
        assert_eq!(cmd.program, "busctl");
        assert_eq!(
            cmd.args,
            vec![
                "--system",
                "set-property",
                "org.armada.Power",
                "/org/armada/Power",
                "org.armada.Power1",
                "Profile",
                "s",
                "Performance",
            ]
        );
        assert!(cmd.validate().is_ok());

        let get_temp = cmd_get_armada_property(ArmadaProperty::Temperature);
        assert_eq!(get_temp.args[1], "get-property");
        assert_eq!(get_temp.args[5], "Temperature");
        assert!(get_temp.validate().is_ok());

        let cmd_on = cmd_set_hardware_charge_limit(true, 80).expect("valid charge limit cmd");
        assert_eq!(
            cmd_on.args,
            vec![
                "--system",
                "call",
                "com.steampowered.SteamOSManager1",
                "/com/steampowered/SteamOSManager1",
                "com.steampowered.SteamOSManager1",
                "SetMaxChargeLevel",
                "i",
                "80",
            ]
        );
        assert!(!cmd_on.args.iter().any(|a| is_forbidden_npu_str(a)));

        let cmd_off = cmd_set_hardware_charge_limit(false, 80).expect("valid disable cmd");
        assert_eq!(cmd_off.args.last().map(String::as_str), Some("0"));

        let cmd_full = cmd_set_hardware_charge_limit(true, 100).expect("valid 100% disable cmd");
        assert_eq!(cmd_full.args.last().map(String::as_str), Some("0"));
    }

    #[test]
    fn argv_validation_rejects_shell_and_control_chars() {
        let shell_cmd = ArgvCommand::new("sh", vec!["-c".into(), "echo hi".into()]);
        assert!(matches!(
            shell_cmd.validate(),
            Err(ArmadaPowerError::InvalidCommand { .. })
        ));

        let newline_cmd = ArgvCommand::new("busctl", vec!["--system\nrm".into()]);
        assert!(matches!(
            newline_cmd.validate(),
            Err(ArmadaPowerError::InvalidCommand { .. })
        ));

        let nul_cmd = ArgvCommand::new("busctl", vec!["a\0b".into()]);
        assert!(matches!(
            nul_cmd.validate(),
            Err(ArmadaPowerError::InvalidCommand { .. })
        ));
    }

    #[test]
    fn w52_root_tdp_method_name_is_not_a_verified_write_contract() {
        // UIW81 exposes this method name, not a typed legal range or
        // readback. A discovered name alone must never become an allowed
        // argv operation. No target/value is guessed and nothing is run.
        let candidate = ArgvCommand::new(BUSCTL_PROGRAM,
            ["--system", "call", STEAMOS_MANAGER_SERVICE, STEAMOS_MANAGER_OBJECT_PATH,
                "com.steampowered.SteamOSManager1.RootManager", "SetTdpLimit"]
                .into_iter().map(str::to_owned).collect());
        assert!(!candidate.has_known_dbus_contract());
        assert!(candidate.to_std_command().is_err());
        for domain in [managed_limit::PowerDomain::Cpu, managed_limit::PowerDomain::Gpu,
            managed_limit::PowerDomain::System] {
            let limit = managed_limit::power_limit_readout(domain);
            assert!(!limit.writable && limit.legal_range_mw.is_none()
                && limit.readback_mw.is_none() && limit.discrete_targets_mw.is_empty());
        }
    }

    #[test]
    fn npu_write_forbid_invariant() {
        assert_eq!(FORBIDDEN_NPU_PREFIX, "/run/vela-npu/power");

        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power")).is_err());
        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power/")).is_err());
        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power/limit")).is_err());
        assert!(
            assert_path_writable_not_npu(Path::new("/run/vela-npu/other/../power/state")).is_err()
        );
        assert!(assert_path_writable_not_npu(Path::new("\\run\\vela-npu\\power\\mode")).is_err());

        // Sibling paths outside /run/vela-npu/power remain allowed.
        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power_status")).is_ok());

        // ArgvCommand also blocks any argument referencing the forbidden NPU prefix.
        let bad_cmd = ArgvCommand::new(
            "busctl",
            vec!["--system".into(), "/run/vela-npu/power/limit".into()],
        );
        assert!(matches!(
            bad_cmd.validate(),
            Err(ArmadaPowerError::ForbiddenNpuWrite { .. })
        ));
        assert!(bad_cmd.to_std_command().is_err());

        // Quoted/uppercase/traversal variants are also blocked.
        assert!(is_forbidden_npu_str(r#""/run/vela-npu/power""#));
        assert!(is_forbidden_npu_str("/RUN/VELA-NPU/POWER/limit"));
        assert!(is_forbidden_npu_str("--target=/run/vela-npu/foo/../power"));
        assert!(!is_forbidden_npu_str("/run/vela-npu/power_status"));
    }

    #[test]
    fn only_typed_power_operations_materialize_without_executing_them() {
        let cpu = TuneProperty::CpuScheduler.set("s", "lavd").unwrap();
        assert!(cpu.to_std_command().is_ok());
        for profile in ArmadaPowerProfile::ALL {
            assert!(cmd_set_profile(profile).to_std_command().is_ok());
        }
        for pct in [60, 80, 99, 100] {
            assert!(cmd_set_hardware_charge_limit(true, pct).unwrap().to_std_command().is_ok());
        }
        let mut changed = cpu.clone();
        *changed.args.last_mut().unwrap() = "unknown".into();
        assert!(changed.to_std_command().is_err());
        changed = cpu.clone();
        changed.program = "other-program".into();
        assert!(changed.to_std_command().is_err());
        let mut unknown = cmd_get_armada_property(ArmadaProperty::Profile);
        *unknown.args.last_mut().unwrap() = "UnreviewedProperty".into();
        assert!(unknown.to_std_command().is_err());
    }

    #[test]
    fn parse_busctl_replies_and_telemetry() {
        assert_eq!(parse_busctl_string(r#"s "Balanced""#).unwrap(), "Balanced");
        assert_eq!(parse_busctl_string(r#"v s "Balanced""#).unwrap(), "Balanced");
        assert_eq!(parse_busctl_string(r#"s "a \"b\" \\ c""#).unwrap(), r#"a "b" \ c"#);
        assert!(parse_busctl_string("u 42").is_err());

        assert_eq!(parse_busctl_u32("u 850").unwrap(), 850);
        assert_eq!(parse_busctl_u32("v u 640").unwrap(), 640);
        assert_eq!(parse_busctl_u32("y 128").unwrap(), 128);
        assert!(parse_busctl_u32("s \"850\"").is_err());

        assert_eq!(parse_busctl_f32("d 54.25").unwrap(), 54.25);
        assert_eq!(parse_busctl_f32("v d 51.5").unwrap(), 51.5);
        assert!(parse_busctl_f32("d NaN").is_err());

        let raw = ArmadaBusctlRawOutputs {
            fan_rpm: Some("u 3200"),
            temperature: Some("d 58.5"),
            profile: Some(r#"s "Performance""#),
            governor: Some(r#"s "schedutil""#),
        };
        let tel = ArmadaPowerTelemetry::from_busctl_outputs(&raw).unwrap();
        assert_eq!(tel.fan_rpm, Some(3200));
        assert_eq!(tel.temperature_c, Some(58.5));
        assert_eq!(tel.profile, Some(ArmadaPowerProfile::Performance));
        assert_eq!(tel.governor, Some(CpuGovernor::Schedutil));
    }

    #[test]
    fn qam_temperature_rejects_invalid_evidence_without_erasing_profile_or_fan() {
        for (raw, expected) in [
            (None, None), (Some("d 0"), Some(0.0)), (Some("d 200"), Some(200.0)),
            (Some("v d 54.25"), Some(54.25)), (Some("i 52"), Some(52.0)),
            (Some("u 52"), Some(52.0)), (Some("n 52"), Some(52.0)),
            (Some("q 52"), Some(52.0)), (Some("d -0.1"), None),
            (Some("d 200.1"), None), (Some("d 54250"), None),
            (Some("d NaN"), None), (Some("d inf"), None), (Some("u -1"), None),
            (Some("i 52.5"), None), (Some("q 52e0"), None),
            (Some("d 52 53"), None), (Some("s 52"), None),
        ] {
            let readout = ArmadaPowerTelemetry::from_busctl_outputs(&ArmadaBusctlRawOutputs {
                temperature: raw, profile: Some(r#"s "Balanced""#), fan_rpm: Some("u 1100"),
                governor: None,
            }).unwrap();
            assert_eq!(readout.temperature_c, expected, "{raw:?}");
            assert_eq!(readout.profile, Some(ArmadaPowerProfile::Balanced));
            assert_eq!(readout.fan_rpm, Some(1100));
        }
    }

    #[test]
    fn five_language_profile_labels_governor_identifiers_and_serde_roundtrip() {
        use i18n::Lang;
        const BALANCED_EN: &str = ArmadaPowerProfile::Balanced.label(Lang::English);
        assert_eq!(BALANCED_EN, "Balanced");
        for active in Lang::ALL {
            crate::builtin::with_language(active, || {
                for (profile, key, en, zh) in [
                    (ArmadaPowerProfile::Eco, "Eco", "Eco", "节能"),
                    (ArmadaPowerProfile::Balanced, "Balanced|power_profile", "Balanced", "均衡"),
                    (ArmadaPowerProfile::Performance, "Performance", "Performance", "性能"),
                ] {
                    assert_eq!(profile.label_en(), en);
                    assert_eq!(profile.label_zh_cn(), zh, "missing or changed zh-CN key: {key}");
                    assert_eq!(profile.label(Lang::SimplifiedChinese), zh);
                    let value = profile.label(active);
                    assert!(!value.is_empty() && !value.contains('|'));
                    assert_eq!(value, i18n::tr(key), "{key}: {active:?}");
                }
                assert_eq!(i18n::language(), active);
            });
        }
        for (governor, kernel_name) in [
            (CpuGovernor::Conservative, "conservative"), (CpuGovernor::Ondemand, "ondemand"),
            (CpuGovernor::Userspace, "userspace"), (CpuGovernor::Performance, "performance"),
            (CpuGovernor::Schedutil, "schedutil"),
        ] {
            for lang in Lang::ALL {
                assert_eq!(governor.label(lang), kernel_name);
                assert_ne!(governor.label(lang), ArmadaPowerProfile::Performance.label(lang));
                assert_ne!(governor.label(lang), ArmadaPowerProfile::Balanced.label(lang));
            }
        }

        let telemetry = ArmadaPowerTelemetry {
            fan_rpm: Some(2100),
            temperature_c: Some(46.5),
            profile: Some(ArmadaPowerProfile::Balanced),
            governor: Some(CpuGovernor::Ondemand),
            ..Default::default()
        };
        let tel_json = serde_json::to_string(&telemetry).unwrap();
        let tel_back: ArmadaPowerTelemetry = serde_json::from_str(&tel_json).unwrap();
        assert_eq!(tel_back, telemetry);

        let pol = ChargeLimitPolicy {
            enabled: true,
            threshold_pct: 85,
        };
        let pol_json = serde_json::to_string(&pol).unwrap();
        let pol_back: ChargeLimitPolicy = serde_json::from_str(&pol_json).unwrap();
        assert_eq!(pol_back, pol);
    }

    #[test]
    fn charge_limit_policy_clamps_60_to_100_and_defaults_to_80() {
        let mut pol = ChargeLimitPolicy::default();
        assert!(!pol.enabled);
        assert_eq!(pol.threshold_pct, 80);
        assert_eq!(pol.effective_dbus_level(), 0);

        pol.enabled = true;
        assert_eq!(pol.effective_dbus_level(), 80);

        pol.set_threshold_pct(25);
        assert_eq!(pol.threshold_pct, CHARGE_LIMIT_MIN_PCT);
        assert_eq!(pol.effective_dbus_level(), 60);

        pol.set_threshold_pct(150);
        assert_eq!(pol.threshold_pct, CHARGE_LIMIT_MAX_PCT);
        assert_eq!(pol.effective_dbus_level(), 0);

        let sanitized = ChargeLimitPolicy {
            enabled: true,
            threshold_pct: 10,
        }
        .sanitized();
        assert_eq!(sanitized.threshold_pct, 60);
    }

    #[test]
    fn charge_limit_probe_handles_supported_unsupported_and_forbids_npu_path() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("aurora-charge-limit-test-{unique}"));

        // 1. Unsupported kernel (battery present, but no charge_control_end_threshold).
        let bat_dir = root.join("qcom-battmgr-bat");
        std::fs::create_dir_all(&bat_dir).expect("create fake battery dir");
        std::fs::write(bat_dir.join("type"), "Battery\n").expect("write type");
        std::fs::write(bat_dir.join("present"), "1\n").expect("write present");
        let unsupported = probe_charge_control_from_dir(&root);
        assert!(!unsupported.supported);
        assert_eq!(unsupported.current_threshold_pct, None);

        // Peripheral battery with attribute must be ignored.
        let pad_dir = root.join("hid-gamepad-bat");
        std::fs::create_dir_all(&pad_dir).expect("create fake pad dir");
        std::fs::write(pad_dir.join("type"), "Battery\n").expect("write pad type");
        std::fs::write(pad_dir.join("scope"), "Device\n").expect("write pad scope");
        std::fs::write(pad_dir.join("charge_control_end_threshold"), "85\n")
            .expect("write pad threshold");
        assert!(!probe_charge_control_from_dir(&root).supported);

        // 2. Supported kernel: primary battery exposes charge_control_end_threshold.
        std::fs::write(bat_dir.join("charge_control_end_threshold"), "80\n")
            .expect("write threshold");
        let supported = probe_charge_control_from_dir(&root);
        assert!(supported.supported);
        assert_eq!(supported.current_threshold_pct, Some(80));
        assert_eq!(supported.supply_name.as_deref(), Some("qcom-battmgr-bat"));

        // Hardware can expose a value below the user slider's minimum.
        std::fs::write(bat_dir.join("charge_control_end_threshold"), "55\n").unwrap();
        assert_eq!(probe_charge_control_from_dir(&root).current_threshold_pct, Some(55));

        // 3. Zero NPU path invariant: /run/vela-npu/power is strictly rejected.
        let npu_probe = probe_charge_control_from_dir(Path::new(FORBIDDEN_NPU_PREFIX));
        assert!(!npu_probe.supported);
        assert_eq!(npu_probe.current_threshold_pct, None);
        assert_eq!(npu_probe.supply_name, None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parallel_armada_profile_requests_are_isolated() {
        // Prime this thread to detect accidental sharing even before a worker
        // writes. Command construction does not execute busctl.
        let _ = cmd_set_profile(ArmadaPowerProfile::Performance);
        let both_written = std::sync::Barrier::new(2);
        let check = |profile| {
            let initial = last_requested_profile();
            let _ = cmd_set_profile(profile);
            both_written.wait();
            assert_eq!(initial, None);
            assert_eq!(last_requested_profile(), Some(profile));
        };

        std::thread::scope(|scope| {
            let eco = scope.spawn(|| check(ArmadaPowerProfile::Eco));
            let balanced = scope.spawn(|| check(ArmadaPowerProfile::Balanced));
            eco.join().unwrap();
            balanced.join().unwrap();
        });
        assert_eq!(last_requested_profile(), Some(ArmadaPowerProfile::Performance));
    }

    #[test]
    fn post_wake_armada_profile_drift_reasserts_and_rejects_npu_prefix() {
        let _ = cmd_set_profile(ArmadaPowerProfile::Balanced);
        assert_eq!(last_requested_profile(), Some(ArmadaPowerProfile::Balanced));

        // No drift -> no command emitted.
        assert_eq!(
            plan_post_wake_profile_reassert(
                Some(ArmadaPowerProfile::Balanced),
                Some(ArmadaPowerProfile::Balanced)
            ),
            Ok(None)
        );
        // No pre-sleep profile -> no command emitted.
        assert_eq!(
            plan_post_wake_profile_reassert(None, Some(ArmadaPowerProfile::Eco)),
            Ok(None)
        );
        // Drifted from Balanced -> Performance across s2idle -> re-assert Balanced.
        let cmd = plan_post_wake_profile_reassert(
            Some(ArmadaPowerProfile::Balanced),
            Some(ArmadaPowerProfile::Performance),
        )
        .expect("reassert plan must succeed")
        .expect("drifted profile must emit set-property command");
        assert_eq!(cmd.program, BUSCTL_PROGRAM);
        assert_eq!(cmd.args.last().map(String::as_str), Some("Balanced"));
        assert!(cmd.validate().is_ok());

        // Any command referencing /run/vela-npu/power/ is strictly rejected.
        let bad = ArgvCommand::new(
            BUSCTL_PROGRAM,
            vec!["--path=/run/vela-npu/power/limit".to_string()],
        );
        assert!(matches!(
            bad.validate(),
            Err(ArmadaPowerError::ForbiddenNpuWrite { .. })
        ));
    }
}

#[cfg(test)]
mod w16_charge_transaction_tests{
    use super::*;
    use std::cell::Cell;
    fn cap(g:u64,pct:u8)->ChargeCapability{ChargeCapability{generation:ChargeGeneration{supply:(1,g),attribute:(2,g),present_attribute:Some((3,g)),bus:"0123456789abcdef0123456789abcdef".into(),owner:":1.7".into()},threshold_pct:pct}}
    fn request()->ChargeRequest{ChargeRequest{ticket:9,before:cap(1,70),policy:ChargeLimitPolicy{enabled:true,threshold_pct:80}}}
    #[test]
    fn w52_charge_kernel_requires_stable_present_and_threshold_even_when_missing() {
        use ChargeKernelCandidate::{Absent, Present};
        let observed = ChargeKernelObservation {
            supply: (1, 2),
            present: Some(("1\n".into(), (1, 3))),
            threshold: Some(("80\n".into(), (1, 4))),
        };
        assert_eq!(confirmed_charge_kernel_candidate(&observed, &observed),
            Some(Present(Some(ChargeKernelSample { supply: (1, 2), attribute: (1, 4), present_attribute: Some((1, 3)), pct: 80 }))));

        let missing = ChargeKernelObservation { threshold: None, ..observed.clone() };
        assert_eq!(confirmed_charge_kernel_candidate(&missing, &missing), Some(Present(None)));
        let absent = ChargeKernelObservation {
            present: Some(("0\n".into(), (1, 3))), threshold: None, ..observed.clone()
        };
        assert_eq!(confirmed_charge_kernel_candidate(&absent, &absent), Some(Absent));

        for changed in [
            missing.clone(),
            absent.clone(),
            ChargeKernelObservation { supply: (1, 9), ..observed.clone() },
            ChargeKernelObservation { present: None, ..observed.clone() },
            ChargeKernelObservation { present: Some(("1\n".into(), (1, 8))), ..observed.clone() },
            ChargeKernelObservation { threshold: Some(("80\n".into(), (1, 8))), ..observed.clone() },
            ChargeKernelObservation { threshold: Some(("90\n".into(), (1, 4))), ..observed.clone() },
        ] {
            assert_eq!(confirmed_charge_kernel_candidate(&observed, &changed), None);
            assert_eq!(confirmed_charge_kernel_candidate(&changed, &observed), None);
        }
        assert_eq!(confirmed_charge_kernel_candidate(&missing, &absent), None);
        assert_eq!(confirmed_charge_kernel_candidate(&missing,
            &ChargeKernelObservation { supply: (1, 9), ..missing.clone() }), None);
        for invalid in [
            ChargeKernelObservation { threshold: Some(("0\n".into(), (1, 4))), ..observed.clone() },
            ChargeKernelObservation { threshold: Some(("101\n".into(), (1, 4))), ..observed.clone() },
            ChargeKernelObservation { present: Some(("unknown".into(), (1, 3))), ..observed.clone() },
        ] {
            assert_eq!(confirmed_charge_kernel_candidate(&invalid, &invalid), None);
        }
        // An existing kernel without a present attribute remains supported
        // by the same stable, uniquely selected threshold readback.
        let legacy = ChargeKernelObservation { present: None, ..observed.clone() };
        assert_eq!(confirmed_charge_kernel_candidate(&legacy, &legacy),
            Some(Present(Some(ChargeKernelSample {
                supply: (1, 2), attribute: (1, 4), present_attribute: None, pct: 80,
            }))));
    }

    #[test]
    fn w52_m24r_active_charge_readback_requires_same_pack_and_bracketed_source() {
        use super::super::hardware_info::BatteryStatus::*;
        let pack = ChargeKernelSample { supply: (1, 2), attribute: (1, 3),
            present_attribute: Some((1, 4)), pct: 80 };
        let read = |after: ChargeKernelProbe, first, last, a, b| {
            let mut probes = [(ChargeKernelProbe::Measured(pack.clone()), first), (after, last)].into_iter();
            let mut power = [a, b].into_iter();
            verified_active_charge(|| probes.next().unwrap(), || power.next().unwrap())
        };
        let same = || ChargeKernelProbe::Measured(pack.clone());
        assert_eq!(read(same(), NotCharging, NotCharging, Some(true), Some(true)),
            Some(ActiveChargeReadback { threshold_pct: 80, status: NotCharging, ac: Some(true) }));
        assert_eq!(read(same(), Full, Full, Some(false), Some(false)).unwrap().status, Full);
        assert_eq!(read(same(), Charging, Charging, Some(false), Some(false)).unwrap().status, Unknown);
        assert_eq!(read(same(), NotCharging, Charging, Some(true), Some(true)).unwrap().status, Unknown);
        assert_eq!(read(same(), NotCharging, NotCharging, None, Some(true)).unwrap().ac, None);
        assert_eq!(read(same(), Unknown, Unknown, None, None).unwrap().status, Unknown);
        assert!(read(same(), Charging, NotCharging, Some(true), Some(false)).is_none());
        assert!(read(ChargeKernelProbe::Measured(ChargeKernelSample { supply: (1, 9), ..pack.clone() }),
            NotCharging, NotCharging, Some(true), Some(true)).is_none());
        assert!(read(ChargeKernelProbe::Measured(ChargeKernelSample { present_attribute: Some((1, 9)), ..pack.clone() }),
            NotCharging, NotCharging, Some(true), Some(true)).is_none());
        assert!(read(ChargeKernelProbe::Unknown, NotCharging, Unknown, Some(true), Some(true)).is_none());
        assert!(read(ChargeKernelProbe::Unsupported, NotCharging, Unknown, Some(true), Some(true)).is_none());
    }

    #[test]
    fn w52_qam_charge_threshold_requires_repeated_unique_kernel_evidence() {
        let first = ChargeKernelSample {
            supply: (1, 2),
            attribute: (1, 4),
            present_attribute: Some((1, 3)),
            pct: 80,
        };
        let observe = |before, after| {
            let mut samples = [before, after].into_iter();
            verified_charge_threshold_pct(|| samples.next().expect("bounded read"))
        };
        assert_eq!(
            observe(ChargeKernelProbe::Measured(first.clone()), ChargeKernelProbe::Measured(first.clone())),
            Some(80)
        );
        for later in [
            ChargeKernelProbe::Unknown, // Includes more than one primary candidate.
            ChargeKernelProbe::Unsupported,
            ChargeKernelProbe::Measured(ChargeKernelSample { supply: (1, 5), ..first.clone() }),
            ChargeKernelProbe::Measured(ChargeKernelSample { attribute: (1, 5), ..first.clone() }),
            ChargeKernelProbe::Measured(ChargeKernelSample { present_attribute: None, ..first.clone() }),
            ChargeKernelProbe::Measured(ChargeKernelSample { present_attribute: Some((1, 5)), ..first.clone() }),
            ChargeKernelProbe::Measured(ChargeKernelSample { pct: 75, ..first.clone() }),
        ] {
            assert_eq!(observe(ChargeKernelProbe::Measured(first.clone()), later), None);
        }
        let mut calls = 0;
        assert_eq!(verified_charge_threshold_pct(|| {
            calls += 1;
            ChargeKernelProbe::Unknown
        }), None);
        assert_eq!(calls, 1, "no retry on missing unique evidence");
    }

    #[test]
    fn w45_charge_provider_failure_does_not_certify_removed_or_changed_battery() {
        let old = ChargeKernelSample { supply: (1, 2), attribute: (1, 3), present_attribute: Some((1, 7)), pct: 80 };
        assert_eq!(read_only_charge_if_still_observed(&old, ChargeKernelProbe::Measured(old.clone())), ChargeProbe::ReadOnly(80));
        for now in [
            ChargeKernelProbe::Unknown,
            ChargeKernelProbe::Unsupported,
            ChargeKernelProbe::Measured(ChargeKernelSample { supply: (1, 4), ..old.clone() }),
            ChargeKernelProbe::Measured(ChargeKernelSample { attribute: (1, 4), ..old.clone() }),
            ChargeKernelProbe::Measured(ChargeKernelSample { present_attribute: Some((1, 8)), ..old.clone() }),
            ChargeKernelProbe::Measured(ChargeKernelSample { pct: 85, ..old.clone() }),
        ] {
            assert_eq!(read_only_charge_if_still_observed(&old, now), ChargeProbe::Unknown);
        }
    }

    #[test]
    fn w52_guide_battery_status_requires_two_matching_pinned_reads() {
        use super::super::hardware_info::BatteryStatus::*;
        let status = |raw: &str, inode| (raw.to_owned(), (1, inode));
        for (raw, result) in [
            ("Charging", Charging), ("Full", Full), ("Not charging", NotCharging),
            ("Discharging", Discharging), ("thermal", Unknown),
        ] {
            let a = status(raw, 4);
            assert_eq!(stable_charge_status(Some(&a), Some(&a)), result);
            assert_eq!(stable_charge_status(Some(&a), Some(&status(raw, 5))), Unknown);
            assert_eq!(stable_charge_status(Some(&a), None), Unknown);
        }
        assert_eq!(stable_charge_status(Some(&status("Charging", 4)),
            Some(&status("Not charging", 4))), Unknown);
    }

    #[test]
    fn w52_guide_equal_limit_on_replaced_presence_holder_is_not_a_receipt() {
        let old = request();
        let mut replacement_before = cap(1, 70);
        replacement_before.generation.present_attribute = Some((3, 2));
        assert_eq!(run_charge_transaction(&old, || ChargeProbe::Writable(replacement_before.clone()),
            || true, |_, _| panic!("replacement is not the reviewed battery")), ChargeResult::Stale);
        let replacement_after = ChargeCapability { threshold_pct: 80, ..replacement_before };
        let mut observations = [ChargeProbe::Writable(old.before.clone()),
            ChargeProbe::Writable(replacement_after)].into_iter();
        assert_eq!(run_charge_transaction(&old, || observations.next().unwrap(),
            || true, |_, _| true), ChargeResult::Unconfirmed(None));
    }

    #[test]
    fn w16_charge_exact_ticket_and_different_readback(){
        for (post,accepted,result) in [
            (ChargeProbe::Writable(cap(1,80)),true,ChargeResult::Applied(80)),
            (ChargeProbe::Writable(cap(1,75)),true,ChargeResult::Unconfirmed(Some(75))),
            (ChargeProbe::Writable(cap(2,80)),true,ChargeResult::Unconfirmed(None)),
            (ChargeProbe::Writable(cap(1,80)),false,ChargeResult::Unconfirmed(Some(80))),
            (ChargeProbe::Unknown,true,ChargeResult::Unconfirmed(None)),
        ]{
            let mut samples=[ChargeProbe::Writable(cap(1,70)),post].into_iter();
            let writes=Cell::new(0);
            assert_eq!(run_charge_transaction(&request(),||samples.next().unwrap(),||true,|g,v|{assert_eq!(*g,cap(1,70).generation);assert_eq!(v,80);writes.set(writes.get()+1);accepted}),result);
            assert_eq!(writes.get(),1);
        }
    }
    #[test]
    fn w16_charge_device_replace_cancel_and_late_reply(){
        for pre in [ChargeProbe::Writable(cap(2,70)),ChargeProbe::Writable(cap(1,71)),ChargeProbe::Unknown]{
            assert_eq!(run_charge_transaction(&request(),||pre.clone(),||true,|_,_|panic!("stale write")),ChargeResult::Stale);
        }
        let current=Cell::new(true);
        assert_eq!(run_charge_transaction(&request(),||{current.set(false);ChargeProbe::Writable(cap(1,70))},||current.get(),|_,_|panic!("cancelled write")),ChargeResult::Stale);
        let n=Cell::new(0);
        assert_eq!(run_charge_transaction(&request(),||{n.set(n.get()+1);ChargeProbe::Writable(cap(1,if n.get()==1{70}else{80}))},||n.get()<2,|_,_|true),ChargeResult::Stale);
    }
    #[test]
    fn w16_charge_already_observed_and_serialized_guard_rejected(){
        let mut r=request();r.before=cap(1,100);r.policy.enabled=false;
        assert_eq!(run_charge_transaction(&r,||ChargeProbe::Writable(cap(1,100)),||true,|_,_|panic!("duplicate write")),ChargeResult::AlreadyObserved(100));
        assert!(advertises_charge_method(".SetMaxChargeLevel method i - -"));
        assert!(!advertises_charge_method(".SetMaxChargeLevel method s - -"));
        let cmd=charge_guarded_command(&r.before.generation,Some(0));assert!(cmd.to_std_command().is_ok());
        let forged:ArgvCommand=serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();assert!(forged.to_std_command().is_err());
        let mut wrong=cmd;wrong.args[3]=":1.99".into();assert!(wrong.to_std_command().is_err());
    }

    #[test]
    fn w53_m45e_charge_ticket_changes_during_final_settle_read() {
        use ChargeProbe::{Unknown, Writable};
        use ChargeResult::{Applied, Stale, Unconfirmed};

        let old = request(); // 70% -> 80%
        let next = ChargeRequest {
            ticket: old.ticket + 1,
            before: cap(1, 80),
            policy: ChargeLimitPolicy { enabled: true, threshold_pct: 85 },
        };
        let live = Cell::new(old.ticket);
        for delayed_pct in [80, 75] {
            live.set(old.ticket);
            let mut reads = [
                (old.ticket, old.before.clone()),
                (old.ticket, old.before.clone()),
                // The target changes while the final read is in flight, not
                // during its preceding wait. Neither success nor diagnostics
                // from this ticket may describe the new request.
                (next.ticket, cap(1, delayed_pct)),
            ].into_iter();
            let waits = Cell::new(0);
            let result = run_charge_transaction_with_readback_settle(
                &old,
                || { let (ticket, sample) = reads.next().unwrap(); live.set(ticket); Writable(sample) },
                || live.get() == old.ticket,
                |_, level| { assert_eq!(level, 80); true },
                1, || waits.set(waits.get() + 1),
            );
            assert_eq!((result, waits.get()), (Stale, 1));
            assert!(reads.next().is_none());
        }

        // The new ticket starts with the old 80% now visible on the device.
        // Its own fresh, same-device observation is the only proof of 85%.
        for (last, expected) in [
            (Writable(cap(1, 85)), Applied(85)),
            (Writable(cap(1, 80)), Unconfirmed(Some(80))),
            (Writable(cap(2, 85)), Unconfirmed(None)),
            (Unknown, Unconfirmed(None)),
        ] {
            let mut reads = [Writable(next.before.clone()), Writable(next.before.clone()), last].into_iter();
            let result = run_charge_transaction_with_readback_settle(
                &next, || reads.next().unwrap(), || live.get() == next.ticket,
                |generation, level| { assert_eq!(generation, &next.before.generation); assert_eq!(level, 85); true },
                1, || {},
            );
            assert_eq!(result, expected);
            assert!(reads.next().is_none());
        }
    }

    #[test]
    fn w52_m27u_charge_readback_settle_handles_delay_rejection_clamp_and_stale() {
        // 1. Accepted write with delayed kernel readback converges on 2nd settle read without replaying write.
        let mut samples = [
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(1, 80)),
        ].into_iter();
        let writes = Cell::new(0);
        let waits = Cell::new(0);
        assert_eq!(
            run_charge_transaction_with_readback_settle(
                &request(),
                || samples.next().unwrap(),
                || true,
                |_, _| { writes.set(writes.get() + 1); true },
                2,
                || waits.set(waits.get() + 1),
            ),
            ChargeResult::Applied(80)
        );
        assert_eq!((writes.get(), waits.get()), (1, 2));

        // 2. Vendor rejection (accepted == false) never sleeps or retries readback.
        let mut samples = [
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(1, 70)),
        ].into_iter();
        let waits = Cell::new(0);
        assert_eq!(
            run_charge_transaction_with_readback_settle(
                &request(),
                || samples.next().unwrap(),
                || true,
                |_, _| false,
                2,
                || waits.set(waits.get() + 1),
            ),
            ChargeResult::Unconfirmed(Some(70))
        );
        assert_eq!(waits.get(), 0);

        // 3. Vendor clamping (80 requested, firmware holds 75) exhausts bounded settle and reports observed 75%.
        let mut samples = [
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(1, 75)),
            ChargeProbe::Writable(cap(1, 75)),
            ChargeProbe::Writable(cap(1, 75)),
        ].into_iter();
        let writes = Cell::new(0);
        let waits = Cell::new(0);
        assert_eq!(
            run_charge_transaction_with_readback_settle(
                &request(),
                || samples.next().unwrap(),
                || true,
                |_, _| { writes.set(writes.get() + 1); true },
                2,
                || waits.set(waits.get() + 1),
            ),
            ChargeResult::Unconfirmed(Some(75))
        );
        assert_eq!((writes.get(), waits.get()), (1, 2));

        // 4. Suspend/unplug invalidation during settle stops immediately as Stale.
        let mut samples = [
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(1, 70)),
        ].into_iter();
        let live = Cell::new(true);
        assert_eq!(
            run_charge_transaction_with_readback_settle(
                &request(),
                || samples.next().unwrap(),
                || live.get(),
                |_, _| true,
                2,
                || live.set(false),
            ),
            ChargeResult::Stale
        );

        // 5. Device/daemon generation replacement during settle stops immediately as Unconfirmed(None).
        let mut samples = [
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(1, 70)),
            ChargeProbe::Writable(cap(2, 80)),
        ].into_iter();
        let waits = Cell::new(0);
        assert_eq!(
            run_charge_transaction_with_readback_settle(
                &request(),
                || samples.next().unwrap(),
                || true,
                |_, _| true,
                2,
                || waits.set(waits.get() + 1),
            ),
            ChargeResult::Unconfirmed(None)
        );
        assert_eq!(waits.get(), 1);
    }
}

#[cfg(test)]
mod m54g_battery_read_tests {
    use super::*;
    use super::super::{hardware_info::BatteryStatus, power::{HeaderBatteryDisplay, HeaderBatteryKind}};
    use std::cell::Cell;

    #[test]
    fn partial_status_and_limit_recovery_do_not_invent_a_capacity_or_charge_bolt() {
        let sample = |threshold: Option<&str>, phase: Option<&str>| {
            let frame = ChargeKernelObservation {
                supply: (1, 2), present: Some(("1\n".into(), (1, 3))),
                threshold: threshold.map(|s| (s.into(), (1, 4))),
            };
            let probe = match confirmed_charge_kernel_candidate(&frame, &frame) {
                Some(ChargeKernelCandidate::Present(Some(sample))) => ChargeKernelProbe::Measured(sample),
                _ => ChargeKernelProbe::Unknown,
            };
            let pinned_status = phase.map(|s| (s.into(), (1, 5)));
            (probe, stable_charge_status(pinned_status.as_ref(), pinned_status.as_ref()))
        };
        let read = |threshold, phases: [Option<&str>; 2], source: [Option<bool>; 2]| {
            let mut observations = phases.into_iter().map(|phase| sample(threshold, phase));
            let mut power = source.into_iter();
            verified_active_charge(|| observations.next().unwrap(), || power.next().unwrap())
        };
        assert!(read(None, [Some("Charging"); 2], [Some(true); 2]).is_none());
        assert!(read(Some("0"), [Some("Charging"); 2], [Some(true); 2]).is_none());
        assert!(read(Some("82"), [Some("Charging"); 2], [Some(true), Some(false)]).is_none());

        let missing_phase = read(Some("82"), [Some("Not charging"), None], [Some(true); 2]).unwrap();
        assert_eq!(missing_phase.status, BatteryStatus::Unknown);
        let header = HeaderBatteryDisplay::from_active_charge(None, false, false, missing_phase);
        assert_eq!((header.percent, header.charge_limit), (None, Some(82)));
        assert_eq!(header.kind, HeaderBatteryKind::External);
        assert!(!header.green());

        let uncertain_port = read(Some("82"), [Some(" Charging\n"); 2], [None, Some(true)]).unwrap();
        let header = HeaderBatteryDisplay::from_active_charge(Some(37), false, false, uncertain_port);
        assert_eq!((header.percent, header.charge_limit, header.power_source), (Some(37), Some(82), None));
        assert_eq!(header.kind, HeaderBatteryKind::Charging);
        assert!(!header.green(), "phase alone is not a verified charging source");

        let recovered = read(Some("82"), [Some("Not charging"); 2], [Some(true); 2]).unwrap();
        let header = HeaderBatteryDisplay::from_active_charge(Some(82), false, false, recovered);
        assert_eq!(header.kind, HeaderBatteryKind::Stopped);
        assert_eq!((header.percent, header.charge_limit), (Some(82), Some(82)));
        assert!(!header.green(), "a stop at the limit is not Full");
    }

    #[test]
    fn restarted_provider_cannot_confirm_the_same_limit_with_a_delayed_receipt() {
        let old = ChargeCapability::for_test(7, 70);
        let mut reopened = old.clone();
        reopened.generation.owner = ":1.8".into();
        let delayed = ChargeCapability { threshold_pct: 82, ..old };
        let confirmed = ChargeCapability { threshold_pct: 82, ..reopened.clone() };
        let run = |last| {
            let request = ChargeRequest {
                ticket: 21,
                before: reopened.clone(),
                policy: ChargeLimitPolicy { enabled: true, threshold_pct: 82 },
            };
            let mut steps = [
                ChargeProbe::Writable(reopened.clone()), ChargeProbe::Writable(reopened.clone()),
                ChargeProbe::Writable(last),
            ].into_iter();
            let sends = Cell::new(0);
            let settles = Cell::new(0);
            let result = run_charge_transaction_with_readback_settle(
                &request, || steps.next().expect("one synthetic observation per read"),
                || true, |generation, target| {
                    assert_eq!(generation, &reopened.generation);
                    assert_eq!(target, 82);
                    sends.set(sends.get() + 1);
                    true
                }, 1, || settles.set(settles.get() + 1),
            );
            assert_eq!((sends.get(), settles.get()), (1, 1));
            assert!(steps.next().is_none());
            result
        };
        assert_eq!(run(delayed.clone()), ChargeResult::Unconfirmed(None));
        assert_eq!(run(confirmed), ChargeResult::Applied(82));
        assert_eq!(run(delayed), ChargeResult::Unconfirmed(None));
    }
}
