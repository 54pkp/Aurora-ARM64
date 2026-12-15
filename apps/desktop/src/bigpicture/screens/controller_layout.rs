//! Local, per-game layout chooser. No controller discovery, downloads or live commands.
use super::{BigPicture, Frame, Page, compact_row, heading, paint};
use crate::odin_resume::{Input, InputStamp};
use std::path::{Path, PathBuf};
use crate::bigpicture::{focus::Place, handoff, settings::game_input::{self, Item, Selection, Visit}};
use client::{BindingChoice, LayoutDocument};
use egui::{Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use ui::{icons, widgets as w};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Closed,
    Loading,
    Browse,
    Preview,
    Confirm,
    Verified,
    Keep(client::LayoutRequest),
    Failed,
}

enum Notice {
    Saved,
    Kept,
}

enum Reply {
    Items(Vec<Item>),
    Document(Option<Preview>),
    Checked(bool),
}

// Compile once on the existing reader thread. The UI still translates
// native-action placeholders using the active language at render time.
struct Preview {
    document: LayoutDocument,
    native: usize,
    rows: Vec<(&'static str, Vec<Option<String>>)>,
}

impl Preview {
    fn new(document: LayoutDocument) -> Self {
        let native = document.native_actions().len();
        let mut rows = Vec::new();
        for (control, outputs) in document.legacy_map().0 {
            for part in outputs.chunks(4) {
                let values = part.iter().map(|output| match output {
                    client::Output::Native(..) => None,
                    _ => Some(output.display_label()),
                }).collect();
                rows.push((control.name(), values));
            }
        }
        Self { document, native, rows }
    }
}

#[derive(Default)]
pub(in crate::bigpicture) struct Picker {
    selection: Selection,
    view: View,
    epoch: u64,
    displayed: Option<u64>,
    pending: Option<Receiver<Reply>>,
    verifying: bool,
    pads: Option<usize>,
    document: Option<Preview>,
    notice: Option<Notice>,
    return_choice: Option<BindingChoice>,
    return_to_entry: bool,
    displayed_request: Option<client::LayoutRequest>,
    root: PathBuf,
    seen: u64,
    wake: Option<InputStamp>,
}

impl Picker {
    fn continuous(&mut self, root: &Path, frame: u64, wake: Option<InputStamp>) -> bool {
        if self.root.as_path() != root || wake != self.wake || frame < self.seen || frame > self.seen.saturating_add(1) {
            return false;
        }
        self.seen = frame;
        true
    }

    fn switch(&mut self, view: View) {
        self.pending = None;
        self.verifying = false;
        self.displayed_request = None;
        self.epoch = self.epoch.wrapping_add(1);
        self.view = view;
    }

    // Invalidate approvals before poll(), including a verification that has
    // already replied. A steady zero count must still allow touch controls.
    fn sync_devices(&mut self, pads: usize) -> bool {
        let Some(previous) = self.pads.replace(pads) else { return false };
        if previous == pads {
            return false;
        }
        self.displayed = None;
        self.displayed_request = None;
        if matches!(self.view, View::Confirm | View::Keep(_) | View::Verified)
            || (self.view == View::Loading && self.verifying)
        {
            self.back();
        }
        true
    }

    fn review_keep(&mut self, pending: Option<client::LayoutRequest>) {
        if let View::Keep(request) = self.view && pending != Some(request) {
            self.back();
        }
    }

    // Preserve the visit's undo only. A drawer or loss of focus cancels
    // the prompt and its worker before any result can be collected.
    fn interrupt(&mut self) {
        self.switch(View::Closed);
        self.displayed = None;
        self.selection.items.clear();
        self.selection.preview = None;
        self.document = None;
        self.notice = None;
        self.return_choice = None;
        self.return_to_entry = true;
    }

    pub(in crate::bigpicture) fn back(&mut self) -> bool {
        if self.view == View::Closed {
            return false;
        }
        if self.view == View::Confirm {
            self.switch(View::Preview);
            return true;
        }
        let next = if self.view == View::Browse || self.selection.items.is_empty() {
            View::Closed
        } else {
            View::Browse
        };
        self.return_to_entry = next == View::Closed;
        self.return_choice = self.selection.preview.take().map(|entry| entry.choice);
        self.document = None;
        if self.return_to_entry {
            self.selection.items.clear();
            self.notice = None;
        }
        self.switch(next);
        true
    }

