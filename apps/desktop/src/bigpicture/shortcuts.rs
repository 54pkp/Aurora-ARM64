//! Non-Steam games share the desktop library's local entries. Steam's list is
//! read only when the user asks to see it and no entries are preselected.

use super::paint::{self, Kind};
use super::screens::library_search::Query;
use super::screens::{apply_page_target, button, compact_row, empty, heading, library_search_box, page_target, with_library};
use super::{BigPicture, Frame, Page, Tab};
use egui::{Id, Rect, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use local::shortcuts::Shortcut;
use ui::icons;

struct Candidate {
    shortcut: Shortcut,
    name: String,
    label: String,
    added: bool,
    selected: bool,
}

pub(super) struct Picker {
    owner: u64,
    entries: Vec<Candidate>,
    previous_query: String,
    revision: u64,
    reveal: Option<usize>,
}

impl Picker {
    fn new(owner: u64, shortcuts: Vec<(Shortcut, bool)>, previous_query: String) -> Self {
        let mut entries: Vec<_> = shortcuts.into_iter().map(|(shortcut, new)| Candidate {
            name: shortcut.display_name(),
            label: String::new(),
            shortcut,
            added: !new,
            selected: false,
        }).collect();
        entries.sort_by_cached_key(|entry| (entry.added, entry.name.to_lowercase()));
        for group in entries.chunk_by_mut(|a, b| a.added == b.added && a.name.eq_ignore_ascii_case(&b.name)) {
            if group.len() > 1 {
                for (i, entry) in group.iter_mut().enumerate() {
                    // Source ID or local position, never the private command line.
                    let id = entry.shortcut.app_id;
                    entry.label = if id == 0 {
                        format!("#{} · {}", i + 1, entry.name)
                    } else {
                        format!("ID {id} · {}", entry.name)
                    };
                }
            }
        }
        Self { owner, entries, previous_query, revision: 0, reveal: None }
    }

    fn selected(&self) -> impl Iterator<Item = &Shortcut> {
        self.entries.iter().filter(|e| e.selected && !e.added).map(|e| &e.shortcut)
    }

    // Recheck on explicit confirmation. An updater may change the
    // target, profile or visibility after the user has opened the picker.
    fn confirm(&self, owner: u64, fresh: &[(Shortcut, bool)]) -> Option<Vec<Shortcut>> {
        if owner == 0 || self.owner != owner {
            return None;
        }
        let mut used = vec![false; fresh.len()];
        self.selected().map(|pick| {
            let index = fresh.iter().zip(&used).position(|((now, new), taken)| {
                !*taken && *new && pick.same_import(now)
            })?;
            used[index] = true;
            Some(fresh[index].0.clone())
        }).collect()
    }

    // Refresh never selects a new download. Carry explicit choices only
    // when the entire selection is still identical and available.
    fn refresh(&mut self, fresh: Vec<(Shortcut, bool)>, query: &Query) -> Option<&'static str> {
        let mut filtered = false;
        let mut next = Self::new(self.owner, fresh, std::mem::take(&mut self.previous_query));
        next.revision = self.revision.wrapping_add(1);
        let mut used = vec![false; self.entries.len()];
        for (index, entry) in next.entries.iter_mut().enumerate() {
            if entry.added {
                continue;
            }
            if let Some(old_index) = self.entries.iter().zip(&used).position(|(old, taken)| {
                !*taken && !old.added && old.shortcut.same_import(&entry.shortcut)
            }) {
                used[old_index] = true;
                entry.selected = self.entries[old_index].selected;
            } else if !entry.matches(query) {
                filtered = true;
            } else if next.reveal.is_none() {
                next.reveal = Some(index);
            }
        }
        let reset = self.selected().count() != next.selected().count();
        if reset {
            for entry in &mut next.entries {
                entry.selected = false;
            }
        }
        *self = next;
        if reset {
            Some(t!("The shortcut list changed. Review it and select again."))
        } else if filtered && self.reveal.is_none() {
            Some(t!("Clear the filter to see newly available shortcuts."))
        } else {
            None
        }
    }

    fn review_again(&mut self, fresh: Vec<(Shortcut, bool)>, query: &Query) {
        let _ = self.refresh(fresh, query);
        for entry in &mut self.entries {
            entry.selected = false;
        }
    }

    fn select_visible(&mut self, query: &Query, selected: bool) {
        for entry in &mut self.entries {
            if !entry.added && entry.matches(query) {
                entry.selected = selected;
            }
        }
    }
}

