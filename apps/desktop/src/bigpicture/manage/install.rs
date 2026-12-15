//! First installs share the game detail page's picker. Never treat a lost
//! copy or a failed download as an invitation to choose a new destination.
use super::*;
use crate::builtin::library::MainAction;
use model::DownloadPhase;
use crate::builtin::library::install_storage::{self, Picker, Probe};
use std::sync::{Arc, OnceLock, Weak};

fn accepts(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && super::super::handoff::focused(ui.ctx())
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
}

pub(super) fn entry(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, y: &mut f32, width: f32) -> bool {
    let st = &f.app.state;
    if f.app.demo || f.app.exiting || st.steam_id == 0 || st.phase != client::state::Phase::LoggedIn
        || st.playing == Some(id) || !f.app.local.incomplete_scans.is_empty()
        || st.launching == Some(id) || bp.slot.active(id) || super::progress::worker_active(st, id)
        || st.downloads.get(&id).is_some_and(|d| d.phase == DownloadPhase::Failed)
        || st.apps.as_ref().and_then(|a| a.get(&id)).is_none_or(|a| a.is_dlc())
        || f.app.local.installations.iter().any(|g| g.app_id == id)
    {
        return false;
    }
    let key = Id::unique(("bp-manage-install", st.steam_id, id));
    let online = st.online();
    if with_library(f.app, f.actions, |lib, cx| lib.action_for_copy(cx, id, None)) != Some(MainAction::Install) {
        return false;
    }
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y), vec2(width, 58.0 * f.s));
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
    fn observe(&mut self, title: &str, status: &str, usable: bool, chosen: bool, focused: bool) {
        let make = || Detail {
            title: title.to_owned(),
            status: status.to_owned(),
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
    y: &mut f32, picker: &mut Picker, chosen: &std::path::Path,
) -> Location {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(960.0 * s);
    let refresh = Id::unique(("bp-install-refresh", id));
    let owner = f.app.state.steam_id;
    let active = owner != 0 && !f.app.demo && !f.app.exiting
        && f.app.state.phase == client::state::Phase::LoggedIn && f.app.state.online() && accepts(bp, ui);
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
            let usable = !incomplete && probe.as_ref().is_ok_and(|(_, space)| space.require_peak(Some(0)).is_ok());
            let matches = picker.marks_selected(chosen, path, probe);
            let is_chosen = matches || (path == chosen && !usable);
            // A replacement at the same path must not inherit preferred focus.
            targets.add(key, usable, is_chosen);
            let selected = usable && matches;
            let folder = install_storage::destination(path, &f.app.local.steam_root, probe);
            let title = format!("{} · {folder}", index + 1);
            let status = if incomplete { t!("Scan incomplete").to_string() } else { install_storage::label(probe) };
            let hit = compact_row(bp, ui, f, key, Rect::from_min_size(pos2(left, *y), vec2(width, 62.0 * s)),
                if selected { icons::CHECK } else { icons::DRIVES }, &title, &status);
            details.observe(&title, &status, usable, is_chosen, hit.focused);
            if shown && !changed && !bp.focus.moved && hit.activated && let Some(choice) = bp.install.as_mut() {
                if !incomplete {
                    picker.select(&mut choice.1, path, probe);
                }
                if !usable {
                    f.actions.push(extensions::Action::Toast(status));
                }
                changed = true;
            }
            *y += 76.0 * s;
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
                f.t.text_dim,
                width,
                usize::MAX,
            )
            .bottom()
                + 14.0 * s;
        }
        if let Some(detail) = details.resolve(had_choice) {
            *y = paint::wrapped(ui.painter(), pos2(left, *y), &detail.title, w::font(18.0 * s),
                f.t.text_dim, width, usize::MAX).bottom() + 4.0 * s;
            if let Some(note) = status_detail(detail.usable, &detail.status) {
                *y = paint::wrapped(ui.painter(), pos2(left, *y), &note, w::font(18.0 * s),
                    f.t.text_dim, width, usize::MAX).bottom() + 14.0 * s;
            } else {
                *y += 10.0 * s;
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
            f.t.text_dim, width, usize::MAX).bottom() + 14.0 * s;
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
        missing.observe("1 · Internal", "64.0 GB free", true, false, false);
        assert_eq!(missing.resolve(true), None);

        // Focused target wins over chosen target and exposes its failure status.
        let mut focused_failed = Details::default();
        focused_failed.observe("1 · Internal", "64.0 GB free", true, true, false);
        focused_failed.observe("2 · SD Card", "Read-only folder", false, false, true);
        let detail = focused_failed.resolve(true).expect("focused target");
        assert_eq!(detail.title, "2 · SD Card");
        assert!(!detail.usable);
        assert_eq!(
            status_detail(detail.usable, &detail.status),
            Some(t!("Unavailable: {reason}", reason = "Read-only folder").to_string())
        );

        // Chosen failed drive stays visible when unfocused instead of falling back to another usable drive.
        let mut chosen_failed = Details::default();
        chosen_failed.observe("1 · Internal", "64.0 GB free", true, false, false);
        chosen_failed.observe("2 · SD Card", "Scan incomplete", false, true, false);
        let detail = chosen_failed.resolve(true).expect("chosen failed target");
        assert_eq!(detail.title, "2 · SD Card");
        assert_eq!(detail.status, "Scan incomplete");

        // Without an existing choice, resolve prefers usable over unusable, then first.
        let mut no_choice = Details::default();
        no_choice.observe("1 · Locked", "No permission", false, false, false);
        no_choice.observe("2 · Internal", " 42.5 GB free ", true, false, false);
        let detail = no_choice.resolve(false).expect("first usable target");
        assert_eq!(detail.title, "2 · Internal");
        assert_eq!(status_detail(detail.usable, &detail.status), Some("42.5 GB free".into()));
        assert_eq!(status_detail(true, "   "), None);
        assert_eq!(status_detail(false, "   "), Some(t!("Target unavailable").to_string()));
    }
}
