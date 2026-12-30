use super::{Checked, DENY, DEPOT, GID, Link, decode, installed, require, validate_graph};
use crate::download::{InstallRequest, odin};
use rustix::fs::{openat2, symlinkat, readlinkat, Mode, OFlags, ResolveFlags, CWD};
use std::{collections::{BTreeMap, HashSet}, fs::File, io::{self, Read},
    os::unix::fs::MetadataExt, path::Path};

const ACF: &str = "appmanifest_3029110.acf";
const CACHE: &str = "depotcache/3029111_5651209366699977846.manifest";
const ROOT: &str = "common/Lepton/images/rootfs";
type Id = (u64, u64);
type Stamp = (Id, u64, i64, i64);
fn uid() -> u32 { unsafe { libc::geteuid() } }

fn stamp(f: &File) -> Checked<Stamp> {
    let m = f.metadata().map_err(|_| DENY)?;
    require(m.uid() == uid())?;
    Ok(((m.dev(), m.ino()), m.len(), m.ctime(), m.ctime_nsec()))
}

fn root(path: &Path) -> Checked<File> {
    require(path.is_absolute() && !path.components().any(|c| matches!(c, std::path::Component::ParentDir)))?;
    let file = openat2(CWD, path, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(), ResolveFlags::NO_SYMLINKS).map_err(|_| DENY)?;
    Ok(File::from(file))
}

// O_PATH pins the final entry itself. Never open a FIFO or device to classify it.
fn lookup(dir: &File, path: &str) -> io::Result<File> {
    Ok(openat2(dir, path, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(), ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV)?.into())
}

fn directory(dir: &File, path: &str) -> Checked<File> {
    let child = lookup(dir, path).map_err(|_| DENY)?;
    let m = child.metadata().map_err(|_| DENY)?;
    require(m.is_dir() && m.uid() == uid() && m.mode() & 0o002 == 0)?;
    Ok(child)
}

fn source(dir: &File, path: &str) -> Checked<(File, Stamp, Vec<u8>)> {
    use std::os::fd::AsRawFd;
    let pin = lookup(dir, path).map_err(|_| DENY)?;
    let id = stamp(&pin)?;
    require(pin.metadata().map_err(|_| DENY)?.is_file() && id.1 > 0 && id.1 <= 1024 * 1024)?;
    let file = File::open(format!("/proc/self/fd/{}", pin.as_raw_fd())).map_err(|_| DENY)?;
    let mut bytes = Vec::new();
    (&file).take(id.1 + 1).read_to_end(&mut bytes).map_err(|_| DENY)?;
    require(bytes.len() as u64 == id.1 && stamp(&file)? == id)?;
    Ok((pin, id, bytes))
}

fn existing(parent: &File, name: &str, expected: &str) -> Checked<Option<Stamp>> {
    let leaf = match lookup(parent, name) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(DENY.into()),
    };
    require(leaf.metadata().map_err(|_| DENY)?.is_symlink())?;
    let actual = readlinkat(&leaf, "", Vec::new()).map_err(|_| DENY)?;
    require(actual.as_bytes() == expected.as_bytes())?;
    stamp(&leaf).map(Some)
}

fn endpoint(root: &File, target: &str) -> Checked<Option<Id>> {
    match lookup(root, target) {
        Ok(f) => {
            let m = f.metadata().map_err(|_| DENY)?;
            require(m.is_file() || m.is_dir())?;
            Ok(Some((m.dev(), m.ino())))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(DENY.into()),
    }
}

struct Tree<'a> {
    apps: &'a File,
    dirs: BTreeMap<String, File>,
}

impl<'a> Tree<'a> {
    fn new(apps: &'a File, items: &[Link]) -> Checked<Self> {
        let mut dirs = BTreeMap::new();
        for l in items {
            let full = format!("{ROOT}/{}", l.name);
            for (n, _) in full.match_indices('/') {
                let rel = &full[..n];
                if !dirs.contains_key(rel) {
                    dirs.insert(rel.to_owned(), directory(apps, rel)?);
                }
            }
        }
        Ok(Self { apps, dirs })
    }