impl Candidate {
    fn matches(&self, query: &Query) -> bool {
        query.matches_any(&[&self.name, &self.label])
    }
}

#[derive(Clone, Copy)]
struct Imported {
    owner: u64,
    frame: u64,
    key: Id,
}

impl Imported {
    fn target(self, owner: u64, frame: u64, rows: &[crate::builtin::library::ShortcutRow]) -> Option<Id> {
        (owner != 0 && self.owner == owner && frame.checked_sub(self.frame).is_some_and(|age| age <= 1)
            && rows.iter().any(|row| row.key == self.key)).then_some(self.key)
    }
}

fn result_id() -> Id {
    Id::unique("bp-new-shortcut")
}

pub(super) fn import_id() -> Id {
    Id::unique("bp-shortcut-import")
}

pub(super) fn open_picker(bp: &mut BigPicture, f: &mut Frame) {
    if f.app.demo || super::identity::viewer(&f.app.state).is_none() {
        f.actions.push(Action::Toast(t!("Sign in to import your Steam shortcuts.").into()));
        return;
    }
    let shortcuts = with_library(f.app, f.actions, |lib, ctx| lib.steam_shortcuts(ctx)).unwrap_or_default();
    bp.shortcut_picker = Some(Picker::new(f.app.state.steam_id, shortcuts, std::mem::take(&mut bp.library_query)));
    bp.library_search_open = false;
    bp.focus.current = None;
    *bp.scroller("page") = Default::default();
}

pub(super) fn close_picker(bp: &mut BigPicture) -> bool {
    let Some(picker) = bp.shortcut_picker.take() else { return false };
    bp.library_query = picker.previous_query;
    bp.library_search_open = false;
    bp.scroll.remove(&format!("{}/page", Page::Tab(Tab::Library).key()));
    if bp.page() == Page::Tab(Tab::Library) {
        bp.focus.current = Some(import_id());
    }
    true
}

