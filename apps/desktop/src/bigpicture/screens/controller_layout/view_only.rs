//! Isolated M5 View Layout candidate. Host wiring is deliberately separate.
//! The sheet borrows UI focus and immutable display data only; no editor is reachable.

use super::{ViewConfig, ViewMenu, ViewVisit, paint, w};
use crate::bigpicture::{
    focus::{Focus, Place},
    steam_skin::SpPalette,
    steam_ui::{
        controller_overview_paint::configurator as cfg_paint,
        glyphs::SteamGlyph,
    },
};
use crate::odin_resume::InputStamp;
use client::pads::templates::{BindingMode, GameControllerLayout};
use client::{BindingChoice, Control, LayoutDocument, Output};
use cfg_paint::{ConfiguratorIcon, SummaryCalloutGroup, SummaryCalloutRow, SummaryDeviceKind};
use egui::{Color32, Id, Rect, Ui, pos2, vec2};
use i18n::t;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReadOnlyVisit {
    pub(super) visit: ViewVisit,
    pub(super) wake: Option<InputStamp>,
    /// Host-owned generation. Increment on opening, revocation or account/link
    /// transitions, including away-and-back changes within the same frame.
    pub(super) generation: u64,
}

impl ReadOnlyVisit {
    pub(super) fn back_id(self) -> Id {
        self.key(0)
    }

    pub(super) fn surface_id(self, surface: ViewSurface) -> Id {
        self.key(10_000 + usize::from(surface == ViewSurface::Desktop))
    }

    pub(super) fn group_button(self, next: bool) -> Id {
        self.key(10_002 + usize::from(next))
    }

