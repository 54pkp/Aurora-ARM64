//! Isolated M5 View Layout candidate. Host wiring is deliberately separate.
//! The sheet borrows UI focus and immutable display data only; no editor is reachable.

use super::{ViewConfig, ViewMenu, ViewVisit, paint, w};
use crate::bigpicture::{
    focus::{Focus, Place},
    steam_skin::SpPalette,
};
use crate::odin_resume::InputStamp;
use client::pads::templates::{BindingMode, GameControllerLayout};
use client::{BindingChoice, LayoutDocument};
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
        let mut out = Self { key: scope.back_id(), wake: scope.wake, choice: saved_choice.clone(), rows: Vec::new() };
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
                    for set in sets {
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
                if !legacy.0.is_empty() {
                    out.section(t!("Mappings"));
                    for (control, outputs) in legacy.0 {
                        for (slot, part) in outputs.chunks(4).enumerate() {
                            let values = part.iter().map(client::Output::display_label).collect::<Vec<_>>().join(" + ");
                            let name = control.name();
                            let ordinal = if outputs.len() > 4 { format!(" · {}", slot + 1) } else { String::new() };
                            out.row(format!("{name}{ordinal}  →  {values}"));
                        }
                    }
                } else if native_count == 0 {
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
    let text = value.chars().filter(|c| !c.is_control()
        && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(128).collect::<String>();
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
}

/// Purely a page body. Activation on a row is consumed by Focus without an
/// intent. No shoulder/Tab/Edit/Template commands are accepted by this API.
/// Host must return early (before drawing any parent/edit items) on Back.
pub(super) fn draw(
    ui: &Ui,
    focus: &mut Focus,
    left: f32,
    top: f32,
    width: f32,
    scale: f32,
    scope: ReadOnlyVisit,
    snapshot: &ViewLayoutSnapshot,
    current_choice: &BindingChoice,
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
    if armed && ui.is_enabled() && ui.ctx().current_pass_index() == 0 && !focus.moved && hit.activated {
        return (back.bottom() - top, Some(ViewLayoutIntent::Back));
    }
    y = back.bottom() + 12.0 * s;
    let steam_skin = paint::is_steam_skin_ctx(ui.ctx());
    for (index, row) in snapshot.rows.iter().enumerate() {
        let size = (if row.section { 22.0 } else { 18.0 }) * s;
        let max_w = (width - 16.0 * s).max(1.0);
        let text_pos = pos2(left + 8.0 * s, y + 6.0 * s);
        let galley = p.layout(row.text.clone(), w::font(size), Color32::WHITE, max_w);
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
        paint::wrapped(p, text_pos, &row.text, w::font(size), color, max_w, usize::MAX);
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