pub(super) fn picker(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> f32 {
    let mut picker = bp.shortcut_picker.take().expect("picker is open");
    if f.app.demo || super::identity::viewer(&f.app.state) != Some(picker.owner) {
        // Never restore another account's filter.
        bp.library_query.clear();
        bp.library_search_open = false;
        bp.scroll.remove(&format!("{}/page", Page::Tab(Tab::Library).key()));
        bp.focus.pause_frame();
        bp.focus.current = None;
        ui.ctx().request_repaint();
        return 0.0;
    }
    let open_search = f.x && accepts_input(bp, ui);
    if open_search {
        bp.focus.pause_frame();
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let mut y = top + 16.0 * s;
    heading(ui, f, &mut y, t!("Import from Steam"));

    let count = picker.selected().count();
    let confirm = t!("Import {n}", n = count);
    let query = Query::new(&bp.library_query);
    let mut x = left;
    let mut control = |bp: &mut BigPicture, key: &str, icon: &str, label: &str, kind: Kind| {
        if x > left && x + paint::pill_width(ui, true, label, s) > left + width {
            x = left;
            y += 82.0 * s;
        }
        let (r, hit) = button(bp, ui, f, Id::unique(("bp-pick", key)), pos2(x, y), 0.0, Some(icon), label, kind, None);
        x = r.right() + 14.0 * s;
        hit.activated && accepts_input(bp, ui)
    };
    let go = control(bp, "import", icons::DOWNLOAD, &confirm, if count == 0 { Kind::Muted } else { Kind::Primary });
    let mut selection_changed = false;
    let mut available = picker.entries.iter().filter(|e| !e.added && e.matches(&query)).peekable();
    if available.peek().is_some() {
        let all = available.all(|e| e.selected);
        let label = if all { t!("Deselect all") } else { t!("Select all") };
        if control(bp, "select", icons::CHECK, label, Kind::Secondary) {
            selection_changed = true;
            picker.select_visible(&query, !all);
            ui.ctx().request_repaint();
        }
    }
    let search = control(bp, "search", icons::SEARCH, t!("Filter"), Kind::Secondary);
    let refresh = control(bp, "refresh", icons::REFRESH, t!("Refresh"), Kind::Secondary);
    let cancel = control(bp, "cancel", icons::BACK, t!("Cancel"), Kind::Secondary);
    if search || open_search {
        bp.library_search_open = true;
        bp.osk.reset_focus();
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
    }
    if cancel {
        bp.shortcut_picker = Some(picker);
        close_picker(bp);
        ui.ctx().request_repaint();
        return 0.0;
    }
    if refresh && !selection_changed && !bp.library_search_open {
        if let Some(fresh) = with_library(f.app, f.actions, |lib, ctx| lib.steam_shortcuts(ctx))
            && let Some(hint) = picker.refresh(fresh, &query)
        {
            f.actions.push(Action::Toast(hint.into()));
        }
        bp.shortcut_picker = Some(picker);
        bp.focus.pause_frame();
        bp.focus.current = None;
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
        return 0.0;
    }
    y = library_search_box(bp, ui, f, y + 94.0 * s);
    let cleared = bp.library_query.is_empty() && !query.is_empty();
    let reveal = picker.reveal.take();
    let mut visible = Vec::new();
    for (index, entry) in picker.entries.iter_mut().enumerate() {
        if !cleared && !entry.matches(&query) {
            continue;
        }
        // A pointer press from before the refresh cannot select a new row at the same index.
        let id = Id::unique(("bp-shortcut-pick", picker.owner, picker.revision, index));
        if visible.is_empty() || reveal == Some(index) {
            bp.preferred = Some(id);
        }
        let (icon, status) = if entry.added {
            (icons::CHECK, t!("Already imported"))
        } else if entry.selected {
            (icons::CHECK, t!("Selected"))
        } else if entry.shortcut.hidden {
            (icons::CIRCLE, t!("hidden in Steam"))
        } else {
            (icons::CIRCLE, t!("Select"))
        };
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 66.0 * s));
        let label = if entry.label.is_empty() { &entry.name } else { &entry.label };
        if shortcut_hit(bp, ui, f, id, rect, icon, label, status) && reveal.is_none() && !cleared {
            selection_changed = true;
            if entry.added {
                f.actions.push(Action::Toast(t!("Already imported. Edit the program and launch options in Aurora’s desktop library.").into()));
            } else {
                entry.selected = !entry.selected;
                ui.ctx().request_repaint();
            }
        }
        y += 76.0 * s;
        visible.push(id);
    }
    // A row activation and Y may arrive in one frame. Never import the
    // previous selection while the user is changing it or clearing search.
    let confirm = (go || f.y) && !selection_changed && !cleared && reveal.is_none() && accepts_input(bp, ui);
    if confirm && count == 0 {
        f.actions.push(Action::Toast(t!("Select at least one shortcut before importing.").into()));
    }
    if confirm && count > 0 {
        let imported = with_library(f.app, f.actions, |lib, ctx| {
            if super::identity::viewer(ctx.state) != Some(picker.owner) {
                return None;
            }
            let fresh = lib.steam_shortcuts(ctx);
            let Some(picks) = picker.confirm(ctx.state.steam_id, &fresh) else {
                picker.review_again(fresh, &query);
                ctx.toast(t!("The shortcut list changed. Review it and select again."));
                return None;
            };
            // Import appends to the local list. Carry its actual key through
            // sorting; names can collide and a previous filter may hide it.
            let first_new = lib.shortcut_count();
            let n = lib.import_shortcuts(picks);
            if n == 0 {
                picker.review_again(fresh, &query);
                ctx.toast(t!("The shortcut list changed. Review it and select again."));
                return None;
            }
            ctx.toast(t!("Imported {n} non-Steam games from Steam", n = n));
            lib.shortcut_rows(ctx).get(first_new).map(|row| Imported {
                owner: picker.owner, frame: ui.ctx().cumulative_frame_nr(), key: row.key,
            })
        }).flatten();
        bp.focus.pause_frame();
        bp.focus.current = None;
        bp.shortcut_picker = Some(picker);
        if let Some(result) = imported {
            close_picker(bp);
            bp.library_query.clear();
            ui.ctx().data_mut(|d| d.insert_temp(result_id(), result));
        }
        *bp.scroller("page") = Default::default();
        ui.ctx().request_repaint();
        return 0.0;
    }

    if bp.library_search_open || reveal.is_some() {
        bp.focus.current = None;
    } else {
        let jump = page_target(bp, f, 1, 76.0 * s, visible.iter().copied());
        apply_page_target(bp, jump);
    }
    if visible.is_empty() {
        bp.preferred = Some(if bp.library_query.is_empty() { Id::unique(("bp-pick", "refresh")) } else { Id::unique("bp-lib-clear") });
        let title = if picker.entries.is_empty() { t!("Steam has no non-Steam games for this account.") } else { t!("No matching games") };
        empty(bp, ui, f, y, icons::CONTROLLER, title, "", None);
        y += 340.0 * s;
    }
    bp.shortcut_picker = Some(picker);
    y - top + 30.0 * s
}

