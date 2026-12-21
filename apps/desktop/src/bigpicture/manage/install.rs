//! First installs share the game detail page's picker. Never treat a lost
//! copy or a failed download as an invitation to choose a new destination.
use super::*;
use crate::builtin::library::MainAction;
use crate::builtin::library::install_storage::{self, Picker, Probe};
use crate::builtin::{is_soundtrack_app, is_soundtrack_entry};
use local::odin_storage::{Space, StorageError};
use model::DownloadPhase;
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

const INSTALL_MIN_SAFETY_MARGIN: u64 = 64 * 1024 * 1024;
const INSTALL_MAX_SAFETY_MARGIN: u64 = 512 * 1024 * 1024;

fn install_safety_margin(estimated_bytes: u64) -> u64 {
    (estimated_bytes / 20).clamp(INSTALL_MIN_SAFETY_MARGIN, INSTALL_MAX_SAFETY_MARGIN)
}

fn install_required_bytes(estimated_bytes: u64) -> Result<u64, StorageError> {
    if estimated_bytes == 0 {
        return Ok(INSTALL_MIN_SAFETY_MARGIN);
    }
    estimated_bytes
        .checked_add(install_safety_margin(estimated_bytes))
        .ok_or(StorageError::SizeOverflow)
}

fn preflight_space(space: Space, estimated_bytes: u64) -> Result<u64, StorageError> {
    let required = install_required_bytes(estimated_bytes)?;
    space.require_peak(Some(required))?;
    Ok(space.available)
}

fn preflight_target_status(incomplete: bool, probe: &Probe, estimated_bytes: u64) -> (bool, String) {
    if incomplete {
        return (false, t!("Scan incomplete").to_string());
    }
    match probe {
        Err(error) => (false, install_storage::message(*error).to_string()),
        Ok((_, space)) => match preflight_space(*space, estimated_bytes) {
            Ok(free) => (true, t!("{free} free", free = ui::bytes(free))),
            Err(StorageError::Insufficient {
                required,
                available,
            }) => (
                false,
                t!(
                    "Not enough space: need {need}, {free} free",
                    need = ui::bytes(required),
                    free = ui::bytes(available)
                ),
            ),
            Err(error) => (false, install_storage::message(error).to_string()),
        },
    }
}

fn estimated_install_bytes(bp: &BigPicture, state: &client::State, id: AppId, platform: &str) -> u64 {
    if let Some((cid, cplat, plan)) = &bp.install_plan_cache
        && *cid == id
        && *cplat == platform
    {
        return plan.size;
    }
    state
        .apps
        .as_ref()
        .and_then(|apps| apps.get(&id))
        .map(|o| {
            o.depots
                .iter()
                .filter(|d| {
                    d.dlc_app.is_none()
                        && !d.shared_install
                        && (d.os.is_empty() || d.os.split(',').any(|x| x.trim() == platform))
                })
                .filter_map(|d| d.manifest("public").map(|m| m.1))
                // Never wrap many large depot estimates into a small eligible install.
                .fold(0_u64, u64::saturating_add)
        })
        .unwrap_or(0)
}

fn library_storage_breakdown(
    state: &client::State,
    installations: &[model::InstalledGame],
    path: &Path,
    canonical: Option<&Path>,
) -> Option<String> {
    let summary = local::summarize_installed_with(
        installations
            .iter()
            .filter(|g| g.library == path || canonical.is_some_and(|root| g.library == root)),
        |g| {
            let owned = state.apps.as_ref().and_then(|apps| apps.get(&g.app_id));
            is_soundtrack_entry(owned, Some(g))
        },
    );
    if summary.soundtracks == 0 {
        return None;
    }
    if summary.games > 0 {
        Some(t!(
            "{n} games · {m} soundtracks · {size}",
            n = summary.games,
            m = summary.soundtracks,
            size = ui::bytes(summary.bytes())
        ))
    } else {
        Some(t!(
            "{n} soundtracks · {size}",
            n = summary.soundtracks,
            size = ui::bytes(summary.soundtrack_bytes)
        ))
    }
}

#[derive(Clone, Copy)]
struct EntryCheck {
    demo: bool,
    exiting: bool,
    steam_id: model::SteamId,
    logged_in: bool,
    title_active: bool,
    soundtrack: bool,
    incomplete_scans: bool,
    slot_active: bool,
    transfer_active: bool,
    failed_download: bool,
    installable_app: bool,
    already_installed: bool,
}

