//! Local, per-game layout chooser. No controller discovery, downloads or live commands.
use super::{BigPicture, Frame, Page, compact_row, heading, paint};
use crate::odin_resume::{Input, InputStamp};
use std::path::{Path, PathBuf};
use crate::bigpicture::{
    focus::Place,
    handoff,
    settings::game_input::{self, InputModeState, Item, SavedStatus, Selection, Visit},
};
use client::pads::action_layers::{
    ActionBinding, ActionLayer, ActionLayerEngine, ActionSet, ActivatorKind,
};
use client::pads::templates::{self, ControllerTemplateId, GameControllerLayout};
use client::{BindingChoice, LayoutDocument};
use egui::{Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use ui::{icons, widgets as w};

fn is_zh() -> bool {
    i18n::language() == i18n::Lang::SimplifiedChinese
}

fn zh(en: &'static str, zh_cn: &'static str) -> &'static str {
    if is_zh() { zh_cn } else { en }
}

fn locale_code() -> &'static str {
    if is_zh() { "zh-CN" } else { "en" }
}

fn build_action_layer_engine(layout: &GameControllerLayout) -> ActionLayerEngine {
    let mut base = ActionSet::new("Default");
    for binding in layout.effective_bindings() {
        let input_id = format!("{:?}", binding.source).to_ascii_lowercase();
        let action_id = format!("{:?}", binding.mode);
        base.bind(input_id, ActionBinding::regular(action_id));
    }
    if layout.effective_gyro_enabled() {
        let gyro_layer = ActionLayer::new("GyroAim").with_binding(
            "gyro",
            ActionBinding::new("GyroAim", ActivatorKind::LongPress { hold_ms: 150 }),
        );
        base.add_layer(gyro_layer);
    }
    if layout.effective_nintendo_face_swap() {
        let nintendo_layer = ActionLayer::new("NintendoABXY").with_binding(
            "facebuttons",
            ActionBinding::regular("NintendoSwappedFaceButtons"),
        );
        base.add_layer(nintendo_layer);
    }
    let mut engine = ActionLayerEngine::new();
    engine.register_action_set(base);
    if layout.effective_gyro_enabled() {
        let _ = engine.push_layer("GyroAim");
    }
    if layout.effective_nintendo_face_swap() {
        let _ = engine.push_layer("NintendoABXY");
    }
    engine
}

fn action_layers_summary(layout: &GameControllerLayout) -> String {
    let engine = build_action_layer_engine(layout);
    let binding_count = engine
        .active_action_set()
        .map(|s| s.bindings.len())
        .unwrap_or(0);
    let layers = engine.layer_stack().as_slice();
    let layer_list = if layers.is_empty() {
        zh("None", "无").to_owned()
    } else {
        layers.join(" → ")
    };
    if is_zh() {
        format!(
            "动作集 Default · {binding_count} 项绑定 · 活动动作层: {layer_list} · 覆盖: {}",
            layout.binding_overrides.len()
        )
    } else {
        format!(
            "Action Set Default · {binding_count} bindings · Active Layers: {layer_list} · Overrides: {}",
            layout.binding_overrides.len()
        )
    }
}

fn apply_template_snapshot(
    store: &mut templates::GameControllerLayoutStore,
    app_id: AppId,
    template_id: ControllerTemplateId,
) -> Result<Option<GameControllerLayout>, templates::LayoutIoError> {
    let previous = store.get(app_id).cloned();
    store.select_template(app_id, template_id)?;
    Ok(previous)
}