fn accepts_input(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && super::handoff::focused(ui.ctx())
        && !bp.library_search_open && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
}

// Keep offscreen rows reachable without laying out their text.
fn shortcut_hit(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id, rect: Rect, icon: &str, name: &str, status: &str) -> bool {
    if !ui.clip_rect().intersects(rect) {
        bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
        return false;
    }
    compact_row(bp, ui, f, id, rect, icon, name, status).activated && accepts_input(bp, ui)
}

pub(super) fn matching_rows(bp: &BigPicture, f: &mut Frame) -> (Vec<crate::builtin::library::ShortcutRow>, bool) {
    let mut rows = with_library(f.app, f.actions, |lib, ctx| lib.shortcut_rows(ctx)).unwrap_or_default();
    let no_games = rows.is_empty();
    let query = Query::new(&bp.library_query);
    rows.sort_by_cached_key(|g| g.name.to_lowercase());
    // Same-name profiles have different launch keys. Don't modify saved titles.
    for group in rows.chunk_by_mut(|a, b| a.name.eq_ignore_ascii_case(&b.name)) {
        if group.len() > 1 {
            for (i, row) in group.iter_mut().enumerate() {
                row.name = format!("#{} · {}", i + 1, row.name);
            }
        }
    }
    rows.retain(|g| query.matches(&g.name));
    (rows, no_games)
}

fn shortcut_error(error: &str) -> String {
    if error.starts_with("program file unavailable: ") {
        t!("Program not found. Reconnect the drive or edit the program path in Aurora’s desktop library.").into()
    } else if error.starts_with("working directory not found: ") {
        t!("Start folder not found. Reconnect the drive or edit the start folder in Aurora’s desktop library.").into()
    } else if error.starts_with("couldn't start ") {
        t!("Could not start the shortcut. Check its program, permissions and launch options.").into()
    } else if error.starts_with("couldn't create the Proton prefix: ") {
        t!("Could not create the Proton environment. Check free space and write access.").into()
    } else if error == "Windows games need a Steam install for Proton" {
        t!("The Steam library used for Proton is unavailable. Check the library folder.").into()
    } else if error == "No Proton is installed. Install one in Steam (Library → Tools → Proton)." {
        t!("No compatible Proton installation was found. Check the library drive and installed tools.").into()
    } else if error == "no data folder" {
        t!("Could not find Aurora’s data folder. Check access to your home folder.").into()
    } else {
        i18n::tr_dyn(error)
    }
}

