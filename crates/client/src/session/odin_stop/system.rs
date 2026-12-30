//! The only signal backend. Accept a directory pinned while our own Child
//! was unreaped and a member. Neither a scope name nor a PID authorizes stop.
use super::super::odin_tracking::owned_path;
use super::{ForceOwned, ForcePeer, Owned};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::Child,
};

pub(in super::super) struct Scope {
    app: u32,
    user: u32,
    sway: u32,
    name: String,
    path: PathBuf,
    directory: File,
    id: (u64, u64),
    force_peer: Option<ForcePeer<OwnedFd>>,
}

impl Scope {
    pub(in super::super) fn capture(child: &Child, app: u32, sway: i32) -> Option<Self> {
        // SAFETY: geteuid has no arguments.
        let user = unsafe { libc::geteuid() };
        let name = format!("app-aurora-game{app}-{}.scope", std::process::id());
        let raw = fs::read_to_string(format!("/proc/{}/cgroup", child.id())).ok()?;
        let path = Path::new("/sys/fs/cgroup").join(owned_path(&raw, &name)?);
        let expected = PathBuf::from(format!("/sys/fs/cgroup/user.slice/user-{user}.slice/user@{user}.service/app.slice")).join(&name);
        if path != expected {
            return None;
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
            .ok()?;
        let meta = directory.metadata().ok()?;
        let id = (meta.dev(), meta.ino());
        let scope = Self {
            app,
            user,
            sway: u32::try_from(sway).ok()?,
            name,
            path,
            directory,
            id,
            force_peer: None,
        };
        scope.birth(child.id()).ok()?;
        scope.members().ok()?.contains(&child.id()).then_some(scope)
    }

    pub(in super::super) fn clear_force_peer(&mut self) {
        self.force_peer = None;
    }

    // Only the accepted, unique, direct game-window observation can pass
    // its already opened FD here. Do not retain the launcher or pin anew.
    pub(in super::super) fn bind_force_peer(&mut self, pid: u32, birth: u64, handle: OwnedFd) {
        self.force_peer = ForcePeer::from_original(self, pid, birth, handle);
    }

    pub(in super::super) fn matches(&self, path: &Path, id: Option<(u64, u64)>) -> bool {
        self.path == path && Some(self.id) == id && self.current()
    }

    fn current(&self) -> bool {
        // SAFETY: geteuid has no arguments.
        let user = unsafe { libc::geteuid() };
        self.user == user
            && self
                .path
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir() && self.id == (m.dev(), m.ino()))
    }

    fn read(&self, name: &std::ffi::CStr) -> Result<String, ()> {
        if !self.current() {
            return Err(());
        }
        // SAFETY: the directory FD is held, and the only names are literal
        // cgroup files. Each successful openat transfers one new FD.
        let raw = unsafe {
            libc::openat(
                self.directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if raw < 0 {
            return Err(());
        }
        // SAFETY: the returned FD is fresh and nonnegative.
        let file = unsafe { File::from_raw_fd(raw) };
        let mut text = String::new();
        file.take(8193).read_to_string(&mut text).map_err(|_| ())?;
        (text.len() <= 8192).then_some(text).ok_or(())
    }
}

impl Owned for Scope {
    type Process = OwnedFd;
    fn app(&self) -> u32 {
        self.app
    }

    fn members(&self) -> Result<BTreeSet<u32>, ()> {
        super::members(&self.read(c"cgroup.stat")?, &self.read(c"cgroup.procs")?)
    }

    fn birth(&self, pid: u32) -> Result<u64, ()> {
        if pid <= 1 || pid > i32::MAX as u32 || pid == std::process::id() || pid == self.sway || !self.current() {
            return Err(());
        }
        let proc = PathBuf::from(format!("/proc/{pid}"));
        if proc.metadata().map_err(|_| ())?.uid() != self.user {
            return Err(());
        }
        let raw = fs::read_to_string(proc.join("cgroup")).map_err(|_| ())?;
        let group = owned_path(&raw, &self.name).ok_or(())?;
        if Path::new("/sys/fs/cgroup").join(group) != self.path {
            return Err(());
        }
        let stat = fs::read_to_string(proc.join("stat")).map_err(|_| ())?;
        super::start_ticks(&stat)
    }

    fn pin(&self, pid: u32) -> Result<Self::Process, ()> {
        // SAFETY: pidfd_open takes a validated PID and zero flags.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) };
        if raw < 0 {
            return Err(());
        }
        // SAFETY: the syscall succeeded and returned a fresh descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw as i32) })
    }

    #[cfg(not(test))]
    fn terminate(&self, process: &Self::Process) -> Result<(), ()> {
        // SAFETY: owned process descriptor, fixed graceful signal, no payload.
        // A PID reused after validation cannot retarget the descriptor.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                process.as_raw_fd(),
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        (result == 0).then_some(()).ok_or(())
    }

    #[cfg(test)]
    fn terminate(&self, _: &Self::Process) -> Result<(), ()> {
        Err(())
    }
}

impl ForceOwned for Scope {
    fn force_peer(&self) -> Option<&ForcePeer<OwnedFd>> {
        self.force_peer.as_ref()
    }

    #[cfg(not(test))]
    fn force_one(&self, process: &OwnedFd) -> Result<(), ()> {
        // Only the original accepted game peer. No fallback signal by PID,
        // no scope/launcher/group cleanup, no new privileges.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal, process.as_raw_fd(), libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(), 0u32,
            )
        };
        (result == 0).then_some(()).ok_or(())
    }

    #[cfg(test)]
    fn force_one(&self, _: &OwnedFd) -> Result<(), ()> {
        Err(())
    }
}