    fn reject_aliases(&self, items: &[Link]) -> Checked<()> {
        use std::os::fd::AsRawFd;
        let mut expected = BTreeMap::<String, BTreeMap<String, &str>>::new();
        for l in items {
            let (path, name) = l.name.rsplit_once('/').unwrap_or(("", &l.name));
            let parent = if path.is_empty() { ROOT.to_owned() } else { format!("{ROOT}/{path}") };
            expected.entry(parent).or_default().insert(name.to_lowercase(), name);
        }
        for (path, names) in expected {
            let dir = self.dirs.get(&path).ok_or(DENY)?;
            for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd())).map_err(|_| DENY)? {
                let name = entry.map_err(|_| DENY)?.file_name().into_string().map_err(|_| DENY)?;
                if let Some(expected) = names.get(&name.to_lowercase()) { require(name == *expected)?; }
            }
        }
        Ok(())
    }

    fn parent(&self, l: &Link) -> Checked<&File> {
        let full = format!("{ROOT}/{}", l.name);
        let mut dir = self.apps;
        let mut start = 0;
        for (n, _) in full.match_indices('/') {
            let pin = self.dirs.get(&full[..n]).ok_or(DENY)?;
            let current = directory(dir, &full[start..n])?;
            require(stamp(&current)?.0 == stamp(pin)?.0)?;
            dir = pin;
            start = n+1;
        }
        Ok(dir)
    }
}

#[derive(Debug)]
struct LinkFailure {
    detail: String,
    // Preserve a witnessed capacity/interruption reason for the ordinary
    // download worker, without treating an identity refusal as retryable I/O.
    io: Option<io::Error>,
}

impl From<String> for LinkFailure {
    fn from(detail: String) -> Self {
        Self { detail, io: None }
    }
}

impl From<&str> for LinkFailure {
    fn from(detail: &str) -> Self {
        detail.to_owned().into()
    }
}

impl LinkFailure {
    fn creation(errno: i32) -> Self {
        let error = io::Error::from_raw_os_error(errno);
        let detail = match errno {
            libc::ENOSPC | libc::EDQUOT =>
                "Lepton link creation stopped because the target library is full or over quota. Free capacity and check again.".into(),
            libc::EINTR =>
                "Lepton link creation was interrupted. Check the current version again before retrying.".into(),
            _ => return format!("Lepton link creation refused ({error})").into(),
        };
        Self { detail, io: Some(error) }
    }

    fn into_install_error(self) -> depot::Error {
        match self.io {
            Some(error) => depot::Error::Io(error),
            None => depot::Error::Format(self.detail),
        }
    }
}

// Authorized, quiescent user library. The same exclusive writer lock as install
// stays held throughout. Recheck the named anchors around every no-replace
// operation. Never unlink, replace, chmod, or try to roll back on failure.
fn execute(apps: &File, items: &[Link], apply: bool, check: impl Fn() -> Checked<()>) -> Result<(usize,usize,usize), LinkFailure> {
    check()?;
    let tree = Tree::new(apps, items)?;
    let root = tree.dirs.get(ROOT).ok_or(DENY)?;
    tree.reject_aliases(items)?;
    let mut plan = Vec::new();
    for l in items {
        let leaf = l.name.rsplit('/').next().ok_or(DENY)?;
        let parent = tree.parent(l)?;
        let status = existing(parent, leaf, &l.value)?;
        let target = endpoint(root, &l.target)?;
        // A pinned image file may never disappear. Only endpoints absent
        // from this exact image can be supplied later by Android mounts.
        require(target.is_some() || l.projected)?;
        plan.push((l, leaf, status, target));
    }
    require(plan.iter().filter(|p| p.3.is_none()).count() <= 25)?;
    let present = plan.iter().filter(|p| p.2.is_some()).count();
    check()?;
    let mut created = 0;
    let result = (|| -> Result<(), LinkFailure> {
        for (l, leaf, status, target) in &mut plan {
            check()?;
            let parent = tree.parent(l)?;
            require(existing(parent, leaf, &l.value)? == *status && endpoint(root, &l.target)? == *target)?;
            if apply && status.is_none() {
                symlinkat(l.value.as_str(), parent, *leaf)
                    .map_err(|e| LinkFailure::creation(e.raw_os_error()))?;
                created += 1;
                check()?;
                *status = existing(tree.parent(l)?, leaf, &l.value)?;
                require(status.is_some())?;
            }
        }
        for (l, leaf, status, target) in &plan {
            require(existing(tree.parent(l)?, leaf, &l.value)? == *status && endpoint(root, &l.target)? == *target)?;
        }
        tree.reject_aliases(items)?;
        check()?;
        Ok(())
    })();
    result.map_err(|mut error| {
        error.detail = format!("{} Created {created} of {} missing links before stopping; not a readiness result.",
            error.detail, items.len()-present);
        error
    })?;
    Ok((present, created, items.len()-present-created))
}