    fn key(self, row: usize) -> Id {
        Id::unique(("bp-view-layout-only", self.visit.owner, self.visit.game, self.visit.opened, self.generation, row))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    text: String,
    section: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ViewLayoutSnapshot {
    key: Id,
    wake: Option<InputStamp>,
    choice: BindingChoice,
    rows: Vec<Row>,
    document: Option<DocumentView>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ViewSurface {
    #[default]
    Gamepad,
    Desktop,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ViewSelection {
    pub(super) surface: ViewSurface,
    pub(super) group: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentBinding {
    source: String,
    input: String,
    label: String,
    control: Option<Control>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentGroup {
    title: String,
    bindings: Vec<DocumentBinding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentView {
    kind: Option<SummaryDeviceKind>,
    controller_type: String,
    groups: Vec<DocumentGroup>,
}

fn binding_caption(value: &str) -> String {
    super::super::summary_caption(value).trim().to_owned()
}

fn binding_label(command: &str) -> String {
    Output::parse(command).map_or_else(|| binding_caption(command), |output| binding_caption(&output.display_label()))
}

impl DocumentView {
    fn from_document(doc: &LayoutDocument) -> Self {
        let mappings = doc.mappings();
        let controller_type = binding_caption(mappings.str("controller_type").unwrap_or_default());
        let kind = match controller_type.as_str() {
            "controller_neptune" | "controller_steamdeck" => Some(SummaryDeviceKind::SteamDeck),
            "controller_xboxone" | "controller_xbox360" => Some(SummaryDeviceKind::Xbox),
            _ => None,
        };
        let definitions: std::collections::HashMap<_, _> = mappings.iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("group"))
            .filter_map(|(_, value)| { let group = value.as_obj()?; Some((group.str("id")?, group)) })
            .collect();
        let (_, summaries) = client::parse_vdf_summary(&doc.write());
        let mut groups = Vec::new();
        for (index, preset) in mappings.iter().filter(|(key, _)| key.eq_ignore_ascii_case("preset"))
            .filter_map(|(_, value)| value.as_obj()).enumerate()
        {
            let name = preset.str("name").unwrap_or_default();
            let title = summaries.get(index).filter(|set| set.name == name)
                .and_then(|set| metadata_caption(&set.title)).or_else(|| metadata_caption(name))
                .unwrap_or_else(|| format!("{} {}", t!("Game actions"), index + 1));
            let mut bindings = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for (id, raw) in preset.obj("group_source_bindings").into_iter().flat_map(|o| o.iter()) {
                if !seen.insert(id) { continue; }
                let mut words = raw.as_str().unwrap_or_default().split_whitespace();
                let Some(source) = words.next() else { continue };
                if words.next() != Some("active") { continue; }
                let Some(group) = definitions.get(&*id) else { continue; };
                if let Some(actions) = group.obj("gameactions") {
                    for (set, action) in actions.iter().filter_map(|(set, v)| Some((set, v.as_str()?))) {
                        bindings.push(DocumentBinding { source: binding_caption(source),
                            input: binding_caption(group.str("mode").unwrap_or_default()),
                            label: format!("{} · {}", binding_caption(set), binding_caption(action)),
                            control: Control::from_steam(source, "") });
                    }
                } else if let Some(mode) = group.str("mode").filter(|mode| !mode.trim().is_empty()) {
                    if matches!(source, "left_joystick" | "right_joystick" | "gyro" | "left_trackpad" | "right_trackpad") {
                        bindings.push(DocumentBinding { source: binding_caption(source), input: String::new(),
                            label: binding_caption(mode), control: Control::from_steam(source, "") });
                    }
                }
                for (input, value) in group.obj("inputs").into_iter().flat_map(|o| o.iter()) {
                    let Some(input_doc) = value.as_obj() else { continue; };
                    let outputs: Vec<_> = input_doc.obj("activators").into_iter().flat_map(|o| o.iter())
                        .filter_map(|(_, act)| act.as_obj()?.obj("bindings"))
                        .flat_map(|bindings| bindings.iter())
                        .filter_map(|(key, v)| key.eq_ignore_ascii_case("binding").then(|| v.as_str()).flatten())
                        .map(binding_label).filter(|label| !label.is_empty()).collect();
                    if !outputs.is_empty() {
                        bindings.push(DocumentBinding { source: binding_caption(source), input: binding_caption(input),
                            label: outputs.join(" + "), control: Control::from_steam(source, input) });
                    }
                }
            }
            groups.push(DocumentGroup { title, bindings });
        }
        // Overrides have their own stored scope, not an invented binding in
        // each native preset. Keep separate so set changes never mix inputs.
        let overrides: Vec<_> = doc.overrides().map(|(control, output)| {
            let (source, input) = control.steam();
            DocumentBinding { source: source.into(), input: input.into(), label: output.display_label(), control: Some(control) }
        }).collect();
        if !overrides.is_empty() {
            groups.push(DocumentGroup { title: t!("Mappings").into(), bindings: overrides });
        }
        if groups.is_empty() {
            groups.push(DocumentGroup { title: t!("Mappings").into(), bindings: Vec::new() });
        }
        Self { kind, controller_type, groups }
    }
}

impl ViewLayoutSnapshot {
    /// Capture the game's existing Aurora template, Steam Input choice and
    /// game-controller settings separately. A saved/locally readable layout
    /// is not an acknowledgment from the game bridge.
    #[cfg(test)]
    pub(super) fn from_snapshot(
        scope: ReadOnlyVisit,
        game_title: &str,
        saved_choice: &BindingChoice,
        local_doc: Option<&LayoutDocument>,
        stored_template: Option<&GameControllerLayout>,
        cfg: Option<&ViewConfig>,
        locale: &str,
    ) -> Option<Self> {
        Self::from_resolved_snapshot(scope, game_title, saved_choice, None, local_doc, stored_template, cfg, locale)
    }

    pub(super) fn from_resolved_snapshot(
        scope: ReadOnlyVisit,
        game_title: &str,
        saved_choice: &BindingChoice,
        resolved_document: Option<&LayoutDocument>,
        preview_document: Option<&LayoutDocument>,
        stored_template: Option<&GameControllerLayout>,
        cfg: Option<&ViewConfig>,
        locale: &str,
    ) -> Option<Self> {
        let id = scope.visit.game;
        if scope.visit.owner == 0 || id == 0 {
            return None;
        }
        let game_title = game_title.trim();
        let mut out = Self { key: scope.back_id(), wake: scope.wake, choice: saved_choice.clone(), rows: Vec::new(),
            document: resolved_document.map(DocumentView::from_document) };
        out.section(format!("{} · {}", t!("Local layouts"), t!("Read-only")));
        out.row(if game_title.is_empty() { format!("#{id}") } else { format!("#{id} · {game_title}") });

        out.section(t!("Steam Input"));
        out.row(t!("Saved layout. Runtime bindings not verified."));
        out.row(match saved_choice {
            BindingChoice::Auto => t!("Automatic"),
            BindingChoice::Workshop(_) => t!("Workshop"),
            BindingChoice::Community(_) => t!("Community"),
            BindingChoice::Custom(_) | BindingChoice::LocalFile(_) => t!("Local layouts"),
            BindingChoice::Template(_) => t!("Template"),
        });
        let local_doc = resolved_document.or_else(|| {
            // Only the authenticated cold resolver may associate a document
            // with Auto or Workshop; editor preview caches never do that.
            if matches!(saved_choice, BindingChoice::Auto | BindingChoice::Workshop(_)) {
                None
            } else {
                preview_document
            }
        });
        if resolved_document.is_none() && local_doc.is_some() {
            out.row(super::layout_unresolved());
            out.section(t!("Preview"));
        }
        match local_doc {
            None => out.row(super::layout_unresolved()),
            Some(doc) => {
                if let Some(name) = doc.title().and_then(metadata_caption) {
                    out.row(name);
                }
                if let Some(author) = doc.mappings().str("author_name")
                    .or_else(|| doc.mappings().str("author"))
                    .or_else(|| doc.mappings().str("creator_name"))
                    .and_then(metadata_caption)
                    .filter(|name| !name.chars().all(|c| c.is_ascii_digit()))
                {
                    out.row(format!("{} · {author}", t!("Author")));
                }
                let native_count = doc.native_actions().len();
                if native_count > 0 {
                    out.row(format!("{} · {native_count}", t!("Game actions")));
                    let (_, sets) = client::parse_vdf_summary(&doc.write());
                    for set in sets.into_iter().filter(|_| resolved_document.is_none()) {
                        if let Some(title) = metadata_caption(&set.title) {
                            out.section(title);
                        }
                        for (group, control, actions) in set.bindings {
                            if !actions.is_empty() {
                                let source = metadata_caption(&control).or_else(|| metadata_caption(&group));
                                let values = actions.iter().filter_map(|s| metadata_caption(s))
                                    .collect::<Vec<_>>().join(" + ");
                                if let Some(source) = source.filter(|_| !values.is_empty()) {
                                    out.row(format!("{source}  →  {values}"));
                                }
                            }
                        }
                    }
                }
                let legacy = doc.legacy_map();
                if resolved_document.is_none() && !legacy.0.is_empty() {
                    out.section(t!("Mappings"));
                    for (control, outputs) in legacy.0 {
                        for (slot, part) in outputs.chunks(4).enumerate() {
                            let values = part.iter().map(client::Output::display_label).collect::<Vec<_>>().join(" + ");
                            let name = control.name();
                            let ordinal = if outputs.len() > 4 { format!(" · {}", slot + 1) } else { String::new() };
                            out.row(format!("{name}{ordinal}  →  {values}"));
                        }
                    }
                } else if resolved_document.is_none() && native_count == 0 {
                    out.row(format!("{} · 0", t!("Mappings")));
                }
            }
        }

        out.section(t!("Template"));
        // A saved per-game template and its overrides are different from
        // client::BindingChoice::Template and from a runtime applied VDF.
        if let Some(template) = stored_template.filter(|tpl| tpl.app_id == id) {
            out.row(template.template_id.name(locale));
            if let Some(name) = &template.custom_name {
                out.row(name.as_str());
            }
            for binding in template.effective_bindings() {
                let source = binding.source.label(locale);
                let mut value = mode_label(binding.mode).to_owned();
                if let Some(action) = binding.click_action {
                    value.push_str(&format!(" · {action}"));
                }
                if let Some(percent) = binding.sensitivity_percent {
                    value.push_str(&format!(" · {percent}%"));
                }
                out.row(format!("{source}  →  {value}"));
            }
        } else {
            // get(id), not layout_for(id): a synthesized default must not be
            // described as selected or data from a different game displayed.
            out.row(t!("Unavailable"));
        }

        out.section(t!("Radial menu"));
        if let Some(cfg) = cfg { out.virtual_menu(&cfg.radial_menu); } else { out.row(t!("Unknown")); }
        out.section(t!("Touch menu"));
        if let Some(cfg) = cfg { out.virtual_menu(&cfg.touch_menu); } else { out.row(t!("Unknown")); }
        Some(out)
    }

    pub(super) fn matches(&self, current: ReadOnlyVisit, choice: &BindingChoice) -> bool {
        self.key == current.back_id() && self.wake == current.wake && &self.choice == choice
    }

    pub(super) fn group_count(&self, selection: ViewSelection) -> usize {
        if selection.surface == ViewSurface::Desktop { return 0; }
        self.document.as_ref().map_or(0, |doc| doc.groups.len())
    }

    pub(super) fn shoulder_target(&self, selection: ViewSelection, delta: isize) -> ViewSelection {
        let count = self.group_count(selection);
        if count <= 1 { return selection; }
        ViewSelection { group: (selection.group as isize + delta).rem_euclid(count as isize) as usize, ..selection }
    }

    fn row(&mut self, text: impl Into<String>) {
        self.rows.push(Row { text: text.into(), section: false });
    }

    fn section(&mut self, text: impl Into<String>) {
        self.rows.push(Row { text: text.into(), section: true });
    }

    fn virtual_menu(&mut self, menu: &ViewMenu) {
        if !menu.enabled {
            self.row(t!("Off"));
            return;
        }
        if menu.slots.is_empty() {
            self.row(t!("Unavailable"));
            return;
        }
        for (index, label) in menu.slots.iter().take(8).enumerate() {
            self.row(format!("{}  ·  {label}", index + 1));
        }
    }
}

fn metadata_caption(value: &str) -> Option<String> {
    let text = super::super::summary_caption(value);
    let trimmed = text.trim();
    (!trimmed.is_empty() && !trimmed.starts_with('#')).then(|| trimmed.to_owned())
}

fn mode_label(mode: BindingMode) -> &'static str {
    match mode {
        BindingMode::JoystickMove => t!("Movement"),
        BindingMode::JoystickCamera => t!("Camera"),
        BindingMode::AsMouse => t!("Mouse"),
        BindingMode::DirectionalPad => t!("D-Pad"),
        BindingMode::WasdKeys => "WASD",
        BindingMode::ArrowKeys => t!("Arrow keys"),
        BindingMode::StandardFaceButtons => "Xbox (ABXY)",
        BindingMode::NintendoSwappedFaceButtons => "Nintendo (BAYX)",
        BindingMode::KeyboardActions => t!("Keyboard"),
        BindingMode::BrowserShortcuts => t!("Browser shortcuts"),
        BindingMode::BrowserNavigation => t!("Browser navigation"),
        BindingMode::MouseClicks => t!("Mouse buttons"),
        BindingMode::ScrollWheel => t!("Scroll wheel"),
        BindingMode::AnalogTriggers => t!("Triggers"),
        BindingMode::ShoulderButtons => t!("Bumpers"),
        BindingMode::GripModifiers => t!("Grip modifiers"),
        BindingMode::GyroAsMouse => t!("Gyro as mouse"),
        BindingMode::GyroAsJoystick => t!("Gyro as joystick"),
        BindingMode::SystemMenu => t!("System menu"),
        BindingMode::GameNativeDefault => t!("Game actions"),
        BindingMode::Disabled => t!("Disabled"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewLayoutIntent {
    Back,
    SelectSurface(ViewSurface),
    SelectGroup(usize, bool),
}

fn diagram_icon(binding: &DocumentBinding, device: SummaryDeviceKind) -> Option<(usize, ConfiguratorIcon)> {
    use ConfiguratorIcon as I;
    use SteamGlyph as G;
    use Control::*;
    let side = match binding.control {
        Some(LB) => (0, I::Glyph(G::Lb)),
        Some(LT) => (0, I::Glyph(G::Lt)),
        Some(Back) => (0, I::Glyph(G::View)),
        Some(RB) => (1, I::Glyph(G::Rb)),
        Some(RT) => (1, I::Glyph(G::Rt)),
        Some(Start) => (1, I::Glyph(G::Menu)),
        Some(L4 | L5) if device == SummaryDeviceKind::SteamDeck => (0, I::BackPaddle(if binding.control == Some(L4) { "L4" } else { "L5" })),
        Some(R4 | R5) if device == SummaryDeviceKind::SteamDeck => (1, I::BackPaddle(if binding.control == Some(R4) { "R4" } else { "R5" })),
        Some(Up) => (2, I::DpadUp),
        Some(Down) => (2, I::DpadDown),
        Some(Left) => (2, I::DpadLeft),
        Some(Right) => (2, I::DpadRight),
        Some(L3) => (3, I::Glyph(G::L3)),
        Some(LeftStick | LeftStickUp | LeftStickDown | LeftStickLeft | LeftStickRight) => (3, I::Glyph(G::LStick)),
        Some(R3) => (4, I::Glyph(G::R3)),
        Some(RightStick | RightStickUp | RightStickDown | RightStickLeft | RightStickRight) => (4, I::Glyph(G::RStick)),
        Some(A) => (5, I::Glyph(G::FaceConfirm)),
        Some(B) => (5, I::Glyph(G::FaceBack)),
        Some(X) => (5, I::Glyph(G::FaceX)),
        Some(Y) => (5, I::Glyph(G::FaceY)),
        None if device == SummaryDeviceKind::SteamDeck
            && matches!(binding.source.as_str(), "left_trackpad" | "right_trackpad") => {
            let left = binding.source == "left_trackpad";
            let icon = match binding.input.as_str() {
                "click" => if left { I::TrackpadClickLeft } else { I::TrackpadClickRight },
                "touch" => if left { I::TrackpadTouchLeft } else { I::TrackpadTouchRight },
                "dpad_north" => I::TrackpadUp(left),
                "dpad_south" => I::TrackpadDown(left),
                "dpad_west" => I::TrackpadLeft(left),
                "dpad_east" => I::TrackpadRight(left),
                _ => return None,
            };
            (usize::from(!left), icon)
        }
        _ => return None,
    };
    Some(side)
}

fn document_callouts(group: &DocumentGroup, device: SummaryDeviceKind) -> [Vec<(ConfiguratorIcon, String)>; 6] {
    let mut labels: [Vec<_>; 6] = std::array::from_fn(|_| Vec::new());
    for binding in &group.bindings {
        if let Some((bucket, glyph)) = diagram_icon(binding, device) {
            // The raw input may borrow the document; only canonical names are static.
            let source = match binding.control {
                Some(control) => control.name(),
                None => binding.input.as_str(),
            };
            labels[bucket].push((glyph, format!("{source} · {}", binding.label)));
        }
    }
    labels
}

fn paint_document_diagram(ui: &Ui, rect: Rect, scale: f32, device: SummaryDeviceKind, group: &DocumentGroup) -> f32 {
    let labels = document_callouts(group, device);
    let rows: [Vec<SummaryCalloutRow<'_>>; 6] = std::array::from_fn(|bucket| {
        labels[bucket].iter().map(|(glyph, label)| SummaryCalloutRow {
                label: label.as_str(), glyph: *glyph, secondary_glyph: None, focused: false, tall: false,
            }).collect()
    });
    let [left, right, dpad, ls, rs, face] = &rows;
    let dpad = SummaryCalloutGroup { heading: t!("D-Pad"), mode_label: None, rows: dpad };
    let ls = SummaryCalloutGroup { heading: t!("Left Stick"), mode_label: None, rows: ls };
    let rs = SummaryCalloutGroup { heading: t!("Right Stick"), mode_label: None, rows: rs };
    let face = SummaryCalloutGroup { heading: t!("Buttons"), mode_label: None, rows: face };
    let gyro_commands = group.bindings.iter().filter(|b| b.control == Some(Control::Gyro))
        .map(|b| if b.input.is_empty() { b.label.clone() } else { format!("{} · {}", b.input, b.label) })
        .collect::<Vec<_>>().join(" / ");
    let gyro = SummaryCalloutGroup {
        heading: t!("Gyro"),
        mode_label: (!gyro_commands.is_empty()).then_some(gyro_commands.as_str()),
        rows: &[],
    };
    let bottom = match device {
        SummaryDeviceKind::SteamDeck => vec![dpad, ls, gyro, rs, face],
        SummaryDeviceKind::Xbox => vec![ls, dpad, rs, face],
    };
    let family = match device {
        SummaryDeviceKind::SteamDeck => paint::GlyphFamily::SteamDeck,
        SummaryDeviceKind::Xbox => paint::GlyphFamily::Xbox,
    };
    // Flow the measured diagram before the complete mapping list, including
    // bindings without a diagram icon. Neither presentation hides the tail.
    cfg_paint::paint_summary_flow(ui.painter(), rect, scale, device, None, family, left, right, &bottom,
        Some(cfg_paint::SummaryFlow { clip: ui.clip_rect(), right_header_space: 0.0, trackpads: None }))
        .content_bottom.max(rect.bottom())
}

fn pill(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, label: &str,
    active: bool, armed: bool, scale: f32,
) -> bool {
    let hit = focus.item(ui, id, rect, ui.clip_rect(), Place::Page);
    let ink = if hit.focused || active { Color32::BLACK } else { SpPalette::HIGH_EMPHASIS };
    let fill = if hit.focused || active { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_6 };
    ui.painter().rect_filled(rect, paint::radius(4.0 * scale), fill);
    paint::line(ui.painter(), rect.center(), egui::Align2::CENTER_CENTER,
        label, w::font(15.0 * scale), ink, (rect.width() - 12.0 * scale).max(1.0));
    if hit.focused { focus.hide_ring(); }
    armed && ui.is_enabled() && ui.ctx().current_pass_index() == 0
        && ui.clip_rect().contains_rect(rect) && !focus.moved && hit.activated
}

/// Existing isolated fixture entry keeps the default surface.
#[cfg(test)]
pub(super) fn draw(
    ui: &Ui, focus: &mut Focus, left: f32, top: f32, width: f32, scale: f32,
    scope: ReadOnlyVisit, snapshot: &ViewLayoutSnapshot, current_choice: &BindingChoice,
    back_requested: bool, armed: bool,
) -> (f32, Option<ViewLayoutIntent>) {
    draw_selected(ui, focus, left, top, width, scale, scope, snapshot, current_choice,
        ViewSelection::default(), back_requested, armed)
}

/// Only page-local surface/group selection and Back can leave the renderer.
pub(super) fn draw_selected(
    ui: &Ui,
    focus: &mut Focus,
    left: f32,
    top: f32,
    width: f32,
    scale: f32,
    scope: ReadOnlyVisit,
    snapshot: &ViewLayoutSnapshot,
    current_choice: &BindingChoice,
    selection: ViewSelection,
    back_requested: bool,
    armed: bool,
) -> (f32, Option<ViewLayoutIntent>) {
    if !snapshot.matches(scope, current_choice) {
        return (0.0, None);
    }
    if back_requested {
        return (0.0, Some(ViewLayoutIntent::Back));
    }
    if width <= 0.0 || !width.is_finite() || !left.is_finite() || !top.is_finite() {
        return (0.0, None);
    }
    let s = crate::bigpicture::steam_ui::primitives::sanitize_scale(scale);
    let clip = ui.clip_rect();
    let column = Rect::from_min_max(pos2(left, clip.top()), pos2(left + width, clip.bottom()));
    let drag_id = scope.back_id().with(("diagram-body", selection.group, selection.surface == ViewSurface::Desktop));
    let armed = armed && ui.is_enabled() && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard();
    let drag = (armed && column.is_positive()).then(|| ui.interact(column, drag_id, egui::Sense::drag()));
    let dragging = drag.as_ref().is_some_and(|hit| hit.dragged_by(egui::PointerButton::Primary));
    let drag_owned = dragging || drag.as_ref().is_some_and(|hit| hit.drag_stopped());
    let dy = if dragging { ui.input(|input| input.pointer.delta().y) } else { 0.0 };
    if dy.is_finite() && dy != 0.0 {
        // Same host scrolling as the wheel, including below the diagram in
        // the full mapping list; no second offset to lose on group changes.
        ui.input_mut(|input| input.smooth_scroll_delta.y += dy);
        ui.ctx().request_repaint();
    }
    let mut y = top + 12.0 * s;
    let back = Rect::from_min_size(pos2(left, y), vec2(width.min(260.0 * s), (46.0 * s).max(44.0)));
    let hit = focus.item(ui, scope.back_id(), back, ui.clip_rect(), Place::Page);
    let p = ui.painter();
    if hit.focused {
        p.rect_filled(back, paint::radius(4.0 * s), SpPalette::FOCUS_BG);
        focus.hide_ring();
    }
    let color = if hit.focused { Color32::BLACK } else { SpPalette::HIGH_EMPHASIS };
    paint::line(p, back.left_center() + vec2(10.0 * s, 0.0), egui::Align2::LEFT_CENTER,
        t!("Back"), w::font(19.0 * s), color, (back.width() - 20.0 * s).max(1.0));
    if armed && !drag_owned && clip.contains_rect(back) && !focus.moved && hit.activated {
        return (back.bottom() - top, Some(ViewLayoutIntent::Back));
    }
    // Scrolling the read-only sheet must not switch the surface or group
    // from the release of the very same gesture.
    let armed = armed && !drag_owned;
    y = back.bottom() + 12.0 * s;
    let gap = 8.0 * s;
    let half = ((width - gap) * 0.5).max(1.0);
    let h = (42.0 * s).max(44.0);
    for (i, (surface, label)) in [(ViewSurface::Gamepad, t!("Gamepad")), (ViewSurface::Desktop, t!("Desktop"))].into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(left + i as f32 * (half + gap), y), vec2(half, h));
        if pill(ui, focus, scope.surface_id(surface), r, label, selection.surface == surface, armed, s)
            && selection.surface != surface
        {
            return (r.bottom() - top, Some(ViewLayoutIntent::SelectSurface(surface)));
        }
    }
    y += h + gap;
    if selection.surface == ViewSurface::Desktop {
        // No trusted, explicit desktop assignment supplied by the backend.
        // Never display the selected game's mappings or general templates here.
        let text = format!("{} · {}", t!("Desktop"), super::layout_unresolved());
        let layout = paint::wrapped(p, pos2(left + 8.0 * s, y), &text, w::font(18.0 * s),
            SpPalette::HIGH_EMPHASIS, (width - 16.0 * s).max(1.0), usize::MAX);
        return (y + layout.height() + gap - top, None);
    }

    let mut selected_rows: Vec<Row> = Vec::new();
    if let Some(doc) = &snapshot.document {
        let read_only = paint::wrapped(p, pos2(left, y), t!("Saved layout. Runtime bindings not verified."),
            w::font(16.0 * s), SpPalette::GREYNEUTRAL_12, width, usize::MAX);
        y += read_only.height() + gap;
        let device = if doc.controller_type.is_empty() { t!("Unknown") } else { doc.controller_type.as_str() };
        let caption = format!("{} · {device}", t!("Controller"));
        let device_info = paint::wrapped(p, pos2(left, y), &caption, w::font(18.0 * s),
            SpPalette::HIGH_EMPHASIS, width, usize::MAX);
        y += device_info.height() + gap;
        if let Some(group) = doc.groups.get(selection.group) {
            let side = (width * 0.25).max(1.0);
            let group_count = doc.groups.len();
            if group_count > 1 {
                for (next, label, x) in [(false, "LB", left), (true, "RB", left + width - side)] {
                    let r = Rect::from_min_size(pos2(x, y), vec2(side, h));
                    let next_sel = snapshot.shoulder_target(selection, if next { 1 } else { -1 });
                    if pill(ui, focus, scope.group_button(next), r, label, false, armed, s) && selection != next_sel {
                        return (r.bottom() - top, Some(ViewLayoutIntent::SelectGroup(next_sel.group, next)));
                    }
                }
            }
            let progress = format!("{} / {}  ·  {}", selection.group + 1, group_count, group.title);
            let title_w = (if group_count > 1 { width - 2.0 * side - gap } else { width - gap }).max(1.0);
            let ink = SpPalette::HIGH_EMPHASIS;
            let title = cfg_paint::summary_text(p, &progress, title_w, 16.0 * s, ink);
            let title_h = h.max(title.size().y + 4.0 * s);
            paint::line_galley(p, pos2(left + width * 0.5, y + title_h * 0.5), egui::Align2::CENTER_CENTER,
                &progress, title, ink);
            y += title_h + gap;
            if let Some(kind) = doc.kind {
                let rect = Rect::from_min_size(pos2(left, y), vec2(width, (width * 468.5 / 833.0).min(460.0 * s)));
                let bottom = paint_document_diagram(ui, rect, s, kind, group);
                y = bottom + gap;
            } else {
                let notice = paint::wrapped(p, pos2(left, y), t!("Unavailable"), w::font(16.0 * s),
                    SpPalette::GREYNEUTRAL_12, width, usize::MAX);
                y += notice.height() + gap;
            }
            selected_rows.push(Row { text: group.title.clone(), section: true });
            if group.bindings.is_empty() {
                selected_rows.push(Row { text: format!("{} · 0", t!("Mappings")), section: false });
            }
            for binding in &group.bindings {
                let source = binding.control.map_or_else(|| {
                    if binding.input.is_empty() { binding.source.clone() } else { format!("{} · {}", binding.source, binding.input) }
                }, |control| control.name().into());
                selected_rows.push(Row { text: format!("{source}  →  {}", binding.label), section: false });
            }
        }
    }
    let steam_skin = paint::is_steam_skin_ctx(ui.ctx());
    for (index, row) in selected_rows.iter().chain(&snapshot.rows).enumerate() {
        let size = (if row.section { 22.0 } else { 18.0 }) * s;
        let max_w = (width - 16.0 * s).max(1.0);
        let text_pos = pos2(left + 8.0 * s, y + 6.0 * s);
        let galley = cfg_paint::summary_text(p, &row.text, max_w, size, Color32::WHITE);
        let rect = Rect::from_min_max(
            pos2(left, y),
            pos2(left + width, (text_pos.y + galley.size().y + 6.0 * s).max(y + 44.0)),
        );
        let mut focused_steam = false;
        if !row.section {
            // Register even if clipped, so the page's existing Focus scroll
            // can reveal every genuine binding without an edit affordance.
            let hit = focus.item(ui, scope.key(index + 1), rect, ui.clip_rect(), Place::Page);
            if hit.focused {
                if steam_skin {
                    p.rect_filled(rect, egui::CornerRadius::ZERO, SpPalette::FOCUS_BG);
                    focus.hide_ring();
                    focused_steam = true;
                } else {
                    focus.ring_around(rect, 4.0 * s);
                }
            }
        }
        let color = if focused_steam {
            Color32::BLACK
        } else if row.section {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_12
        };
        let galley = cfg_paint::summary_text(p, &row.text, max_w, size, color);
        paint::line_galley(p, text_pos, egui::Align2::LEFT_TOP, &row.text, galley, color);
        y = rect.bottom() + 4.0 * s;
    }
    (y - top, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::{
        Control, Output, TemplateChoice, BuiltInTemplate,
        pads::templates::{ControllerTemplateId, InputBinding, InputSource},
    };

    const W26_LAYOUT: &str = r#""controller_mappings" {
        "controller_type" "controller_neptune"
        "actions" { "one" { "title" "First group" } "two" { "title" "Second group" } }
        "group" { "id" "1" "mode" "four_buttons" "inputs" {
            "button_a" { "activators" { "press" { "bindings" { "binding" "key_press VK_20" } } } }
        } }
        "group" { "id" "2" "mode" "four_buttons" "inputs" {
            "button_b" { "activators" { "press" { "bindings" { "binding" "game_action two different_action" } } } }
        } }
        "preset" { "id" "0" "name" "one" "group_source_bindings" { "1" "button_diamond active" "2" "button_diamond inactive" } }
        "preset" { "id" "1" "name" "two" "group_source_bindings" { "2" "button_diamond active" } }
    }"#;

    #[test]
    fn w43_view_only_reuses_shared_caption_sanitizer() {
        let caption = " \u{202e}e\u{301}\n\u{6d4b}\u{8bd5}\u{0000}\u{2069} ";
        let expected = "e\u{301}\n\u{6d4b}\u{8bd5}";
        assert_eq!(binding_caption(caption), expected);
        assert_eq!(metadata_caption(caption).as_deref(), Some(expected));
        assert_eq!(metadata_caption(" \u{2066}#raw_token\u{2069}"), None);
        assert_eq!(metadata_caption(" \u{0000}\u{202e} "), None);
        let long = format!("{}e\u{301}\nlast 👩‍💻", "界".repeat(200));
        let marked = format!("\u{202a}\u{2067}{long}\u{2068}\u{0000}\u{202c}");
        assert_eq!(super::super::super::summary_caption(&marked), long);
        assert_eq!(binding_caption(&marked), long);
        assert_eq!(metadata_caption(&marked).as_deref(), Some(long.as_str()));
        assert_eq!(super::super::super::summary_caption("\r\t\n"), "\n");
    }

    #[test]
    fn w33_view_only_uses_shared_configurator_for_saved_binding() {
        let group = DocumentGroup {
            title: "Fixture".into(),
            bindings: vec![
                DocumentBinding {
                    source: "switch".into(),
                    input: "left_bumper".into(),
                    label: "Fixture binding".into(),
                    control: Some(Control::LB),
                },
                DocumentBinding {
                    source: "right_trackpad".into(),
                    input: "touch".into(),
                    label: "Pad".into(),
                    control: None,
                },
            ],
        };
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 520.0));
        let diagram = Rect::from_min_size(pos2(10.0, 10.0), vec2(833.0, 468.5));
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| { paint_document_diagram(ui, diagram, 1.0, SummaryDeviceKind::SteamDeck, &group); },
        );
        output.textures_delta.clear();
        // The production diagram must prefer the canonical name when known and
        // retain the document-owned input for the unmapped trackpad binding.
        for caption in ["LB · Fixture binding", "touch · Pad"] {
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::Text(text) if text.galley.text().contains(caption)
            )), "missing diagram caption {caption}");
        }
    }

    #[test]
    fn w40_summary_read_only_diagram_keeps_all_same_group_commands_in_order() {
        let group = DocumentGroup {
            title: "Selected only".into(),
            bindings: (0..7).map(|index| DocumentBinding {
                source: "button_diamond".into(),
                input: "button_a".into(),
                label: format!("command {index} {} END{index}", "e\u{301} ".repeat(160)),
                control: Some(Control::A),
            }).collect(),
        };
        let other = DocumentGroup { title: "Other".into(), bindings: Vec::new() };
        let buckets = document_callouts(&group, SummaryDeviceKind::Xbox);
        assert_eq!(buckets[5].len(), 7);
        for (index, (glyph, label)) in buckets[5].iter().enumerate() {
            assert_eq!(*glyph, ConfiguratorIcon::Glyph(SteamGlyph::FaceConfirm));
            assert!(label.starts_with(&format!("A · command {index} ")));
            assert!(label.ends_with(&format!("END{index}")));
            assert_eq!(label.matches("e\u{301}").count(), 160);
        }
        assert!(document_callouts(&other, SummaryDeviceKind::Xbox)[5].is_empty());

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 520.0));
        let nominal = Rect::from_min_size(pos2(10.0, 10.0), vec2(833.0, 468.5));
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let bottom = paint_document_diagram(ui, nominal, 1.5, SummaryDeviceKind::Xbox, &group);
            assert!(bottom > nominal.bottom());
            let scroll_at_end = bottom - screen.bottom();
            assert!(scroll_at_end > 0.0);
            assert!((bottom - scroll_at_end - screen.bottom()).abs() < 0.01);
        }).textures_delta.clear();
    }

    #[test]
    fn w26_view_layout_uses_exact_group_and_device_without_desktop_substitution() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let before = doc.write();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let mapping = snapshot.document.as_ref().unwrap();
        assert_eq!(mapping.kind, Some(SummaryDeviceKind::SteamDeck));
        assert_eq!(mapping.groups.len(), 2);
        assert_eq!(mapping.groups[0].title, "First group");
        assert_eq!(mapping.groups[0].bindings.len(), 1);
        assert_eq!(mapping.groups[0].bindings[0].control, Some(Control::A));
        assert_eq!(mapping.groups[1].title, "Second group");
        assert_eq!(mapping.groups[1].bindings.len(), 1);
        assert_eq!(mapping.groups[1].bindings[0].control, Some(Control::B));
        assert_eq!(mapping.groups[1].bindings[0].label, "two · different_action");
        let default = ViewSelection::default();
        assert_eq!(snapshot.shoulder_target(default, -1).group, 1);
        assert_eq!(snapshot.shoulder_target(snapshot.shoulder_target(default, 1), 1), default);
        let desktop = ViewSelection { surface: ViewSurface::Desktop, group: 0 };
        assert_eq!(snapshot.group_count(desktop), 0);
        assert_eq!(snapshot.shoulder_target(desktop, 1), desktop);
        assert_eq!(doc.write(), before);
        let unknown = LayoutDocument::parse(&W26_LAYOUT.replace("controller_neptune", "fixture_unknown_family")).unwrap();
        let unknown_view = DocumentView::from_document(&unknown);
        assert_eq!(unknown_view.kind, None);
        assert_eq!(unknown_view.groups, mapping.groups);
    }

    #[test]
    fn w26_focus_on_group_control_changes_only_displayed_group() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let before = snapshot.clone();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 850.0));
        let mut focus = Focus::default();
        focus.current = Some(visit().group_button(true));
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let (_, intent) = draw_selected(ui, &mut focus, 10.0, 0.0, 880.0, 1.0, visit(), &snapshot,
                &BindingChoice::Auto, ViewSelection::default(), false, true);
            assert_eq!(intent, Some(ViewLayoutIntent::SelectGroup(1, true)));
        }).textures_delta.clear();
        assert_eq!(snapshot, before);
    }

    #[test]
    fn w26_desktop_surface_does_not_paint_game_bindings() {
        let doc = LayoutDocument::parse(W26_LAYOUT).unwrap();
        let snapshot = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0));
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            let (_, intent) = draw_selected(ui, &mut focus, 10.0, 0.0, 880.0, 1.0, visit(), &snapshot,
                &BindingChoice::Auto, ViewSelection { surface: ViewSurface::Desktop, group: 0 }, false, true);
            assert_eq!(intent, None);
        });
        output.textures_delta.clear();
        let painted = |term: &str| output.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(t) => t.galley.text().contains(term),
            _ => false,
        });
        assert!(painted(super::super::layout_unresolved()));
        assert!(!painted("different_action"));
        assert!(!painted("First group"));
    }

    #[test]
    fn ui_w14_cold_view_uses_only_the_resolved_auto_document_and_named_author() {
        let doc = LayoutDocument::parse(r#""controller_mappings" {
            "title" "Cold layout"
            "author_name" "Fixture author"
        }"#).unwrap();
        let cold = ViewLayoutSnapshot::from_resolved_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, None, "en",
        ).unwrap();
        assert!(cold.rows.iter().any(|row| row.text == "Cold layout"));
        assert!(cold.rows.iter().any(|row| row.text.contains("Fixture author")));
        let preview_only = ViewLayoutSnapshot::from_snapshot(
            visit(), "Fixture", &BindingChoice::Auto, Some(&doc), None, None, "en",
        ).unwrap();
        assert!(!preview_only.rows.iter().any(|row| row.text == "Cold layout"));
    }

    fn visit() -> ReadOnlyVisit {
        ReadOnlyVisit { visit: ViewVisit { owner: 5, game: 42, opened: 19 }, wake: None, generation: 9 }
    }

    #[test]
    fn m5_view_layout_reads_exact_saved_rows_without_fabricating_remote_or_default_layout() {
        let mut doc = LayoutDocument::automatic();
        doc.set_title("Fixture VDF");
        doc.set_binding(Control::A, &Output::Key(0x20));
        let choice = BindingChoice::Template(TemplateChoice::BuiltIn(BuiltInTemplate::Camera));
        let mut template = GameControllerLayout::for_app(42, ControllerTemplateId::GamepadWithJoystickTrackpad);
        template.binding_overrides.insert(InputSource::LeftStick, InputBinding::new(
            InputSource::LeftStick, BindingMode::WasdKeys, Some("Fixture override"), Some(130),
        ));
        let mut cfg = ViewConfig::default();
        cfg.radial_menu.enabled = true;
        cfg.radial_menu.slots = vec!["Fixture radial A".into(), "Fixture radial B".into()];
        cfg.touch_menu.slots = vec!["Hidden disabled touch slot".into()];
        let doc_before = doc.write();
        let template_before = template.clone();
        let config_before = cfg.clone();
        let first = ViewLayoutSnapshot::from_snapshot(visit(), "Fixture game", &choice, Some(&doc), Some(&template), Some(&cfg), "en").unwrap();
        let has = |snapshot: &ViewLayoutSnapshot, value: &str| snapshot.rows.iter().any(|row| row.text.contains(value));
        assert!(has(&first, "#42 · Fixture game"));
        assert!(has(&first, "Fixture VDF"));
        assert!(has(&first, &format!("A  →  {}", Output::Key(0x20).display_label())));
        assert!(has(&first, "Left Stick  →  WASD · Fixture override · 130%"));
        assert!(has(&first, "2  ·  Fixture radial B"));
        assert!(!has(&first, "Hidden disabled touch slot"));

        for selection in [BindingChoice::Auto, BindingChoice::Workshop(77)] {
            let other = GameControllerLayout::for_app(999, template.template_id);
            let snapshot = ViewLayoutSnapshot::from_snapshot(visit(), "", &selection, Some(&doc), Some(&other), Some(&cfg), "en").unwrap();
            assert!(has(&snapshot, "#42"));
            assert!(!has(&snapshot, "Fixture VDF"));
            assert!(!has(&snapshot, template.template_id.name("en")));
            assert!(has(&snapshot, if selection == BindingChoice::Auto { t!("Automatic") } else { super::super::layout_unresolved() }));
        }
        assert_eq!(doc.write(), doc_before);
        assert_eq!(template, template_before);
        assert_eq!(cfg, config_before);
    }

    #[test]
    fn m5_view_layout_real_painter_only_returns_back_and_keeps_snapshot_intact() {
        let sheet = ViewLayoutSnapshot::from_snapshot(visit(), "Fake", &BindingChoice::Auto, None, None,
            None, "en").unwrap();
        let before = sheet.clone();
        let old = visit();
        let new = ReadOnlyVisit { generation: old.generation + 1, ..old };
        assert_ne!(old.back_id(), new.back_id());
        assert!(sheet.matches(old, &BindingChoice::Auto));
        assert!(!sheet.matches(new, &BindingChoice::Auto));
        assert!(!sheet.matches(old, &BindingChoice::Workshop(303)));
        let (sample, transition) = crate::odin_resume::Input::test_pair();
        let stamped = ReadOnlyVisit { wake: Some(sample.stamp()), ..old };
        let stamped_sheet = ViewLayoutSnapshot::from_snapshot(stamped, "Fake", &BindingChoice::Auto, None, None,
            None, "en").unwrap();
        transition(crate::odin_resume::Action::PrepareForSleep);
        transition(crate::odin_resume::Action::Resume);
        assert!(!stamped_sheet.matches(ReadOnlyVisit { wake: Some(sample.stamp()), ..stamped }, &BindingChoice::Auto));
        for (target, explicit_back, armed, expected) in [
            (old.key(2), false, true, None), // game identity focused + A
            (old.key(2), true, true, Some(ViewLayoutIntent::Back)), // A and B in one frame
            (old.back_id(), false, false, None), // opening A cannot re-activate Back
            (old.back_id(), false, true, Some(ViewLayoutIntent::Back)),
            (old.back_id(), true, false, Some(ViewLayoutIntent::Back)), // B can always leave
        ] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 600.0));
            let mut focus = Focus::default();
            focus.current = Some(target);
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                let (_, intent) = draw(ui, &mut focus, 10.0, 0.0, 340.0, 1.0, old, &sheet, &BindingChoice::Auto, explicit_back, armed);
                result = result.or(intent);
            });
            output.textures_delta.clear();
            assert_eq!(result, expected);
        }
        assert_eq!(sheet, before);
    }

    #[test]
    fn w94_b6_view_only_row_focus_guards_ring_behind_not_steam_skin() {
        let sheet = ViewLayoutSnapshot::from_snapshot(
            visit(),
            "TUNIC",
            &BindingChoice::Auto,
            None,
            None,
            None,
            "en",
        )
        .unwrap();
        let old = visit();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 600.0));
        for steam_skin in [false, true] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(
                    Id::unique("aurora_active_skin"),
                    if steam_skin {
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode
                    } else {
                        crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault
                    },
                );
            });
            let mut focus = Focus::default();
            focus.current = Some(old.key(2));
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    let _ = draw(
                        ui,
                        &mut focus,
                        10.0,
                        0.0,
                        340.0,
                        1.0,
                        old,
                        &sheet,
                        &BindingChoice::Auto,
                        false,
                        true,
                    );
                },
            );
            output.textures_delta.clear();
            let has_focus_fill = output.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG && r.rect.width() >= 339.0)
            });
            let has_black_row_text = output.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.text().contains("TUNIC")
                        && t.galley.job.sections.iter().any(|sec| sec.format.color == Color32::BLACK))
            });
            assert_eq!(has_focus_fill, steam_skin, "steam_skin={steam_skin}");
            assert_eq!(has_black_row_text, steam_skin, "steam_skin={steam_skin}");
        }
    }
}