    // Each request has a private receiver. Closing or replacing the picker
    // drops that receiver, even for the same app and a same-named layout.
    fn load(&mut self, ctx: &egui::Context, read: impl FnOnce() -> Reply + Send + 'static) {
        self.switch(View::Loading);
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        if std::thread::Builder::new().name("bp-local-layout".into()).spawn(move || {
            if tx.send(read()).is_ok() {
                ctx.request_repaint();
            }
        }).is_err() {
            self.switch(View::Failed);
        }
    }

    fn poll(&mut self) {
        let Some(receiver) = self.pending.as_ref() else { return };
        match receiver.try_recv() {
            Ok(Reply::Items(items)) => {
                self.selection.items = items;
                self.switch(View::Browse);
            }
            Ok(Reply::Document(Some(doc))) => {
                self.document = Some(doc);
                self.switch(View::Preview);
            }
            Ok(Reply::Checked(matched)) => self.switch(if self.verifying && matched { View::Verified } else { View::Failed }),
            Ok(Reply::Document(None)) | Err(TryRecvError::Disconnected) => self.switch(View::Failed),
            Err(TryRecvError::Empty) => {}
        }
    }

    fn preview(&mut self, ui: &Ui, f: &Frame, visit: Visit) {
        let verifying = self.view == View::Confirm;
        if !verifying {
            self.document = None;
            self.notice = None;
        }
        let Some(entry) = self.selection.preview.as_ref() else { return };
        let choice = entry.choice.clone();
        if matches!(choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)) {
            self.switch(View::Failed);
        } else if choice == BindingChoice::Auto {
            self.switch(if verifying { View::Verified } else { View::Preview });
        } else {
            let root = f.app.local.steam_root.clone();
            let selected = entry.clone();
            let previous = self.document.take();
            self.load(ui.ctx(), move || {
                let read = client::binding_document(&choice, &root, model::account_id(visit.owner), visit.game);
                if verifying {
                    Reply::Checked(previous.zip(read).is_some_and(|(preview, doc)| preview.document == doc))
                } else {
                    Reply::Document(read.filter(|doc| {
                        selected.matches_header(doc.title(), doc.mappings().str("controller_type"))
                    }).map(Preview::new))
                }
            });
            self.verifying = verifying && self.view == View::Loading;
        }
    }
}

fn visit(bp: &BigPicture, f: &Frame, game: AppId) -> Option<Visit> {
    let owner = f.app.state.steam_id;
    (bp.page() == Page::Controller(game) && !f.app.exiting && !f.app.demo && f.app.state.account != "demo" && owner != 0 && model::account_id(owner) != 0 && game != 0
        && f.app.state.phase == client::state::Phase::LoggedIn)
        .then_some(Visit { owner, game, opened: bp.page_since.to_bits() })
}

fn note(ui: &Ui, f: &Frame, y: &mut f32, label: &str) {
    let r = paint::wrapped(ui.painter(), pos2(f.view.left() + f.pad, *y), label,
        w::font(18.0 * f.s), f.t.text_dim, f.view.width() - 2.0 * f.pad, 4);
    *y = r.bottom() + 10.0 * f.s;
}

fn show_document(
    doc: &Preview, bp: &mut BigPicture, ui: &Ui, f: &Frame, y: &mut f32, key: impl Fn(usize) -> Id,
) {
    if doc.native > 0 {
        note(ui, f, y, &format!("{} · {}", t!("Game actions"), doc.native));
    }
    for (index, (name, outputs)) in doc.rows.iter().enumerate() {
        let values = outputs.iter().map(|value| value.as_deref().unwrap_or_else(|| t!("Game actions")))
            .collect::<Vec<_>>().join(" + ");
        // Register every mapping, including those outside the clip. D-pad
        // navigation can then reveal them without a wheel or a right stick.
        let top = *y;
        note(ui, f, y, &format!("{name}  →  {values}"));
        let row = Rect::from_min_size(pos2(f.view.left() + f.pad, top),
            vec2(f.view.width() - 2.0 * f.pad, *y - top));
        let hit = bp.focus.item(ui, key(index + 2), row, ui.clip_rect(), Place::Page);
        if hit.focused {
            bp.focus.ring_around(row, 6.0 * f.s);
        }
    }
    if doc.rows.is_empty() && doc.native == 0 {
        note(ui, f, y, t!("No mappings to preview."));
    }
}

