//! One reviewed, plaintext depotcache encoding. This is a byte pin, not a Valve
//! signature or authority to apply arbitrary depot symlinks. Never used by Verify.
use std::collections::HashSet;

const APP: u32 = 3029110;
const DEPOT: u32 = 3029111;
const GID: u64 = 5651209366699977846;
const PREFIX: &str = "images/rootfs/";
const DENY: &str = "Lepton rootfs identity or link plan changed; no automatic cleanup.";
type Checked<T> = Result<T, String>;

// Keep the reviewed content pin shared by the native link plan and any
// install-evidence consumer. Neither an AppID alone nor a different GID is
// authority to treat this version as the reviewed rootfs.
fn reviewed_install(app_id: u32, manifests: impl Iterator<Item = (u32, u64)>) -> bool {
    app_id == APP && manifests.into_iter().any(|(depot, gid)| depot == DEPOT && gid == GID)
}

// The pinned Lepton cache must be verified before the installed ACF can
// proclaim success. A failed cache write/readback never invokes publication.
pub(super) fn publish_after_evidence<T, E>(
    evidence: impl FnOnce() -> Result<T, E>,
    publish: impl FnOnce() -> Result<(), E>,
) -> Result<T, E> {
    let receipt = evidence()?;
    publish()?;
    Ok(receipt)
}

fn require(ok: bool) -> Checked<()> {
    if ok { Ok(()) } else { Err(DENY.into()) }
}

#[derive(Debug)]
struct Link {
    name: String,
    value: String,
    target: String,
    projected: bool,
}

fn ordinary(s: &str) -> bool {
    !s.is_empty() && s.len() <= 255 && !matches!(s, "." | "..")
        && !s.contains(['/', '\\', ':']) && !s.chars().any(char::is_control)
}

fn link(name: &str, raw: &str) -> Checked<Link> {
    require(name.len() < 4096 && name.split('/').all(ordinary) && raw.len() < 4096)?;
    let parent = name.rsplit_once('/').map_or("", |(p, _)| p);
    let mut path: Vec<&str> = parent.split('/').filter(|p| !p.is_empty()).collect();
    let value = if let Some(abs) = raw.strip_prefix('/') {
        require(abs.split('/').all(ordinary))?;
        let relative = "../".repeat(path.len()) + abs;
        path = abs.split('/').collect();
        relative
    } else {
        let mut descending = false;
        for part in raw.split('/') {
            if part == ".." && !descending {
                path.pop().ok_or(DENY)?;
            } else {
                require(ordinary(part))?;
                descending = true;
                path.push(part);
            }
        }
        require(descending)?;
        raw.to_owned()
    };
    require(value.len() < 4096)?;
    Ok(Link { name: name.into(), value, target: path.join("/"), projected: false })
}

fn disjoint(path: &str, links: &HashSet<String>) -> bool {
    let key = path.to_lowercase();
    !links.contains(&key) && key.match_indices('/').all(|(i, _)| !links.contains(&key[..i]))
}

fn validate_graph(items: &[Link], other: impl Iterator<Item = impl AsRef<str>>) -> Checked<()> {
    let names: HashSet<_> = items.iter().map(|l| l.name.to_lowercase()).collect();
    require(names.len() == items.len())?;
    for l in items {
        // This specific image contains no link-to-link edges. Refuse chains,
        // cycles and linked parents, including case-only collisions.
        require(disjoint(&l.target, &names))?;
        if let Some((p, _)) = l.name.rsplit_once('/') { require(disjoint(p, &names))?; }
    }
    for path in other {
        let lowered = path.as_ref().to_lowercase();
        if let Some(name) = lowered.strip_prefix(PREFIX) { require(disjoint(name, &names))?; }
    }
    Ok(())
}

fn decode(bytes: &[u8]) -> Checked<Vec<Link>> {
    const SHA: &str = "fa1e5ab604ae36538bfe882b439ead5195b622a972849447691015ca0c0d18f9";
    require(bytes.len() == 488489)?;
    let digest = crate::launch::sha256_bytes(bytes);
    require(digest.iter().map(|b| format!("{b:02x}")).collect::<String>() == SHA)?;
    let m = depot::Manifest::parse(bytes).map_err(|_| DENY)?;
    require(m.depot == DEPOT && m.gid == GID && !m.encrypted_names && m.files.len() == 4257)?;
    let mut absolute = 0;
    let mut items = Vec::new();
    for f in &m.files {
        if let Some(raw) = &f.link {
            let name = f.name.strip_prefix(PREFIX).ok_or(DENY)?;
            absolute += usize::from(raw.starts_with('/'));
            items.push(link(name, raw)?);
        }
    }
    require(items.len() == 463 && absolute == 62)?;
    validate_graph(&items, m.files.iter().filter(|f| f.link.is_none()).map(|f| &f.name))?;
    let mapped: HashSet<_> = m.files.iter().filter_map(|f| f.name.strip_prefix(PREFIX)).collect();
    for l in &mut items {
        l.projected = !mapped.contains(l.target.as_str());
    }
    require(items.iter().any(|l| l.name == "init" && l.target == "system/bin/init" && !l.projected))?;
    Ok(items)
}