impl EntryCheck {
    fn allows(&self) -> bool {
        !self.demo
            && !self.exiting
            && self.steam_id != 0
            && self.logged_in
            && !self.title_active
            && !self.soundtrack
            && !self.incomplete_scans
            && !self.slot_active
            && !self.transfer_active
            && !self.failed_download
            && self.installable_app
            && !self.already_installed
    }
}

fn accepts(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && super::super::handoff::focused(ui.ctx())
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
}

pub(super) fn entry(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, y: &mut f32, width: f32) -> bool {
    let st = &f.app.state;
    let check = EntryCheck {
        demo: f.app.demo,
        exiting: f.app.exiting,
        steam_id: st.steam_id,
        logged_in: st.phase == client::state::Phase::LoggedIn,
        title_active: st.playing == Some(id) || st.launching == Some(id),
        soundtrack: is_soundtrack_app(st, &f.app.local, id),
        incomplete_scans: !f.app.local.incomplete_scans.is_empty(),
        slot_active: bp.slot.active(id),
        transfer_active: super::progress::worker_active(st, id)
            || st.moving.contains_key(&id)
            || st.backing_up.contains_key(&id)
            || st.restoring.as_ref().is_some_and(|r| r.app_id == id)
            || st.download_queue.contains(&id)
            || st.download_held(id),
        failed_download: st.downloads.get(&id).is_some_and(|d| d.phase == DownloadPhase::Failed),
        installable_app: st
            .apps
            .as_ref()
            .and_then(|a| a.get(&id))
            .is_some_and(|a| !a.is_dlc() && !local::is_music_kind(&a.kind)),
        already_installed: f.app.local.installations.iter().any(|g| g.app_id == id),
    };
    if !check.allows() {
        return false;
    }
    let key = Id::unique(("bp-manage-install", st.steam_id, id));
    let online = st.online();
    if with_library(f.app, f.actions, |lib, cx| lib.action_for_copy(cx, id, None)) != Some(MainAction::Install) {
        return false;
    }
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y), vec2(width, (58.0 * f.s).max(44.0)));
    *y = rect.bottom() + 14.0 * f.s;
    if online {
        bp.preferred = Some(key);
    }
    let label = if online { t!("Choose an install location") } else { t!("Offline") };
    let hit = compact_row(bp, ui, f, key, rect, icons::DOWNLOAD, t!("Install"), label);
    if !hit.activated || !accepts(bp, ui) {
        return false;
    }
    if !online {
        f.actions.push(extensions::Action::Toast(t!("Go online to install this game.").into()));
        return false;
    }
    bp.focus.pause_frame();
    bp.install = None;
    bp.open(Page::Install(id), f.now);
    true
}

type Results = OnceLock<Vec<(PathBuf, Probe)>>;

// A replacement card can have the same path. Every refresh allocates a
// different result cell. Remember only its identity, not the user's paths.
#[derive(Clone)]
struct Seen {
    owner: model::SteamId,
    app: AppId,
    frame: u64,
    first: u64,
    batch: Weak<Results>,
}

impl Seen {
    fn follow(&mut self, old: &Self) {
        if self.owner == old.owner && self.app == old.app && self.batch.ptr_eq(&old.batch)
            && (old.frame..=old.frame.saturating_add(1)).contains(&self.frame)
        {
            self.first = old.first;
        }
    }
}

#[derive(Default)]
struct Targets {
    first: Option<Id>,
    usable: Option<Id>,
    chosen: Option<Id>,
    selected: Option<Id>,
}

impl Targets {
    fn add(&mut self, key: Id, usable: bool, chosen: bool) {
        self.first.get_or_insert(key);
        if usable { self.usable.get_or_insert(key); }
        if chosen {
            self.chosen = Some(key);
            if usable { self.selected = Some(key); }
        }
    }

