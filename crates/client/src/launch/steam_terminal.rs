//! Evidence for one official Steam launch, independent of reaper/idle heuristics.
//! The caller proves the unique per-request reaper and game window. This module
//! proves their live ancestry and pins that exact game process before exit.

use std::{
    ffi::CStr,
    fs::{File, Metadata},
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::fs::MetadataExt,
};

type Identity = (u32, u64);
const MAX_LINEAGE: usize = 32;
const EXIT_MASK: u64 = libc::PIDFD_INFO_EXIT as u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Run {
    pub(super) app: u32,
    pub(super) launch: u64,
    pub(super) client: (u32, u64),
    pub(super) reaper: (u32, u64),
}

#[derive(Debug)]
pub(super) struct Pin {
    run: Run,
    fd: OwnedFd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Live {
    identity: Identity,
    parent: u32,
    uid: u32,
    dev: u64,
    ino: u64,
}

impl Pin {
    pub(super) fn bind(run: Run, game: (u32, u64)) -> Option<Self> {
        // SAFETY: These syscalls only read our process's user IDs.
        let uid = unsafe { libc::geteuid() };
        if unsafe { libc::getuid() } != uid {
            return None;
        }
        // Keep the first chain's proc directory FDs alive across pidfd_open and
        // the second walk. The stamps include their device/inode, in addition to
        // every PID, birth tick, parent and UID; reject reparenting and reuse.
        let before = lineage(run, game, uid, |pid| live_process(pid, uid))?;
        let pid = libc::pid_t::try_from(game.0).ok()?;
        // SAFETY: The PID and zero flags are scalars. A successful pidfd_open
        // returns a new owned descriptor for the process leader.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
        let raw = libc::c_int::try_from(raw).ok().filter(|fd| *fd >= 0)?;
        // SAFETY: raw was just returned by a successful pidfd_open.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let after = lineage(run, game, uid, |pid| live_process(pid, uid))?;
        if !same_chain(&before, &after) || exit_ready(&fd) != Some(false) {
            return None;
        }
        Some(Self { run, fd })
    }