fn interactive(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && handoff::focused(ui.ctx()) && bp.menu.is_none()
        && bp.quick_access.is_none() && !bp.launch_dialog
}

pub(super) fn entry(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, rect: Rect) {
    let Some(scope) = visit(bp, f, id) else { return };
    let entry_id = Id::unique(("layout-open", id));
    if interactive(bp, ui) && std::mem::take(&mut bp.settings.layout.return_to_entry) {
        bp.focus.current = None;
        bp.focus.moved = true;
        bp.preferred = Some(entry_id);
    }
    let hit = compact_row(bp, ui, f, entry_id, rect,
        icons::CONTROLLER, t!("Local layouts"), "");
    if hit.activated && !bp.focus.moved && interactive(bp, ui) {
        let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
        let wake = input.as_ref().map(Input::stamp);
        if input.as_ref().zip(wake).is_some_and(|(source, stamp)| !source.accepts(stamp)) {
            return;
        }
        let root = f.app.local.steam_root.clone();
        let picker = &mut bp.settings.layout;
        if picker.root != root || picker.wake != wake {
            *picker = Picker::default();
        }
        picker.root = root.clone();
        picker.seen = ui.ctx().cumulative_frame_nr();
        picker.wake = wake;
        picker.pads = Some(bp.pads);
        picker.selection.bind(scope, &client::app_binding(id));
        picker.selection.items.clear();
        picker.load(ui.ctx(), move || Reply::Items(game_input::catalog(
            client::managed_options(&root, model::account_id(scope.owner), id),
        )));
        ui.ctx().request_repaint();
    }
}

fn with_settings<R>(
    f: &mut Frame, scope: Visit, op: impl FnOnce(&mut crate::builtin::settings::Settings) -> R,
) -> Option<R> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions: f.actions,
    };
    app.registry.with_ext::<crate::builtin::settings::Settings, _>("settings", env, |settings, ctx| {
        (ctx.state.steam_id == scope.owner && ctx.state.phase == client::state::Phase::LoggedIn)
            .then(|| op(settings))
    }).flatten()
}