    fn preferred(&self, had_choice: bool, refresh: Id) -> Id {
        if had_choice {
            // A missing choice is not permission to move to a different disk.
            self.chosen.unwrap_or(refresh)
        } else {
            self.usable.or(self.first).unwrap_or(refresh)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Detail {
    title: String,
    status: String,
    media: Option<String>,
    usable: bool,
}

#[derive(Default)]
struct Details {
    focused: Option<Detail>,
    chosen: Option<Detail>,
    usable: Option<Detail>,
    first: Option<Detail>,
}

impl Details {
    fn observe(
        &mut self,
        title: &str,
        status: &str,
        media: Option<String>,
        usable: bool,
        chosen: bool,
        focused: bool,
    ) {
        let make = || Detail {
            title: title.to_owned(),
            status: status.to_owned(),
            media: media.clone(),
            usable,
        };
        if focused {
            self.focused = Some(make());
        }
        if chosen {
            self.chosen = Some(make());
        }
        if usable && self.usable.is_none() {
            self.usable = Some(make());
        }
        if self.first.is_none() {
            self.first = Some(make());
        }
    }

    fn resolve(self, had_choice: bool) -> Option<Detail> {
        if let Some(detail) = self.focused {
            return Some(detail);
        }
        if had_choice {
            return self.chosen;
        }
        self.usable.or(self.first)
    }
}

fn status_detail(usable: bool, status: &str) -> Option<String> {
    let text = status.trim();
    if usable {
        (!text.is_empty()).then(|| text.to_owned())
    } else if text.is_empty() {
        Some(t!("Target unavailable").to_string())
    } else {
        Some(t!("Unavailable: {reason}", reason = text).to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Location {
    Stable(Id),
    Review,
    Settings,
}

// A pointer-down on a disabled button, another drive, an older probe or
// a different set of options must not authorize this installation.
fn confirmation(selected: Option<Id>, ready: bool, shortcut: bool, platform: &str) -> Location {
    match selected {
        Some(key) if ready => Location::Stable(key.with(("bp-install-go", shortcut, platform))),
        _ => Location::Review,
    }
}

pub(crate) fn locations(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId,
    y: &mut f32, picker: &mut Picker, chosen: &Path,
) -> Location {
    let s = f.s;
    let (c_dim, c_away) = if f.is_steam_skin() {
        (
            crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12,
            crate::bigpicture::steam_skin::SpPalette::AMBER,
        )
    } else {
        (f.t.text_dim, f.t.away)
    };
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(960.0 * s);
    if is_soundtrack_app(&f.app.state, &f.app.local, id) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left, *y),
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
            w::font(18.0 * s),
            c_dim,
            width,
            usize::MAX,
        )
        .bottom()
            + 14.0 * s;
        return Location::Review;
    }
    if f.app.state.playing == Some(id) || f.app.state.launching == Some(id) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left, *y),
            t!("Close the game first."),
            w::font(18.0 * s),
            c_away,
            width,
            usize::MAX,
        )
        .bottom()
            + 14.0 * s;
        return Location::Review;
    }
    let refresh = Id::unique(("bp-install-refresh", id));
    let owner = f.app.state.steam_id;
    let active = owner != 0 && !f.app.demo && !f.app.exiting
        && f.app.state.phase == client::state::Phase::LoggedIn && f.app.state.online() && accepts(bp, ui);
    let platform = bp
        .install
        .as_ref()
        .filter(|(app, ..)| *app == id)
        .map_or("windows", |(_, _, _, os)| *os);
    let estimated_bytes = estimated_install_bytes(bp, &f.app.state, id, platform);
    let rows = picker.rows.clone();
    let ready = rows.get();
    let frame = ui.ctx().cumulative_frame_nr();
    let first = ui.ctx().data_mut(|data| {
        let key = Id::unique("bp-install-shown");
        if ready.is_none() || !active {
            data.remove::<Seen>(key);
            return frame;
        }
        let mut now = Seen { owner, app: id, frame, first: frame, batch: Arc::downgrade(&rows) };
        if let Some(old) = data.get_temp::<Seen>(key) {
            now.follow(&old);
        }
        let first = now.first;
        data.insert_temp(key, now);
        first
    });
    let shown = frame != first;
    let had_choice = !chosen.as_os_str().is_empty();
    let mut targets = Targets::default();
    let mut changed = false;
    let mut details = Details::default();
    if let Some(entries) = ready {
        for (index, (path, probe)) in entries.iter().enumerate() {
            // A release can arrive several frames after a card swap.
            let key = Id::unique(("bp-install-lib", owner, id, first, path));
            let incomplete = f.app.local.incomplete_scans.contains(path);
            let (usable, status) = preflight_target_status(incomplete, probe, estimated_bytes);
            let matches = picker.marks_selected(chosen, path, probe);
            let is_chosen = matches || (path == chosen && !usable);
            // A replacement at the same path must not inherit preferred focus.
            targets.add(key, usable, is_chosen);
            let selected = usable && matches;
            let folder = install_storage::destination(path, &f.app.local.steam_root, probe);
            let title = format!("{} · {folder}", index + 1);
            let canonical = probe.as_ref().ok().map(|(lib_id, _)| lib_id.canonical_root());
            let media = library_storage_breakdown(&f.app.state, &f.app.local.installations, path, canonical);
            let row_h = (62.0 * s).max(44.0);
            let hit = compact_row(bp, ui, f, key, Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
                if selected { icons::CHECK } else { icons::DRIVES }, &title, &status);
            details.observe(&title, &status, media, usable, is_chosen, hit.focused);
            if shown && !changed && !bp.focus.moved && hit.activated && let Some(choice) = bp.install.as_mut() {
                // Retain the user's destination even on a refused pick, but
                // never give a stale or unaffordable disk an approval token.
                if usable {
                    picker.select(&mut choice.1, path, probe);
                } else {
                    picker.select(&mut choice.1, path, &Err(StorageError::ConfirmationRequired));
                }
                if !usable {
                    f.actions.push(extensions::Action::Toast(status));
                }
                changed = true;
            }
            *y += row_h + (14.0 * s).max(8.0);
        }
        if entries.is_empty() {
            heading(ui, f, y, t!("No library folders found"));
        }
        if had_choice && targets.chosen.is_none() {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                t!("Selected location is missing. Reinsert the drive, recheck storage, or choose another location."),
                w::font(18.0 * s),
                c_dim,
                width,
                usize::MAX,
            )
            .bottom()
                + 14.0 * s;
        }
        if let Some(detail) = details.resolve(had_choice) {
            *y = paint::wrapped(ui.painter(), pos2(left, *y), &detail.title, w::font(18.0 * s),
                c_dim, width, usize::MAX).bottom() + 4.0 * s;
            if let Some(note) = status_detail(detail.usable, &detail.status) {
                *y = paint::wrapped(ui.painter(), pos2(left, *y), &note, w::font(18.0 * s),
                    c_dim, width, usize::MAX).bottom() + 6.0 * s;
            }
            if let Some(media) = detail.media {
                *y = paint::wrapped(ui.painter(), pos2(left, *y), &media, w::font(17.0 * s),
                    c_dim, width, usize::MAX).bottom() + 10.0 * s;
            } else {
                *y += 8.0 * s;
            }
        }
        if targets.usable.is_none() && active && shown && !changed
            && super::progress::storage_row(bp, ui, f, id, y, width)
        {
            bp.install_plan_cache = None;
            return Location::Settings;
        }
    } else {
        *y = paint::wrapped(ui.painter(), pos2(left, *y), t!("Checking storage…"), w::font(18.0 * s),
            c_dim, width, usize::MAX).bottom() + 14.0 * s;
    }
    let recheck = button(bp, ui, f, refresh, pos2(left, *y), 0.0, Some(icons::DRIVES),
        t!("Recheck storage"), Kind::Secondary, None).1;
    if shown && !changed && !bp.focus.moved && recheck.activated && let Some(choice) = bp.install.as_mut() {
        picker.refresh(ui, owner, &f.app.local.steam_root, &f.app.local.libraries, &mut choice.1, true);
        changed = true;
    }
    *y += 84.0 * s;
    bp.preferred = Some(targets.preferred(had_choice, refresh));
    if active && !shown && !bp.focus.moved && !bp.focus.by_pointer
        && bp.focus.current == Some(refresh)
    {
        bp.focus.current = None;
    }
    if changed || (!shown && active && ready.is_some()) {
        ui.ctx().request_repaint();
    }
    let Some((app, path, shortcut, platform)) = &bp.install else { return Location::Review };
    confirmation(targets.selected, active && shown && !changed && *app == id && path == chosen, *shortcut, platform)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_target_focus_does_not_substitute_another_drive() {
        let mut targets = Targets::default();
        let retry = Id::unique("retry");
        let locked = Id::unique("locked");
        let internal = Id::unique("internal");
        let card = Id::unique("card");
        assert_eq!(targets.preferred(false, retry), retry);
        targets.add(locked, false, false);
        targets.add(internal, true, false);
        assert_eq!(targets.preferred(false, retry), internal);
        assert_eq!(targets.preferred(true, retry), retry);
        targets.add(card, false, true);
        assert_eq!(targets.preferred(true, retry), card);
    }

    #[test]
    fn install_target_confirmation_is_bound_to_one_ready_selection() {
        let mut targets = Targets::default();
        let retry = Id::unique("retry");
        let card = Id::unique(("lib", 12, "card"));
        let replacement = Id::unique(("lib", 13, "card"));
        targets.add(card, false, true);
        targets.add(replacement, true, false);
        assert_eq!(confirmation(targets.selected, true, false, "linux"), Location::Review);
        let mut swapped = Targets::default();
        swapped.add(replacement, true, false);
        assert_eq!(swapped.preferred(true, retry), retry);
        assert_eq!(confirmation(swapped.selected, true, false, "linux"), Location::Review);
        targets.add(card, true, true);
        let ready = confirmation(targets.selected, true, false, "linux");
        assert!(matches!(ready, Location::Stable(_)));
        assert_eq!(confirmation(targets.selected, false, false, "linux"), Location::Review);
        assert_ne!(ready, confirmation(Some(replacement), true, false, "linux"));
        assert_ne!(ready, confirmation(Some(card), true, true, "linux"));
        assert_ne!(ready, confirmation(Some(card), true, false, "windows"));
    }

    #[test]
    fn install_target_requires_a_visible_result_for_this_visit() {
        let a = Arc::new(Results::new());
        let b = Arc::new(Results::new());
        let seen = |owner, app, frame, rows| Seen {
            owner, app, frame, first: frame, batch: Arc::downgrade(rows),
        };
        let old = seen(7, 42, 10, &a);
        let mut same = seen(7, 42, 11, &a);
        same.follow(&old);
        assert_eq!(same.first, 10);
        for mut other in [seen(8, 42, 11, &a), seen(7, 43, 11, &a), seen(7, 42, 11, &b), seen(7, 42, 15, &a)] {
            other.follow(&old);
            assert_eq!(other.first, other.frame);
        }
    }

    #[test]
    fn install_target_detail_surfaces_status_and_respects_missing_choice() {
        // Missing chosen drive must not silently fall back to internal storage detail.
        let mut missing = Details::default();
        missing.observe("1 · Internal", "64.0 GB free", None, true, false, false);
        assert_eq!(missing.resolve(true), None);

        // Focused target wins over chosen target and exposes its failure status.
        let mut focused_failed = Details::default();
        focused_failed.observe("1 · Internal", "64.0 GB free", None, true, true, false);
        focused_failed.observe("2 · SD Card", "Read-only folder", None, false, false, true);
        let detail = focused_failed.resolve(true).expect("focused target");
        assert_eq!(detail.title, "2 · SD Card");
        assert!(!detail.usable);
        assert_eq!(
            status_detail(detail.usable, &detail.status),
            Some(t!("Unavailable: {reason}", reason = "Read-only folder").to_string())
        );

        // Chosen failed drive stays visible when unfocused instead of falling back to another usable drive.
        let mut chosen_failed = Details::default();
        chosen_failed.observe("1 · Internal", "64.0 GB free", None, true, false, false);
        chosen_failed.observe("2 · SD Card", "Scan incomplete", None, false, true, false);
        let detail = chosen_failed.resolve(true).expect("chosen failed target");
        assert_eq!(detail.title, "2 · SD Card");
        assert_eq!(detail.status, "Scan incomplete");

        // Without an existing choice, resolve prefers usable over unusable, then first.
        let mut no_choice = Details::default();
        no_choice.observe("1 · Locked", "No permission", None, false, false, false);
        no_choice.observe("2 · Internal", " 42.5 GB free ", Some("1 soundtracks · 1.0 KB".into()), true, false, false);
        let detail = no_choice.resolve(false).expect("first usable target");
        assert_eq!(detail.title, "2 · Internal");
        assert_eq!(detail.media.as_deref(), Some("1 soundtracks · 1.0 KB"));
        assert_eq!(status_detail(detail.usable, &detail.status), Some("42.5 GB free".into()));
        assert_eq!(status_detail(true, "   "), None);
        assert_eq!(status_detail(false, "   "), Some(t!("Target unavailable").to_string()));
    }

    #[test]
    fn install_preflight_enforces_required_bytes_safety_margin_and_mount_errors() {
        let gib = 1024 * 1024 * 1024u64;
        // Unknown (0) size still requires the minimum safety margin.
        assert_eq!(install_required_bytes(0), Ok(INSTALL_MIN_SAFETY_MARGIN));
        assert_eq!(install_safety_margin(gib), INSTALL_MIN_SAFETY_MARGIN);
        assert_eq!(install_safety_margin(40 * gib), INSTALL_MAX_SAFETY_MARGIN);
        assert_eq!(install_required_bytes(u64::MAX), Err(StorageError::SizeOverflow));

        let need = install_required_bytes(2 * gib).unwrap();
        let tight = Space { available: need - 1, allocation_unit: 4096 };
        let exact = Space { available: need, allocation_unit: 4096 };
        let full = Space { available: 0, allocation_unit: 4096 };
        let unknown_unit = Space { available: 10 * gib, allocation_unit: 0 };

        assert_eq!(
            preflight_space(tight, 2 * gib),
            Err(StorageError::Insufficient {
                required: need,
                available: need - 1,
            })
        );
        assert_eq!(preflight_space(exact, 2 * gib), Ok(need));
        assert_eq!(preflight_space(full, 2 * gib), Err(StorageError::Full));
        assert_eq!(preflight_space(unknown_unit, 2 * gib), Err(StorageError::SpaceUnknown));

        // Mount errors (removed SD / read-only / incomplete scan) fail closed with localized status.
        for error in [StorageError::Unavailable, StorageError::ReadOnly, StorageError::PermissionDenied] {
            let probe: Probe = Err(error);
            let (usable, status) = preflight_target_status(false, &probe, 2 * gib);
            assert!(!usable);
            assert_eq!(status, install_storage::message(error));
        }
        let scan_probe: Probe = Err(StorageError::Unavailable);
        let (usable, status) = preflight_target_status(true, &scan_probe, 2 * gib);
        assert!(!usable);
        assert_eq!(status, t!("Scan incomplete"));
    }

    #[test]
    fn install_entry_rejects_soundtracks_active_titles_and_busy_transfers() {
        let base = EntryCheck {
            demo: false,
            exiting: false,
            steam_id: 77,
            logged_in: true,
            title_active: false,
            soundtrack: false,
            incomplete_scans: false,
            slot_active: false,
            transfer_active: false,
            failed_download: false,
            installable_app: true,
            already_installed: false,
        };
        assert!(base.allows());
        assert!(!EntryCheck { soundtrack: true, ..base }.allows());
        assert!(!EntryCheck { title_active: true, ..base }.allows());
        assert!(!EntryCheck { transfer_active: true, ..base }.allows());
        assert!(!EntryCheck { incomplete_scans: true, ..base }.allows());
        assert!(!EntryCheck { installable_app: false, ..base }.allows());
        assert!(!EntryCheck { already_installed: true, ..base }.allows());
        assert!(!EntryCheck { failed_download: true, ..base }.allows());
        assert!(!EntryCheck { steam_id: 0, ..base }.allows());
    }

    #[test]
    fn install_storage_breakdown_preserves_soundtrack_media_distinction() {
        let sd = Path::new("/run/media/sd");
        let internal = Path::new("/internal");
        let mut state = client::State::default();
        state.apps = Some(
            [
                (1, model::OwnedApp { app_id: 1, kind: "game".into(), ..Default::default() }),
                (2, model::OwnedApp { app_id: 2, kind: "music".into(), ..Default::default() }),
            ]
            .into_iter()
            .collect(),
        );
        let game = model::InstalledGame {
            app_id: 1,
            name: "Game".into(),
            library: sd.into(),
            install_dir: sd.join("steamapps/common/Game"),
            size_on_disk: 4096,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let ost = model::InstalledGame {
            app_id: 2,
            name: "OST".into(),
            library: sd.into(),
            install_dir: sd.join("steamapps/music/OST"),
            size_on_disk: 2048,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        assert!(library_storage_breakdown(&state, &[game.clone()], sd, None).is_none());
        assert!(library_storage_breakdown(&state, &[game.clone(), ost.clone()], internal, None).is_none());
        let both = library_storage_breakdown(&state, &[game, ost.clone()], sd, None).expect("mixed breakdown");
        assert!(both.contains("1"));
        let only_ost = library_storage_breakdown(&state, &[ost], Path::new("/card"), Some(sd)).expect("canonical match");
        assert!(only_ost.contains("1"));
    }
}