fn revert_template_snapshot(
    store: &mut templates::GameControllerLayoutStore,
    app_id: AppId,
    previous: Option<GameControllerLayout>,
) -> Result<(), templates::LayoutIoError> {
    match previous {
        Some(layout) => store.set_layout(layout),
        None => {
            store.remove_layout(app_id);
            Ok(())
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Closed,
    Loading,
    Browse,
    Templates,
    TemplatePreview(ControllerTemplateId),
    Preview,
    Confirm,
    Verified,
    Keep(client::LayoutRequest),
    Failed,
}

enum Notice {
    Saved,
    Kept,
    TemplateApplied,
    TemplateReverted,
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

const LONG_PREVIEW_ROWS: usize = 8;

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
    return_from_undo: bool,
    return_keep: Option<client::LayoutRequest>,
    return_to_entry: bool,
    displayed_request: Option<client::LayoutRequest>,
    root: PathBuf,
    seen: u64,
    wake: Option<InputStamp>,
    template_undo: Option<(AppId, Option<GameControllerLayout>)>,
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
        self.return_from_undo = false;
        self.return_keep = None;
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
        if matches!(self.view, View::TemplatePreview(_)) {
            self.switch(View::Templates);
            return true;
        }
        if self.view == View::Templates {
            self.switch(View::Browse);
            return true;
        }
        let keep_request = match self.view {
            View::Keep(request) => Some(request),
            _ => None,
        };
        let next = if self.view == View::Browse || self.selection.items.is_empty() {
            View::Closed
        } else {
            View::Browse
        };
        self.return_to_entry = next == View::Closed;
        self.return_choice = self.selection.preview.take().map(|entry| entry.choice);
        self.return_keep = if self.return_to_entry { None } else { keep_request };
        self.document = None;
        if self.return_to_entry {
            self.return_from_undo = false;
            self.selection.items.clear();
            self.notice = None;
        }
        self.switch(next);
        true
    }

    fn retire_to_entry() -> Self {
        Self { return_to_entry: true, ..Self::default() }
    }

    fn reload_catalog(&mut self, ctx: &egui::Context, root: &Path, scope: Visit) {
        self.selection.preview = None;
        self.document = None;
        self.notice = None;
        self.return_choice = None;
        self.return_from_undo = false;
        self.return_keep = None;
        let root = root.to_path_buf();
        self.load(ctx, move || Reply::Items(game_input::catalog(
            client::managed_options(&root, model::account_id(scope.owner), scope.game),
        )));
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
            Ok(Reply::Items(items)) if !self.verifying => {
                self.selection.items = items;
                self.switch(View::Browse);
            }
            Ok(Reply::Document(Some(doc))) if !self.verifying => {
                self.document = Some(doc);
                self.switch(View::Preview);
            }
            Ok(Reply::Checked(matched)) => self.switch(if self.verifying && matched { View::Verified } else { View::Failed }),
            Ok(Reply::Document(None)) => {
                if self.return_from_undo {
                    self.selection.undo = None;
                    self.return_from_undo = false;
                }
                self.switch(View::Failed);
            }
            Ok(_) | Err(TryRecvError::Disconnected) => self.switch(View::Failed),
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

fn is_file_layout(choice: &BindingChoice) -> bool {
    matches!(
        choice,
        BindingChoice::Custom(_)
            | BindingChoice::Community(_)
            | BindingChoice::Template(client::TemplateChoice::Installed(_))
    )
}

fn item_display_label(item: &Item) -> String {
    let base = item.label();
    if item.title.is_empty() && is_file_layout(&item.choice) {
        format!("{base} · {}", t!("Untitled"))
    } else {
        base
    }
}

fn item_kind_text(item: &Item) -> Option<&str> {
    if !item.kind.is_empty() {
        Some(item.kind.as_str())
    } else if is_file_layout(&item.choice) {
        Some(t!("Unspecified controller"))
    } else {
        None
    }
}

fn browse_entry_text(index: usize, item: &Item, is_saved: bool) -> (String, String) {
    let label = format!("{}. {}", index + 1, item_display_label(item));
    let value = match (item_kind_text(item), is_saved) {
        (Some(kind), true) => format!("{kind} · {}", t!("Current")),
        (Some(kind), false) => kind.to_owned(),
        (None, true) => t!("Current").to_owned(),
        (None, false) => String::new(),
    };
    (label, value)
}

fn describe_entry(selection: &Selection, choice: &BindingChoice) -> String {
    if let Some((index, entry)) = selection.items.iter().enumerate().find(|(_, item)| &item.choice == choice) {
        let mut label = format!("{}. {}", index + 1, item_display_label(entry));
        if let Some(kind) = item_kind_text(entry) {
            label.push_str(" · ");
            label.push_str(kind);
        }
        label
    } else {
        selection.describe_choice(choice)
    }
}

fn describe_saved(selection: &Selection, saved: &BindingChoice) -> String {
    let base = describe_entry(selection, saved);
    if selection.saved_status(saved) == SavedStatus::Missing {
        format!("{base} · {}", t!("Unavailable"))
    } else {
        base
    }
}

fn browse_return_slot(
    items: &[Item],
    undo: Option<&BindingChoice>,
    choice: &BindingChoice,
    from_undo: bool,
) -> Option<usize> {
    if from_undo && undo.is_some() {
        return Some(1);
    }
    if let Some(i) = items.iter().position(|item| &item.choice == choice) {
        return Some(i + 2);
    }
    (undo == Some(choice)).then_some(1)
}

fn mapping_row_label(rows: &[(&'static str, Vec<Option<String>>)], index: usize) -> String {
    let (name, outputs) = &rows[index];
    let mut start = index;
    while start > 0 && rows[start - 1].0 == *name {
        start -= 1;
    }
    let mut end = index + 1;
    while end < rows.len() && rows[end].0 == *name {
        end += 1;
    }
    let group_len = end - start;
    let values = outputs
        .iter()
        .map(|value| value.as_deref().unwrap_or_else(|| t!("Game actions")))
        .collect::<Vec<_>>()
        .join(" + ");
    let control = if group_len > 1 {
        format!("{name} ({}/{group_len})", index - start + 1)
    } else {
        (*name).to_owned()
    };
    if rows.len() > LONG_PREVIEW_ROWS {
        format!("{}/{} · {control}  →  {values}", index + 1, rows.len())
    } else {
        format!("{control}  →  {values}")
    }
}

fn show_document(
    doc: &Preview,
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    y: &mut f32,
    key: impl Fn(usize) -> Id,
    ready: bool,
    top_target: Id,
) {
    if doc.native > 0 && !doc.rows.is_empty() {
        note(ui, f, y, &format!("{} · {}  ·  {} · {}",
            t!("Game actions"), doc.native, t!("Mappings"), doc.rows.len()));
    } else if doc.native > 0 {
        note(ui, f, y, &format!("{} · {}", t!("Game actions"), doc.native));
        note(ui, f, y, t!("Uses native in-game actions without legacy key mappings."));
    } else if !doc.rows.is_empty() {
        note(ui, f, y, &format!("{} · {}", t!("Mappings"), doc.rows.len()));
    }
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let pad_x = 10.0 * f.s;
    let pad_y = 6.0 * f.s;
    let gap = 6.0 * f.s;
    for index in 0..doc.rows.len() {
        let label = mapping_row_label(&doc.rows, index);
        // Register every mapping, including those outside the clip. D-pad
        // navigation can then reveal them without a wheel or a right stick.
        let top = *y;
        let text_rect = paint::wrapped(
            ui.painter(),
            pos2(left + pad_x, top + pad_y),
            &label,
            w::font(18.0 * f.s),
            f.t.text_dim,
            (width - 2.0 * pad_x).max(60.0 * f.s),
            6,
        );
        let row = Rect::from_min_size(
            pos2(left, top),
            vec2(width, (text_rect.bottom() - top) + pad_y),
        );
        let hit = bp.focus.item(ui, key(index + 2), row, ui.clip_rect(), Place::Page);
        if hit.focused {
            bp.focus.ring_around(row, 6.0 * f.s);
        }
        *y = row.bottom() + gap;
    }
    if doc.rows.len() > LONG_PREVIEW_ROWS {
        let step = 58.0 * f.s;
        let rect = Rect::from_min_size(pos2(left, *y + 4.0 * f.s), vec2(width, step - 6.0 * f.s));
        let back_top = compact_row(
            bp,
            ui,
            f,
            key(doc.rows.len() + 2),
            rect,
            icons::CARET_LEFT,
            t!("Back to top"),
            "",
        );
        *y = rect.bottom() + 10.0 * f.s;
        if ready && back_top.activated {
            bp.focus.current = None;
            bp.focus.moved = true;
            bp.preferred = Some(top_target);
            ui.ctx().request_repaint();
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
        bp.settings.layout = Picker::retire_to_entry();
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
    let mode_note = InputModeState::resolve(
        client::app_controller(id),
        &client::controller_settings().families,
    )
    .layout_inactive_note();
    let cancel = compact_row(bp, ui, f, key(0), rect(y), icons::CARET_LEFT, t!("Back"), "");
    y += step;
    if cancel.activated {
        picker.back();
    } else {
        match picker.view {
            View::Loading => note(ui, f, &mut y, t!("Loading…")),
            View::Failed => {
                note(ui, f, &mut y, t!("Layout unavailable. Reopen the list to refresh."));
                let refresh = compact_row(bp, ui, f, key(1), rect(y), icons::REFRESH, t!("Refresh"), "");
                y += step;
                let can_reset = saved != BindingChoice::Auto
                    && picker.selection.items.iter().any(|item| item.choice == BindingChoice::Auto);
                let reset = can_reset && {
                    let hit = compact_row(bp, ui, f, key(2), rect(y), icons::RESTORE, t!("Reset to defaults"), "");
                    y += step;
                    hit.activated
                };
                if ready && refresh.activated {
                    picker.reload_catalog(ui.ctx(), &f.app.local.steam_root, scope);
                } else if ready && reset && picker.selection.select_default() {
                    picker.return_from_undo = false;
                    picker.preview(ui, f, scope);
                }
            }
            View::Keep(request) => {
                note(ui, f, &mut y, &describe_saved(&picker.selection, &saved));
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
                    picker.return_keep = None;
                    picker.notice = kept.then_some(Notice::Kept);
                    picker.switch(if kept { View::Browse } else { View::Failed });
                }
            }
            View::Browse => {
                if let Some(notice) = &picker.notice {
                    note(ui, f, &mut y, match notice {
                        Notice::Saved => t!("Local layout preference updated."),
                        Notice::Kept => t!("Current layout kept."),
                        Notice::TemplateApplied => zh(
                            "Built-in Steam Deck template snapshot saved to Aurora JSON.",
                            "已将内置 Steam Deck 控制器模板快照保存至 Aurora 本地配置。",
                        ),
                        Notice::TemplateReverted => zh(
                            "Reverted to previous controller template snapshot.",
                            "已还原为上一个控制器模板快照。",
                        ),
                    });
                }
                let stage2_key = |tag: &'static str| {
                    Id::unique(("bp-stage2-ctrl", scope.owner, id, scope.opened, epoch, tag))
                };
                // Per-game virtual controller target selector (Aurora JSON only, never Steam VDF).
                let active_target = game_input::virtual_target(id);
                let target_value = if active_target.is_motion_capable() {
                    format!("{} · {}", active_target.label_localized(is_zh()), zh("Gyro OK", "支持陀螺仪"))
                } else {
                    format!("{} · {}", active_target.label_localized(is_zh()), zh("No Gyro", "无陀螺仪"))
                };
                let target_hit = compact_row(
                    bp,
                    ui,
                    f,
                    stage2_key("virtual-target"),
                    rect(y),
                    icons::CONTROLLER,
                    zh("Virtual controller target", "虚拟控制器目标"),
                    &target_value,
                );
                y += step;
                if ready && target_hit.activated {
                    let _ = game_input::cycle_virtual_target(id, 1);
                    ui.ctx().request_repaint();
                }

                // Built-in Steam Deck 7 templates browser + Action Layers summary.
                let (tpl_store, _) = templates::load_store();
                let active_tpl_layout = tpl_store.layout_for(id);
                let tpl_hit = compact_row(
                    bp,
                    ui,
                    f,
                    stage2_key("builtin-templates"),
                    rect(y),
                    icons::SLIDERS,
                    zh("Steam Deck templates (7)", "Steam Deck 内置模板（7 套）"),
                    active_tpl_layout.template_id.name(locale_code()),
                );
                y += step;
                note(ui, f, &mut y, &action_layers_summary(&active_tpl_layout));
                if ready && tpl_hit.activated {
                    picker.switch(View::Templates);
                }
                if let Some(text) = mode_note {
                    note(ui, f, &mut y, text);
                }
                match picker.selection.saved_status(&saved) {
                    SavedStatus::Missing => note(
                        ui,
                        f,
                        &mut y,
                        t!("The saved layout is unavailable. Choose Automatic (default) or another layout to replace it."),
                    ),
                    SavedStatus::External => note(
                        ui,
                        f,
                        &mut y,
                        &t!("Layout preference · {layout}", layout = describe_entry(&picker.selection, &saved)),
                    ),
                    SavedStatus::Listed => {}
                }
                let request = with_settings(f, scope, |settings| settings.pending_auto_apply(scope.owner, id)).flatten();
                let keep_row_id = request.map(|req| Id::unique((key(usize::MAX), req.request_id)));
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
                let from_undo = std::mem::take(&mut picker.return_from_undo);
                let returned_keep = picker.return_keep.take();
                if let Some(choice) = picker.return_choice.take()
                    && let Some(slot) = browse_return_slot(
                        &picker.selection.items,
                        picker.selection.undo.as_ref(),
                        &choice,
                        from_undo,
                    )
                {
                    bp.focus.current = None;
                    bp.focus.moved = true;
                    bp.preferred = Some(key(slot));
                } else if returned_keep.is_some()
                    && returned_keep == request
                    && let Some(row_id) = keep_row_id
                {
                    bp.focus.current = None;
                    bp.focus.moved = true;
                    bp.preferred = Some(row_id);
                }
                let mut pick = None;
                for (i, item) in picker.selection.items.iter().enumerate() {
                    let is_saved = item.choice == saved;
                    let icon = if is_saved { icons::CHECK } else { icons::CONTROLLER };
                    let (label, value) = browse_entry_text(i, item, is_saved);
                    if compact_row(bp, ui, f, key(i + 2), rect(y), icon, &label, &value).activated {
                        pick = Some(i);
                    }
                    y += step;
                }
                if let Some(request) = keep {
                    picker.return_from_undo = false;
                    picker.return_keep = Some(request);
                    picker.switch(View::Keep(request));
                } else if ready && (if undo {
                    picker.return_from_undo = true;
                    picker.selection.select_previous()
                } else {
                    picker.return_from_undo = false;
                    pick.is_some_and(|index| picker.selection.select(index))
                }) {
                    picker.preview(ui, f, scope);
                }
            }
            View::Preview | View::Confirm => {
                if let Some(item) = &picker.selection.preview {
                    let selection = &picker.selection;
                    let target = describe_entry(selection, &item.choice);
                    if item.choice == saved {
                        note(ui, f, &mut y, &format!("{target} · {}", t!("Current")));
                    } else {
                        let current = describe_saved(selection, &saved);
                        note(ui, f, &mut y, &format!("{current}  →  {target}"));
                    }
                    if let Some(text) = mode_note {
                        note(ui, f, &mut y, text);
                    }
                    note(ui, f, &mut y, t!("Shared by local accounts and controllers for this game."));
                    note(ui, f, &mut y, t!("In-game layout support depends on the game and launch method."));
                    let confirm = picker.view == View::Confirm;
                    let label = if confirm { t!("Confirm layout change") } else { t!("Apply") };
                    let can_apply = item.choice != saved;
                    let change = can_apply && {
                        let hit = compact_row(bp, ui, f, key(1), rect(y), icons::CHECK, label, "");
                        y += step;
                        hit.activated && ready
                    };
                    let top_target = if can_apply && !confirm { key(1) } else { key(0) };
                    if let Some(doc) = &picker.document {
                        show_document(doc, bp, ui, f, &mut y, key, ready, top_target);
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
            View::Templates => {
                let (tpl_store, _) = templates::load_store();
                let active_tpl = tpl_store.layout_for(id);
                note(
                    ui,
                    f,
                    &mut y,
                    zh(
                        "Built-in Steam Deck controller templates (stored in Aurora JSON; Steam VDF is never modified).",
                        "Steam Deck 内置控制器模板（仅保存在 Aurora 本地 JSON，绝不修改 Steam VDF）。",
                    ),
                );
                note(ui, f, &mut y, &action_layers_summary(&active_tpl));
                let has_undo = picker
                    .template_undo
                    .as_ref()
                    .is_some_and(|(undo_app, _)| *undo_app == id);
                if has_undo {
                    let revert_hit = compact_row(
                        bp,
                        ui,
                        f,
                        key(1),
                        rect(y),
                        icons::RESTORE,
                        zh("Revert previous template snapshot", "还原上一个模板快照"),
                        "",
                    );
                    y += step;
                    if ready && revert_hit.activated
                        && let Some((_, prev)) = picker.template_undo.take()
                    {
                        let (mut store, _) = templates::load_store();
                        if revert_template_snapshot(&mut store, id, prev).is_ok()
                            && templates::save_store(&store).is_ok()
                        {
                            picker.notice = Some(Notice::TemplateReverted);
                            picker.switch(View::Browse);
                        } else {
                            picker.switch(View::Failed);
                        }
                    }
                }
                for (idx, tpl_id) in ControllerTemplateId::ALL.into_iter().enumerate() {
                    let is_current = active_tpl.template_id == tpl_id;
                    let icon = if is_current { icons::CHECK } else { icons::CONTROLLER };
                    let value = if is_current { t!("Current") } else { "" };
                    let hit = compact_row(
                        bp,
                        ui,
                        f,
                        key(idx + 2),
                        rect(y),
                        icon,
                        tpl_id.name(locale_code()),
                        value,
                    );
                    y += step;
                    if ready && hit.activated {
                        picker.switch(View::TemplatePreview(tpl_id));
                    }
                }
            }
            View::TemplatePreview(tpl_id) => {
                let tpl = tpl_id.template();
                let preview_layout = GameControllerLayout::for_app(id, tpl_id);
                note(ui, f, &mut y, tpl.name(locale_code()));
                note(ui, f, &mut y, tpl.description(locale_code()));
                note(ui, f, &mut y, &action_layers_summary(&preview_layout));
                let flags_text = if is_zh() {
                    format!(
                        "陀螺仪: {} · 任天堂 ABXY 互换: {}",
                        if tpl.gyro_enabled { "开启" } else { "关闭" },
                        if tpl.nintendo_face_swap { "开启" } else { "关闭" },
                    )
                } else {
                    format!(
                        "Gyro: {} · Nintendo ABXY Swap: {}",
                        if tpl.gyro_enabled { "On" } else { "Off" },
                        if tpl.nintendo_face_swap { "On" } else { "Off" },
                    )
                };
                note(ui, f, &mut y, &flags_text);
                let apply_hit = compact_row(
                    bp,
                    ui,
                    f,
                    key(1),
                    rect(y),
                    icons::CHECK,
                    zh("Apply template snapshot", "应用模板快照"),
                    "",
                );
                y += step;
                if ready && apply_hit.activated {
                    let (mut store, _) = templates::load_store();
                    if let Ok(prev) = apply_template_snapshot(&mut store, id, tpl_id)
                        && templates::save_store(&store).is_ok()
                    {
                        picker.template_undo = Some((id, prev));
                        picker.notice = Some(Notice::TemplateApplied);
                        picker.switch(View::Browse);
                    } else {
                        picker.switch(View::Failed);
                    }
                }
                for binding in &tpl.bindings {
                    let line = format!(
                        "{}  →  {:?}",
                        binding.source.label(locale_code()),
                        binding.mode
                    );
                    note(ui, f, &mut y, &line);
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
            picker.return_from_undo = false;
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

    #[test]
    fn long_and_split_preview_rows_show_chunk_and_position_cues() {
        let split = vec![
            ("A", vec![Some("L1".into()), Some("R1".into())]),
            ("A", vec![Some("Mouse 5".into())]),
        ];
        assert_eq!(mapping_row_label(&split, 0), "A (1/2)  →  L1 + R1");
        assert_eq!(mapping_row_label(&split, 1), "A (2/2)  →  Mouse 5");

        let mut long = vec![
            ("Start", vec![Some("Esc".into())]),
            ("A", vec![Some("Space".into())]),
            ("A", vec![None]),
        ];
        for _ in 0..7 {
            long.push(("B", vec![Some("Enter".into())]));
        }
        assert!(long.len() > LONG_PREVIEW_ROWS);
        assert_eq!(mapping_row_label(&long, 0), "1/10 · Start  →  Esc");
        assert_eq!(mapping_row_label(&long, 1), "2/10 · A (1/2)  →  Space");
        assert_eq!(mapping_row_label(&long, 2), format!("3/10 · A (2/2)  →  {}", t!("Game actions")));
        assert_eq!(mapping_row_label(&long, 9), "10/10 · B (7/7)  →  Enter");

        // The last row can be the final member of a multi-row group or a
        // single-row group; only the former gets a chunk suffix.
        let mut split_tail = long.clone();
        split_tail.push(("C", vec![Some("F1".into())]));
        assert_eq!(split_tail.len(), 11);
        assert_eq!(mapping_row_label(&split_tail, 3), "4/11 · B (1/7)  →  Enter");
        assert_eq!(mapping_row_label(&split_tail, 9), "10/11 · B (7/7)  →  Enter");
        assert_eq!(mapping_row_label(&split_tail, 10), "11/11 · C  →  F1");
    }

    #[test]
    fn untitled_and_unknown_controller_entries_are_distinguished_without_leaking_ids() {
        let auto = Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() };
        let (auto_label, auto_val) = browse_entry_text(0, &auto, true);
        assert!(auto_label.starts_with("1. ") && !auto_label.contains(t!("Untitled")));
        assert_eq!(auto_val, t!("Current"));
        assert_eq!(browse_entry_text(0, &auto, false).1, "");

        let builtin = Item {
            choice: BindingChoice::Template(client::TemplateChoice::BuiltIn(client::BuiltInTemplate::Gamepad)),
            title: String::new(),
            kind: String::new(),
        };
        let (bi_label, bi_val) = browse_entry_text(1, &builtin, false);
        assert!(!bi_label.contains(t!("Untitled")) && bi_val.is_empty());

        let unnamed = Item { choice: BindingChoice::Community(987654), title: String::new(), kind: String::new() };
        let (label, val) = browse_entry_text(2, &unnamed, false);
        assert!(label.contains(t!("Untitled")) && !label.contains("987654"));
        assert_eq!(val, t!("Unspecified controller"));
        let (_, active_val) = browse_entry_text(2, &unnamed, true);
        assert_eq!(active_val, format!("{} · {}", t!("Unspecified controller"), t!("Current")));
    }

    #[test]
    fn returning_from_undo_or_keep_restores_the_originating_row() {
        let items = vec![
            Item { choice: BindingChoice::Auto, title: String::new(), kind: String::new() },
            Item { choice: BindingChoice::Community(11), title: "动作".into(), kind: "Xbox".into() },
        ];
        assert_eq!(browse_return_slot(&items, None, &BindingChoice::Community(11), false), Some(3));
        assert_eq!(
            browse_return_slot(&items, Some(&BindingChoice::Community(11)), &BindingChoice::Community(11), true),
            Some(1),
        );
        assert_eq!(
            browse_return_slot(&items, Some(&BindingChoice::Community(99)), &BindingChoice::Community(99), false),
            Some(1),
        );

        let request = client::LayoutRequest { account: 7, app_id: 42, request_id: 3 };
        let mut picker = Picker {
            view: View::Keep(request),
            return_from_undo: true,
            ..Default::default()
        };
        picker.selection.items = items;
        assert!(picker.back() && picker.view == View::Browse);
        assert_eq!(picker.return_keep, Some(request));
        assert!(picker.back() && picker.view == View::Closed);
        assert!(picker.return_to_entry && picker.return_keep.is_none() && !picker.return_from_undo);
    }

    #[test]
    fn failed_undo_clears_stale_undo_and_unexpected_verify_reply_fails() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            view: View::Loading,
            pending: Some(rx),
            return_from_undo: true,
            ..Default::default()
        };
        picker.selection.items = game_input::catalog(Vec::new());
        picker.selection.undo = Some(BindingChoice::Community(55));
        tx.send(Reply::Document(None)).unwrap();
        picker.poll();
        assert!(picker.view == View::Failed);
        assert!(picker.selection.undo.is_none());
        assert!(!picker.return_from_undo);

        // An unexpected Items reply while verifying must never bypass confirmation.
        let (tx2, rx2) = mpsc::channel();
        picker.view = View::Loading;
        picker.verifying = true;
        picker.pending = Some(rx2);
        tx2.send(Reply::Items(game_input::catalog(Vec::new()))).unwrap();
        picker.poll();
        assert!(picker.view == View::Failed && !picker.verifying);
    }

    #[test]
    fn failed_view_back_and_retire_to_entry_avoid_focus_dead_ends() {
        let mut empty_failed = Picker { view: View::Failed, ..Default::default() };
        assert!(empty_failed.back());
        assert!(empty_failed.view == View::Closed && empty_failed.return_to_entry);

        let missing = BindingChoice::Template(client::TemplateChoice::Installed(
            String::from("missing.vdf").try_into().unwrap(),
        ));
        let mut selection = Selection::default();
        selection.items = game_input::catalog(Vec::new());
        let saved_text = describe_saved(&selection, &missing);
        assert!(saved_text.contains(t!("Unavailable")) && !saved_text.contains("missing.vdf"));
        assert!(!describe_saved(&selection, &BindingChoice::Auto).contains(t!("Unavailable")));

        let retired = Picker::retire_to_entry();
        assert!(retired.view == View::Closed && retired.return_to_entry);
    }

    #[test]
    fn builtin_templates_snapshot_apply_revert_and_action_layers_summary() {
        assert_eq!(ControllerTemplateId::ALL.len(), 7);
        let mut store = templates::GameControllerLayoutStore::default();
        let app_id: AppId = 1091500;

        // Apply Mouse Trackpad (gyro enabled) -> verify action layers summary includes GyroAim.
        let prev = apply_template_snapshot(
            &mut store,
            app_id,
            ControllerTemplateId::GamepadWithMouseTrackpad,
        )
        .expect("apply mouse trackpad template");
        assert!(prev.is_none());
        let active = store.layout_for(app_id);
        assert_eq!(active.template_id, ControllerTemplateId::GamepadWithMouseTrackpad);
        let summary = action_layers_summary(&active);
        assert!(summary.contains("Default"));
        assert!(summary.contains("GyroAim"));

        // Apply Nintendo Face Layout -> verify NintendoABXY layer appears and previous snapshot is captured.
        let prev2 = apply_template_snapshot(
            &mut store,
            app_id,
            ControllerTemplateId::NintendoFaceLayout,
        )
        .expect("apply nintendo template");
        assert_eq!(
            prev2.as_ref().map(|l| l.template_id),
            Some(ControllerTemplateId::GamepadWithMouseTrackpad)
        );
        let nintendo_summary = action_layers_summary(&store.layout_for(app_id));
        assert!(nintendo_summary.contains("NintendoABXY"));

        // Revert back to previous snapshot.
        revert_template_snapshot(&mut store, app_id, prev2).expect("revert snapshot");
        assert_eq!(
            store.layout_for(app_id).template_id,
            ControllerTemplateId::GamepadWithMouseTrackpad
        );

        // Picker::back() navigates TemplatePreview -> Templates -> Browse -> Closed.
        let mut picker = Picker {
            view: View::TemplatePreview(ControllerTemplateId::WebBrowser),
            ..Default::default()
        };
        assert!(picker.back() && picker.view == View::Templates);
        assert!(picker.back() && picker.view == View::Browse);
        assert!(picker.back() && picker.view == View::Closed);
    }
}