fn installed(bytes: &[u8]) -> Checked<()> {
    fn field<'a>(obj: &'a vdf::Obj, key: &str) -> Checked<&'a vdf::Value> {
        let mut fields = obj.iter().filter(|(k, _)| k.eq_ignore_ascii_case(key));
        let (_, value) = fields.next().ok_or(DENY)?;
        require(fields.next().is_none())?;
        Ok(value)
    }
    let doc = vdf::parse(std::str::from_utf8(bytes).map_err(|_| DENY)?).map_err(|_| DENY)?;
    let app = field(&doc, "AppState")?.as_obj().ok_or(DENY)?;
    require(field(app, "appid")?.as_str() == Some("3029110")
        && field(app, "installdir")?.as_str() == Some("Lepton"))?;
    let flags = field(app, "StateFlags")?.as_str().ok_or(DENY)?;
    if flags != "4" {
        // Do not use the general UI state as write authorization. It only
        // explains why the exact fully-installed repair gate did not pass.
        let phase = model::InstallState::from_flags(flags.parse().map_err(|_| DENY)?);
        return Err(match phase {
            model::InstallState::Downloading => "Lepton installation is not complete. Check Downloads for the current transfer or an interrupted install before repairing.",
            model::InstallState::UpdateRequired => "Lepton needs an update. Complete the current version in Downloads before repairing.",
            _ => DENY,
        }.into());
    }
    let depots = field(app, "InstalledDepots")?.as_obj().ok_or(DENY)?;
    let main = field(depots, "3029111")?.as_obj().ok_or(DENY)?;
    let manifest = field(main, "manifest")?.as_str().ok_or(DENY)?;
    if manifest != "5651209366699977846"
        && manifest.parse::<u64>().is_ok_and(|gid| gid != 0 && gid != GID)
    {
        return Err("The installed Lepton version is not supported by this repair. Check the current version in Downloads; no repair was applied.".into());
    }
    require(manifest == "5651209366699977846")
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod native;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use native::repair_lepton_rootfs;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use native::{install_plan, prepare_install_evidence};


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w127_guest_rebases_absolute_and_rejects_escape_or_ambiguous_syntax() {
        assert_eq!(link("init", "/system/bin/init").unwrap().value, "system/bin/init");
        let abs = link("a/b/link", "/vendor/tool").unwrap();
        assert_eq!((abs.value.as_str(), abs.target.as_str()), ("../../vendor/tool", "vendor/tool"));
        let rel = link("a/b/link", "../../private/etc").unwrap();
        assert_eq!(rel.target, "private/etc");
        for bad in ["", "..", "a//b", "/a/../b", "../..", "../../../host", "a/../b",
                    "a\\b", "a\0b", "C:/tool", "//host", "/"] {
            assert!(link("a/b/link", bad).is_err(), "{bad:?}");
        }
        for bad in ["../out", "link/", "a/./x", "/abs", "x\\y"] {
            assert!(link(bad, "/valid").is_err());
        }
    }

    #[test]
    fn w127_graph_rejects_cross_depot_collision_cycles_and_linked_parents() {
        for (a,b) in [(("a","b"),("b","a")), (("a","b/c"),("b","other")),
                      (("d","ok"),("d/link","ok")), (("alias","ok"),("ALIAS","ok"))] {
            let links = [link(a.0,a.1).unwrap(),link(b.0,b.1).unwrap()];
            assert!(validate_graph(&links, std::iter::empty::<&str>()).is_err());
        }
        let one = [link("some/place", "/guest/mounted").unwrap()];
        assert!(validate_graph(&one, ["images/rootfs/SOME/place"].into_iter()).is_err());
        assert!(validate_graph(&one, ["images/rootfs/some/place/file"].into_iter()).is_err());
        assert!(validate_graph(&one, ["outside/tool", "images/rootfs/some"].into_iter()).is_ok());
    }

    #[test]
    fn w53_m28w_reviewed_install_evidence_is_bound_to_app_depot_and_gid() {
        assert!(reviewed_install(APP, [(99, 1), (DEPOT, GID)].into_iter()));
        assert!(!reviewed_install(APP + 1, [(DEPOT, GID)].into_iter()));
        assert!(!reviewed_install(APP, [(DEPOT + 1, GID)].into_iter()));
        assert!(!reviewed_install(APP, [(DEPOT, GID + 1)].into_iter()));
        assert!(!reviewed_install(APP, std::iter::empty()));
    }

    #[test]
    fn w53_m28w_evidence_failure_never_publishes_installed_acf_and_retry_orders_receipt() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let failed = publish_after_evidence(|| {
            calls.borrow_mut().push("cache-fail");
            Err::<(u32, u64), _>("capacity")
        }, || {
            calls.borrow_mut().push("acf");
            Ok(())
        });
        assert_eq!(failed, Err("capacity"));
        assert_eq!(*calls.borrow(), ["cache-fail"]);
        let retry = publish_after_evidence(|| {
            calls.borrow_mut().push("cache-readback");
            Ok((DEPOT, GID))
        }, || {
            calls.borrow_mut().push("acf");
            Ok::<(), &str>(())
        });
        assert_eq!(retry, Ok((DEPOT, GID)));
        assert_eq!(*calls.borrow(), ["cache-fail", "cache-readback", "acf"]);
    }

    #[test]
    fn w53_m48y_verified_cache_does_not_commit_a_failed_acf_publication() {
        use std::cell::{Cell, RefCell};

        const COMPLETE: &str = r#""AppState" {
            "appid" "3029110" "StateFlags" "4" "installdir" "Lepton"
            "InstalledDepots" { "3029111" { "manifest" "5651209366699977846" } }
        }"#;
        let partial = COMPLETE.replace(r#""StateFlags" "4""#, r#""StateFlags" "1048580""#);
        let current = Cell::new(partial.as_str());
        let calls = RefCell::new(Vec::new());
        assert!(installed(current.get().as_bytes()).is_err());

        // A completed cache readback is not a successful publication receipt.
        let denied = publish_after_evidence(
            || {
                calls.borrow_mut().push("first-cache");
                Ok((DEPOT, GID))
            },
            || {
                calls.borrow_mut().push("failed-acf");
                Err("acf publication failed")
            },
        );
        assert_eq!(denied, Err("acf publication failed"));
        assert!(installed(current.get().as_bytes()).is_err());
        assert_eq!(*calls.borrow(), ["first-cache", "failed-acf"]);

        let retry = publish_after_evidence(
            || {
                calls.borrow_mut().push("retry-cache");
                assert!(installed(current.get().as_bytes()).is_err());
                Ok((DEPOT, GID))
            },
            || {
                calls.borrow_mut().push("published-acf");
                current.set(COMPLETE);
                Ok::<(), &str>(())
            },
        );
        assert_eq!(retry, Ok((DEPOT, GID)));
        assert_eq!(
            *calls.borrow(),
            ["first-cache", "failed-acf", "retry-cache", "published-acf"]
        );
        assert!(installed(current.get().as_bytes()).is_ok());
    }


    #[test]
    fn m51f_lepton_same_entry_cancel_cache_conflict_and_new_publication_receipts() {
        use crate::{DownloadFinishError, Event, State};
        use crate::download::Failure;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        use crate::odin_install_finish::{cancel_transfer, last};
        use model::{DownloadPhase, DownloadStatus};
        use std::cell::{Cell, RefCell};

        const COMPLETE: &str = r#""AppState" {
            "appid" "3029110" "StateFlags" "4" "installdir" "Lepton"
            "InstalledDepots" { "3029111" { "manifest" "5651209366699977846" } }
        }"#;
        let partial = COMPLETE.replace(r#""StateFlags" "4""#, r#""StateFlags" "1048580""#);
        let manifest = Cell::new(partial.as_str());
        let calls = RefCell::new(Vec::new());
        let mut state = State::default();
        let tick = |phase, downloaded, paused| DownloadStatus {
            app_id: APP, phase, downloaded, download_total: 23, disk_done: downloaded,
            disk_total: 23, speed: 100, disk_speed: 100, paused,
            install_dir: Some("synthetic-lepton".into()), ..Default::default()
        };
        // On Odin exercise the actual native last-worker helper; elsewhere
        // supply the same synthetic pre-publication event at the portable
        // State boundary, without importing or reimplementing native policy.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let publication_tick = |downloaded, paused, reused| last(tick(DownloadPhase::Done, downloaded, paused), reused);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let publication_tick = |downloaded, _paused, reused| DownloadStatus {
            speed: 0, disk_speed: 0, paused: false, reused,
            ..tick(DownloadPhase::Finishing, downloaded, false)
        };
        let completed = |state: &mut State, result: Result<(u32,u64), Failure>, accepted|
            state.apply(&Event::DownloadFinished {
                app_id: APP, notice: None, result: Failure::finish_worker(result.map(|_| String::new()), accepted),
            });
        // Older successful publication and independent proof, not a reusable
        // terminal for a new same-AppID download.
        state.apply(&Event::Download(publication_tick(23, false, 0)));
        completed(&mut state, publish_after_evidence(|| {
            calls.borrow_mut().push("old-cache"); Ok((DEPOT,GID))
        }, || {
            calls.borrow_mut().push("old-acf"); manifest.set(COMPLETE); Ok(())
        }), false);
        assert_eq!(state.downloads[&APP].phase, DownloadPhase::Done);
        assert!(installed(manifest.get().as_bytes()).is_ok());

        state.apply(&Event::DownloadQueue(vec![APP]));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        assert!(!state.downloads.contains_key(&APP), "the queued retry retires old Done");
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        assert_eq!(state.downloads[&APP].phase, DownloadPhase::Done, "portable queue waits for its next progress sample");
        state.apply(&Event::Download(tick(DownloadPhase::Downloading, 3, true)));
        assert!(state.downloads[&APP].paused);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let accepted = {
            let paused_worker = depot::Progress::default();
            paused_worker.set_phase(depot::Phase::Downloading);
            let accepted = cancel_transfer(&paused_worker);
            assert!(accepted);
            assert!(!cancel_transfer(&paused_worker));
            accepted
        };
        // Portable test starts at the accepted-cancel receipt, not at
        // Odin's worker gate. Failure::finish_worker and State are real.
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let accepted = true;
        let cancelled = Failure::finish_worker::<String>(Err(Failure::storage_message("interrupted while paused".into())), accepted);
        assert_eq!(cancelled, Err(DownloadFinishError::Cancelled));
        state.apply(&Event::DownloadFinished { app_id: APP, notice: None, result: cancelled });
        assert!(!state.downloads.contains_key(&APP));

        // A new attempt has its own counters and a fresh required cache
        // readback. The older published ACF cannot substitute for this.
        manifest.set(partial.as_str());
        state.apply(&Event::DownloadQueue(vec![APP]));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let next = depot::Progress::default();
            next.set_phase(depot::Phase::Finishing);
            assert!(!cancel_transfer(&next));
        }
        state.apply(&Event::Download(publication_tick(2, true, 21)));
        assert_eq!(state.downloads[&APP].phase, DownloadPhase::Finishing);
        assert_eq!((state.downloads[&APP].downloaded, state.downloads[&APP].reused), (2,21));
        assert!(!state.downloads[&APP].paused);
        let denied = publish_after_evidence(|| {
            calls.borrow_mut().push("fresh-cache-failed");
            Err::<(u32,u64),_>(Failure::storage_message("fresh cache unavailable".into()))
        }, || panic!("an earlier receipt cannot authorize fresh ACF publication"));
        completed(&mut state, denied, false);
        assert_eq!(state.downloads[&APP].phase, DownloadPhase::Failed);
        assert_eq!(state.downloads[&APP].error.as_deref(), Some("fresh cache unavailable"));
        assert!(installed(manifest.get().as_bytes()).is_err());

        // Even verified fresh bytes are not installation evidence until
        // publication itself succeeds; the conflicting ACF is left unchanged.
        state.apply(&Event::DownloadQueue(vec![APP]));
        state.apply(&Event::Download(publication_tick(0, false, 23)));
        let conflict = publish_after_evidence(|| {
            calls.borrow_mut().push("fresh-cache-readback"); Ok((DEPOT,GID))
        }, || {
            calls.borrow_mut().push("acf-conflict");
            Err(Failure::from("ACF publication conflict"))
        });
        completed(&mut state, conflict, false);
        assert_eq!(state.downloads[&APP].phase, DownloadPhase::Failed);
        assert_eq!(state.downloads[&APP].error.as_deref(), Some("ACF publication conflict"));
        assert!(installed(manifest.get().as_bytes()).is_err());

        state.apply(&Event::DownloadQueue(vec![APP]));
        state.apply(&Event::Download(publication_tick(0, false, 23)));
        assert_eq!(state.downloads[&APP].phase, DownloadPhase::Finishing);
        completed(&mut state, publish_after_evidence(|| {
            calls.borrow_mut().push("retry-cache-readback"); Ok((DEPOT,GID))
        }, || {
            calls.borrow_mut().push("retry-acf"); manifest.set(COMPLETE); Ok(())
        }), false);
        assert_eq!(state.downloads[&APP].phase, DownloadPhase::Done);
        assert_eq!((state.downloads[&APP].downloaded, state.downloads[&APP].reused), (0,23));
        assert!(state.downloads[&APP].error.is_none());
        assert!(installed(manifest.get().as_bytes()).is_ok());
        assert_eq!(*calls.borrow(), ["old-cache","old-acf","fresh-cache-failed",
            "fresh-cache-readback","acf-conflict","retry-cache-readback","retry-acf"]);
    }

    #[test]
    fn w53_m48y_exact_install_gate_rejects_ambiguous_state_and_depot_receipts() {
        const COMPLETE: &str = r#""AppState" {
            "appid" "3029110" "StateFlags" "4" "installdir" "Lepton"
            "InstalledDepots" { "3029111" { "manifest" "5651209366699977846" } }
        }"#;
        assert!(installed(COMPLETE.as_bytes()).is_ok());
        assert_eq!(
            model::InstallState::from_flags(5),
            model::InstallState::Installed
        );
        for flags in [
            r#""StateFlags" "5""#,
            r#""StateFlags" "4" "stateflags" "1048580""#,
            r#""STATEFLAGS" "1048580" "StateFlags" "4""#,
        ] {
            let candidate = COMPLETE.replace(r#""StateFlags" "4""#, flags);
            assert_eq!(installed(candidate.as_bytes()).unwrap_err(), DENY, "{flags}");
        }
        for manifest in [
            r#""manifest" "5651209366699977846" "MANIFEST" "5651209366699977845""#,
            r#""MANIFEST" "5651209366699977845" "manifest" "5651209366699977846""#,
        ] {
            let candidate = COMPLETE.replace(r#""manifest" "5651209366699977846""#, manifest);
            assert_eq!(installed(candidate.as_bytes()).unwrap_err(), DENY, "{manifest}");
        }
    }

    #[test]
    fn w52_lepton_repair_diagnostics_keep_exact_installed_version_gate() {
        let acf = r#""AppState" { "appid" "3029110" "StateFlags" "4" "installdir" "Lepton"
            "InstalledDepots" { "3029111" { "manifest" "5651209366699977846" } } }"#;
        let state = |flags: &str| acf.replace(r#""StateFlags" "4""#, &format!(r#""StateFlags" "{flags}""#));
        let manifest = |gid: &str| acf.replace("5651209366699977846", gid);
        assert!(installed(acf.as_bytes()).is_ok());
        assert!(installed(state("1048580").as_bytes()).unwrap_err().contains("not complete"));
        assert!(installed(state("6").as_bytes()).unwrap_err().contains("needs an update"));
        assert!(installed(manifest("5651209366699977845").as_bytes()).unwrap_err().contains("not supported"));
        for bad in [state("04"), state("bogus"), manifest("0"), manifest("bogus"),
            manifest("+5651209366699977846")] {
            assert_eq!(installed(bad.as_bytes()).unwrap_err(), DENY);
        }
        let foreign = state("1048580").replace("3029110", "3029120");
        assert_eq!(installed(foreign.as_bytes()).unwrap_err(), DENY);
    }

    #[test]
    fn w127_repair_rejects_foreign_or_incomplete_acf_and_unpinned_cache() {
        let acf = r#""AppState" { "appid" "3029110" "StateFlags" "4" "installdir" "Lepton"
            "InstalledDepots" { "3029111" { "manifest" "5651209366699977846" } } }"#;
        assert!(installed(acf.as_bytes()).is_ok());
        for (key, value) in [("3029110","3029111"),("3029111","3029112"),
            ("9977846","9977845"), ("Lepton","../Lepton"), ("\"4\"","\"6\""),
            ("\"appid\"", "\"AppID\" \"3029110\" \"appid\"")] {
            assert!(installed(acf.replace(key,value).as_bytes()).is_err());
        }
        assert!(decode(&vec![0u8;488489]).is_err());
        assert!(decode(b"").is_err());
    }
}