pub(super) fn page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32, id: AppId) -> Option<f32> {
    let mut picker = std::mem::take(&mut bp.settings.layout);
    if picker.view == View::Closed {
        bp.settings.layout = picker;
        return None;
    }
    // Never let a stale activation land on a controller-mode row underneath.
    let Some(scope) = visit(bp, f, id) else { return Some(0.0) };
    let saved = client::app_binding(id);
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let wake = input.as_ref().map(Input::stamp);
    if picker.selection.bind(scope, &saved)
        || !picker.continuous(&f.app.local.steam_root, ui.ctx().cumulative_frame_nr(), wake)
        || input.as_ref().zip(wake).is_some_and(|(source, stamp)| !source.accepts(stamp))
    {
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    if !interactive(bp, ui) {
        picker.interrupt();
        bp.settings.layout = picker;
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    let before = picker.epoch;
    let devices_changed = picker.sync_devices(bp.pads);
    if matches!(picker.view, View::Keep(_)) {
        let pending = with_settings(f, scope, |settings| settings.pending_auto_apply(scope.owner, id)).flatten();
        picker.review_keep(pending);
    }
    let s = f.s;
    let mut y = top + 12.0 * s;
    let step = 58.0 * s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let rect = |y| Rect::from_min_size(pos2(left, y), vec2(width, step - 6.0 * s));
    let epoch = picker.epoch;
    let ready = picker.displayed.replace(epoch) == Some(epoch) && !bp.focus.moved;
    let key = |slot: usize| Id::unique(("bp-local-layout", scope.owner, id, scope.opened, epoch, slot));
    heading(ui, f, &mut y, t!("Local layouts"));
    bp.bg_want = Some(id);
    bp.preferred = Some(key(0));
    let cancel = compact_row(bp, ui, f, key(0), rect(y), icons::CARET_LEFT, t!("Back"), "");
    y += step;
    if cancel.activated {
        picker.back();
    } else {
        match picker.view {
            View::Loading => note(ui, f, &mut y, t!("Loading…")),
            View::Failed => note(ui, f, &mut y, t!("Layout unavailable. Reopen the list to refresh.")),
            View::Keep(request) => {
                note(ui, f, &mut y, &picker.selection.describe_choice(&saved));
                note(ui, f, &mut y, t!("The download can finish without changing this game's layout."));
                let confirm = compact_row(bp, ui, f, key(1), rect(y), icons::CHECK, t!("Keep current layout"), "");
                y += step;
                if ready && confirm.activated {
                    let mut keep = || with_settings(f, scope, |settings| {
                        settings.keep_game_layout(scope.owner, request)
                    }).unwrap_or(false);
                    let kept = request.app_id == id && match (input.as_ref(), wake) {
                        (Some(input), Some(stamp)) => input.if_current(stamp, keep).unwrap_or(false),
                        (None, None) => keep(),
                        _ => false,
                    };
                    picker.notice = kept.then_some(Notice::Kept);
                    picker.switch(if kept { View::Browse } else { View::Failed });
                }
            }
            View::Browse => {
                if let Some(notice) = &picker.notice {
                    note(ui, f, &mut y, match notice {
                        Notice::Saved => t!("Local layout preference updated."),
                        Notice::Kept => t!("Current layout kept."),
                    });
                }
                let request = with_settings(f, scope, |settings| settings.pending_auto_apply(scope.owner, id)).flatten();
                let keep = request.filter(|request| {
                    let row = Id::unique((key(usize::MAX), request.request_id));
                    let hit = compact_row(bp, ui, f, row, rect(y), icons::CONTROLLER,
                        t!("Cancel automatic layout change"), "");
                    y += step;
                    hit.activated && ready && picker.displayed_request == Some(*request)
                });
                picker.displayed_request = request;
                let undo = picker.selection.undo.is_some() && {
                    let hit = compact_row(bp, ui, f, key(1), rect(y), icons::REFRESH, t!("Undo layout change"), "");
                    y += step;
                    hit.activated
                };
                if let Some(choice) = picker.return_choice.take()
                    && let Some(i) = picker.selection.items.iter().position(|item| item.choice == choice)
                {
                    bp.focus.current = None;
                    bp.focus.moved = true;
                    bp.preferred = Some(key(i + 2));
                }
                let mut pick = None;
                for (i, item) in picker.selection.items.iter().enumerate() {
                    let icon = if item.choice == saved { icons::CHECK } else { icons::CONTROLLER };
                    let label = format!("{}. {}", i + 1, item.label());
                    if compact_row(bp, ui, f, key(i + 2), rect(y), icon, &label, &item.kind).activated {
                        pick = Some(i);
                    }
                    y += step;
                }
                if let Some(request) = keep {
                    picker.switch(View::Keep(request));
                } else if ready && (if undo {
                    picker.selection.select_previous()
                } else {
                    pick.is_some_and(|index| picker.selection.select(index))
                }) {
                    picker.preview(ui, f, scope);
                }
            }
            View::Preview | View::Confirm => {
                if let Some(item) = &picker.selection.preview {
                    let selection = &picker.selection;
                    let target = selection.describe_choice(&item.choice);
                    if item.choice == saved {
                        note(ui, f, &mut y, &target);
                    } else {
                        let current = selection.describe_choice(&saved);
                        note(ui, f, &mut y, &format!("{current}  →  {target}"));
                    }
                    note(ui, f, &mut y, t!("Shared by local accounts and controllers for this game."));
                    note(ui, f, &mut y, t!("In-game layout support depends on the game and launch method."));
                    let confirm = picker.view == View::Confirm;
                    let label = if confirm { t!("Confirm layout change") } else { t!("Apply") };
                    let change = item.choice != saved && {
                        let hit = compact_row(bp, ui, f, key(1), rect(y), icons::CHECK, label, "");
                        y += step;
                        hit.activated && ready
                    };
                    if let Some(doc) = &picker.document {
                        show_document(doc, bp, ui, f, &mut y, key);
                    } else if item.choice == BindingChoice::Auto {
                        note(ui, f, &mut y, t!("Use the default settings"));
                    }
                    if change {
                        if confirm {
                            picker.preview(ui, f, scope);
                        } else {
                            picker.switch(View::Confirm);
                        }
                    }
                }
            }
            View::Closed | View::Verified => {}
        }
    }
    // The visible Back row, like B, must retire a queued verification before
    // polling it. Only the explicit second action can arm View::Verified.
    picker.poll();
    if picker.view == View::Verified {
        let mut commit = || picker.selection.commit(scope, &saved, |choice| {
            with_settings(f, scope, |settings| settings.save_controller_layout(scope.owner, id, &saved, choice))
                .unwrap_or(false)
        });
        let ok = match (input, wake) {
            (Some(input), Some(stamp)) => input.if_current(stamp, commit).unwrap_or(false),
            (None, None) => commit(),
            _ => false,
        };
        picker.notice = ok.then_some(Notice::Saved);
        if ok {
            picker.return_choice = Some(client::app_binding(id));
        }
        picker.document = None;
        picker.switch(if ok { View::Browse } else { View::Failed });
    }
    if before != picker.epoch || devices_changed {
        ui.ctx().request_repaint();
    }
    bp.settings.layout = picker;
    Some(y - top + 64.0 * s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_keeps_all_outputs_from_the_active_preset() {
        let doc = LayoutDocument::parse(r#"
            "controller_mappings" {
                "group" {
                    "id" "1"
                    "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" {
                        "binding" "mouse_button LEFT"
                        "binding" "mouse_button RIGHT"
                        "binding" "mouse_button MIDDLE"
                        "binding" "mouse_button 4"
                        "binding" "mouse_button 5"
                    } } } } }
                }
                "preset" { "id" "0" "group_source_bindings" { "1" "button_diamond active" } }
            }
        "#).unwrap();
        let preview = Preview::new(doc);
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.rows[0].0, "A");
        assert_eq!(preview.rows[0].1.len(), 4);
        assert_eq!(preview.rows[1].1, vec![Some(client::Output::MouseButton(5).display_label())]);
    }

    #[test]
    fn closing_an_overlay_preserves_undo_but_not_pending_approval() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker { view: View::Loading, pending: Some(rx), ..Default::default() };
        picker.selection.undo = Some(BindingChoice::Auto);
        tx.send(Reply::Checked(true)).unwrap();
        picker.interrupt();
        picker.poll();
        assert!(picker.view == View::Closed && picker.return_to_entry);
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
        assert!(tx.send(Reply::Checked(true)).is_err());
    }

    #[test]
    fn returning_to_the_catalog_tracks_the_choice_then_the_entry() {
        let mut picker = Picker { view: View::Confirm, ..Default::default() };
        picker.selection.items = game_input::catalog(Vec::new());
        assert!(picker.selection.select(0));
        assert!(picker.back() && picker.view == View::Preview);
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.return_choice, Some(BindingChoice::Auto));
        assert!(!picker.return_to_entry);
        assert!(picker.back() && picker.view == View::Closed);
        assert!(picker.return_to_entry && picker.return_choice.is_none());
    }

    #[test]
    fn a_pending_layout_read_cannot_cross_a_root_change_or_frame_gap() {
        let mut picker = Picker { root: PathBuf::from("first"), seen: 10, ..Default::default() };
        assert!(picker.continuous(Path::new("first"), 11, None));
        assert!(!picker.continuous(Path::new("next"), 11, None));
        assert!(!picker.continuous(Path::new("first"), 13, None));
        assert!(!picker.continuous(Path::new("first"), 11, Some(InputStamp::default())));
    }

    #[test]
    fn cancelling_a_queued_verification_drops_the_document_before_poll() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker { view: View::Loading, pending: Some(rx), ..Default::default() };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.document = Some(Preview::new(LayoutDocument::automatic()));
        tx.send(Reply::Checked(true)).unwrap();
        assert!(picker.back());
        picker.poll();
        assert!(picker.view == View::Browse && picker.document.is_none() && picker.pending.is_none());
    }

    #[test]
    fn cancelled_load_cannot_replace_the_next_preview() {
        let mut picker = Picker::default();
        let (late, first) = mpsc::channel();
        picker.pending = Some(first);
        picker.view = View::Loading;
        assert!(picker.back());
        let (current, next) = mpsc::channel();
        picker.pending = Some(next);
        picker.view = View::Loading;
        assert!(late.send(Reply::Document(None)).is_err());
        current.send(Reply::Items(vec![Item {
            choice: BindingChoice::Auto, title: String::new(), kind: String::new(),
        }])).unwrap();
        picker.poll();
        assert!(picker.view == View::Browse);
        assert!(picker.selection.select(0));
        assert_eq!(picker.selection.preview.as_ref().unwrap().choice, BindingChoice::Auto);
        assert!(picker.back() && picker.selection.preview.is_none());
    }

    #[test]
    fn steady_zero_gamepads_keeps_fallback_confirmation_available() {
        let mut picker = Picker {
            view: View::Confirm,
            displayed: Some(0),
            pads: Some(0),
            ..Default::default()
        };
        assert!(!picker.sync_devices(0));
        assert!(picker.view == View::Confirm);
        assert_eq!(picker.displayed, Some(0));
        assert_eq!(picker.pads, Some(0));
    }

    #[test]
    fn disconnecting_last_gamepad_disarms_confirm_but_keeps_preview_fallback() {
        let mut picker = Picker {
            view: View::Confirm,
            displayed: Some(0),
            document: Some(Preview::new(LayoutDocument::automatic())),
            pads: Some(1),
            ..Default::default()
        };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Auto);
        assert!(picker.selection.select(0));
        assert!(picker.sync_devices(0));
        assert!(picker.view == View::Preview);
        assert!(picker.displayed.is_none());
        assert!(picker.document.is_some());
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
        assert_eq!(picker.pads, Some(0));
    }

    #[test]
    fn connecting_a_gamepad_cancels_in_flight_verification_before_poll() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading,
            pending: Some(rx),
            verifying: true,
            pads: Some(0),
            ..Default::default()
        };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Auto);
        assert!(picker.selection.select(0));
        tx.send(Reply::Checked(true)).unwrap();
        assert!(picker.sync_devices(1));
        picker.poll();
        assert!(picker.view == View::Browse);
        assert!(picker.pending.is_none() && !picker.verifying);
        assert_eq!(picker.return_choice, Some(BindingChoice::Auto));
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
        assert!(tx.send(Reply::Checked(true)).is_err());
    }

    #[test]
    fn disconnecting_gamepad_during_catalog_load_preserves_browse_and_blocks_unchecked_verify() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading,
            pending: Some(rx),
            displayed: Some(0),
            pads: Some(1),
            ..Default::default()
        };
        assert!(picker.sync_devices(0));
        assert!(picker.view == View::Loading && picker.displayed.is_none());
        tx.send(Reply::Items(vec![Item {
            choice: BindingChoice::Auto, title: String::new(), kind: String::new(),
        }])).unwrap();
        picker.poll();
        assert!(picker.view == View::Browse && picker.selection.items.len() == 1);

        let (tx2, rx2) = mpsc::channel();
        picker.view = View::Loading;
        picker.pending = Some(rx2);
        tx2.send(Reply::Checked(true)).unwrap();
        picker.poll();
        assert!(picker.view == View::Failed);
    }

    #[test]
    fn same_pad_count_accepts_only_a_requested_verification() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading, pending: Some(rx), verifying: true, pads: Some(1), ..Default::default()
        };
        tx.send(Reply::Checked(true)).unwrap();
        assert!(!picker.sync_devices(1));
        picker.poll();
        assert!(picker.view == View::Verified && !picker.verifying);
    }

    #[test]
    fn a_replaced_layout_request_retires_the_old_keep_prompt() {
        let request = client::LayoutRequest { account: 7, app_id: 42, request_id: 1 };
        let mut picker = Picker { view: View::Keep(request), displayed: Some(0), ..Default::default() };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Auto);
        picker.review_keep(Some(request));
        assert!(picker.view == View::Keep(request));
        picker.review_keep(Some(client::LayoutRequest { request_id: 2, ..request }));
        assert!(picker.view == View::Browse && picker.displayed != Some(picker.epoch));
        assert_eq!(picker.selection.undo, Some(BindingChoice::Auto));
    }
}