fn same_apps(library: &Path, locked: &File) -> Checked<()> {
    let live = directory(&root(library)?, "steamapps")?;
    require(stamp(&live)?.0 == stamp(locked)?.0)
}

/// Counts are (already valid, created by this call, still missing).
/// The separate, explicitly confirmed recovery command is the only caller.
/// Never invoked by Verify, startup, or a background discovery scan.
pub fn repair_lepton_rootfs(steam_root: &Path, library: &Path, apply: bool) -> Checked<(usize,usize,usize)> {
    require(uid() != 0 && uid() == unsafe { libc::getuid() })?;
    let (id, _) = local::odin_storage::preview(library, None).map_err(|_| DENY)?;
    let apps = odin::reserve_library(&id).map_err(|_| "Lepton library lock unavailable")?;
    same_apps(library, &apps)?;
    let steam = root(steam_root)?;
    let (acf, acf_id, bytes) = source(&apps, ACF)?;
    installed(&bytes)?;
    let (manifest, manifest_id, raw) = source(&steam, CACHE)?;
    let items = decode(&raw)?;
    execute(&apps, &items, apply, || {
        same_apps(library, &apps)?;
        require(stamp(&acf)? == acf_id && stamp(&manifest)? == manifest_id
            && stamp(&lookup(&apps, ACF).map_err(|_| DENY)?)? == acf_id
            && stamp(&lookup(&root(steam_root)?, CACHE).map_err(|_| DENY)?)? == manifest_id)
    }).map_err(|error| error.detail)
}


fn cache_evidence(cache: &File, expected: &[u8]) -> Checked<()> {
    let name = CACHE.strip_prefix("depotcache/").ok_or(DENY)?;
    let (pin, id, raw) = source(cache, name)?;
    require(pin.metadata().map_err(|_| DENY)?.nlink() == 1 && raw.as_slice() == expected
        && stamp(&lookup(cache, name).map_err(|_| DENY)?)? == id)
}

/// The reviewed manifest is required evidence, not an optional cache, for
/// this specific Lepton install. Run only after real link finalization under
/// the same library writer; never repair an arbitrary or newer manifest here.
pub(in crate::download) fn prepare_install_evidence(
    req: &InstallRequest, manifests: &[depot::Manifest],
) -> depot::Result<Option<(u32, u64)>> {
    if !super::reviewed_install(req.app_id, manifests.iter().map(|m| (m.depot, m.gid))) {
        return Ok(None);
    }
    let checked = || -> Checked<&depot::Manifest> {
        require(uid() != 0 && uid() == unsafe { libc::getuid() })?;
        require(manifests.iter().filter(|m| m.depot == DEPOT).count() == 1)?;
        manifests.iter().find(|m| m.depot == DEPOT && m.gid == GID).ok_or_else(|| DENY.into())
    };
    let manifest = checked().map_err(depot::Error::Format)?;
    let expected = manifest.to_bytes();
    decode(&expected).map_err(depot::Error::Format)?;
    // The cache directory is pinned by the checked root helper. Reuse the
    // exact same safe file reader as repair, and compare the named anchor.
    odin::cache_required_manifest(req, manifest, |cache| {
        cache_evidence(cache, &expected).map_err(depot::Error::Format)
    })?;
    Ok(Some((DEPOT, GID)))
}

