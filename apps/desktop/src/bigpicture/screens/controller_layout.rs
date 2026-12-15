//! Local, per-game layout chooser. No controller discovery, downloads or live commands.
use super::{BigPicture, Frame, Page, compact_row, heading, paint};
use crate::odin_resume::{Input, InputStamp};
use std::path::{Path, PathBuf};
use crate::bigpicture::{handoff, settings::game_input::{self, Item, Selection, Visit}};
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
    Failed,
}

enum Reply {
    Items(Vec<Item>),
    Document(Option<LayoutDocument>),
}

#[derive(Default)]
pub(in crate::bigpicture) struct Picker {
    selection: Selection,
    view: View,
    epoch: u64,
    displayed: Option<u64>,
    pending: Option<Receiver<Reply>>,
    document: Option<LayoutDocument>,
    notice: bool,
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
        self.epoch = self.epoch.wrapping_add(1);
        self.view = view;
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
        self.document = None;
        self.selection.preview = None;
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
                if let Some(original) = &self.document {
                    // Confirmation re-reads the same managed file, never a fresh list index.
                    let matched = original == &doc;
                    self.switch(if matched { View::Verified } else { View::Failed });
                } else {
                    self.document = Some(doc);
                    self.switch(View::Preview);
                }
            }
            Ok(Reply::Document(None)) | Err(TryRecvError::Disconnected) => self.switch(View::Failed),
            Err(TryRecvError::Empty) => {}
        }
    }

    fn preview(&mut self, ui: &Ui, f: &Frame, visit: Visit) {
        let verifying = self.view == View::Confirm;
        if !verifying {
            self.document = None;
            self.notice = false;
        }
        let Some(entry) = self.selection.preview.as_ref() else { return };
        let choice = entry.choice.clone();
        if matches!(choice, BindingChoice::LocalFile(_) | BindingChoice::Workshop(_)) {
            self.switch(View::Failed);
        } else if choice == BindingChoice::Auto {
            self.switch(if verifying { View::Verified } else { View::Preview });
        } else {
            let root = f.app.local.steam_root.clone();
            self.load(ui.ctx(), move || Reply::Document(client::binding_document(
                &choice, &root, model::account_id(visit.owner), visit.game,
            )));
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

fn show_document(doc: &LayoutDocument, ui: &Ui, f: &Frame, y: &mut f32) {
    let map = doc.legacy_map();
    let actions = doc.native_actions();
    if !actions.is_empty() {
        note(ui, f, y, &format!("{} · {}", t!("Game actions"), actions.len()));
    }
    for (control, outputs) in &map.0 {
        let values = outputs.iter().take(4).map(|output| match output {
            client::Output::Native(..) => t!("Game actions").to_string(),
            _ => output.display_label(),
        }).collect::<Vec<_>>().join(" + ");
        note(ui, f, y, &format!("{}  →  {}", control.name(), values));
    }
    if map.0.is_empty() && actions.is_empty() {
        note(ui, f, y, t!("No mappings to preview."));
    }
}

fn interactive(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && handoff::focused(ui.ctx()) && bp.menu.is_none()
        && bp.quick_access.is_none() && !bp.launch_dialog
}

pub(super) fn entry(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId, rect: Rect) {
    let Some(scope) = visit(bp, f, id) else { return };
    let hit = compact_row(bp, ui, f, Id::unique(("layout-open", id)), rect,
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
        picker.selection.bind(scope, &client::app_binding(id));
        picker.selection.items.clear();
        picker.load(ui.ctx(), move || Reply::Items(game_input::catalog(
            client::managed_options(&root, model::account_id(scope.owner), id),
        )));
        ui.ctx().request_repaint();
    }
}

fn save(f: &mut Frame, scope: Visit, expected: &BindingChoice, choice: &BindingChoice) -> bool {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions: f.actions,
    };
    app.registry.with_ext::<crate::builtin::settings::Settings, _>("settings", env, |settings, ctx| {
        ctx.state.steam_id == scope.owner
            && ctx.state.phase == client::state::Phase::LoggedIn
            && settings.save_controller_layout(scope.owner, scope.game, expected, choice)
    }).unwrap_or(false)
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
    if !interactive(bp, ui) || picker.selection.bind(scope, &saved)
        || !picker.continuous(&f.app.local.steam_root, ui.ctx().cumulative_frame_nr(), wake)
        || input.as_ref().zip(wake).is_some_and(|(source, stamp)| !source.accepts(stamp))
    {
        ui.ctx().request_repaint();
        return Some(0.0);
    }
    let before = picker.epoch;
    let s = f.s;
    let mut y = top + 12.0 * s;
    let step = 58.0 * s;
    let rect = |y| Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(f.view.width() - 2.0 * f.pad, step - 6.0 * s));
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
            View::Browse => {
                if picker.notice {
                    note(ui, f, &mut y, t!("Local layout preference updated."));
                }
                let undo = picker.selection.undo.is_some() && {
                    let hit = compact_row(bp, ui, f, key(1), rect(y), icons::REFRESH, t!("Undo layout change"), "");
                    y += step;
                    hit.activated
                };
                let mut pick = None;
                for (i, item) in picker.selection.items.iter().enumerate() {
                    let icon = if item.choice == saved { icons::CHECK } else { icons::CONTROLLER };
                    let label = format!("{}. {}", i + 1, item.label());
                    if compact_row(bp, ui, f, key(i + 2), rect(y), icon, &label, &item.kind).activated {
                        pick = Some(i);
                    }
                    y += step;
                }
                if ready && (if undo {
                    picker.selection.select_previous()
                } else {
                    pick.is_some_and(|index| picker.selection.select(index))
                }) {
                    picker.preview(ui, f, scope);
                }
            }
            View::Preview | View::Confirm => {
                if let Some(item) = &picker.selection.preview {
                    let label = match picker.selection.items.iter().position(|entry| entry.choice == item.choice) {
                        Some(i) => format!("{}. {}", i + 1, item.label()),
                        None => item.label(),
                    };
                    note(ui, f, &mut y, &label);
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
                        show_document(doc, ui, f, &mut y);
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
        let mut commit = || picker.selection.commit(scope, &saved, |choice| save(f, scope, &saved, choice));
        let ok = match (input, wake) {
            (Some(input), Some(stamp)) => input.if_current(stamp, commit).unwrap_or(false),
            (None, None) => commit(),
            _ => false,
        };
        picker.notice = ok;
        picker.document = None;
        picker.switch(if ok { View::Browse } else { View::Failed });
    }
    if before != picker.epoch {
        ui.ctx().request_repaint();
    }
    bp.settings.layout = picker;
    Some(y - top + 64.0 * s)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let doc = LayoutDocument::automatic();
        picker.document = Some(doc.clone());
        tx.send(Reply::Document(Some(doc))).unwrap();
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
}