    /// Reads evidence only from the original descriptor. One-shot *review*
    /// consumption belongs to the caller, not this idempotent kernel query.
    pub(super) fn finish(&self, run: Run) -> Option<bool> {
        finish_with(
            self.run,
            run,
            || exit_ready(&self.fd) == Some(true),
            || read_exit_info(&self.fd),
        )
    }
}

fn valid_identity((pid, birth): Identity) -> bool {
    pid > 1 && libc::pid_t::try_from(pid).is_ok() && birth > 0
}

fn lineage<T>(
    run: Run,
    game: Identity,
    uid: u32,
    mut read: impl FnMut(u32) -> Option<(Live, T)>,
) -> Option<Vec<(Live, T)>> {
    if run.app == 0
        || run.launch == 0
        || ![game, run.reaper, run.client]
            .into_iter()
            .all(valid_identity)
        || game.0 == run.reaper.0
        || game.0 == run.client.0
        || run.reaper.0 == run.client.0
    {
        return None;
    }

    let mut chain: Vec<(Live, T)> = Vec::with_capacity(8);
    let mut pid = game.0;
    let mut saw_reaper = false;
    for depth in 0..MAX_LINEAGE {
        if pid <= 1 || chain.iter().any(|(p, _)| p.identity.0 == pid) {
            return None;
        }
        let (node, anchor) = read(pid)?;
        if node.identity.0 != pid || !valid_identity(node.identity) || node.uid != uid {
            return None;
        }
        if depth == 0 && node.identity != game {
            return None;
        }
        if chain
            .last()
            .is_some_and(|(child, _)| node.identity.1 > child.identity.1)
        {
            return None;
        }
        if pid == run.reaper.0 {
            if node.identity != run.reaper {
                return None;
            }
            saw_reaper = true;
        }
        chain.push((node, anchor));
        if pid == run.client.0 {
            return (saw_reaper && node.identity == run.client).then_some(chain);
        }
        pid = node.parent;
    }
    None
}

fn same_chain<A, B>(first: &[(Live, A)], second: &[(Live, B)]) -> bool {
    first
        .iter()
        .map(|(p, _)| p)
        .eq(second.iter().map(|(p, _)| p))
}

fn live_process(pid: u32, uid: u32) -> Option<(Live, File)> {
    let dir = File::open(format!("/proc/{pid}")).ok()?;
    let m = dir.metadata().ok()?;
    if !m.is_dir() || m.uid() != uid {
        return None;
    }
    let (parent, birth) = stat_identity(&proc_prefix(&dir, c"stat", 4096)?, pid)?;
    // Restrict all UID fields to the current user (including setuid cases).
    if !all_uids_match(&proc_prefix(&dir, c"status", 1024)?, uid)
        || !same_owner_directory(&m, &dir.metadata().ok()?, uid)
    {
        return None;
    }
    Some((
        Live {
            identity: (pid, birth),
            parent,
            uid,
            dev: m.dev(),
            ino: m.ino(),
        },
        dir,
    ))
}

fn same_owner_directory(before: &Metadata, after: &Metadata, uid: u32) -> bool {
    after.is_dir()
        && after.uid() == uid
        && before.dev() == after.dev()
        && before.ino() == after.ino()
}

fn proc_prefix(dir: &File, name: &CStr, cap: u64) -> Option<Vec<u8>> {
    // SAFETY: dir is an owned open proc directory (borrowed for the call), name
    // is terminated, and no create flags require an extra mode argument.
    let raw = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if raw < 0 {
        return None;
    }
    // SAFETY: successful openat returned a fresh, owned fd.
    let file = unsafe { File::from_raw_fd(raw) };
    let mut prefix = Vec::new();
    file.take(cap).read_to_end(&mut prefix).ok()?;
    Some(prefix)
}

fn stat_identity(raw: &[u8], pid: u32) -> Option<(u32, u64)> {
    // comm can contain spaces, newlines, ')' and non-UTF-8. Ignore it;
    // only the kernel-supplied numeric prefix and fields after the last ')' matter.
    let open = raw.iter().position(|b| *b == b'(')?;
    let close = raw.iter().rposition(|b| *b == b')').filter(|i| *i > open)?;
    let prefix = std::str::from_utf8(raw[..open].strip_suffix(b" ")?).ok()?;
    if prefix.parse::<u32>().ok()? != pid {
        return None;
    }
    let tail = std::str::from_utf8(raw.get(close + 1..)?.strip_prefix(b" ")?).ok()?;
    let mut fields = tail.split_ascii_whitespace();
    if !matches!(
        fields.next()?,
        "R" | "S" | "D" | "T" | "t" | "I" | "W" | "K" | "P"
    ) {
        return None;
    }
    let parent = fields.next()?.parse::<u32>().ok()?;
    let birth = fields.nth(17)?.parse::<u64>().ok()?;
    (birth > 0).then_some((parent, birth))
}

fn all_uids_match(raw: &[u8], uid: u32) -> bool {
    let Some(ids) = raw.split_inclusive(|b| *b == b'\n').find_map(|line| {
        let line = line.strip_suffix(b"\n")?.strip_prefix(b"Uid:")?;
        std::str::from_utf8(line).ok()
    }) else {
        return false;
    };
    let mut fields = ids.split_ascii_whitespace();
    (0..4).all(|_| fields.next().and_then(|v| v.parse::<u32>().ok()) == Some(uid))
        && fields.next().is_none()
}

fn exit_ready(fd: &OwnedFd) -> Option<bool> {
    let mut event = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: event is valid for one pollfd, with an immediate timeout.
    let observed = unsafe { libc::poll(&mut event, 1, 0) };
    match observed {
        0 if event.revents == 0 => Some(false),
        1 if event.revents & (libc::POLLERR | libc::POLLNVAL) == 0
            && event.revents & libc::POLLIN != 0 =>
        {
            Some(true)
        }
        _ => None,
    }
}

fn read_exit_info(fd: &OwnedFd) -> Option<(u64, i32)> {
    // SAFETY: libc's UAPI pidfd_info is exclusively integer fields. Zeroing
    // reserves all fields and we explicitly request EXIT on the held fd.
    let mut info: libc::pidfd_info = unsafe { std::mem::zeroed() };
    info.mask = EXIT_MASK;
    // A kernel-success reply must supply a decodable output, never our default.
    info.exit_code = i32::MIN;
    // SAFETY: ioctl uses libc's typed request for this exact writable UAPI
    // object. fd remains owned by Pin; this does not open or signal a process.
    let rc = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            libc::PIDFD_GET_INFO,
            std::ptr::addr_of_mut!(info),
        )
    };
    (rc == 0).then_some((info.mask, info.exit_code))
}