/// Extract only the reviewed links from the regular-file planner. Keep the
/// full manifest for the depotcache, .acf and resume fingerprint.
pub(in crate::download) fn install_plan(
    req: &InstallRequest, folder: &str, writer: &std::sync::Arc<File>, jobs: &mut [depot::DepotJob],
    retained: Option<&HashSet<String>>,
) -> Checked<Option<depot::install::RecordedFinish>> {
    if !super::reviewed_install(req.app_id, jobs.iter().map(|j| (j.depot, j.manifest.gid))) {
        return Ok(None);
    }
    require(folder == "Lepton" && uid() != 0 && uid() == unsafe { libc::getuid() })?;
    require(jobs.iter().filter(|j| j.depot == DEPOT).count() == 1)?;
    let primary = jobs.iter().find(|j| j.depot == DEPOT).ok_or(DENY)?;
    let links = decode(&primary.manifest.to_bytes())?;
    let other = jobs.iter().filter(|j| j.depot != DEPOT)
        .flat_map(|j| j.manifest.files.iter().map(|f| &f.name));
    validate_graph(&links, other.chain(retained.ok_or(DENY)?.iter()))?;
    // A previous mapping cannot be used for ordinary file reuse or removal
    // at a destination reserved by this pin.
    let reserved: HashSet<_> = links.iter().map(|l| format!("{}{}", super::PREFIX, l.name).to_lowercase()).collect();
    for job in jobs {
        if job.depot == DEPOT {
            job.manifest.files.retain(|f| f.link.is_none());
        }
        if let Some(old) = &mut job.old {
            old.files.retain(|f| !reserved.contains(&f.name.to_lowercase()));
        }
    }
    let active = req.clone();
    let apps = writer.clone();
    Ok(Some(Box::new(move || {
        let run = || -> Result<(), LinkFailure> {
            let placement = odin::open(&active).map_err(|_| DENY)?;
            let game = placement.game.ok_or(DENY)?;
            let root = active.library.canonicalize().map_err(|_| DENY)?;
            execute(&apps, &links, true, || {
                same_apps(&root, &apps)?;
                require(stamp(&game)?.0 == stamp(&directory(&apps, "common/Lepton")?)?.0)
            })?;
            Ok(())
        };
        run().map_err(LinkFailure::into_install_error)
    })))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_m28w_cache_evidence_requires_exact_bytes_and_nonaliased_named_entry() {
        // No real depot or manifest; exercise the native production readback
        // against a fresh synthetic directory and bytes only.
        let temp = tempfile::tempdir().unwrap();
        let cache = root(&temp.path().canonicalize().unwrap()).unwrap();
        let path = temp.path().join(CACHE.strip_prefix("depotcache/").unwrap());
        let expected = b"synthetic reviewed manifest bytes";
        assert!(cache_evidence(&cache, expected).is_err());
        fs::write(&path, b"wrong").unwrap();
        assert!(cache_evidence(&cache, expected).is_err());
        fs::write(&path, expected).unwrap();
        assert!(cache_evidence(&cache, expected).is_ok());
        fs::hard_link(&path, temp.path().join("alias")).unwrap();
        assert!(cache_evidence(&cache, expected).is_err());
        let alternate = tempfile::tempdir().unwrap();
        let alternate_cache = root(&alternate.path().canonicalize().unwrap()).unwrap();
        symlink(&path, alternate.path().join(CACHE.strip_prefix("depotcache/").unwrap())).unwrap();
        assert!(cache_evidence(&alternate_cache, expected).is_err());
    }

    #[test]
    fn w52_lepton_link_creation_keeps_capacity_and_interruption_typed() {
        for errno in [libc::ENOSPC, libc::EDQUOT, libc::EINTR] {
            let failure = LinkFailure::creation(errno);
            let expected = if errno == libc::EINTR { "interrupted" } else { "full or over quota" };
            assert!(failure.detail.contains(expected));
            assert!(matches!(failure.into_install_error(),
                depot::Error::Io(error) if error.raw_os_error() == Some(errno)));
        }
        for errno in [libc::EEXIST, libc::EACCES, libc::EIO] {
            assert!(matches!(LinkFailure::creation(errno).into_install_error(),
                depot::Error::Format(detail) if detail.contains("creation refused")));
        }
    }
    use super::super::link;
    use std::{cell::Cell, fs, os::unix::fs::symlink};

    fn image() -> (tempfile::TempDir, File, PathBuf, Vec<Link>) {
        let temp = tempfile::tempdir().unwrap();
        let apps = root(&temp.path().canonicalize().unwrap()).unwrap();
        let guest = temp.path().join(ROOT);
        fs::create_dir_all(guest.join("system/bin")).unwrap();
        fs::create_dir(guest.join("bin")).unwrap();
        fs::write(guest.join("system/bin/tool"), b"contents").unwrap();
        let a = link("entry", "/system/bin/tool").unwrap();
        let mut b = link("bin/projected", "/guest/data").unwrap();
        b.projected = true;
        (temp, apps, guest, vec![a, b])
    }
    use std::path::PathBuf;

    #[test]
    fn w127_native_readonly_partial_retry_and_idempotent_projected_link() {
        let (_temp, apps, guest, links) = image();
        assert_eq!(execute(&apps, &links, false, || Ok(())).unwrap(), (0,0,2));
        assert!(guest.join("entry").symlink_metadata().is_err());
        let err = execute(&apps, &links, true, || require(!guest.join("entry").is_symlink())).unwrap_err();
        assert!(err.detail.contains("Created 1 of 2") && err.io.is_none());
        assert_eq!(fs::read_link(guest.join("entry")).unwrap(), Path::new("system/bin/tool"));
        assert_eq!(execute(&apps, &links, true, || Ok(())).unwrap(), (1,1,0));
        assert_eq!(execute(&apps, &links, true, || Ok(())).unwrap(), (2,0,0));
        assert_eq!(fs::read_link(guest.join("bin/projected")).unwrap(), Path::new("../guest/data"));
        assert!(!guest.join("guest").exists());
    }

    #[test]
    fn w127_native_refuses_linked_ancestors_conflicts_and_same_name_aliases_before_write() {
        for test in 0..5 {
            let (temp, apps, guest, links) = image();
            let second = guest.join("bin/projected");
            match test {
                0 => fs::write(second, b"existing").unwrap(),
                1 => symlink("/guest/data", second).unwrap(),
                2 => fs::write(guest.join("bin/PROJECTED"), b"alias").unwrap(),
                3 => {
                    fs::rename(guest.join("bin"), temp.path().join("outside")).unwrap();
                    symlink(temp.path().join("outside"), guest.join("bin")).unwrap();
                }
                _ => symlink("/", guest.join("guest")).unwrap(),
            }
            assert!(execute(&apps, &links, true, || Ok(())).is_err());
            assert!(guest.join("entry").symlink_metadata().is_err());
            assert!(temp.path().join("outside/projected").symlink_metadata().is_err());
        }
    }

    #[test]
    fn w127_native_reject_parent_replaced_or_destination_raced_without_overwrite() {
        for swap_parent in [false,true] {
            let (temp, apps, guest, links) = image();
            let once = Cell::new(false);
            assert!(execute(&apps, &links, true, || {
                if guest.join("entry").is_symlink() && !once.replace(true) {
                    if swap_parent {
                        fs::rename(guest.join("bin"), temp.path().join("moved")).unwrap();
                        fs::create_dir(guest.join("bin")).unwrap();
                    } else {
                        fs::write(guest.join("bin/projected"), b"foreign").unwrap();
                    }
                }
                Ok(())
            }).is_err());
            assert!(once.get());
            assert!(temp.path().join("moved/projected").symlink_metadata().is_err());
            if swap_parent {
                assert!(guest.join("bin/projected").symlink_metadata().is_err());
            } else {
                assert_eq!(fs::read(guest.join("bin/projected")).unwrap(), b"foreign");
            }
        }
    }
}