pub(super) fn games(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    top: f32,
    mut y: f32,
    rows: Vec<crate::builtin::library::ShortcutRow>,
    no_games: bool,
) -> f32 {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let pending = ui.ctx().data_mut(|d| {
        let pending = d.get_temp::<Imported>(result_id());
        if pending.is_some() {
            d.remove::<Imported>(result_id());
        }
        pending
    });
    let target = pending.and_then(|p| p.target(f.app.state.steam_id, ui.ctx().cumulative_frame_nr(), &rows));
    bp.preferred = Some(target.or_else(|| rows.first().map(|row| row.key)).unwrap_or_else(|| {
        if bp.library_query.is_empty() { import_id() } else { Id::unique("bp-lib-clear") }
    }));

    if rows.is_empty() {
        let (title, body) = if no_games {
            (t!("No non-Steam games yet"), t!("Choose which shortcuts to import from Steam."))
        } else {
            (t!("No matching games"), t!("Try clearing the search filter."))
        };
        empty(bp, ui, f, y, icons::CONTROLLER, title, body, None);
        return y - top + 350.0 * s;
    }
    let jump = page_target(bp, f, 1, 86.0 * s, rows.iter().map(|row| row.key));
    for row in rows {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 76.0 * s));
        let (icon, status) = match (bp.in_game(), row.running) {
            (true, true) => (icons::PLAY, t!("Return to game")),
            (true, false) => (icons::LIST, t!("Current game menu")),
            (false, true) => (icons::CONTROLLER, t!("Running")),
            (false, false) => (icons::PLAY, t!("Play")),
        };
        let clicked = shortcut_hit(bp, ui, f, row.key, rect, icon, &row.name, status);
        y += 86.0 * s;
        if pending.is_some() {
            continue; // No click-through, including if the imported row was removed.
        }
        if clicked && bp.in_game() {
            if row.running {
                bp.leave(ui.ctx());
            } else {
                bp.open_menu(f.now);
            }
        } else if clicked && !row.running {
            with_library(f.app, f.actions, |lib, ctx| {
                if let Err(error) = lib.request_shortcut(row.key, ui.ctx(), ctx) {
                    ctx.toast(shortcut_error(&error));
                }
            });
        }
    }
    if pending.is_some() {
        if target.is_none() {
            bp.preferred = Some(import_id());
        }
        // Focus::end reveals the preferred row, even below the viewport.
        bp.focus.current = None;
        bp.focus.by_pointer = false;
    } else {
        apply_page_target(bp, jump);
    }
    y - top + 30.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_refresh_reveals_a_new_download_without_selecting_it() {
        let entry = |id, title: &str| Shortcut {
            app_id: id, name: title.into(), exe: "/example".into(), ..Default::default()
        };
        let old = entry(1, "已有");
        let new = entry(2, "新下载");
        let mut picker = Picker::new(7, vec![(old.clone(), true)], "prior".into());
        picker.entries[0].selected = true;
        let query = Query::new("新下载");
        assert!(picker.refresh(vec![(old.clone(), true), (new.clone(), true)], &query).is_none());
        let revealed = picker.reveal.unwrap();
        assert_eq!(picker.entries[revealed].shortcut.app_id, 2);
        assert!(!picker.entries[revealed].selected);
        assert_eq!(picker.selected().map(|s| s.app_id).collect::<Vec<_>>(), [1]);
        assert_eq!(picker.previous_query, "prior");
        picker.entries[revealed].selected = true;
        // Don't silently turn an explicitly selected batch into a partial one.
        assert!(picker.refresh(vec![(new, true)], &query).is_some());
        assert_eq!(picker.selected().count(), 0);
        assert_eq!(picker.revision, 2);
    }

    #[test]
    fn imported_result_targets_the_new_row_only_for_this_account_and_frame() {
        use crate::builtin::library::ShortcutRow;
        let key = Id::unique("new");
        let old = ShortcutRow { key: Id::unique("old"), name: "同名".into(), running: false };
        let new = ShortcutRow { key, name: old.name.clone(), running: false };
        let result = Imported { owner: 42, frame: 10, key };
        let rows = [old, new];
        assert_eq!(result.target(42, 11, &rows), Some(key));
        assert_eq!(result.target(42, 11, &rows[..1]), None);
        assert_eq!(result.target(7, 11, &rows), None);
        assert_eq!(result.target(42, 12, &rows), None);
    }

    #[test]
    fn shortcut_confirmation_rejects_replaced_deleted_and_wrong_account() {
        let make = |id| Shortcut {
            name: "同名".into(), app_id: id, exe: "/fake/运行 程序".into(),
            launch_options: format!("WRAP=1 %command% --profile {id}"), start_dir: "/fake/工作 目录".into(),
            ..Default::default()
        };
        let a = make(1);
        let b = make(2);
        let mut picker = Picker::new(42, vec![(a.clone(), true), (b.clone(), true)], String::new());
        picker.entries[0].selected = true;
        assert!(picker.confirm(7, &[(a.clone(), true)]).is_none());
        assert!(picker.confirm(42, &[(b.clone(), true)]).is_none());
        assert!(picker.confirm(42, &[(a.clone(), false)]).is_none());
        for field in 0..6 {
            let mut edited = a.clone();
            match field {
                0 => edited.exe.push('2'),
                1 => edited.start_dir.push('2'),
                2 => edited.launch_options.push_str(" --updated"),
                3 => edited.app_id += 1,
                4 => edited.hidden = true,
                _ => edited.name.push('2'),
            }
            assert!(picker.confirm(42, &[(edited, true)]).is_none());
        }
        let mut with_icon = a.clone();
        with_icon.icon = "updated".into();
        let picks = picker.confirm(42, &[(b.clone(), true), (with_icon, true)]).unwrap();
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].launch_options, a.launch_options);
        assert_eq!(picks[0].start_dir, a.start_dir);
        picker.entries[1].selected = true;
        assert!(picker.confirm(42, &[(a, true)]).is_none());
    }

    #[test]
    fn mixed_search_selects_only_visible_new_shortcuts() {
        let sample = |name: &str, args: &str| Shortcut { name: name.into(), exe: "/sample".into(), launch_options: args.into(), ..Default::default() };
        let mut picker = Picker::new(
            1,
            vec![
                (sample("星河 Test", "one"), true),
                (sample("星河 Test", "two"), true),
                (sample("星河 Test", "existing"), false),
                (sample("星河", "other"), true),
            ],
            String::new(),
        );
        let query = Query::new("xh TEST");
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&query, true);
        assert_eq!(picker.selected().map(|s| s.launch_options.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        picker.select_visible(&query, false);
        assert_eq!(picker.selected().count(), 0);
    }

    #[test]
    fn shortcuts_require_explicit_selection_and_exclude_existing_games() {
        let shortcut = |name: &str| Shortcut { name: name.into(), exe: "/test".into(), ..Default::default() };
        let mut picker = Picker::new(10, vec![(shortcut("Added"), false), (shortcut("New"), true)], "old".into());
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new("added"), true);
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new("new"), true);
        assert_eq!(picker.selected().count(), 1);
        picker.select_visible(&Query::new(""), false);
        assert_eq!(picker.selected().count(), 0);
        picker.select_visible(&Query::new(""), true);
        assert_eq!(picker.selected().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["New"]);
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.shortcut_picker = Some(picker);
        bp.library_query = "filter".into();
        bp.back(0.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert!(bp.shortcut_picker.is_none());
        assert_eq!(bp.library_query, "old");
    }

    #[test]
    fn duplicate_shortcuts_preserve_and_confirm_one_to_one() {
        let make = |name: &str| Shortcut {
            app_id: 9, name: name.into(), exe: "/dup".into(), ..Default::default()
        };
        let a = make("Dup");
        let b = make("Other");

        // Unchanged duplicates keep the exact selected row without a false reset.
        let mut picker = Picker::new(7, vec![(a.clone(), true), (a.clone(), true)], String::new());
        picker.entries[1].selected = true;
        assert!(picker.refresh(vec![(a.clone(), true), (a.clone(), true)], &Query::new("")).is_none());
        assert!(!picker.entries[0].selected && picker.entries[1].selected);

        // Removing another selected shortcut must not implicitly select an unselected duplicate.
        let mut picker = Picker::new(7, vec![(a.clone(), true), (a.clone(), true), (b, true)], String::new());
        picker.entries[0].selected = true;
        picker.entries[2].selected = true;
        assert!(picker.refresh(vec![(a.clone(), true), (a.clone(), true)], &Query::new("")).is_some());
        assert_eq!(picker.selected().count(), 0);

        // Adding a duplicate reveals it without selecting it, and confirm matches 1-to-1.
        let mut picker = Picker::new(7, vec![(a.clone(), true)], String::new());
        picker.entries[0].selected = true;
        assert!(picker.refresh(vec![(a.clone(), true), (a.clone(), true)], &Query::new("")).is_none());
        assert_eq!(picker.selected().count(), 1);
        assert_eq!(picker.reveal, Some(1));
        assert!(picker.entries[0].selected && !picker.entries[1].selected);

        picker.entries[1].selected = true;
        assert!(picker.confirm(7, &[(a.clone(), true)]).is_none());
        assert_eq!(picker.confirm(7, &[(a.clone(), true), (a.clone(), true)]).unwrap().len(), 2);
        picker.review_again(vec![(a.clone(), true), (a, true)], &Query::new(""));
        assert_eq!(picker.selected().count(), 0);
    }
}