fn finish_with(
    original: Run,
    current: Run,
    ready: impl FnOnce() -> bool,
    read: impl FnOnce() -> Option<(u64, i32)>,
) -> Option<bool> {
    if original != current || !ready() {
        return None;
    }
    let (mask, status) = read()?;
    if mask & EXIT_MASK == 0 || !(0..=0xffff).contains(&status) {
        return None;
    }
    // Linux wait status: a normal exit has only an exit code in the high byte;
    // a signal termination may add a core bit. Stop/continue and malformed
    // statuses are not terminal proof. PID/CREDS may be absent after reaping.
    if status & 0xff == 0 && libc::WIFEXITED(status) {
        Some(libc::WEXITSTATUS(status) == 0)
    } else if status <= 0xff
        && libc::WIFSIGNALED(status)
        && (1..=64).contains(&libc::WTERMSIG(status))
    {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: Run = Run {
        app: 42,
        launch: 9,
        client: (20, 100),
        reaper: (23, 120),
    };
    const GAME: Identity = (27, 140);
    const UID: u32 = 1000;

    fn row(pid: u32, parent: u32, birth: u64) -> Live {
        Live {
            identity: (pid, birth),
            parent,
            uid: UID,
            dev: 1,
            ino: u64::from(pid) + 400,
        }
    }

    fn tree() -> [Live; 5] {
        [
            row(27, 25, 140),
            row(25, 23, 130),
            row(23, 22, 120),
            row(22, 20, 100), // equal birth ticks are valid for genuine ancestry
            row(20, 2, 100),
        ]
    }

    fn walk(run: Run, game: Identity, rows: &[Live]) -> Option<Vec<(Live, ())>> {
        lineage(run, game, UID, |pid| {
            rows.iter()
                .find(|r| r.identity.0 == pid)
                .copied()
                .map(|r| (r, ()))
        })
    }

    #[test]
    fn w21_pidfd_walk_requires_same_uid_birth_and_ordered_lineage() {
        let original = tree();
        let trusted = walk(RUN, GAME, &original).unwrap();
        assert_eq!(
            trusted
                .iter()
                .map(|(p, _)| p.identity.0)
                .collect::<Vec<_>>(),
            [27, 25, 23, 22, 20],
        );
        for (idx, changed) in [
            (0, row(27, 25, 141)), // reused game PID
            (1, row(25, 20, 130)), // unrelated to reaper
            (1, row(25, 27, 130)), // cyclic/malformed relation
            (1, row(25, 23, 141)), // parent newer than child
            (2, row(23, 22, 121)), // reused reaper PID
            (
                3,
                Live {
                    uid: UID + 1,
                    ..original[3]
                },
            ),
            (4, row(20, 2, 101)), // replaced client
        ] {
            let mut altered = original;
            altered[idx] = changed;
            assert!(walk(RUN, GAME, &altered).is_none(), "{altered:?}");
        }
        assert!(walk(RUN, GAME, &original[..4]).is_none());
        assert!(walk(Run { launch: 0, ..RUN }, GAME, &original).is_none());
        assert!(
            walk(
                Run {
                    client: RUN.reaper,
                    ..RUN
                },
                GAME,
                &original
            )
            .is_none()
        );
    }

    #[test]
    fn w21_pidfd_bracket_rejects_reuse_even_with_equal_tick() {
        let old = tree();
        let first = walk(RUN, GAME, &old).unwrap();
        assert!(same_chain(&first, &walk(RUN, GAME, &old).unwrap()));
        let mut reused = old;
        reused[1].ino += 1; // same PID, same jiffy, different proc directory
        assert!(!same_chain(&first, &walk(RUN, GAME, &reused).unwrap()));
        let mut reparented = old;
        reparented[0].parent = RUN.reaper.0;
        assert!(!same_chain(&first, &walk(RUN, GAME, &reparented).unwrap()));
    }

    #[test]
    fn w21_pidfd_stat_and_uid_parse_only_complete_kernel_fields() {
        let mut stat = b"27 (weird name )\n\xff) S 25 ".to_vec();
        stat.extend_from_slice(format!("{}140 0\n", "0 ".repeat(17)).as_bytes());
        assert_eq!(stat_identity(&stat, 27), Some((25, 140)));
        assert_eq!(stat_identity(&stat, 28), None);
        assert_eq!(stat_identity(b"27 (game) Z 25 0 0 0\n", 27), None);
        assert_eq!(stat_identity(b"27 (game) S 25 0\n", 27), None);
        assert!(all_uids_match(
            b"Name:\tgame\nUid:\t1000 1000 1000 1000\n",
            UID
        ));
        assert!(!all_uids_match(b"Uid:\t1000 1000 1000 1001\n", UID));
        assert!(!all_uids_match(b"Uid:\t1000 1000 1000 1000", UID));
    }

    #[test]
    fn w21_pidfd_terminal_only_from_explicit_exit_wait_status() {
        let read = |reply| finish_with(RUN, RUN, || true, || reply);
        assert_eq!(read(Some((EXIT_MASK, 0))), Some(true));
        assert_eq!(read(Some((EXIT_MASK | 4, 37 << 8))), Some(false));
        assert_eq!(read(Some((EXIT_MASK, 9 | 0x80))), Some(false));
        assert_eq!(read(Some((4, 0))), None); // default zero without EXIT
        assert_eq!(read(None), None); // ioctl failure
        for raw in [-1, 0x80, 0x7f, 0xffff, 0x1_0000] {
            assert_eq!(read(Some((EXIT_MASK, raw))), None);
        }
    }

    #[test]
    fn w21_pidfd_finish_keeps_the_original_ticket_and_repeat_read() {
        assert_eq!(
            finish_with(
                RUN,
                Run {
                    launch: RUN.launch + 1,
                    ..RUN
                },
                || panic!("wrong run"),
                || None
            ),
            None,
        );
        // A rapidly reused PID is not the original process instance.
        assert_eq!(
            finish_with(RUN, Run { reaper: (RUN.reaper.0, RUN.reaper.1 + 1), ..RUN },
                || panic!("recycled process"), || panic!("stale read")),
            None,
        );
        assert_eq!(
            finish_with(RUN, RUN, || false, || panic!("not exited")),
            None,
        );
        for _ in 0..2 {
            assert_eq!(
                finish_with(RUN, RUN, || true, || Some((EXIT_MASK, 0))),
                Some(true)
            );
        }
    }
}
