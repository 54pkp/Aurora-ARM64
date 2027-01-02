//! SteamOS Game Mode Power, System Power, and confirmation dialog painters.
//!
//! First isolated M4 slice, extracted from M4-W5 (a7393ac8, integrated in
//! 10e5ecb6). Painters return intentions only. The menu owns B/Back routing,
//! focus stack restoration, explicit review, and dispatch of system actions.

use egui::text::LayoutJob;
use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2, pos2, vec2,
};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Hit, Place, Scroller};
use super::super::paint::GlyphFamily;
use super::super::pin_modal::{KeypadCell, PinInputMode, PinModalPurpose, PinPointerAim, pin_cancel_label};
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::system::family_pin::{MAX_PIN_LEN, MIN_PIN_LEN, PinInputKey};
use super::super::system::power::PowerAction;
use super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::primitives::{self, SpButtonKind};


/// Modal row button height (`46px * s`, floored at `44px`).
pub(crate) fn modal_button_height(scale: f32) -> f32 {
    (46.0 * primitives::sanitize_scale(scale)).max(44.0)
}

// ---------------------------------------------------------------------------
// Shared paint helpers
// ---------------------------------------------------------------------------

fn menu_id(key: &str) -> Id {
    Id::unique(("bp-menu", key))
}

fn power_row_id(action: PowerAction) -> Id {
    menu_id(match action {
        PowerAction::Lock => "sys-lock",
        PowerAction::Sleep => "sys-sleep",
        PowerAction::Restart => "sys-restart",
        PowerAction::ShutDown => "sys-shut-down",
    })
}

/// Centered card rect of `width`x`height` logical px inside `screen`,
/// clamped to a `16px * s` safe margin on every side.
fn centered_card(screen: Rect, width: f32, height: f32, s: f32) -> Rect {
    let max_w = (screen.width() - 32.0 * s).max(1.0);
    let max_h = (screen.height() - 32.0 * s).max(1.0);
    Rect::from_center_size(
        screen.center(),
        vec2(width.min(max_w).max(1.0), height.min(max_h).max(1.0)),
    )
}

// These tokens are local to the launcher Power and flat game gear lists.
// The official 1920×1080 reference uses 1.90 px/pt: 280×48 pt
// gives a 532px-wide list with ~91px rows. Group separators have no hit area.
#[derive(Clone, Copy)]
pub(super) struct FlatContextList {
    pub width: f32,
    pub row_h: f32,
    pub gap: f32,
    pub caption: f32,
    pub margin: f32,
    pub center_bias: f32,
}

impl FlatContextList {
    pub(super) fn new(bounds: Rect, s: f32) -> Self {
        let margin = (16.0 * s).min(bounds.width() * 0.25);
        Self {
            width: (SpMetrics::CONTEXT_MENU_MIN_WIDTH * s).min(bounds.width() - 2.0 * margin),
            row_h: (SpMetrics::FIELD_ROW_HEIGHT * s).max(super::super::paint::MIN_HIT_TARGET_PX),
            gap: (2.0 * s).max(1.0),
            caption: 42.0 * s,
            margin,
            center_bias: 3.0 * s,
        }
    }

    fn reserve_power_row(&mut self, bounds: Rect) {
        // Keep a complete action reachable below a large external title.
        // Spend the outer gaps first, leaving type and hit geometry intact.
        let spare = (bounds.height() - self.caption - self.row_h).max(0.0);
        let top_gap = self.margin.min(self.caption * 10.0 / 42.0);
        if spare < self.margin + top_gap {
            self.margin = (spare * 0.5).floor();
        }
    }

    pub(super) fn body_height(self, rows: usize, gaps: usize) -> f32 {
        self.row_h * rows as f32 + self.gap * gaps as f32
    }

    // Interior edges use row/gap counts, not successive additions in screen
    // coordinates. At the actual scroll limit the bottom edge is the viewport
    // edge itself; this must not make a genuinely clipped row interactive.
    fn row_edge(
        self, first: f32, end: Option<f32>, total: (usize, usize), before: (usize, usize),
    ) -> f32 {
        if before == (0, 0) {
            first
        } else if let Some(end) = end {
            end - self.body_height(total.0 - before.0, total.1 - before.1)
        } else {
            first + self.body_height(before.0, before.1)
        }
    }

    pub(super) fn centered(self, bounds: Rect, height: f32) -> Rect {
        self.centered_with_height(bounds, height).0
    }

    fn centered_with_height(self, bounds: Rect, height: f32) -> (Rect, f32) {
        let bottom = (bounds.bottom() - self.margin).max(bounds.top() + 1.0);
        // The external caption already reserves 42pt. Use the observed 10pt
        // clearance above it rather than stacking the 16pt card margin here.
        let top = (bounds.top() + self.caption + self.margin.min(self.caption * 10.0 / 42.0)).min(bottom - 1.0);
        let height = height.min(bottom - top).max(1.0);
        let y = (bounds.center().y + self.center_bias - 0.5 * height).clamp(top, (bottom - height).max(top));
        (Rect::from_min_size(pos2(bounds.center().x - 0.5 * self.width, y), vec2(self.width, height)), height)
    }
}

pub(super) fn paint_flat_context_caption(
    p: &Painter, panel: Rect, anchor_x: f32, title: &str, s: f32,
) {
    paint_flat_context_caption_scaled(p, panel, anchor_x, title, s, 26.0 * s);
}

fn paint_flat_context_caption_scaled(
    p: &Painter, panel: Rect, anchor_x: f32, title: &str, text_s: f32, offset_y: f32,
) {
    super::super::paint::line(
        p, pos2(anchor_x, panel.top() - offset_y), Align2::CENTER_CENTER,
        title, w::font(18.0 * text_s), SpPalette::FIELD_LABEL, panel.width(),
    );
}

pub(super) fn paint_flat_context_gap(p: &Painter, rect: Rect) {
    p.rect_filled(rect, CornerRadius::ZERO, Color32::BLACK);
}

// Square, borderless modal chrome only for the verified flat lists. Keep the
// legacy shell and its scrim unchanged for confirmations/in-game/System Power.
// This is a dim layer, not a fabricated compositor/background blur.
pub(super) fn flat_context_shell(
    ui: &Ui, screen: Rect, scrim: Rect, card: Rect, extent: f32,
) -> primitives::SpModalChrome {
    flat_context_shell_with_scrim(ui, screen, scrim, card, extent, 188.0)
}

pub(super) fn flat_context_shell_with_scrim(
    ui: &Ui, screen: Rect, scrim: Rect, card: Rect, extent: f32, scrim_alpha: f32,
) -> primitives::SpModalChrome {
    let p = ui.painter().with_clip_rect(screen);
    let opacity = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    if scrim_alpha > 0.0 {
        p.rect_filled(scrim, CornerRadius::ZERO, Color32::from_black_alpha((scrim_alpha * opacity).round() as u8));
    }
    p.rect_filled(card, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
    let inside = card.intersect(screen);
    let strips = [
        Rect::from_min_max(screen.min, pos2(screen.right(), inside.top())),
        Rect::from_min_max(pos2(screen.left(), inside.bottom()), screen.max),
        Rect::from_min_max(pos2(screen.left(), inside.top()), pos2(inside.left(), inside.bottom())),
        Rect::from_min_max(pos2(inside.right(), inside.top()), pos2(screen.right(), inside.bottom())),
    ];
    let mut dismissed_outside = false;
    for (i, strip) in strips.into_iter().enumerate() {
        if strip.is_positive() {
            dismissed_outside |= ui.interact(strip, Id::unique(("steam-flat-context-outside", i)), Sense::click()).clicked();
        }
    }
    primitives::SpModalChrome { content_rect: card, dismissed_outside }
}

/// Lay out a status note once so the scroll extent includes exactly what is painted.
fn context_status_note(
    p: &Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> Option<std::sync::Arc<egui::Galley>> {
    // Both Power and SystemPower can disclose why an action is blocked or
    // why a request must not be repeated. The final recovery line is part
    // of that disclosure, not optional decoration.
    (!text.is_empty()).then(|| review_copy(p, max_width, text, font, color))
}

/// Single-line text vertically centered at `cy`, left-aligned at `x`.
fn paint_line(p: &Painter, x: f32, cy: f32, text: &str, font: FontId, color: Color32, max_w: f32) {
    if text.is_empty() {
        return;
    }
    let mut job = LayoutJob::simple(text.to_owned(), font, color, max_w.max(1.0));
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let pos = Align2::LEFT_CENTER
        .anchor_size(pos2(x, cy), galley.size())
        .min;
    p.galley(pos, galley, color);
}

/// Apply stick scrolling to `scroll` and return the clamped paint offset.
fn scroll_offset(scroll: &mut Scroller, stick_delta: f32, content_h: f32, viewport_h: f32) -> f32 {
    let max_scroll = (content_h - viewport_h).max(0.0);
    if stick_delta.is_finite() {
        scroll.target = (scroll.target + stick_delta).clamp(0.0, max_scroll);
    }
    if !scroll.pos.is_finite() {
        scroll.pos = 0.0;
    }
    if !scroll.target.is_finite() {
        scroll.target = scroll.pos;
    }
    scroll.pos = scroll.target.clamp(0.0, max_scroll);
    scroll.pos
}

// ---------------------------------------------------------------------------
// 2. SteamOS Power & SystemPower modals (`mod 6276 BasicContextMenuModal`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerModalItemAction {
    ConfirmSystem(PowerAction),
    SwitchToDesktop,
    ChangeAccount,
    ExitBigPicture,
    QuitClient,
    RestartClient,
    ReturnToGame,
    Back,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PowerModalRowSpec {
    pub id: Id,
    pub icon: &'static str,
    pub label: String,
    pub trailing_value: Option<&'static str>,
    pub enabled: bool,
    pub danger: bool,
    pub divider_after: bool,
    pub action: PowerModalItemAction,
}

/// Read-only view-model for the SteamOS `Power` modal.
#[derive(Clone, Debug)]
pub(crate) struct PowerModalModel {
    pub in_game: bool,
    pub power_supported: bool,
    pub sleep_available: bool,
    pub shutdown_available: bool,
    pub restart_available: bool,
    pub show_exit_big_picture: bool,
    pub show_unavailable_client_lifecycle: bool,
    pub desktop_switch_available: bool,
    pub status_notes: Vec<String>,
}

impl PowerModalModel {
    pub(crate) fn entry_focus(&self) -> Id {
        if self.in_game { menu_id("leave") }
        else if self.power_supported && self.sleep_available { power_row_id(PowerAction::Sleep) }
        else { menu_id("power-cancel") }
    }
}

/// Keep the host, client session, and desktop actions in presentation order.
/// Cancel follows the same safe dismiss route as clicking outside the card.
pub(crate) fn build_power_modal_rows(model: &PowerModalModel) -> Vec<PowerModalRowSpec> {
    power_rows_for_client(model, [false; 2])
}

fn power_rows_for_client(model: &PowerModalModel, client_ready: [bool; 2]) -> Vec<PowerModalRowSpec> {
    let mut rows = Vec::new();
    if model.in_game {
        // An in-game drawer has no authority over the launcher or OS session.
        rows.push(PowerModalRowSpec {
            id: menu_id("leave"),
            icon: icons::PLAY,
            label: t!("Return to game").to_owned(),
            trailing_value: None,
            enabled: true,
            danger: false,
            divider_after: false,
            action: PowerModalItemAction::ReturnToGame,
        });
        return rows;
    }

    if model.power_supported {
        for (available, action, icon, label, danger) in [
            (model.sleep_available, PowerAction::Sleep, icons::CLOCK, t!("Sleep"), false),
            (model.shutdown_available, PowerAction::ShutDown, icons::POWER, t!("Shut Down"), true),
            (model.restart_available, PowerAction::Restart, icons::REFRESH, t!("Restart"), true),
        ] {
            rows.push(PowerModalRowSpec {
                id: power_row_id(action),
                icon,
                label: label.to_owned(),
                trailing_value: (!available).then(|| t!("Unavailable")),
                enabled: available,
                danger,
                divider_after: action == PowerAction::Restart,
                action: PowerModalItemAction::ConfirmSystem(action),
            });
        }
    }

    let mut nav = |key: &str, icon: &'static str, label: &str, action: PowerModalItemAction, enabled: bool, divider_after: bool| {
        rows.push(PowerModalRowSpec {
            id: menu_id(key), icon, label: label.to_owned(),
            trailing_value: (!enabled).then(|| t!("Unavailable")),
            enabled, danger: false, divider_after, action,
        });
    };
    nav("signout", icons::SIGN_OUT, t!("Change Account"), PowerModalItemAction::ChangeAccount, true, false);
    if model.show_exit_big_picture {
        nav("exit-big-picture", icons::SIGN_OUT, t!("Exit Big Picture Mode"), PowerModalItemAction::ExitBigPicture, true, false);
    }
    if model.show_unavailable_client_lifecycle || client_ready.iter().any(|&ready| ready) {
        // Keep a stable client/account group without manufacturing support.
        nav("quit-client", icons::SIGN_OUT, t!("Quit Aurora"), PowerModalItemAction::QuitClient, client_ready[0], false);
        nav("restart-steam", icons::REFRESH, t!("Restart Steam"), PowerModalItemAction::RestartClient, client_ready[1], true);
    }
    nav("leave", icons::DESKTOP, t!("Switch to Desktop"), PowerModalItemAction::SwitchToDesktop, model.desktop_switch_available, true);
    nav("power-cancel", icons::BACK, t!("Cancel"), PowerModalItemAction::Back, true, false);
    rows
}

/// Paint one flat `BasicContextMenuModal` row; returns `true` when activated.
fn contrast_buttons(ui: &Ui) -> bool {
    ui.ctx().data(|d| d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false))
}

#[allow(clippy::too_many_arguments)]
fn paint_power_row(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    rect: Rect,
    row: &PowerModalRowSpec,
    active: bool,
    s: f32,
    flat_labels: bool,
    require_full_hit: bool,
) -> bool {
    let text_s = primitives::sanitize_scale(
        s * super::settings_paint::text_scale_factor(
            super::settings_paint::native_text_scale_pct(ui.ctx()),
        ),
    );
    // A covered/translucent parent may retain its visual selection, but it owns no input row.
    // Keep logical D-pad geometry, but a clipped system row must not handle
    // pointer activation or turn a stale controller press into an intent.
    let hit_visible = !require_full_hit || (rect.is_positive() && clip.intersect(ui.clip_rect()).contains_rect(rect));
    let hit_clip = if hit_visible { clip } else { Rect::NOTHING };
    let hit = (active && row.enabled).then(|| {
        if flat_labels && row.id == menu_id("power-cancel") && row.action == PowerModalItemAction::Back {
            focus.item_with_terminal_up(ui, row.id, rect, hit_clip, Place::Page)
        } else {
            focus.item(ui, row.id, rect, hit_clip, Place::Page)
        }
    });
    let focused = hit.as_ref().is_some_and(|hit| hit.focused) || (!active && row.enabled && focus.current == Some(row.id));
    let strong = contrast_buttons(ui);
    let glow = hit.as_ref().map_or(0.0, |hit| hit.glow);
    if active && focused {
        focus.hide_ring();
    }
    if let Some(resp) = hit.as_ref().and_then(|hit| hit.response.as_ref()) {
        resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let p = ui.painter().with_clip_rect(clip);
    if active && row.enabled && hit_visible {
        super::super::paint::qa_record_menu_control(&p, row.id, rect, &row.label);
    }
    if focused {
        let bg = if strong { Color32::WHITE } else if row.danger && !flat_labels {
            SpPalette::DESTRUCTIVE_RED
        } else {
            SpPalette::FOCUS_BG
        };
        p.rect_filled(rect, CornerRadius::ZERO, bg);
    } else if glow > 0.01 {
        p.rect_filled(
            rect,
            CornerRadius::ZERO,
            SpPalette::GREYNEUTRAL_7.gamma_multiply(glow.clamp(0.0, 1.0)),
        );
    }
    let ink = if !row.enabled {
        SpPalette::GREYNEUTRAL_10
    } else if focused {
        if strong { Color32::BLACK } else if row.danger && !flat_labels {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FOCUS_INK
        }
    } else if row.danger && !flat_labels {
        SpPalette::DESTRUCTIVE_RED
    } else if flat_labels {
        zoo::CONTEXT_MENU_IDLE_INK
    } else {
        SpPalette::FIELD_LABEL
    };
    let pad_x = (if flat_labels { 14.0 } else { 16.0 }) * s;
    let cy = rect.center().y;
    let icon_w = if flat_labels {
        0.0
    } else {
        p.text(
            pos2(rect.left() + pad_x + 8.0 * s, cy),
            Align2::CENTER_CENTER,
            row.icon,
            w::font(16.0 * s),
            ink,
        );
        26.0 * s
    };
    let trailing_w = if let Some(value) = row.trailing_value {
        let font = w::font(SpTypography::ACTIVITY_META * text_s);
        let width = p.layout_no_wrap(value.to_owned(), font.clone(), ink).size().x
            .min(((rect.width() - 2.0 * pad_x - icon_w) * 0.42).max(1.0));
        super::super::paint::line(&p, pos2(rect.right() - pad_x, cy), Align2::RIGHT_CENTER,
            value, font, ink, width);
        width + 10.0 * s
    } else {
        0.0
    };
    paint_line(
        &p,
        rect.left() + pad_x + icon_w,
        cy,
        &row.label,
        w::font(SpTypography::FIELD_LABEL * text_s),
        ink,
        (rect.width() - pad_x * 2.0 - icon_w - trailing_w).max(1.0),
    );
    if row.divider_after && !flat_labels {
        primitives::sp_gradient_divider(
            &p,
            Rect::from_min_size(
                pos2(rect.left() + pad_x, rect.bottom() - 1.0 * s),
                vec2((rect.width() - pad_x * 2.0).max(1.0), 1.0 * s),
            ),
            SpPalette::FIELD_SEPARATOR,
        );
    }
    active && hit_visible && hit.is_some_and(|hit| hit.activated)
}

fn complete_status_note_paint(
    painter: &Painter, active: bool, opacity: f32, galley: &egui::Galley, pos: Pos2,
) -> bool {
    let rect = galley.rect.translate(pos.to_vec2());
    active && opacity >= 1.0 && painter.is_visible() && !galley.elided
        && rect.is_finite() && rect.is_positive() && painter.clip_rect().contains_rect(rect)
}

/// Shared centered context-menu card painter for Power / SystemPower:
/// `280px..=440px` wide, `#23262e` card via `sp_modal_shell`, `18px`
/// medium `#dcdedf` header, status notes, then flat rows. The caller has
/// already begun `focus` for this frame; `default_id` is guaranteed as the
/// safe default focus before returning.
#[allow(clippy::too_many_arguments)]
fn draw_context_menu_modal(
    ui: &mut Ui, focus: &mut Focus, scroll: &mut Scroller, screen: Rect,
    scale: f32, extent: f32, stick_delta: f32, active: bool, title: &str,
    notes: &[String], rows: &[PowerModalRowSpec], default_id: Id,
    launcher_scale: Option<f32>, launcher_root: Option<PowerRootGeometry>,
    system_review: bool,
) -> (Option<PowerModalItemAction>, bool) {
    let mut unused = false;
    draw_context_menu_modal_with_note(
        ui, focus, scroll, screen, scale, extent, stick_delta, active, title,
        notes, rows, default_id, launcher_scale, launcher_root, system_review, &mut unused,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_context_menu_modal_with_note(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    title: &str,
    notes: &[String],
    rows: &[PowerModalRowSpec],
    default_id: Id,
    launcher_scale: Option<f32>,
    launcher_root: Option<PowerRootGeometry>,
    system_review: bool,
    first_note_presented: &mut bool,
) -> (Option<PowerModalItemAction>, bool) {
    *first_note_presented = false;
    let page_scale = primitives::sanitize_scale(scale);
    if !primitives::rect_is_finite(screen) || rows.is_empty() {
        return (None, false);
    }
    let active = active && ui.is_enabled() && extent.is_finite() && extent > 0.0;
    // The input gate may close before the last visible frame. Keep its
    // disabled painter separate from the explicit appearance of the list.
    let foreground_extent = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 0.0 };
    let inherited_opacity = ui.opacity();
    let foreground_opacity = inherited_opacity * foreground_extent;
    let mut disabled;
    let ui = if !active {
        focus.take_press();
        if !rows.iter().any(|row| row.enabled && Some(row.id) == focus.current) {
            focus.current = rows.iter().find(|row| row.enabled && row.id == default_id)
                .or_else(|| rows.iter().find(|row| row.enabled)).map(|row| row.id);
        }
        disabled = ui.new_child(egui::UiBuilder::new().max_rect(screen));
        disabled.disable();
        &mut disabled
    } else { ui };
    let layout_bounds = screen.intersect(ui.clip_rect());
    if !layout_bounds.is_positive() {
        focus.take_press();
        return (None, false);
    }
    let header_h = launcher_root.map_or_else(|| super::chrome::header_height(screen, page_scale),
        |root| root.header_h);
    let flat_bounds = Rect::from_min_max(
        pos2(screen.left(), screen.top() + header_h), screen.max,
    ).intersect(layout_bounds);
    let external_title = launcher_scale.is_some()
        && layout_bounds.height() >= 152.0 * launcher_root.map_or(page_scale, |root| root.scale)
        && flat_bounds.is_positive();
    // The launcher Power card uses the normal picture scale and stays below
    // Home's chrome. QA44 D01 measures the scrim and card viewport separately.
    let s = if external_title {
        primitives::sanitize_scale(launcher_scale.unwrap_or(page_scale))
    } else {
        page_scale
    };
    let text_pct = super::settings_paint::native_text_scale_pct(ui.ctx());
    let text_factor = super::settings_paint::text_scale_factor(text_pct);
    let text_s = primitives::sanitize_scale(s * text_factor);
    // QA44 D01 uses the shared 280px launcher list at 100% text scale.
    // Only expand width and external caption clearance when text_factor > 1.0
    // so 100% retains strict official 280x48 + 42pt caption geometry.
    let mut flat = external_title.then(|| FlatContextList::new(flat_bounds, s));
    let mut row_h = flat.map_or_else(|| modal_button_height(s), |list| list.row_h);
    let mut caption_offset_y = 26.0 * s;
    if text_factor > 1.0 {
        row_h = row_h.max((SpTypography::FIELD_LABEL * text_s + 16.0 * s).ceil());
        if let Some(list) = flat.as_mut() {
            list.row_h = row_h;
            let p = ui.painter();
            let label_font = w::font(SpTypography::FIELD_LABEL * text_s);
            let trailing_font = w::font(SpTypography::ACTIVITY_META * text_s);
            let caption_font = w::font(18.0 * text_s);
            let pad_x = zoo::CONTEXT_MENU_PAD_CSS * s;
            let max_safe_w = (flat_bounds.width() - 2.0 * list.margin).max(1.0);
            let title_galley = p.layout_no_wrap(title.to_owned(), caption_font, SpPalette::FIELD_LABEL);
            let mut needed_w = list.width.max((title_galley.size().x + 16.0 * s).ceil());
            for row in rows {
                let label_w = p.layout_no_wrap(row.label.clone(), label_font.clone(), Color32::WHITE).size().x;
                let trailing_w = row.trailing_value.map_or(0.0, |v| {
                    p.layout_no_wrap(v.to_owned(), trailing_font.clone(), Color32::WHITE).size().x + 10.0 * s
                });
                needed_w = needed_w.max((label_w + trailing_w + 2.0 * pad_x + 4.0 * s).ceil());
            }
            list.width = needed_w.min(max_safe_w);
            let title_h = title_galley.size().y;
            caption_offset_y = (26.0 * s).max(title_h * 0.5 + 15.0 * s);
            list.caption = (42.0 * s).max((title_h + 20.0 * s).ceil());
        }
    }
    let header_h = if external_title {
        0.0
    } else if text_factor > 1.0 {
        (52.0 * s).max((18.0 * text_s + 24.0 * s).ceil())
    } else {
        52.0 * s
    };
    let pad_y = if external_title { 0.0 } else { 8.0 * s };
    let note_font = w::font(SpTypography::ACTIVITY_META * text_s);
    let card_w = flat.map_or_else(|| confirm_card_width(layout_bounds, s), |list| list.width);
    let note_w = (card_w - 32.0 * s).max(1.0);
    let note_color = SpPalette::GREYNEUTRAL_12;
    let note_layouts: Vec<_> = notes.iter().map(|note| {
        context_status_note(ui.painter(), note, note_font.clone(), note_color, note_w)
    }).collect();
    let note_gap = 8.0 * s;
    let notes_h: f32 = note_layouts.iter()
        .map(|g| g.as_ref().map_or(0.0, |g| g.size().y) + note_gap)
        .sum();
    let group_gaps = rows.iter().take(rows.len().saturating_sub(1)).filter(|row| row.divider_after).count();
    let list_h = flat.map_or(row_h * rows.len() as f32, |list| list.body_height(rows.len(), group_gaps));
    let total_content_h = pad_y * 2.0 + notes_h + list_h;
    let card_h = header_h + total_content_h;
    let (card, flat_height) = if let Some(mut list) = flat {
        list.reserve_power_row(flat_bounds);
        let (card, height) = list.centered_with_height(flat_bounds, card_h);
        (card, Some(height))
    } else {
        (centered_card(layout_bounds, card_w, card_h, s), None)
    };
    // Back is first in the system model. On overflow, keep it before
    // the scrolling status/action body and keep the same D-pad order.
    let pin_back = system_review && card_h > card.height() && rows[0].action == PowerModalItemAction::Back;
    let header_h = if pin_back {
        // When feasible, reserve a whole action row or a complete line of
        // copy, rather than allowing the title to make every body row inert.
        let body_min = row_h.max((SpTypography::ACTIVITY_META + 4.0) * text_s + pad_y * 2.0);
        let available = (card.height() - row_h - body_min).max(0.0);
        let fitting = header_h.min(available);
        if fitting >= 18.0 * text_s { fitting } else { 0.0 }
    } else { header_h };
    let content_h = if pin_back { total_content_h - row_h } else { total_content_h };

    // Backdrop keeps its own original extent and paint path, not the
    // foreground's alpha. In particular the composited launcher blur must
    // be submitted before the list, never captured with that list's opacity.
    let backdrop_opacity = ui.opacity();
    let backdrop = ui.painter().with_clip_rect(screen);
    if external_title {
        if contrast_buttons(ui) {
            let opacity = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
            backdrop.rect_filled(flat_bounds, CornerRadius::ZERO,
                Color32::from_black_alpha((188.0 * opacity).round() as u8));
        } else {
            // A launcher ROOT drawer excludes the global footer. Its D01
            // material belongs underneath that translucent footer too, but
            // the list, caption and outside hit strips keep their aperture.
            // Never widen a local/cropped canvas or a secondary viewport.
            // Input fencing dims a disabled child automatically. D01 is a
            // material, not a disabled control: use the inherited opacity
            // exactly, never force an already faded parent to opaque.
            let mut p = ui.painter().clone();
            p.set_opacity(inherited_opacity);
            let full_root = ui.ctx().content_rect();
            let material = if ui.ctx().viewport_id() == egui::ViewportId::ROOT
                && full_root.is_finite() && full_root.is_positive()
                && full_root.contains_rect(screen)
                && screen.min == full_root.min && screen.right() == full_root.right()
                && p.clip_rect().contains_rect(full_root)
            {
                full_root
            } else {
                screen
            };
            // One original D01 submission (dim, blur and opacity policy
            // unchanged) before the sharp card, not a second footer veil.
            super::modal_backdrop_gl::paint_power_backdrop(&p, material, s, extent, active);
        }
    } else {
        let opacity = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
        let scrim = SpPalette::MODAL_SCRIM_40.gamma_multiply(opacity);
        if scrim.a() > 0 {
            backdrop.rect_filled(screen, CornerRadius::ZERO, scrim);
        }
    }
    // Only the card, caption, notes, rows and dividers receive this shared
    // visual extent. Restoring the opacity below does not re-enable input.
    ui.set_opacity(foreground_opacity);
    let chrome = if external_title {
        flat_context_shell_with_scrim(ui, screen, screen, card, extent, 0.0)
    } else {
        primitives::sp_modal_shell_without_scrim(ui, screen, card, None, s)
    };
    let p = ui.painter().with_clip_rect(screen);
    if external_title {
        paint_flat_context_caption_scaled(&p, card, card.center().x, title, text_s, caption_offset_y);
    } else if header_h > 0.0 {
        paint_line(
            &p, card.left() + 16.0 * s, card.top() + header_h * 0.5, title,
            w::font_medium(18.0 * text_s), SpPalette::HIGH_EMPHASIS, (card.width() - 32.0 * s).max(1.0),
        );
        p.line_segment(
            [pos2(card.left(), card.top() + header_h), pos2(card.right(), card.top() + header_h)],
            Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
    }

    let pinned_top = card.top() + header_h;
    let body_top = if pin_back { (pinned_top + row_h).min(card.bottom()) } else { pinned_top };
    let viewport = Rect::from_min_max(pos2(card.left(), body_top), card.max);
    let clip = viewport.intersect(layout_bounds);
    // A translated f32 rectangle can round on y + height and lose a
    // fraction again on max - min. Decide overflow in local coordinates,
    // but keep the actual rectangle for painting and full-row hit clipping.
    let viewport_h = flat_height.unwrap_or_else(|| viewport.height());
    let max_offset = (content_h - viewport_h).max(0.0);
    scroll.clamp(content_h, viewport_h);
    let drag_blocked = scroll.drawer_gesture(ui, focus, clip, active);
    let stick_scrolling = stick_delta.is_finite() && stick_delta != 0.0;
    // The flat launcher has the same logical off-clip D-pad rows as the
    // SystemPower page. Manual reading is not an activation gesture.
    let reading = drag_blocked || (max_offset > 0.0 && stick_scrolling);
    if reading {
        focus.take_press();
    }
    let offset = scroll_offset(scroll, if active { stick_delta } else { 0.0 }, content_h, viewport_h);
    let mut action = None;
    if pin_back {
        let back = &rows[0];
        let rect = Rect::from_min_max(pos2(card.left(), pinned_top), pos2(card.right(), body_top));
        if paint_power_row(ui, focus, card.intersect(layout_bounds), rect, back, active, s, false, true) {
            action = Some(back.action);
        }
    }

    let mut y = viewport.top() - offset + pad_y;
    let notes_painter = p.with_clip_rect(clip);
    for (index, galley) in note_layouts.into_iter().enumerate() {
        if let Some(galley) = galley {
            let note_h = galley.size().y;
            let pos = pos2(card.left() + 16.0 * s, y);
            if index == 0 {
                *first_note_presented =
                    complete_status_note_paint(&notes_painter, active, foreground_opacity, &galley, pos);
            }
            notes_painter.galley(pos, galley, note_color);
            y += note_h;
        }
        y += note_gap;
    }
    let first_row_y = viewport.top() + (notes_h - offset);
    let end = (offset == max_offset).then_some(viewport.bottom());
    let mut gaps_before = 0;
    for (i, row) in rows.iter().enumerate().skip(usize::from(pin_back)) {
        let (top, bottom) = if let Some(list) = flat {
            let total = (rows.len(), group_gaps);
            (list.row_edge(first_row_y, end, total, (i, gaps_before)),
             list.row_edge(first_row_y, end, total, (i + 1, gaps_before)))
        } else {
            (y, y + row_h)
        };
        let rect = Rect::from_min_max(pos2(card.left(), top), pos2(card.right(), bottom));
        if paint_power_row(ui, focus, clip, rect, row, active, s, external_title, true) {
            action = Some(row.action);
        }
        y = bottom;
        if let Some(list) = flat.filter(|_| row.divider_after && i + 1 < rows.len()) {
            gaps_before += 1;
            let next = list.row_edge(first_row_y, end, (rows.len(), group_gaps), (i + 1, gaps_before));
            paint_flat_context_gap(
                &p.with_clip_rect(clip),
                Rect::from_min_max(pos2(card.left(), bottom), pos2(card.right(), next)),
            );
        }
    }
    // Capability loss must not select a positional neighbor (e.g. Change
    // Account). Resolve the deterministic fallback after processing input,
    // so a press on a disappearing item cannot activate the replacement.
    if active {
        if focus.current.is_some_and(|id| !focus.exists(id)) {
            focus.current = None;
        }
        focus.end(&[default_id], default_id);
    }
    // The in-game card can overflow just like the launcher card at high zoom.
    // Let D-pad focus reveal its row; a manual stick gesture still takes precedence.
    let pinned_focused = pin_back && focus.current == Some(rows[0].id);
    if active && !pinned_focused && max_offset > 0.0 {
        let before = scroll.target;
        scroll.follow_drawer(focus, viewport, drag_blocked || stick_scrolling);
        scroll.clamp(content_h, viewport_h);
        if (before - scroll.target).abs() > 0.01 {
            ui.ctx().request_repaint();
        }
    }
    ui.set_opacity(backdrop_opacity);
    let dismissed = active && !drag_blocked && chrome.dismissed_outside;
    (if dismissed || reading { None } else { action }, dismissed)
}


/// The flat launcher list has a local calibrated picture scale. The header
/// reservation is still governed separately by the actual current page scale.
fn launcher_power_picture_scale(picture_scale: f32, in_game: bool) -> Option<f32> {
    (!in_game).then(|| primitives::sanitize_scale(picture_scale))
}

#[derive(Clone, Copy)]
pub(crate) struct PowerRootGeometry {
    scale: f32,
    header_h: f32,
}

/// The caller supplies the known committed mode and actual reserved body.
/// The ROOT scale getter itself is same-pass, ROOT-only, standard-text and
/// absent for high contrast/in-game. Do not infer Auto from its numeric value.
pub(crate) fn launcher_power_root_geometry(
    ui: &Ui, drawer: Rect, body: Rect, auto: bool, standard_launcher: bool,
) -> Option<PowerRootGeometry> {
    let ctx = ui.ctx();
    let full = ctx.content_rect();
    let root = super::detail_body_paint::standard_auto_root_scale(
        full, drawer, ctx.pixels_per_point(), standard_launcher, auto,
        super::chrome::root_launcher_geometry_scale(ctx),
    )?;
    // The drawer starts at the full root top, and the body has already
    // excluded ROOT chrome; never apply a translated or compact body's offset.
    super::detail_body_paint::standard_auto_root_scale(
        full, body, ctx.pixels_per_point(), standard_launcher, auto, Some(root),
    )?;
    if ((drawer.top() - full.top()) * ctx.pixels_per_point()).abs() > 1.0 { return None; }
    let header_h = super::detail_body_paint::reserved_root_top(full, body, Some(root))?;
    (header_h > 0.0 && header_h < drawer.height()).then_some(PowerRootGeometry { scale: root, header_h })
}

/// Render the centered SteamOS `Power` modal (`BasicContextMenuModal`).
/// Returns `(Option<PowerModalItemAction>, dismissed_outside)`. Default
/// focus is Sleep if available, otherwise Cancel (Return to game in a game).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_power_modal(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    page_scale: f32,
    picture_scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    model: &PowerModalModel,
) -> (Option<PowerModalItemAction>, bool) {
    draw_power_modal_for_client(ui, focus, scroll, screen, page_scale, picture_scale, extent, stick_delta, active, model, [false; 2])
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_power_modal_for_client(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    page_scale: f32,
    picture_scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    model: &PowerModalModel,
    client_ready: [bool; 2],
) -> (Option<PowerModalItemAction>, bool) {
    draw_power_modal_for_client_root(ui, focus, scroll, screen, page_scale, picture_scale,
        extent, stick_delta, active, model, client_ready, None)
}

/// Native Power adapter; old callers and fixtures retain their fallback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_power_modal_for_client_root(
    ui: &mut Ui, focus: &mut Focus, scroll: &mut Scroller, screen: Rect,
    page_scale: f32, picture_scale: f32, extent: f32, stick_delta: f32,
    active: bool, model: &PowerModalModel, client_ready: [bool; 2],
    root: Option<PowerRootGeometry>,
) -> (Option<PowerModalItemAction>, bool) {
    draw_power_modal_for_client_root_with_note(
        ui, focus, scroll, screen, page_scale, picture_scale, extent, stick_delta,
        active, model, client_ready, root,
    ).0
}

/// A per-paint witness. Unlike the model, it cannot prove a note that was
/// clipped, faded, disabled, or only present in a previous pass.
#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_power_modal_for_client_root_with_note(
    ui: &mut Ui, focus: &mut Focus, scroll: &mut Scroller, screen: Rect,
    page_scale: f32, picture_scale: f32, extent: f32, stick_delta: f32,
    active: bool, model: &PowerModalModel, client_ready: [bool; 2],
    root: Option<PowerRootGeometry>,
) -> ((Option<PowerModalItemAction>, bool), bool) {
    let root = root.filter(|_| !model.in_game);
    let rows = power_rows_for_client(model, client_ready);
    let default = if focus.current.is_none() { model.entry_focus() }
        else if model.in_game { menu_id("leave") }
        else { menu_id("power-cancel") };
    let launcher_scale = root.map(|root| root.scale)
        .or_else(|| launcher_power_picture_scale(picture_scale, model.in_game));
    let mut first_note_presented = false;
    let intent = draw_context_menu_modal_with_note(
        ui,
        focus,
        scroll,
        screen,
        page_scale,
        extent,
        stick_delta,
        active,
        t!("Power"),
        &model.status_notes,
        &rows,
        default,
        launcher_scale,
        root,
        false,
        &mut first_note_presented,
    );
    // Preserve the explicit navigation action separately from the scrim.
    // The owner alone knows whether this Power page has a live Guide opener.
    (intent, first_note_presented)
}

/// Read-only model for `View::SystemPower` diagnostic/action modal.
#[derive(Clone, Debug)]
pub(crate) struct SystemPowerModalModel {
    pub available_actions: Vec<(Id, &'static str, String, bool, PowerAction)>,
    pub pending_focus_id: Option<Id>,
    pub notes: Vec<String>,
}

/// Render `View::SystemPower` modal. Returns
/// `(Option<PowerModalItemAction>, dismissed_outside)`. `Back` is listed
/// first and default-focused; available host actions follow in caller order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_system_power_modal(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    model: &SystemPowerModalModel,
) -> (Option<PowerModalItemAction>, bool) {
    let mut rows = vec![PowerModalRowSpec {
        id: menu_id("back"),
        icon: icons::BACK,
        label: t!("Back").to_owned(),
        trailing_value: None,
        enabled: true,
        danger: false,
        divider_after: false,
        action: PowerModalItemAction::Back,
    }];
    for (id, icon, label, danger, action) in &model.available_actions {
        rows.push(PowerModalRowSpec {
            id: *id,
            icon,
            label: label.clone(),
            trailing_value: None,
            enabled: true,
            danger: *danger,
            divider_after: false,
            action: PowerModalItemAction::ConfirmSystem(*action),
        });
    }
    let default_id = model.pending_focus_id.unwrap_or_else(|| menu_id("back"));
    draw_context_menu_modal(
        ui,
        focus,
        scroll,
        screen,
        scale,
        extent,
        stick_delta,
        active,
        t!("System power"),
        &model.notes,
        &rows,
        default_id,
        None,
        None,
        true,
    )
}

// ---------------------------------------------------------------------------
// 3. Standard SteamOS confirmation modal (`mod 2053`, 660px, default-Cancel)
// ---------------------------------------------------------------------------

const CONFIRM_CARD_WIDTH: f32 = 660.0;
const CONFIRM_CARD_BORDER: f32 = 2.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfirmPresentation {
    Standard,
    StopInformation { back_ready: bool },
    Uninstall,
}

// Uninstall shares the shell width; its destructive review retains its own button spacing.
const UNINSTALL_BUTTON_GAP: f32 = 29.5;
const UNINSTALL_BUTTON_HEIGHT: f32 = 42.0;
const UNINSTALL_BUTTON_IDLE: Color32 = Color32::from_rgb(0x32, 0x37, 0x3d);
const UNINSTALL_WARNING_INK: Color32 = Color32::from_rgb(0xff, 0xd1, 0x9c);

pub(in crate::bigpicture) fn confirm_card_width(screen: Rect, scale: f32) -> f32 {
    (CONFIRM_CARD_WIDTH * scale).min((screen.width() - 32.0 * scale).max(1.0))
}

/// mod 2053: padding: calc(12px + 2.25vh) 2.8vw. Viewport units are
/// already in painter coordinates; only the fixed CSS pixel term is scaled.
fn confirm_card_padding(viewport: Vec2, width: f32, scale: f32) -> Vec2 {
    // Keep room for two controls and their gutter when the viewport is very narrow.
    let max_x = ((width - (2.0 * CONFIRM_CARD_BORDER + 100.0) * scale) * 0.5).max(0.0);
    vec2(
        (viewport.x * SpMetrics::PAGE_GUTTER_VW).clamp(0.0, max_x),
        12.0 * scale + 0.0225 * viewport.y.max(0.0),
    )
}

// The review text scrolls; the action row never scrolls out with it.
fn confirm_footer(card_top: f32, card_bottom: f32, padding: f32, button_h: f32) -> egui::emath::Rangef {
    let height = (card_bottom - card_top).max(0.0);
    let h = button_h.min(height).max(0.0);
    let bottom = card_bottom - padding.max(0.0).min(height - h);
    // Keep the measured trailing edge. Reconstructing it as (bottom - h) + h
    // can land outside the card by one ULP and retire both otherwise visible actions.
    egui::emath::Rangef::new((bottom - h).max(card_top), bottom)
}

// Preserve the full button row and a complete disclosure line. Spend the
// most compact views' decorative outer/inner spacing, not text or controls.
fn confirm_card_height_limit(height: f32, scale: f32, minimum_review_height: f32) -> f32 {
    let margin = (16.0 * scale).min(((height - minimum_review_height) * 0.5).max(0.0));
    height - 2.0 * margin
}

fn confirm_review_insets(
    max_card_height: f32,
    padding: f32,
    footer_gap: f32,
    button_height: f32,
    line_height: f32,
) -> (f32, f32) {
    let budget = (max_card_height - button_height - line_height).max(0.0);
    let ideal = 2.0 * padding + footer_gap;
    let fit = (budget / ideal.max(1.0)).min(1.0);
    (padding * fit, footer_gap * fit)
}

// When a warning is the last disclosure block, its paint is inset inside
// its own chrome. Reserve the complete final line at the scroll limit,
// including actual ink above the row and the trailing chrome below it.
fn confirm_warning_tail(galley: &egui::Galley, block_h: f32, scale: f32, uninstall: bool) -> f32 {
    galley.rows.last().map_or(0.0, |row| {
        let ink = row.visuals.mesh_bounds.translate(row.pos.to_vec2());
        let top = if ink.is_positive() { row.rect().top().min(ink.top()) } else { row.rect().top() };
        let inset = if uninstall { 5.0 * scale } else { (block_h - galley.size().y) * 0.5 };
        (block_h - inset - top).max(0.0).ceil()
    })
}

fn standard_disclosure_replaced(ui: &Ui, disclosure: Id) -> bool {
    let key = Id::new(("steam-standard-confirm-disclosure", ui.ctx().viewport_id(), ui.layer_id()));
    ui.ctx().data_mut(|data| {
        let previous = data.get_temp::<Id>(key);
        data.insert_temp(key, disclosure);
        previous.is_some_and(|old| old != disclosure)
    })
}

// Keep the review copy verbatim and prefer normal word breaks. If a token
// still overflows (a URL or path), fall back to glyph breaks rather than
// horizontally clipping the tail or replacing it with an ellipsis.
fn review_galley(
    p: &Painter,
    width: f32,
    mut job: LayoutJob,
) -> std::sync::Arc<egui::Galley> {
    let width = width.max(1.0);
    job.wrap.max_width = width;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    let galley = p.layout_job(job);
    if galley.size().x > width + 0.5 {
        let mut job = (*galley.job).clone();
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    } else {
        galley
    }
}

fn review_copy(
    p: &Painter,
    width: f32,
    text: &str,
    font: FontId,
    ink: Color32,
) -> std::sync::Arc<egui::Galley> {
    review_galley(p, width, LayoutJob::simple(text.to_owned(), font, ink, width))
}

fn confirm_heading_job(title: &str, scale: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.append(
        &title.to_uppercase(),
        0.0,
        egui::text::TextFormat {
            font_id: w::font_bold(SpTypography::PAGE_TITLE * scale),
            extra_letter_spacing: scale,
            color: SpPalette::HIGH_EMPHASIS,
            ..Default::default()
        },
    );
    job
}

// Handoff actions are part of the disclosure: a narrow viewport must not
// abbreviate which operation the native consent owner is about to perform.
// Preserve the zoo button font, padding and centered ink, measuring the
// full text once for both the row height and its eventual paint.
fn handoff_action_galley(
    p: &Painter,
    width: f32,
    label: &str,
    text_scale: f32,
) -> std::sync::Arc<egui::Galley> {
    let pad_x = zoo::BUTTON_PAD_X_CSS.min(width * 0.25);
    let mut job = LayoutJob::default();
    job.halign = egui::Align::Center;
    job.append(label, 0.0, egui::text::TextFormat {
        font_id: w::font(16.0 * text_scale),
        color: Color32::PLACEHOLDER,
        line_height: Some(20.0 * text_scale),
        ..Default::default()
    });
    review_galley(p, (width - 2.0 * pad_x).max(1.0), job)
}

struct HandoffReviewSpace {
    body_h: f32,
    button_h: f32,
    footer_gap: f32,
}

fn handoff_review_space(
    inner_h: f32,
    item_gap: f32,
    desired_button_h: f32,
    review_row_h: f32,
) -> HandoffReviewSpace {
    const FOOTER_GAP: f32 = 20.0;
    const MIN_BUTTON_H: f32 = 48.0;
    // Keep the ordinary zoo spacing when it fits. On a short viewport,
    // spend the decorative gap before clipping action labels or the first
    // full review line. The wrapped title itself never sets the reservation.
    let available = inner_h - 3.0 * item_gap;
    let button_h = desired_button_h.min((available - review_row_h).max(MIN_BUTTON_H));
    let footer_gap = (available - button_h - review_row_h).clamp(0.0, FOOTER_GAP);
    HandoffReviewSpace {
        body_h: available - button_h - footer_gap,
        button_h,
        footer_gap,
    }
}

/// The handoff consent owner still receives the native egui modal response
/// and the same Cancel/Confirm response order. Only the Steam skin paints it.
pub(crate) fn draw_handoff_modal(
    ctx: &egui::Context,
    id: Id,
    title: &str,
    message: &str,
    detail: Option<&str>,
    cancel: &str,
    confirm: &str,
    input: &mut crate::bigpicture::handoff::Input,
) -> egui::ModalResponse<(egui::Response, egui::Response)> {
    let viewport = ctx.content_rect();
    let text_pct = super::settings_paint::native_text_scale_pct(ctx);
    let text_s = super::settings_paint::text_scale_factor(text_pct);
    let card_w = confirm_card_width(viewport, 1.0);
    let pad = confirm_card_padding(viewport.size(), card_w, 1.0);
    // egui::Frame stores integer margins. Subtract the *applied* margin
    // rather than a fractional ideal so the outer box stays 660 points.
    let vertical_margin = pad.y.min((viewport.height() - 100.0).max(0.0) * 0.15);
    let margin = egui::Margin::symmetric(pad.x.round() as i8, vertical_margin.round() as i8);
    let width = (card_w - 2.0 * (f32::from(margin.left) + CONFIRM_CARD_BORDER)).max(1.0);
    let inner_height = viewport.height() - 2.0 * (f32::from(margin.top) + CONFIRM_CARD_BORDER + 6.0);
    egui::Modal::new(id)
        .backdrop_color(SpPalette::MODAL_SCRIM_40)
        .frame(egui::Frame::new()
            .fill(SpPalette::GREYNEUTRAL_2)
            .stroke(Stroke::new(CONFIRM_CARD_BORDER, SpPalette::GREYNEUTRAL_6))
            .corner_radius(CornerRadius::same(2))
            .inner_margin(margin))
        .show(ctx, |ui| {
            ui.set_width(width);
            let gap = zoo::MODAL_BUTTON_ROW_GAP_CSS.min(width * 0.25);
            let button_w = ((width - gap) * 0.5).max(1.0);
            let cancel_text = handoff_action_galley(ui.painter(), button_w, cancel, text_s);
            let confirm_text = handoff_action_galley(ui.painter(), button_w, confirm, text_s);
            let text_h = cancel_text.size().y.max(confirm_text.size().y);
            let desired_row_h = (text_h + 2.0 * zoo::BUTTON_PAD_Y_CSS).max(48.0);
            let review_row_h = ui.fonts_mut(|fonts| {
                let heading = fonts.row_height(&w::font_bold(SpTypography::PAGE_TITLE * text_s));
                let body = fonts.row_height(&w::font(SpTypography::FIELD_LABEL * text_s));
                let detail = if detail.is_some() {
                    fonts.row_height(&w::font(SpTypography::ACTIVITY_META * text_s))
                } else {
                    0.0
                };
                heading.max(body).max(detail).ceil()
            }).max(SpTypography::FIELD_LABEL * text_s);
            let space = handoff_review_space(
                inner_height, ui.spacing().item_spacing.y, desired_row_h, review_row_h,
            );
            let button_size = vec2(button_w, space.button_h);
            let label_w = (button_w - 2.0 * zoo::BUTTON_PAD_X_CSS.min(button_w * 0.25)).max(1.0);
            let labels_fit = [cancel_text.as_ref(), confirm_text.as_ref()].into_iter().all(|g| {
                !g.elided && g.size().x <= label_w + 0.5
                    && g.size().y + 2.0 * zoo::BUTTON_PAD_Y_CSS <= button_size.y + 0.5
            });
            crate::bigpicture::handoff::review_body(ui, space.body_h, input, |ui| {
                // A long heading is part of the disclosure, not space stolen
                // from the fixed action row on narrow/high-zoom views.
                let width = width.min(ui.available_width()).max(1.0);
                let heading = review_galley(ui.painter(), width, confirm_heading_job(title, text_s));
                ui.label(heading);
                ui.add_space(12.0);
                let message = review_copy(ui.painter(), width, message, w::font(SpTypography::FIELD_LABEL * text_s), SpPalette::FIELD_LABEL);
                ui.label(message);
                if let Some(detail) = detail {
                    ui.add_space(6.0);
                    let detail = review_copy(ui.painter(), width, detail, w::font(SpTypography::ACTIVITY_META * text_s), SpPalette::GREYNEUTRAL_12);
                    ui.label(detail);
                }
            });
            ui.add_space(space.footer_gap);
            let can_review = ui.is_visible() && ui.opacity() >= 0.99
                && space.body_h + 0.001 >= review_row_h && labels_fit;
            let strong = contrast_buttons(ui);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let button = |ui: &mut Ui, label: &std::sync::Arc<egui::Galley>| {
                    let (rect, response) = ui.allocate_exact_size(button_size, Sense::click());
                    let state = if response.has_focus() {
                        if strong {
                            zoo::ZooButtonState::HighContrastFocused
                        } else {
                            zoo::ZooButtonState::Focused
                        }
                    } else {
                        zoo::ZooButtonState::Idle
                    };
                    let p = ui.painter();
                    let ink = zoo::paint_zoo_button_face(p, rect, state, 1.0);
                    let pos = pos2(rect.center().x, rect.center().y - label.size().y * 0.5);
                    p.with_clip_rect(rect.intersect(p.clip_rect())).galley(pos, label.clone(), ink);
                    response.on_hover_cursor(egui::CursorIcon::PointingHand)
                };
                let back = button(ui, &cancel_text);
                let open = ui.add_enabled_ui(can_review, |ui| button(ui, &confirm_text)).inner;
                (back, open)
            }).inner
        })
}

pub(crate) fn uninstall_confirm_spec(
    id: model::AppId,
    name: &str,
    size: &str,
    location: String,
    locked: bool,
) -> SpConfirmModalSpec {
    SpConfirmModalSpec {
        title: t!("Uninstall").to_owned(),
        body_lines: vec![
            format!("{} {}", t!("Uninstall {name}?", name = name), t!("This deletes {size} from:", size = size)),
            location,
        ],
        warning_callout: Some(t!("Saves kept inside the game folder are deleted too. Steam Cloud saves aren't affected.").to_owned()),
        cancel_id: Id::unique(("bp-manage-uninst-cancel", id)),
        cancel_label: t!("Cancel").to_owned(),
        confirm_id: Id::unique(("bp-manage-uninst-go", id)),
        confirm_icon: Some(icons::TRASH),
        confirm_label: t!("Uninstall").to_owned(),
        destructive: !locked,
    }
}

/// Specification for any standard SteamOS confirmation dialog
/// (`ConfirmStop`, `ConfirmLeave`, `ConfirmQuit`, `ConfirmSignOut`,
/// `ConfirmSystem`, `ConfirmUninstall`, `StoreHandoff`, `SdEject`,
/// `WifiForget`).
#[derive(Clone, Debug)]
pub(crate) struct SpConfirmModalSpec {
    pub title: String,
    pub body_lines: Vec<String>,
    pub warning_callout: Option<String>,
    pub cancel_id: Id,
    pub cancel_label: String,
    pub confirm_id: Id,
    pub confirm_icon: Option<&'static str>,
    pub confirm_label: String,
    pub destructive: bool,
}

/// Outcome returned by [`draw_confirm_modal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpConfirmOutcome {
    pub cancel_activated: bool,
    pub confirm_activated: bool,
    pub confirm_clicked_primary: bool,
    pub confirm_focused: bool,
    pub dismissed_outside: bool,
}

impl SpConfirmOutcome {
    fn dismissed(dismissed_outside: bool) -> Self {
        Self {
            cancel_activated: false,
            confirm_activated: false,
            confirm_clicked_primary: false,
            confirm_focused: false,
            dismissed_outside,
        }
    }
}

// The reference buttons are text-only. Keep the existing inverted Cancel
// and red destructive focus, rather than treating the official confirm focus
// as a reason to make the dangerous control primary on entry.
#[allow(clippy::too_many_arguments)]
fn paint_uninstall_button(
    ui: &Ui, focus: &mut Focus, clip: Rect, rect: Rect, id: Id,
    label: &str, destructive: bool, s: f32, text_s: f32, pointer_blocked: bool,
) -> Hit {
    let hit_rect = modal_touch_rect(rect);
    let hit_visible = !pointer_blocked
        && rect.is_positive()
        && clip.contains_rect(rect)
        && clip.contains_rect(hit_rect);
    let interaction_clip = if hit_visible { clip } else { Rect::NOTHING };
    let mut hit = focus.item(ui, id, hit_rect, interaction_clip, Place::Page);
    if let Some(response) = hit.response.take() {
        hit.response = Some(response.on_hover_cursor(egui::CursorIcon::PointingHand));
    }
    let p = ui.painter().with_clip_rect(clip);
    let radius = CornerRadius::same((2.0 * s).round() as u8);
    let (fill, ink) = if hit.focused {
        focus.hide_ring();
        zoo::paint_button_focus_shadow(&p, rect, s);
        if contrast_buttons(ui) {
            (Color32::WHITE, Color32::BLACK)
        } else if destructive {
            (SpPalette::DESTRUCTIVE_RED, SpPalette::HIGH_EMPHASIS)
        } else {
            (SpPalette::FOCUS_BG, zoo::BUTTON_FOCUSED_INK)
        }
    } else {
        (UNINSTALL_BUTTON_IDLE, SpPalette::FIELD_LABEL)
    };
    p.rect_filled(rect, radius, fill);
    if hit.focused {
        p.rect_stroke(
            rect.expand(2.0 * s), radius,
            Stroke::new(
                (2.0 * s).max(1.5),
                if destructive { SpPalette::FOCUS_BG } else { SpPalette::BLUE_8 },
            ),
            StrokeKind::Outside,
        );
    }
    let p = p.with_clip_rect(rect.intersect(clip));
    // Measure the entire action label before drawing. A narrow localized
    // confirmation must not hide the part that distinguishes it from Cancel.
    let mut font = w::font(SpTypography::FIELD_LABEL * text_s);
    let measured = p.layout_no_wrap(label.to_owned(), font.clone(), ink);
    let fit = ((rect.width() - 12.0 * s).max(1.0) / measured.size().x.max(1.0))
        .min(rect.height() / measured.size().y.max(1.0)).min(1.0);
    font.size *= fit;
    let galley = if fit < 1.0 { p.layout_no_wrap(label.to_owned(), font, ink) } else { measured };
    p.galley(Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size()).min, galley, ink);
    hit
}

// Standard neutral/danger sp_button uses a single line, two 14px insets
// and an optional 16px icon with an 8px gap. Keep the real hit rectangles
// fixed. Only reduce the paint scale when the translated action would elide.
fn standard_action_scale(
    p: &Painter, rect: Rect, label: &str, icon: Option<&str>, scale: f32,
) -> Option<f32> {
    if label.trim().is_empty() || label.contains(['\n', '\r']) { return None; }
    let mut s = scale;
    for _ in 0..5 {
        let text = p.layout_no_wrap(label.to_owned(), w::font_bold(SpTypography::FIELD_LABEL * s), Color32::WHITE);
        let icon = icon.filter(|v| !v.is_empty()).map(|v|
            p.layout_no_wrap(v.to_owned(), w::font(16.0 * s), Color32::WHITE).size());
        let width = text.size().x + 28.0 * s + icon.map_or(0.0, |v| v.x + 8.0 * s);
        let height = text.size().y.max(icon.map_or(0.0, |v| v.y));
        if width + 1.0 <= rect.width() && height <= rect.height() { return Some(s); }
        if s <= 0.5 { break; }
        // Font hinting changes glyph advances at the new DPI. Verify the
        // measured result again before allowing a positive action.
        let ratio = ((rect.width() - 2.0) / width.max(1.0)).min(rect.height() / height.max(1.0));
        s = primitives::sanitize_scale((s * ratio * 0.98).max(0.5));
    }
    None
}

// Keep painted edges bit-exact on axes which already fit. Rebuilding a
// fractional row from center + size can put its hit just outside the clip
// or make it differ from the row used to validate a retained press.
fn modal_touch_rect(mut rect: Rect) -> Rect {
    let min = super::super::paint::MIN_HIT_TARGET_PX;
    if rect.width() < min {
        let center = rect.center().x;
        rect.min.x = center - min * 0.5;
        rect.max.x = center + min * 0.5;
    }
    if rect.height() < min {
        let center = rect.center().y;
        rect.min.y = center - min * 0.5;
        rect.max.y = center + min * 0.5;
    }
    rect
}

fn confirm_button_rects(area: Rect, s: f32, presentation: ConfirmPresentation) -> [Rect; 2] {
    let gap = (match presentation {
        ConfirmPresentation::Standard | ConfirmPresentation::StopInformation { .. } => 12.0,
        ConfirmPresentation::Uninstall => UNINSTALL_BUTTON_GAP,
    } * s).min(area.width() * 0.25);
    let width = ((area.width() - gap) * 0.5).max(1.0);
    [
        Rect::from_min_max(area.min, pos2(area.left() + width, area.bottom())),
        Rect::from_min_max(pos2(area.left() + width + gap, area.top()), area.max),
    ]
}

/// Bottom Cancel/Confirm button pair shared by the `mod 2053` dialogs.
/// Cancel is registered first and guaranteed as the default focus;
/// destructive confirms use `SpButtonKind::Danger` (`#de3618` on focus).
#[allow(clippy::too_many_arguments)]
fn paint_cancel_confirm_pair(
    ui: &Ui,
    focus: &mut Focus,
    clip: Rect,
    area: Rect,
    cancel_id: Id,
    cancel_label: &str,
    confirm_id: Id,
    confirm_icon: Option<&'static str>,
    confirm_label: &str,
    destructive: bool,
    active: bool,
    confirm_ready: bool,
    s: f32,
    presentation: ConfirmPresentation,
    pointer_blocked: bool,
) -> (SpConfirmOutcome, bool) {
    let [cancel_rect, confirm_rect] = confirm_button_rects(area, s, presentation);
    let live_clip = clip.intersect(ui.clip_rect());
    let fully_visible = |rect: Rect, target: Rect| {
        rect.is_positive() && live_clip.contains_rect(rect) && live_clip.contains_rect(target)
    };
    let cancel_target = modal_touch_rect(cancel_rect);
    let cancel_visible = fully_visible(cancel_rect, cancel_target);
    let confirm_target = modal_touch_rect(confirm_rect);
    let confirm_visible = fully_visible(confirm_rect, confirm_target);
    if active && pointer_blocked {
        // The retiring contact must not produce a Response. Egui picks a
        // new down using the previous pass, so keep both real footer targets
        // registered for the next independent tap without reviving this one.
        focus.retire_drawer_pointer_for_repaint();
    }
    let interaction_clip = |visible| {
        if visible { live_clip } else { Rect::NOTHING }
    };
    if active {
        let painter = ui.painter();
        super::super::paint::qa_record_menu_control(painter, cancel_id, cancel_rect.intersect(live_clip), cancel_label);
        super::super::paint::qa_record_menu_control(painter, confirm_id, confirm_rect.intersect(live_clip), confirm_label);
    }
    let text_s = primitives::sanitize_scale(
        s * super::settings_paint::text_scale_factor(
            super::settings_paint::native_text_scale_pct(ui.ctx()),
        ),
    );
    let mut labels_fit = true;
    let (cancel_hit, confirm_hit) = if presentation == ConfirmPresentation::Uninstall {
        (
            paint_uninstall_button(
                ui, focus, live_clip, cancel_rect, cancel_id, cancel_label, false, s, text_s,
                !cancel_visible,
            ),
            paint_uninstall_button(
                ui, focus, live_clip, confirm_rect, confirm_id, confirm_label, destructive, s, text_s,
                !confirm_visible,
            ),
        )
    } else {
        let cancel_scale = standard_action_scale(ui.painter(), cancel_rect, cancel_label, None, text_s);
        let confirm_scale = standard_action_scale(ui.painter(), confirm_rect, confirm_label, confirm_icon, text_s);
        labels_fit = cancel_scale.is_some() && confirm_scale.is_some();
        let cancel_hit = if presentation == ConfirmPresentation::Standard {
            primitives::sp_modal_cancel(ui, focus, cancel_id, cancel_rect, cancel_target,
                interaction_clip(cancel_visible), cancel_label, cancel_scale.unwrap_or(0.5))
        } else {
            primitives::sp_button(ui, focus, cancel_id, cancel_rect, interaction_clip(cancel_visible),
                None, cancel_label, SpButtonKind::Neutral, None, cancel_scale.unwrap_or(0.5))
        };
        let confirm_kind = if destructive {
            SpButtonKind::Danger
        } else {
            SpButtonKind::Neutral
        };
        let confirm_hit = primitives::sp_button(
            ui,
            focus,
            confirm_id,
            confirm_rect,
            // The generic button centers its minimum hit box. At fractional scales
            // its rounded top can cross the disclosure boundary; keep the pointer
            // registration inside the same target the modal reserved and validated.
            interaction_clip(confirm_visible).intersect(confirm_target),
            confirm_icon,
            confirm_label,
            confirm_kind,
            None,
            confirm_scale.unwrap_or(0.5),
        );
        (cancel_hit, confirm_hit)
    };
    focus.end(&[cancel_id], cancel_id);
    let cancelled = active && cancel_visible && cancel_hit.activated;
    // Focus still drains a blocked A on this frame, but clipped actions
    // cannot activate. The owner's direct Back route remains independent.
    let confirm_activated = active && confirm_ready && labels_fit && !cancelled
        && confirm_visible && confirm_hit.activated;
    if !confirm_ready || !labels_fit || !confirm_visible {
        focus.take_press();
    }
    let both_actions_visible = active && labels_fit && !pointer_blocked
        && cancel_visible && confirm_visible;
    (SpConfirmOutcome {
        cancel_activated: cancelled,
        confirm_activated,
        confirm_clicked_primary: confirm_activated
            && confirm_hit.response.as_ref().is_some_and(|r| r.clicked()),
        confirm_focused: confirm_hit.focused,
        dismissed_outside: false,
    }, both_actions_visible)
}

/// Render a 1:1 `mod 2053` `660px` `#0e141b` + `2px #23262e` confirmation
/// modal with `sp_warning_callout` and `sp_button` (`Cancel` strictly
/// first & default-focused). The caller has already begun `focus`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_confirm_modal(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    spec: &SpConfirmModalSpec,
) -> SpConfirmOutcome {
    draw_confirm_modal_with_style(
        ui, focus, scroll, screen, scale, extent, stick_delta, active, spec,
        ConfirmPresentation::Standard, None,
    )
}


/// The native Stop review additionally requires all of its current copy and both
/// actions in the same rendered frame. It must not infer that from nominal height.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_stop_confirm_modal(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    spec: &SpConfirmModalSpec,
    review_scope: Option<Id>,
) -> (SpConfirmOutcome, bool) {
    draw_confirm_modal_frame(
        ui, focus, scroll, screen, scale, extent, stick_delta, active, spec,
        ConfirmPresentation::Standard, review_scope, true,
    )
}

/// A status-only Stop prompt shares the disclosure layout, not its actions.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_stop_information_modal(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    spec: &SpConfirmModalSpec,
    review_scope: Id,
    back_ready: bool,
) -> (SpConfirmOutcome, bool) {
    draw_confirm_modal_frame(
        ui, focus, scroll, screen, scale, extent, stick_delta, active, spec,
        ConfirmPresentation::StopInformation { back_ready }, Some(review_scope), false,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct UninstallTouchView {
    review: Id,
    disclosure: Id,
    body_clip: Rect,
    viewport: Rect,
    scale: f32,
    pixels_per_point: f32,
}

type UninstallTouchId = (egui::TouchDeviceId, egui::TouchId);

#[derive(Clone, Copy)]
struct UninstallContact {
    id: UninstallTouchId,
    origin: Pos2,
    last_y: f32,
    vertical_drag: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct UninstallTouchSample {
    scroll: f32,
    block_activation: bool,
}

#[derive(Clone, Default)]
struct UninstallBodyTouch {
    previous: Option<(u64, UninstallTouchView)>,
    contacts: Vec<UninstallTouchId>,
    held: Option<UninstallContact>,
    owned: bool,
    retire_pointer: bool,
    blocked_this_frame: bool,
}

impl UninstallBodyTouch {
    fn read(
        &mut self, frame: u64, view: UninstallTouchView, focused: bool,
        accept_drag: bool, events: &[egui::Event],
    ) -> UninstallTouchSample {
        self.read_with_drag_bounds(frame, view, focused, accept_drag, events, view.body_clip, 8.0 * view.scale)
    }

    fn read_pin_feedback(
        &mut self, frame: u64, view: UninstallTouchView, focused: bool,
        accept_drag: bool, events: &[egui::Event],
    ) -> UninstallTouchSample {
        let min_drag = (8.0 * view.scale).min(view.body_clip.height() * 0.25).max(4.0);
        self.read_with_drag_bounds(frame, view, focused, accept_drag, events, view.viewport, min_drag)
    }

    #[allow(clippy::too_many_arguments)]
    fn read_with_drag_bounds(
        &mut self, frame: u64, view: UninstallTouchView, focused: bool,
        accept_drag: bool, events: &[egui::Event], drag_bounds: Rect, min_drag: f32,
    ) -> UninstallTouchSample {
        use egui::{Event, PointerButton, TouchPhase};
        let last = self.previous.replace((frame, view));
        let uninterrupted = last.is_some_and(|(f, old)| f.saturating_add(1) >= frame && old == view);
        // An unchanged action ID and geometry do not carry a held footer
        // contact to a different disclosure. Revoke even on a retried pass.
        if last.is_some_and(|(_, old)| old.review != view.review || old.disclosure != view.disclosure
            || old.viewport != view.viewport || old.scale != view.scale
            || old.pixels_per_point != view.pixels_per_point)
        {
            self.owned |= !self.contacts.is_empty();
        }
        if last.is_some_and(|(f, _)| f == frame) {
            // A discarded egui pass must not replay the same raw dx/dy. A
            // new pose/focus can still revoke a drag in this frame.
            if !focused || !accept_drag || !uninterrupted {
                self.blocked_this_frame |= self.owned;
                self.held = None;
                self.retire_pointer |= self.owned;
            }
            return UninstallTouchSample { scroll: 0.0, block_activation: self.blocked_this_frame };
        }
        let mut block = self.owned;
        if !uninterrupted || !focused || !accept_drag {
            self.held = None;
        }
        if !focused || last.is_some_and(|(f, _)| f.saturating_add(1) < frame) {
            // Native release may have happened while another view owned input.
            // The projected pointer still needs a new press to regain use.
            self.retire_pointer |= self.owned || !self.contacts.is_empty();
            self.contacts.clear();
            self.owned = false;
        }
        let mut scroll = 0.0;
        let mut first_primary_edge = None;
        for event in events {
            if let Event::PointerButton { button: PointerButton::Primary, pressed, .. } = event {
                first_primary_edge.get_or_insert(*pressed);
            }
            let Event::Touch { device_id, id, phase, pos, .. } = event else { continue };
            let id = (*device_id, *id);
            let known = self.contacts.contains(&id);
            match phase {
                TouchPhase::Start => {
                    if !known {
                        self.contacts.push(id);
                    }
                    // An overlapping contact may project as the primary pointer
                    // even if its actual start lies on the footer.
                    if !focused || known || self.contacts.len() > 1 || self.owned {
                        self.owned = true;
                        self.held = None;
                        scroll = 0.0;
                    } else if view.body_clip.is_positive() && view.body_clip.contains(*pos) {
                        self.owned = true;
                        if accept_drag {
                            self.held = Some(UninstallContact {
                                id, origin: *pos, last_y: pos.y, vertical_drag: false,
                            });
                        }
                    }
                }
                TouchPhase::Move => {
                    if !known {
                        self.contacts.push(id);
                        self.owned = true;
                        self.held = None;
                        scroll = 0.0;
                    } else if let Some(contact) = self.held.as_mut().filter(|contact| contact.id == id) {
                        if !drag_bounds.contains(*pos) {
                            // Once outside, no re-entry or release can turn
                            // this into a new drag (or an Uninstall/Cancel tap).
                            self.held = None;
                            scroll = 0.0;
                        } else {
                            let movement = *pos - contact.origin;
                            if contact.vertical_drag {
                                scroll += contact.last_y - pos.y;
                            } else if movement.y.abs() >= min_drag
                                && movement.y.abs() >= movement.x.abs()
                            {
                                contact.vertical_drag = true;
                                scroll -= movement.y;
                            }
                            contact.last_y = pos.y;
                        }
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    if !known || *phase == TouchPhase::Cancel {
                        block = true;
                        scroll = 0.0;
                    }
                    self.contacts.retain(|contact| *contact != id);
                    if self.held.is_some_and(|contact| contact.id == id)
                        || *phase == TouchPhase::Cancel
                    {
                        self.held = None;
                    }
                }
            }
            block |= self.owned;
            if self.contacts.is_empty() {
                self.owned = false;
            }
        }
        // Touch is accompanied by emulated primary-pointer edges on eframe.
        // Eat a trailing release even if it came in a later event batch, but
        // let the next genuine down regain pointer use.
        if block {
            self.retire_pointer = true;
        } else if first_primary_edge == Some(true) {
            self.retire_pointer = false;
        } else if self.retire_pointer && first_primary_edge == Some(false) {
            block = true;
        }
        self.blocked_this_frame = block;
        UninstallTouchSample { scroll, block_activation: block }
    }
}

fn review_touch_key(ui: &Ui, uninstall: bool) -> Id {
    Id::new(("steam-confirm-body-touch", ui.ctx().viewport_id(), ui.layer_id(), uninstall))
}

fn read_review_touch(
    ui: &Ui, view: UninstallTouchView, accept_drag: bool, uninstall: bool,
) -> UninstallTouchSample {
    let ctx = ui.ctx();
    let key = review_touch_key(ui, uninstall);
    let frame = ctx.cumulative_frame_nr();
    let focused = super::super::handoff::focused(ctx);
    let mut touch = ctx.data(|data| data.get_temp::<UninstallBodyTouch>(key)).unwrap_or_default();
    let sample = ctx.input(|i| touch.read(frame, view, focused, accept_drag, &i.events));
    ctx.data_mut(|data| data.insert_temp(key, touch));
    sample
}

/// Uninstall is still an explicit review owned by the game menu. This entry
/// point only selects the separate appearance observed in o-57.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_uninstall_confirm_modal(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    spec: &SpConfirmModalSpec,
) -> SpConfirmOutcome {
    draw_confirm_modal_with_style(
        ui, focus, scroll, screen, scale, extent, stick_delta, active, spec,
        ConfirmPresentation::Uninstall, None,
    )
}

/// The production Properties path supplies the owner/visit/copy review token.
/// The original appearance-only entry remains available to older paint fixtures.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_scoped_uninstall_confirm_modal(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    spec: &SpConfirmModalSpec,
    review_scope: Id,
) -> SpConfirmOutcome {
    draw_confirm_modal_with_style(
        ui, focus, scroll, screen, scale, extent, stick_delta, active, spec,
        ConfirmPresentation::Uninstall, Some(review_scope),
    )
}

/// Read Page Up/Down from the owning modal's original keyboard edges. The
/// main input mapper already consumes them into LB/RB; treating LB/RB itself
/// as paging here would also hijack Tab and the physical shoulder buttons.
pub(crate) fn review_page_key(ui: &Ui) -> i8 {
    let native_sway = cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty())
        && std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_none_or(|v| v.is_empty());
    if (!native_sway && !cfg!(test)) || ui.ctx().current_pass_index() != 0 {
        return 0;
    }
    ui.input(|input| {
        let down_edge = |wanted| input.raw.events.iter().any(|event| matches!(event,
            egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
            if *key == wanted && *modifiers == egui::Modifiers::NONE));
        if down_edge(egui::Key::Escape) {
            return 0;
        }
        down_edge(egui::Key::PageDown) as i8 - down_edge(egui::Key::PageUp) as i8
    })
}

pub(crate) fn review_page_distance(clip: Rect, page: i8, scale: f32) -> f32 {
    if !clip.is_positive() || page == 0 {
        return 0.0;
    }
    let height = clip.height();
    // Preserve a line of overlap without swallowing the step in a compact view.
    f32::from(page) * (height - 28.0 * scale).max(height * 0.5)
}

fn take_confirm_wheel(ui: &Ui, clip: Rect, scale: f32) -> f32 {
    if !clip.is_positive() || !ui.input(|i| i.pointer.hover_pos().is_some_and(|p| clip.contains(p))) {
        return 0.0;
    }
    ui.input_mut(|input| {
        let mut scroll = 0.0;
        let mut handled = false;
        input.events.retain(|event| {
            if let egui::Event::MouseWheel { unit, delta, phase: egui::TouchPhase::Move, modifiers, .. } = event
                && !modifiers.command && !modifiers.ctrl && delta.y != 0.0
            {
                let points = match unit {
                    egui::MouseWheelUnit::Point => delta.y,
                    egui::MouseWheelUnit::Line => delta.y * (24.0 * scale),
                    egui::MouseWheelUnit::Page => delta.y * clip.height(),
                };
                if points.is_finite() {
                    scroll -= points;
                    handled = true;
                    return false;
                }
            }
            true
        });
        // egui also translates the raw event into a smoothed stream. Spend
        // that stream once, including its event-free tail. Only fall back to
        // raw units when no smoothed movement is available.
        let smooth = input.smooth_scroll_delta.y;
        if (handled || (!input.modifiers.command && !input.modifiers.ctrl))
            && smooth.is_finite() && smooth != 0.0
        {
            input.smooth_scroll_delta.y = 0.0;
            -smooth
        } else {
            scroll
        }
    })
}

// The caller's viewport can include an inset sibling or the parent drawing
// behind the modal. Only lay out against the actual content/clip intersection
// and, when already measured by its owning paint pass, the live keyboard.
fn confirm_aperture(ui: &Ui, screen: Rect, scale: f32) -> Rect {
    let bounds = screen.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let Some(keyboard) = super::super::osk::painted_keyboard_rect(ui.ctx()) else {
        return bounds;
    };
    let occupied = bounds.intersect(keyboard);
    let half = confirm_card_width(bounds, scale) * 0.5;
    if !occupied.is_positive() || occupied.right() <= bounds.center().x - half
        || occupied.left() >= bounds.center().x + half
    {
        return bounds;
    }
    let above = Rect::from_min_max(bounds.min, pos2(bounds.right(), occupied.top()));
    let below = Rect::from_min_max(pos2(bounds.left(), occupied.bottom()), bounds.max);
    if above.height() >= below.height() { above } else { below }
}

#[allow(clippy::too_many_arguments)]
fn draw_confirm_modal_with_style(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    spec: &SpConfirmModalSpec,
    presentation: ConfirmPresentation,
    review_scope: Option<Id>,
) -> SpConfirmOutcome {
    draw_confirm_modal_frame(
        ui, focus, scroll, screen, scale, extent, stick_delta, active, spec,
        presentation, review_scope, false,
    ).0
}

fn stop_copy_fully_visible(galley: &egui::Galley, pos: Pos2, clip: Rect) -> bool {
    !galley.elided && clip.contains_rect(galley.rect.translate(pos.to_vec2()))
        && (!galley.mesh_bounds.is_positive()
            || clip.contains_rect(galley.mesh_bounds.translate(pos.to_vec2())))
}

#[allow(clippy::too_many_arguments)]
fn draw_confirm_modal_frame(
    ui: &mut Ui,
    focus: &mut Focus,
    scroll: &mut Scroller,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    spec: &SpConfirmModalSpec,
    presentation: ConfirmPresentation,
    review_scope: Option<Id>,
    stop_review: bool,
) -> (SpConfirmOutcome, bool) {
    let s = primitives::sanitize_scale(scale);
    if !primitives::rect_is_finite(screen) {
        return (SpConfirmOutcome::dismissed(false), false);
    }
    let active = active && ui.is_enabled() && extent.is_finite() && extent > 0.0;
    let stop_information = match presentation {
        ConfirmPresentation::StopInformation { back_ready } => Some(back_ready),
        _ => None,
    };
    // Invalid or missing focus must not inherit a destructive choice.
    if focus.current != Some(spec.cancel_id)
        && (stop_information.is_some() || focus.current != Some(spec.confirm_id))
    {
        // Entry or a changed request: paint Cancel as primary on this frame,
        // not one frame later after focus.end. Never replay an opener press.
        focus.current = Some(spec.cancel_id);
        focus.take_press();
    }
    let mut disabled;
    let ui = if !active {
        focus.current = Some(spec.cancel_id);
        focus.by_pointer = false;
        focus.take_press();
        disabled = ui.new_child(egui::UiBuilder::new().max_rect(screen));
        disabled.disable();
        &mut disabled
    } else { ui };
    let uninstall = presentation == ConfirmPresentation::Uninstall;
    let aperture = confirm_aperture(ui, screen, s);
    if !primitives::rect_is_finite(aperture) || aperture.width() < 1.0 || aperture.height() < 1.0 {
        focus.take_press();
        focus.pause_frame();
        return (SpConfirmOutcome::dismissed(false), false);
    }
    let text_pct = super::settings_paint::native_text_scale_pct(ui.ctx());
    let text_s = primitives::sanitize_scale(s * super::settings_paint::text_scale_factor(text_pct));
    let card_w = confirm_card_width(aperture, s);
    // The owner's screen can exclude the footer. CSS vw/vh use the whole viewport.
    let css_pad = confirm_card_padding(ui.ctx().content_rect().size(), card_w, s);
    let pad_x = css_pad.x + CONFIRM_CARD_BORDER * s;
    let pad_y = css_pad.y + CONFIRM_CARD_BORDER * s;
    let inner_w = (card_w - pad_x * 2.0).max(1.0);
    let p = ui.painter();
    let title = review_galley(p, inner_w, confirm_heading_job(&spec.title, text_s));
    let title_h = (30.0 * text_s).max(title.size().y);
    let body_ink = SpPalette::FIELD_LABEL;
    let body_gap = if uninstall { 4.0 } else { 6.0 } * s;
    let mut body: Vec<_> = spec.body_lines.iter().map(|line| {
        let galley = (!line.is_empty()).then(|| review_copy(p, inner_w, line, w::font(SpTypography::FIELD_LABEL * text_s), body_ink));
        (galley, 0.0)
    }).collect();
    // Each line keeps its distance to the trailing edge, including blank
    // lines and the final gap, rather than accumulating a long heading twice.
    let mut body_h = 0.0;
    for (line, below) in body.iter_mut().rev() {
        *below = body_h + body_gap;
        body_h = *below + line.as_ref().map_or(0.0, |g| g.size().y);
    }
    let warning_ink = if uninstall { UNINSTALL_WARNING_INK } else { SpPalette::HIGH_EMPHASIS };
    let warning_left = if !uninstall && spec.warning_callout.is_some() {
        // Use the existing callout's icon slot and insets. Measure and draw
        // the actual unbounded text separately from its chrome.
        (24.0 * s + p.layout_no_wrap(icons::WARNING.to_owned(), w::font(16.0 * s), Color32::WHITE).size().x)
            .min((inner_w - 13.0 * s).max(0.0))
    } else { 0.0 };
    let warning = spec.warning_callout.as_deref().map(|text| {
        let (width, font) = if uninstall {
            (inner_w, SpTypography::FIELD_LABEL)
        } else {
            ((inner_w - warning_left - 12.0 * s).max(1.0), SpTypography::ACTIVITY_META)
        };
        review_copy(p, width, text, w::font(font * text_s), warning_ink)
    });
    let warning_h = warning.as_ref().map_or(0.0, |g| {
        if uninstall { 5.0 * s + g.size().y }
        else { (56.0 * s).max(g.size().y + 16.0 * s) + 8.0 * s }
    });
    let button_gap_y = if uninstall { 26.0 } else { 20.0 } * s;
    let btn_h = if uninstall {
        (UNINSTALL_BUTTON_HEIGHT * s)
            .max((SpTypography::FIELD_LABEL * text_s * 1.25 + 16.0 * s).ceil())
            .max(super::super::paint::MIN_HIT_TARGET_PX)
    } else {
        modal_button_height(s)
            .max((SpTypography::FIELD_LABEL * text_s * 1.25 + 16.0 * s).ceil())
            .max(48.0 * s)
    };
    // Reserve the actual measured heading when it can fit with both full
    // actions. A short title can wrap at a large scale: reserving only the
    // nominal font row cuts off its second line despite available space in
    // this aperture. For an arbitrarily long title, reserve one complete
    // measured row and leave the remainder in the existing scrollable body.
    let font_row_height = ui.fonts_mut(|fonts| {
        fonts.row_height(&w::font_bold(SpTypography::PAGE_TITLE * text_s))
    }).max(30.0 * text_s);
    let first_row_height = title.rows.first().map_or(font_row_height, |row| {
        let ink = row.visuals.mesh_bounds.translate(row.pos.to_vec2());
        row.rect().bottom().max(if ink.is_positive() { ink.bottom() } else { 0.0 })
    }).ceil().max(font_row_height);
    let full_title_height = title_h.max(if title.mesh_bounds.is_positive() {
        title.mesh_bounds.bottom()
    } else { 0.0 }).ceil().max(first_row_height);
    let line_height = if full_title_height <= aperture.height() - btn_h {
        full_title_height
    } else {
        first_row_height
    };
    // If a final label wraps but fits beside the fixed footer, preserve the
    // whole label plus its real trailing space. For longer copy reserve its
    // final measured row instead; scrolling still exposes all preceding rows.
    let tail_height = if let Some(warning) = &warning {
        confirm_warning_tail(warning, warning_h, s, uninstall)
    } else {
        body.iter().rev().find_map(|(g, below)| g.as_ref().map(|g| {
            let whole = (g.size().y + below).ceil();
            if whole <= aperture.height() - btn_h {
                whole
            } else {
                g.rows.last().map_or(0.0, |row| {
                    let ink = row.visuals.mesh_bounds.translate(row.pos.to_vec2());
                    let top = if ink.is_positive() { row.rect().top().min(ink.top()) } else { row.rect().top() };
                    (g.size().y - top + below).ceil()
                })
            }
        })).unwrap_or(0.0)
    };
    let line_height = line_height.max(tail_height);
    let max_card_h = confirm_card_height_limit(aperture.height(), s, btn_h + line_height);
    let (pad_y, button_gap_y) = confirm_review_insets(max_card_h, pad_y, button_gap_y, btn_h, line_height);
    let content_h = pad_y + title_h + 12.0 * s + body_h + warning_h + button_gap_y + btn_h + pad_y;
    let card = Rect::from_center_size(aperture.center(), vec2(card_w, content_h.min(max_card_h)));

    // The D01 shell owns the entire backdrop: a same-frame blur followed by
    // one 85% veil. Never darken the captured background a second time.
    // The host extent still owns the veil (including dismissal). The D01
    // content has its own bounded 500 ms entrance. Neither clock can arm a
    // positive action before the fully settled review has been presented.
    // Include the real owner/copy/visit token, not merely the same title and
    // display text. A newly reviewed target can have identical visible copy.
    let review_id = Id::new((spec.cancel_id, spec.confirm_id, spec.title.as_str(),
        spec.body_lines.as_slice(), spec.warning_callout.as_deref(), spec.destructive, uninstall,
        review_scope, spec.cancel_label.as_str(), spec.confirm_label.as_str(), spec.confirm_icon,
        text_pct));
    let review_id = if stop_information.is_some() { review_id.with("stop-information") }
        else { review_id };
    let (card, chrome, entrance) = zoo::paint_d01_entrance_in(
        ui, screen, aperture, card, s, active, review_id, true, extent,
    );
    // The host may still paint an exit frame. Unconditionally drain its
    // foreground press before registering any outgoing controls as actionable.
    let active = active && entrance.accepts_input();
    let mut exit_ui;
    let ui = if !active && ui.is_enabled() {
        focus.take_press();
        exit_ui = ui.new_child(egui::UiBuilder::new().max_rect(screen));
        exit_ui.set_clip_rect(ui.clip_rect());
        exit_ui.disable();
        &mut exit_ui
    } else { ui };
    let clip = card.intersect(aperture);
    let footer = confirm_footer(card.top(), card.bottom(), pad_y, btn_h);
    let button_y = footer.min;
    let visible_button_h = footer.span();
    let buttons = Rect::from_min_max(
        pos2(card.left() + pad_x, button_y), pos2(card.right() - pad_x, footer.max),
    );
    let touch_top = if stop_information.is_some() {
        modal_touch_rect(buttons).top()
    } else {
        let [back, accept] = confirm_button_rects(buttons, s, presentation);
        modal_touch_rect(back).top().min(modal_touch_rect(accept).top())
    };
    let body_bottom = (button_y - button_gap_y).min(touch_top).max(clip.top());
    let body_clip = clip.intersect(Rect::from_min_max(clip.min, pos2(clip.right(), body_bottom)));
    // A genuinely too short surface still keeps the negative route, but
    // must not arm an affirmative action on an unreadable presentation.
    let review_fits = visible_button_h + 0.01 >= btn_h
        && body_clip.height() - pad_y + 0.01 >= line_height;
    let body_at_rest_bottom = card.top() + pad_y + title_h + 12.0 * s + body_h + warning_h;
    let max_body_offset = if body_clip.is_positive() {
        (body_at_rest_bottom - body_clip.bottom()).max(0.0)
    } else {
        0.0
    };

    // The owner can change the visible disclosure without switching views
    // (for example, Quit while a different download becomes active). Never
    // open the new copy at the old copy's offset or replay its queued input.
    let replaced = !uninstall && active && clip.is_positive()
        && ui.opacity() >= 0.99 && standard_disclosure_replaced(ui, review_id);
    if replaced {
        scroll.pos = 0.0;
        scroll.target = 0.0;
        focus.current = Some(spec.cancel_id);
        focus.by_pointer = false;
        focus.take_press();
    }

    if active && clip.is_positive() {
        // Register below the action widgets: inert card content owns its
        // click, so a tap on the disclosure cannot reach the obscured view.
        let pointer_only = Sense::click().difference(Sense::focusable_noninteractive());
        ui.interact(clip, review_id.with("confirm-card-shield"), pointer_only);
    }
    let touch_review = review_scope.or_else(|| active.then_some(review_id));
    let touch = touch_review.map_or_else(UninstallTouchSample::default, |review| {
        read_review_touch(ui, UninstallTouchView {
            review, disclosure: review_id, body_clip, viewport: aperture, scale: s,
            pixels_per_point: ui.ctx().pixels_per_point(),
        }, active && entrance.confirmation_allowed() && max_body_offset > 0.0, uninstall)
    });
    let page = if active && !replaced && max_body_offset > 0.0
        && !ui.ctx().will_discard() && super::super::handoff::focused(ui.ctx())
    {
        review_page_key(ui)
    } else { 0 };
    let wheel = if active && super::super::handoff::focused(ui.ctx()) {
        take_confirm_wheel(ui, body_clip, s)
    } else { 0.0 };
    let reading = page != 0 || (max_body_offset > 0.0 && (wheel != 0.0 || stick_delta != 0.0));
    let delta = if active {
        if replaced { 0.0 } else {
            stick_delta + touch.scroll + wheel + review_page_distance(body_clip, page, s)
        }
    } else { 0.0 };
    // The clipped disclosure decides the actual limit, not the entire card;
    // only its text moves. Cancel/Confirm stay in the fixed action row.
    let offset = scroll_offset(scroll, delta, max_body_offset, 0.0);
    let p = ui.painter().with_clip_rect(body_clip);
    let at_end = max_body_offset > 0.0 && offset == max_body_offset;
    let body_end = body_clip.bottom() - warning_h;
    let mut y = if at_end { (body_end - body_h) - (title_h + 12.0 * s) }
        else { (card.top() + pad_y) - offset };
    let left = card.left() + pad_x;
    let title_pos = pos2(left, y);
    let mut stop_disclosure_visible = stop_review && active && review_fits
        && entrance.confirmation_allowed() && !replaced && !reading
        && !touch.block_activation && offset.abs() < 0.01 && scroll.target.abs() < 0.01
        && !ui.ctx().will_discard()
        && stop_copy_fully_visible(&title, title_pos, p.clip_rect());
    p.galley(title_pos, title, SpPalette::HIGH_EMPHASIS);
    y += title_h + 12.0 * s;

    for (line, below) in body {
        if let Some(line) = line {
            let h = line.size().y;
            let line_pos = pos2(left, if at_end { (body_end - below) - h } else { y });
            stop_disclosure_visible = stop_disclosure_visible
                && stop_copy_fully_visible(&line, line_pos, p.clip_rect());
            p.galley(line_pos, line, body_ink);
            y += h;
        }
        y += body_gap;
    }
    if let Some(warning) = warning {
        if at_end { y = body_end; }
        if uninstall {
            p.galley(pos2(left, y + 5.0 * s), warning, warning_ink);
        } else {
            let rect = Rect::from_min_size(pos2(left, y + 4.0 * s), vec2(inner_w, warning_h - 8.0 * s));
            primitives::sp_warning_callout(&p, rect, "", spec.destructive, s);
            let anchor = pos2(left + warning_left, rect.center().y);
            let top = Align2::LEFT_CENTER.anchor_size(anchor, warning.size()).min;
            let warning_painter = p.with_clip_rect(rect.intersect(body_clip));
            stop_disclosure_visible = stop_disclosure_visible
                && stop_copy_fully_visible(&warning, top, warning_painter.clip_rect());
            warning_painter.galley(top, warning, warning_ink);
        }
    }
    // A body touch or replaced disclosure owns its outgoing pointer frame.
    // Keep drawing and registering the real controller geometry for next frame.
    let input_blocked = touch.block_activation || replaced;
    // Standard button chrome uses the Ui painter; fence it too, without
    // narrowing the host backdrop or leaving a different clip to the caller.
    let host_clip = ui.clip_rect();
    ui.set_clip_rect(aperture);
    let (outcome, back_visible, both_actions_visible) = if let Some(back_ready) = stop_information {
        // The footer stays reachable while reading long copy. Presentation
        // proves only the one fixed Back row, never authority to stop a game.
        let hit_rect = modal_touch_rect(buttons);
        let scale = standard_action_scale(ui.painter(), buttons, &spec.cancel_label, None, text_s);
        let back_visible = active && entrance.confirmation_allowed() && !input_blocked
            && !reading && !ui.ctx().will_discard() && ui.ctx().current_pass_index() == 0
            && buttons.is_positive() && clip.contains_rect(hit_rect) && scale.is_some();
        if !back_visible || !back_ready { focus.take_press(); }
        if active {
            super::super::paint::qa_record_menu_control(
                ui.painter(), spec.cancel_id, buttons.intersect(clip), &spec.cancel_label,
            );
        }
        let hit = primitives::sp_button(
            ui, focus, spec.cancel_id, buttons,
            if back_visible && back_ready { clip } else { Rect::NOTHING }, None,
            &spec.cancel_label, SpButtonKind::Neutral, None, scale.unwrap_or(0.5),
        );
        focus.end(&[spec.cancel_id], spec.cancel_id);
        let mut outcome = SpConfirmOutcome::dismissed(false);
        outcome.cancel_activated = back_visible && back_ready && hit.activated;
        (outcome, back_visible, false)
    } else {
        let (outcome, both_actions_visible) = paint_cancel_confirm_pair(
            ui,
            focus,
            clip,
            buttons,
            spec.cancel_id,
            &spec.cancel_label,
            spec.confirm_id,
            spec.confirm_icon,
            &spec.confirm_label,
            spec.destructive,
            active,
            // Reading a disclosure cannot also spend an affirmative edge.
            entrance.confirmation_allowed() && review_fits && !input_blocked && !reading
                && (!stop_review || !spec.destructive || stop_disclosure_visible),
            s,
            presentation,
            input_blocked,
        );
        (outcome, false, both_actions_visible)
    };
    ui.set_clip_rect(host_clip);
    if !active {
        // Keep this frame's button geometry for next-frame directional
        // navigation, but remove it from the live focus graph and pause so
        // the next begin() does not discard the remembered rows.
        focus.pause_frame();
    }
    if active && chrome.dismissed_outside && !input_blocked {
        // Dismissal is not an approval, even if the controller activated
        // a focused confirm button in the same frame.
        (SpConfirmOutcome::dismissed(true), false)
    } else {
        (outcome, back_visible || (stop_disclosure_visible && both_actions_visible && !ui.ctx().will_discard()))
    }
}

/// Shared by the host's repaint window and both skins' dot geometry.
const PIN_ERROR_SHAKE_SECS: f32 = 0.50;

pub(crate) fn active_pin_error_secs(start: Option<std::time::Instant>, now: std::time::Instant, reduced_motion: bool) -> Option<f32> {
    if reduced_motion { return None; }
    let elapsed = now.checked_duration_since(start?)?.as_secs_f32();
    (elapsed < PIN_ERROR_SHAKE_SECS).then_some(elapsed)
}

/// Zero displacement for expired pulses or reduced motion.
pub(crate) fn pin_error_shake_offset_px(elapsed_secs: f32, reduced_motion: bool) -> f32 {
    if reduced_motion || !elapsed_secs.is_finite() || !(0.0..PIN_ERROR_SHAKE_SECS).contains(&elapsed_secs) {
        return 0.0;
    }
    let decay = 1.0 - elapsed_secs / PIN_ERROR_SHAKE_SECS;
    (elapsed_secs * std::f32::consts::TAU * 6.0).sin() * 10.0 * decay
}

// ---------------------------------------------------------------------------
// Family View / Lock Screen PIN (paint only; no credentials enter this layer)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct PinModalViewSpec<'a> {
    pub mandatory: bool,
    pub purpose: PinModalPurpose,
    pub confirm_second_stage: bool,
    pub input_mode: PinInputMode,
    /// Only the masked length, never the actual typed PIN values.
    pub entered_len: usize,
    pub focused_cell: KeypadCell,
    pub locked_out: bool,
    pub feedback: Option<(&'a str, Color32)>,
    pub error_shake_elapsed_secs: Option<f32>,
    pub family: GlyphFamily,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PinModalDrawEvents {
    pub hovered_cell: Option<KeypadCell>,
    pub clicked_cell: Option<KeypadCell>,
    pub clicked_quick_key: Option<PinInputKey>,
    /// An armed pointer release on the scrim, based on the same rect we paint.
    pub dismissed_outside: bool,
}

fn pin_cell_enabled(spec: &PinModalViewSpec<'_>, cell: KeypadCell) -> bool {
    match cell {
        KeypadCell::SwitchMode | KeypadCell::Cancel => true,
        KeypadCell::Digit(_) => pin_can_enter(spec),
        KeypadCell::Backspace => spec.entered_len > 0,
        KeypadCell::Confirm => !spec.locked_out && spec.entered_len >= MIN_PIN_LEN,
    }
}

fn pin_can_enter(spec: &PinModalViewSpec<'_>) -> bool {
    !spec.locked_out && spec.entered_len < MAX_PIN_LEN
}

fn quick_pin_glyph(key: PinInputKey) -> SteamGlyph {
    match key {
        PinInputKey::A => SteamGlyph::FaceConfirm,
        PinInputKey::B => SteamGlyph::FaceBack,
        PinInputKey::X => SteamGlyph::FaceX,
        PinInputKey::Y => SteamGlyph::FaceY,
        PinInputKey::Lb => SteamGlyph::Lb,
        PinInputKey::Rb => SteamGlyph::Rb,
        PinInputKey::Lt => SteamGlyph::Lt,
        PinInputKey::Rt => SteamGlyph::Rt,
        PinInputKey::Digit(_) => SteamGlyph::View,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PinHostEntrance {
    pub opened_frame: u64,
    pub active: bool,
    pub allow_motion: bool,
    pub feedback_scroll: f32,
}

#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct PinCardLayout {
    pub(in crate::bigpicture) card: Rect,
    pub(in crate::bigpicture) scale: f32,
    pub(in crate::bigpicture) inner_w: f32,
    pub(in crate::bigpicture) pad_y: f32,
    pub(in crate::bigpicture) title_h: f32,
    pub(in crate::bigpicture) prompt_h: f32,
    pub(in crate::bigpicture) dots_h: f32,
    pub(in crate::bigpicture) feedback_h: f32,
    pub(in crate::bigpicture) mode_h: f32,
    pub(in crate::bigpicture) switch_h: f32,
    pub(in crate::bigpicture) cell_h: f32,
    pub(in crate::bigpicture) gap: f32,
}

impl PinCardLayout {
    pub(in crate::bigpicture) fn confirm(self, card: Rect) -> Rect {
        Rect::from_min_size(
            pos2(card.center().x - self.inner_w * 0.5, card.bottom() - self.pad_y - self.cell_h),
            vec2(self.inner_w, self.cell_h),
        )
    }
}

#[derive(Clone, Copy)]
struct PinTextMeasurement<'a> {
    painter: &'a Painter,
    title: &'a str,
    prompt: &'a str,
    mode_label: &'a str,
}

pub(in crate::bigpicture) fn pin_card_layout(bounds: Rect, requested: f32, mode: PinInputMode) -> Option<PinCardLayout> {
    pin_card_layout_with_bands(bounds, requested, mode, 1.0, None)
}

fn pin_card_layout_with_bands(
    bounds: Rect,
    requested: f32,
    mode: PinInputMode,
    text_factor: f32,
    measured: Option<PinTextMeasurement<'_>>,
) -> Option<PinCardLayout> {
    if !primitives::rect_is_finite(bounds) || !bounds.is_positive() {
        return None;
    }
    let (rows, columns) = match mode {
        PinInputMode::Numeric => (4.0, 3.0),
        PinInputMode::QuickPin => (3.0, 4.0),
    };
    let scaled_text = text_factor > 1.0;
    let nominal = |s: f32| {
        let width = confirm_card_width(bounds, s);
        let base_inner_w = (width - 48.0 * s).min(412.0 * s);
        let inner_w = if scaled_text {
            (width - 48.0 * s).min((412.0 * s * text_factor).max(base_inner_w))
        } else {
            base_inner_w
        };
        let text_s = primitives::sanitize_scale(s * text_factor);
        let (pad_y, dots_h, gap) = (24.0 * s, 44.0 * s, 8.0 * s);
        let (title_h, prompt_h, feedback_h, switch_h, mode_h, cell_h) = if scaled_text {
            let measure_h = |text: &str, font: FontId, max_w: f32, max_h: f32| -> f32 {
                let Some(m) = measured else { return 0.0; };
                let mut job = LayoutJob::simple(text.to_owned(), font, Color32::WHITE, max_w.max(1.0));
                job.wrap.break_anywhere = true;
                m.painter.layout_job(job).size().y.min(max_h)
            };
            let icon_slot = (30.0 * s).max((20.0 * text_s).min(36.0 * s) + 10.0 * s);
            let title_w = (inner_w - icon_slot).max(1.0);
            let mode_text_w = (inner_w - 66.0 * s).max(1.0);
            let title_h = (30.0 * s * text_factor)
                .max(measure_h(
                    measured.map_or("", |m| m.title),
                    w::font_bold(SpTypography::PAGE_TITLE * text_s),
                    title_w,
                    88.0 * s,
                ) + 6.0 * s)
                .ceil();
            let prompt_h = (28.0 * s * text_factor)
                .max(measure_h(
                    measured.map_or("", |m| m.prompt),
                    w::font((SpTypography::ACTIVITY_META * text_s).max(9.0)),
                    inner_w,
                    72.0 * s,
                ) + 6.0 * s)
                .ceil();
            let feedback_h = (28.0 * s * text_factor).ceil();
            let switch_h = (40.0 * s)
                .max((SpTypography::FIELD_LABEL * text_s * 1.25 + 14.0 * s).ceil())
                .max(measure_h(
                    measured.map_or("", |m| m.mode_label),
                    w::font((SpTypography::FIELD_LABEL * text_s).max(10.0)),
                    mode_text_w,
                    68.0 * s,
                ) + 12.0 * s)
                .ceil();
            let mode_h = switch_h + 4.0 * s;
            let cell_h = (52.0 * s)
                .max((SpTypography::FIELD_LABEL * text_s * 1.25 + 16.0 * s).ceil())
                .max(48.0);
            (title_h, prompt_h, feedback_h, switch_h, mode_h, cell_h)
        } else {
            (30.0 * s, 28.0 * s, 28.0 * s, 40.0 * s, 44.0 * s, (52.0 * s).max(48.0))
        };
        let height = 2.0 * pad_y + title_h + prompt_h + dots_h + feedback_h + mode_h
            + rows * (cell_h + gap) + cell_h;
        (inner_w >= columns * 48.0 + (columns - 1.0) * gap
            && height + 32.0 * s <= bounds.height()).then(|| PinCardLayout {
            card: centered_card(bounds, width, height, s),
            scale: s, inner_w, pad_y, title_h, prompt_h, dots_h, feedback_h, mode_h, switch_h,
            cell_h, gap,
        })
    };
    let requested = primitives::sanitize_scale(requested);
    if let Some(layout) = nominal(requested) {
        return Some(layout);
    }
    // Solve against the live logical viewport after the Clear strip, not the
    // physical display size or the requested scale alone. Leave the normal
    // card untouched where it fits, and preserve a 48pt keypad where possible.
    let mut low = requested.min(0.5);
    if let Some(mut best) = nominal(low) {
        let mut high = requested;
        for _ in 0..16 {
            let middle = (low + high) * 0.5;
            if let Some(layout) = nominal(middle) {
                low = middle;
                best = layout;
            } else {
                high = middle;
            }
        }
        return Some(best);
    }

    // In a short or narrow viewport remove decorative spacing before
    // reducing controls. All painted controls still have whole, disjoint
    // rectangles; a surface too small even for those never becomes actionable.
    let try_compact = |tf: f32| {
        let (pad_y, pad_x, gap, margin) = (6.0, 8.0, 3.0, 6.0);
        let title_h = if tf > 1.0 { (18.0 * tf).ceil() } else { 18.0 };
        let prompt_h = if tf > 1.0 { (15.0 * tf).ceil() } else { 15.0 };
        let dots_h = 20.0;
        let feedback_h = if tf > 1.0 { (16.0 * tf).ceil() } else { 16.0 };
        let switch_h = if tf > 1.0 { (28.0 * tf).ceil() } else { 28.0 };
        let mode_h = switch_h + 4.0;
        let reserved = pad_y * 2.0 + title_h + prompt_h + dots_h + feedback_h + mode_h + rows * gap;
        let cell_h = ((bounds.height() - 2.0 * margin - reserved) / (rows + 1.0)).min(48.0);
        let width = (bounds.width() - 2.0 * margin).min(confirm_card_width(bounds, requested).clamp(200.0, 480.0));
        let inner_w = width - 2.0 * pad_x;
        if cell_h < 34.0 || inner_w < columns * 34.0 + (columns - 1.0) * gap {
            return None;
        }
        Some(PinCardLayout {
            card: Rect::from_center_size(bounds.center(), vec2(width, reserved + (rows + 1.0) * cell_h)),
            scale: 0.5, inner_w, pad_y, title_h, prompt_h, dots_h, feedback_h, mode_h, switch_h,
            cell_h, gap,
        })
    };
    if scaled_text {
        try_compact(text_factor.min(1.3)).or_else(|| try_compact(1.0))
    } else {
        try_compact(1.0)
    }
}

fn pin_fully_visible(rect: Rect, clip: Rect) -> bool {
    primitives::rect_is_finite(rect) && rect.is_positive() && clip.contains_rect(rect)
}

fn pin_geometry_key(rect: Rect) -> [u32; 4] {
    [rect.min.x.to_bits(), rect.min.y.to_bits(), rect.max.x.to_bits(), rect.max.y.to_bits()]
}

/// Accessibility text size is independent of how far a short docked card reflows.
pub(in crate::bigpicture) fn pin_key_text_scale(ui: &Ui, requested: f32) -> f32 {
    primitives::sanitize_scale(requested) * super::settings_paint::text_scale_factor(
        super::settings_paint::native_text_scale_pct(ui.ctx()))
}

fn pin_text_galley(
    p: &Painter, rect: Rect, text: &str, mut font: FontId, color: Color32,
) -> std::sync::Arc<egui::Galley> {
    let make = |font: FontId| {
        let mut job = LayoutJob::simple(text.to_owned(), font, color, rect.width().max(1.0));
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    };
    let mut galley = make(font.clone());
    for _ in 0..12 {
        if (galley.size().x <= rect.width() && galley.size().y <= rect.height()) || font.size <= 8.0 {
            break;
        }
        font.size = (font.size * 0.88).max(8.0);
        galley = make(font.clone());
    }
    galley
}

pub(crate) fn paint_pin_label(p: &Painter, rect: Rect, text: &str, font: FontId, ink: Color32) {
    let inset = rect.shrink2(vec2(3.0, 1.0));
    let galley = pin_text_galley(p, inset, text, font, ink);
    p.with_clip_rect(p.clip_rect().intersect(rect))
        .galley(Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size()).min, galley, ink);
}

fn pin_feedback_scroll_geometry(height: f32, text_height: f32, requested: f32) -> (f32, f32, f32) {
    let overflow = (text_height - height).max(0.0);
    let offset = if requested.is_finite() { requested.clamp(0.0, overflow) } else { 0.0 };
    let top_in_view = ((height - text_height) * 0.5).max(0.0) - offset;
    (overflow, offset, top_in_view)
}

fn pin_feedback_touch_key(ui: &Ui) -> Id {
    Id::new(("bp-pin-feedback-touch", ui.ctx().viewport_id(), ui.layer_id()))
}

fn read_pin_feedback_touch(
    ui: &Ui, identity: Id, clip: Rect, viewport: Rect, scale: f32, accept_drag: bool,
) -> UninstallTouchSample {
    let ctx = ui.ctx();
    let key = pin_feedback_touch_key(ui);
    let frame = ctx.cumulative_frame_nr();
    let focused = super::super::handoff::focused(ctx);
    let view = UninstallTouchView {
        review: identity,
        disclosure: identity,
        body_clip: clip,
        viewport,
        scale,
        pixels_per_point: ctx.pixels_per_point(),
    };
    let mut touch = ctx.data(|d| d.get_temp::<UninstallBodyTouch>(key)).unwrap_or_default();
    let sample = ctx.input(|i| touch.read_pin_feedback(frame, view, focused, accept_drag, &i.events));
    ctx.data_mut(|d| d.insert_temp(key, touch));
    sample
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn paint_pin_feedback(ui: &Ui, p: &Painter, rect: Rect, identity: Id, text: &str, ink: Color32, s: f32, armed: bool, pad_scroll: f32) -> bool {
    let clip = rect.intersect(p.clip_rect()).intersect(ui.clip_rect());
    if !primitives::rect_is_finite(clip) || !clip.is_positive() {
        return read_pin_feedback_touch(
            ui, identity, Rect::NOTHING, ui.ctx().content_rect(), s, false,
        ).block_activation;
    }
    let text_pct = super::settings_paint::native_text_scale_pct(ui.ctx());
    let font_size = (SpTypography::ACTIVITY_META * s).max(9.0)
        * super::settings_paint::text_scale_factor(text_pct);
    let mut job = LayoutJob::simple(text.to_owned(), w::font(font_size), ink, (clip.width() - 8.0).max(1.0));
    job.wrap.break_anywhere = true;
    let galley = p.layout_job(job);
    let height = clip.height();
    let text_height = galley.size().y;
    let overflow = pin_feedback_scroll_geometry(height, text_height, 0.0).0;
    // A different clip or font layout is a different scroll presentation;
    // do not apply a former drag to the replacement disclosure.
    let identity = identity.with((pin_geometry_key(clip), text_pct));
    let key = Id::new(("bp-pin-feedback-offset", ui.layer_id()));
    let (last, mut offset) = ui.ctx().data(|d| d.get_temp::<(Id, f32)>(key)).unwrap_or((identity, 0.0));
    if last != identity || overflow == 0.0 {
        offset = 0.0;
    }
    let touch = read_pin_feedback_touch(
        ui, identity, clip, ui.ctx().content_rect(), s, overflow > 0.0 && armed,
    );
    let mut pointer_blocked = touch.block_activation;
    if overflow > 0.0 && armed {
        let response = ui.interact(clip, identity.with("feedback"), Sense::drag());
        let wheel = if response.hovered() {
            take_confirm_wheel(ui, clip, s)
        } else {
            0.0
        };
        let mouse_drag = if touch.block_activation {
            0.0
        } else {
            if response.dragged()
                || response.drag_started()
                || response.drag_stopped()
                || response.is_pointer_button_down_on()
            {
                pointer_blocked = true;
            }
            response.drag_delta().y
        };
        offset += pad_scroll + touch.scroll + wheel - mouse_drag;
    }
    let (_, offset, top_in_view) = pin_feedback_scroll_geometry(height, text_height, offset);
    ui.ctx().data_mut(|d| d.insert_temp(key, (identity, offset)));
    let x = clip.center().x - galley.size().x * 0.5;
    let painter = p.with_clip_rect(clip);
    painter.galley(pos2(x, clip.top() + top_in_view), galley, ink);
    if overflow > 0.0 {
        let h = height * height / (height + overflow);
        let y = clip.top() + offset / overflow * (height - h);
        let width = clip.width().min(2.0);
        painter.rect_filled(Rect::from_min_size(pos2(clip.right() - width, y), vec2(width, h)), CornerRadius::ZERO, ink);
    }
    pointer_blocked
}

/// Paint one sharp `2px`-radius keypad cell; returns `(hovered, clicked)`.
#[allow(clippy::too_many_arguments)]
fn paint_pin_cell(
    ui: &Ui,
    p: &Painter,
    rect: Rect,
    id: Id,
    focused: bool,
    enabled: bool,
    aim: PinPointerAim,
    s: f32,
) -> (bool, bool) {
    let (hovered, clicked) = aim.target(ui, p.clip_rect(), rect, id, enabled);
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let fill = if !enabled {
        SpPalette::GREYNEUTRAL_5
    } else if focused {
        zoo::paint_button_focus_shadow(p, rect, s);
        SpPalette::FOCUS_BG
    } else {
        zoo::BUTTON_IDLE_BG
    };
    p.rect_filled(rect, cr, fill);
    p.rect_stroke(
        rect,
        cr,
        Stroke::new((1.0 * s).max(1.0), SpPalette::GREYNEUTRAL_8),
        StrokeKind::Inside,
    );
    (hovered, clicked)
}

fn pin_cell_ink(focused: bool, enabled: bool) -> Color32 {
    if !enabled {
        SpPalette::GREYNEUTRAL_10
    } else if focused {
        zoo::BUTTON_FOCUSED_INK
    } else {
        SpPalette::FIELD_LABEL
    }
}

fn pin_modal_prompt(
    purpose: PinModalPurpose, confirm_second_stage: bool, input_mode: PinInputMode,
) -> &'static str {
    crate::bigpicture::pin_modal::pin_purpose_prompt(purpose, confirm_second_stage, input_mode)
}

/// Render SteamOS-styled Family View / Lock Screen PIN modal (`mod 4251`):
/// - Four fixed Steam-style circles + `500ms` horizontal error-shake.
/// - Mode switch bar with vector `SteamGlyph::View`.
/// - 3x4 numeric keypad (48pt preferred; compact on short viewports) OR 2x4
///   Quick-PIN grid painted with **100% vector `SteamGlyph` badges**
///   (`FaceConfirm/Back/X/Y/Lb/Rb/Lt/Rt`), plus Backspace/Cancel/Confirm.
/// Crypto, cooldown, and digit wiping stay in `pin_modal.rs`; clicks are
/// gated on the opening-frame guard and per-control availability. Cooldown
/// does not disable Cancel or erase. Hardware B handling stays in the host;
/// Quick-PIN treats B as an input token, not a generic cancel.
#[cfg(test)]
pub(crate) fn draw_pin_modal(
    ui: &Ui, screen: Rect, scale: f32, armed: bool, spec: &PinModalViewSpec<'_>, host: PinHostEntrance,
) -> (PinModalDrawEvents, bool) {
    draw_pin_modal_in(ui, screen, screen, scale, armed, spec, host)
}

// The full modal veil and keyboard-free input surface deliberately differ.
pub(crate) fn draw_pin_modal_in(
    ui: &Ui, cover: Rect, screen: Rect, scale: f32, armed: bool,
    spec: &PinModalViewSpec<'_>, host: PinHostEntrance,
) -> (PinModalDrawEvents, bool) {
    let mut events = PinModalDrawEvents::default();
    let cover = cover.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    if !primitives::rect_is_finite(cover) || !cover.is_positive() { return (events, false); }
    let bounds = screen.intersect(cover);
    if !primitives::rect_is_finite(bounds) || !bounds.is_positive() {
        // Fully occluded: paint the same cover, with no card or dismiss strips.
        let _ = zoo::paint_d01_entrance_in(ui, cover, Rect::ZERO, cover, 1.0, false,
            Id::new(("pin-covered", host.opened_frame)), false, 1.0);
        return (events, false);
    }
    let title = crate::bigpicture::pin_modal::pin_modal_title(spec.purpose, spec.mandatory);
    let prompt = pin_modal_prompt(spec.purpose, spec.confirm_second_stage, spec.input_mode);
    let mode_label = spec.input_mode.label();
    let text_pct = super::settings_paint::native_text_scale_pct(ui.ctx());
    let text_factor = super::settings_paint::text_scale_factor(text_pct);
    let Some(layout) = pin_card_layout_with_bands(
        bounds,
        scale,
        spec.input_mode,
        text_factor,
        Some(PinTextMeasurement { painter: ui.painter(), title, prompt, mode_label }),
    ) else {
        // Keep the cover and negative input even when there is genuinely
        // not enough visible space for a usable keypad.
        let card = centered_card(bounds, confirm_card_width(bounds, 1.0), 56.0, 1.0);
        let id = Id::new(("pin-small-cover", host.opened_frame, pin_geometry_key(bounds)));
        let (_, chrome, _) = zoo::paint_d01_entrance_in(
            ui, cover, bounds, card, 1.0, host.active, id, false, 1.0,
        );
        paint_pin_label(&ui.painter().with_clip_rect(bounds), card, t!("Unavailable"),
            w::font(14.0), SpPalette::HIGH_EMPHASIS);
        events.dismissed_outside = armed && chrome.dismissed_outside;
        return (events, false);
    };
    let PinCardLayout { scale: s, inner_w, pad_y, title_h, prompt_h, dots_h, feedback_h,
        mode_h, switch_h, cell_h, gap, .. } = layout;
    // Geometry changes count as a new presentation for both controller and
    // pointer. Never key identity on entered tokens or the feedback text.
    let identity = Id::new(("pin-modal", host.opened_frame, std::mem::discriminant(&spec.purpose),
        spec.confirm_second_stage, std::mem::discriminant(&spec.input_mode),
        pin_geometry_key(bounds), pin_geometry_key(layout.card), s.to_bits(),
        ui.ctx().pixels_per_point().to_bits(), text_pct));
    let (card, chrome, entrance) = zoo::paint_d01_entrance_in(
        ui, cover, bounds, layout.card, s, host.active, identity, host.allow_motion, 1.0,
    );
    let confirm_rect = layout.confirm(card);
    let outside_armed = armed;
    let clip = card.intersect(bounds);
    let reviewed = entrance.confirmation_allowed() && pin_fully_visible(card, bounds)
        && pin_fully_visible(confirm_rect, clip);
    let armed = armed && reviewed;
    let aim = PinPointerAim::sample(ui, "bp-pin-steam-contact", identity, armed);
    let text_s = primitives::sanitize_scale(s * text_factor);
    let key_text_scale = pin_key_text_scale(ui, scale);
    let key_x = confirm_rect.left();
    let dot_center = card.center().x;
    let p = ui.painter().with_clip_rect(clip);
    let mut y = card.top() + pad_y;
    let icon_size = if text_factor > 1.0 {
        (20.0 * text_s).min(title_h * 0.85)
    } else {
        20.0 * s
    };
    let icon_slot = if text_factor > 1.0 {
        (30.0 * s).max((20.0 * text_s).min(36.0 * s) + 10.0 * s)
    } else {
        30.0 * s
    };
    p.text(
        pos2(key_x + (icon_slot - 10.0 * s) * 0.5, y + title_h * 0.5),
        Align2::CENTER_CENTER,
        icons::LOCK,
        w::font(icon_size),
        SpPalette::BLUE_8,
    );
    let title_left = key_x + icon_slot;
    let title_rect = Rect::from_min_max(pos2(title_left, y), pos2(confirm_rect.right(), y + title_h));
    let title_ink = SpPalette::HIGH_EMPHASIS;
    let galley = pin_text_galley(&p, title_rect, title, w::font_bold(SpTypography::PAGE_TITLE * text_s), title_ink);
    p.with_clip_rect(clip.intersect(title_rect)).galley(
        pos2(title_left, title_rect.center().y - galley.size().y * 0.5), galley, title_ink);
    y += title_h;
    let prompt_rect = Rect::from_min_size(pos2(key_x, y), vec2(inner_w, prompt_h));
    let prompt_ink = SpPalette::GREYNEUTRAL_12;
    let galley = pin_text_galley(&p, prompt_rect, prompt, w::font((SpTypography::ACTIVITY_META * text_s).max(9.0)), prompt_ink);
    p.with_clip_rect(clip.intersect(prompt_rect)).galley(
        pos2(key_x, (prompt_rect.center().y - galley.size().y * 0.5 - 2.0 * s).max(y)), galley, prompt_ink);
    y += prompt_h;

    // Fixed Steam geometry; an overflow count keeps existing five- and
    // six-token credentials usable without showing any of their values.
    let shake = spec
        .error_shake_elapsed_secs
        .map_or(0.0, |e| pin_error_shake_offset_px(e, crate::bigpicture::paint::is_reduced_motion_ctx(ui.ctx())) * s);
    let slots = 4_usize;
    let dot_r = 7.0 * s;
    let dot_gap = 26.0 * s;
    let dots_w = (slots - 1) as f32 * dot_gap;
    let dots_cy = y + dots_h * 0.5;
    for i in 0..slots {
        let cx = dot_center - dots_w * 0.5 + i as f32 * dot_gap + shake;
        if i < spec.entered_len {
            p.circle_filled(pos2(cx, dots_cy), dot_r, SpPalette::BLUE_8);
        } else {
            p.circle_stroke(
                pos2(cx, dots_cy),
                dot_r,
                Stroke::new((1.5 * s).max(1.0), SpPalette::GREYNEUTRAL_10),
            );
        }
    }
    let extra = spec.entered_len.min(MAX_PIN_LEN).saturating_sub(slots);
    if extra > 0 {
        p.text(
            pos2(dot_center + dots_w * 0.5 + 13.0 * s + shake, dots_cy),
            Align2::LEFT_CENTER,
            format!("+{extra}"),
            w::font(SpTypography::ACTIVITY_META * text_s),
            SpPalette::GREYNEUTRAL_12,
        );
    }
    y += dots_h;

    // Status copy may wrap and scroll without moving any focus or hit target.
    // An active touch/drag on feedback owns the pointer frame and inhibits
    // keypad hits and outside scrim dismissal.
    let feedback_blocked = if let Some((feedback, color)) = spec.feedback {
        let rect = Rect::from_min_size(pos2(key_x, y), vec2(inner_w, feedback_h));
        paint_pin_feedback(ui, &p, rect, identity, feedback, color, s, armed, host.feedback_scroll)
    } else {
        read_pin_feedback_touch(ui, identity, Rect::NOTHING, ui.ctx().content_rect(), s, false)
            .block_activation
    };
    let aim = if feedback_blocked {
        PinPointerAim::clear(ui, "bp-pin-steam-contact");
        PinPointerAim::default()
    } else {
        aim
    };
    y += feedback_h;

    // Mode switch bar with vector View glyph.
    let switch_rect = Rect::from_min_size(pos2(key_x, y), vec2(inner_w, switch_h));
    let switch_focused = spec.focused_cell == KeypadCell::SwitchMode;
    let switch_enabled = pin_cell_enabled(spec, KeypadCell::SwitchMode);
    let (hovered, clicked) = paint_pin_cell(
        ui,
        &p,
        switch_rect,
        identity.with("bp-pin-switch-mode"),
        switch_focused,
        switch_enabled,
        aim,
        s,
    );
    if hovered {
        events.hovered_cell = Some(KeypadCell::SwitchMode);
    }
    if clicked {
        events.clicked_cell = Some(KeypadCell::SwitchMode);
    }
    let glyph_rect = Rect::from_center_size(
        pos2(switch_rect.left() + 30.0 * s, switch_rect.center().y),
        vec2(30.0 * s, 22.0 * s),
    );
    glyphs::paint_glyph(
        &p,
        glyph_rect,
        SteamGlyph::View,
        spec.family,
        GlyphStyle::FooterLight,
        s,
    );
    let mode_text = Rect::from_min_max(
        pos2(switch_rect.left() + 54.0 * s, switch_rect.top() + 1.0),
        pos2(switch_rect.right() - 12.0 * s, switch_rect.bottom() - 1.0),
    );
    let mode_ink = pin_cell_ink(switch_focused, switch_enabled);
    let galley = pin_text_galley(&p, mode_text, mode_label,
        w::font((SpTypography::FIELD_LABEL * text_s).max(10.0)), mode_ink);
    p.with_clip_rect(clip.intersect(mode_text)).galley(
        pos2(mode_text.left(), mode_text.center().y - galley.size().y * 0.5), galley, mode_ink,
    );
    let grid_rows = if spec.input_mode == PinInputMode::Numeric { 4.0 } else { 3.0 };
    // Derive the entire keypad from the fixed CTA, then use these same
    // rectangles for paint, focus feedback and hit testing.
    y = confirm_rect.top() - grid_rows * (cell_h + gap);
    debug_assert!((y - (switch_rect.top() + mode_h)).abs() < 0.02);
    match spec.input_mode {
        PinInputMode::Numeric => {
            let cell_w = (inner_w - gap * 2.0) / 3.0;
            for (row_idx, row) in KeypadCell::GRID.iter().enumerate() {
                for (col_idx, cell) in row.iter().enumerate() {
                    let rect = Rect::from_min_size(
                        pos2(
                            key_x + col_idx as f32 * (cell_w + gap),
                            y + row_idx as f32 * (cell_h + gap),
                        ),
                        vec2(cell_w, cell_h),
                    );
                    let focused = spec.focused_cell == *cell;
                    let enabled = pin_cell_enabled(spec, *cell);
                    let (hovered, clicked) = paint_pin_cell(
                        ui,
                        &p,
                        rect,
                        identity.with(("bp-pin-cell", row_idx, col_idx)),
                        focused,
                        enabled,
                        aim,
                        s,
                    );
                    if hovered {
                        events.hovered_cell = Some(*cell);
                    }
                    if clicked {
                        events.clicked_cell = Some(*cell);
                    }
                    let ink = pin_cell_ink(focused, enabled);
                    match cell {
                        KeypadCell::Digit(d) => paint_pin_label(&p, rect, &d.to_string(),
                            w::font_bold(20.0 * key_text_scale), ink),
                        KeypadCell::Backspace => paint_pin_label(&p, rect, icons::ARROW_LEFT,
                            w::font(18.0 * key_text_scale), ink),
                        KeypadCell::Cancel => paint_pin_label(&p, rect, pin_cancel_label(spec.mandatory),
                            w::font_bold((SpTypography::FIELD_LABEL * key_text_scale).max(10.0)), ink),
                        KeypadCell::SwitchMode | KeypadCell::Confirm => {}
                    }
                }
            }
        }
        PinInputMode::QuickPin => {
            let cell_w = (inner_w - gap * 3.0) / 4.0;
            let grid: [[PinInputKey; 4]; 2] = [
                [
                    PinInputKey::A,
                    PinInputKey::B,
                    PinInputKey::X,
                    PinInputKey::Y,
                ],
                [
                    PinInputKey::Lb,
                    PinInputKey::Rb,
                    PinInputKey::Lt,
                    PinInputKey::Rt,
                ],
            ];
            for (row_idx, row) in grid.iter().enumerate() {
                for (col_idx, key) in row.iter().enumerate() {
                    let rect = Rect::from_min_size(
                        pos2(
                            key_x + col_idx as f32 * (cell_w + gap),
                            y + row_idx as f32 * (cell_h + gap),
                        ),
                        vec2(cell_w, cell_h),
                    );
                    let (hovered, clicked) = paint_pin_cell(
                        ui,
                        &p,
                        rect,
                        identity.with(("bp-pin-quick", row_idx, col_idx)),
                        false,
                        pin_can_enter(spec),
                        aim,
                        s,
                    );
                    let _ = hovered;
                    if clicked {
                        events.clicked_quick_key = Some(*key);
                    }
                    let glyph_rect =
                        Rect::from_center_size(rect.center(), vec2(38.0 * s, 26.0 * s));
                    glyphs::paint_glyph(
                        &p,
                        glyph_rect,
                        quick_pin_glyph(*key),
                        spec.family,
                        GlyphStyle::FooterLight,
                        s,
                    );
                }
            }
            y += 2.0 * (cell_h + gap);
            let half_w = (inner_w - gap) * 0.5;
            for (idx, cell) in [KeypadCell::Backspace, KeypadCell::Cancel]
                .into_iter()
                .enumerate()
            {
                let rect = Rect::from_min_size(
                    pos2(key_x + idx as f32 * (half_w + gap), y),
                    vec2(half_w, cell_h),
                );
                let focused = spec.focused_cell == cell;
                let enabled = pin_cell_enabled(spec, cell);
                let (hovered, clicked) = paint_pin_cell(
                    ui,
                    &p,
                    rect,
                    identity.with(("bp-pin-quick-action", idx)),
                    focused,
                    enabled,
                    aim,
                    s,
                );
                if hovered {
                    events.hovered_cell = Some(cell);
                }
                if clicked {
                    events.clicked_cell = Some(cell);
                }
                let ink = pin_cell_ink(focused, enabled);
                let label = match cell {
                    KeypadCell::Backspace => icons::ARROW_LEFT,
                    _ => pin_cancel_label(spec.mandatory),
                };
                paint_pin_label(&p, rect, label, w::font_bold((SpTypography::FIELD_LABEL * key_text_scale).max(10.0)), ink);
            }
        }
    }

    // Full-width fixed Confirm CTA.
    let confirm_focused = spec.focused_cell == KeypadCell::Confirm;
    let confirm_enabled = pin_cell_enabled(spec, KeypadCell::Confirm);
    let (hovered, clicked) = paint_pin_cell(
        ui,
        &p,
        confirm_rect,
        identity.with("bp-pin-confirm"),
        confirm_focused,
        confirm_enabled,
        aim,
        s,
    );
    if hovered {
        events.hovered_cell = Some(KeypadCell::Confirm);
    }
    if clicked {
        events.clicked_cell = Some(KeypadCell::Confirm);
    }
    paint_pin_label(&p, confirm_rect, &format!("{}  {}", icons::CHECK, t!("Confirm")),
        w::font_bold((SpTypography::FIELD_LABEL * key_text_scale).max(10.0)),
        pin_cell_ink(confirm_focused, confirm_enabled));
    if outside_armed && !feedback_blocked && chrome.dismissed_outside {
        // Cancel needs no affirmative presentation credit.
        events = PinModalDrawEvents { dismissed_outside: true, ..Default::default() };
    } else if !armed {
        // The moving keypad must not steal focus, dispatch or replay a click.
        events = PinModalDrawEvents::default();
    }
    (events, reviewed)
}

// ---------------------------------------------------------------------------
// Calibrated 1:1 SteamOS `/zoo/*` shared widget tokens, geometry & painters
//
// Calibrated directly against the 10 official `tb1d3.zoo.*.png` + `.layout.json`
// goldens (1353.5x761.5 CSS @ DPR 1.42 -> 1920x1080px, single ruler without
// double-scaling) plus `home.power-menu.*` and `settings.display.resolution-dropdown`.
// ---------------------------------------------------------------------------

pub(crate) mod zoo {
    use egui::Shape;
    use egui::epaint::Shadow;
    use egui::text::TextFormat;

    use super::{
        Align2, Color32, CornerRadius, Focus, FontId, Hit, Id, LayoutJob, Painter, Place, Pos2,
        Rect, Sense, SpPalette, Stroke, StrokeKind, Ui, contrast_buttons, pos2, primitives, vec2,
        w,
    };
    #[cfg(test)]
    use super::{GlyphFamily, GlyphStyle, SteamGlyph, glyphs};

    // -- Reference viewport & single DPR ruler (never multiply by user_scale 1.3x) --

    #[cfg(test)]
    pub(crate) const REF_VIEWPORT_WIDTH_CSS: f32 = 1353.5;
    #[cfg(test)]
    pub(crate) const REF_VIEWPORT_HEIGHT_CSS: f32 = 761.5;
    #[cfg(test)]
    pub(crate) const REF_DPR: f32 = 1.42;

    #[cfg(test)]
    #[inline]
    pub(crate) fn css_to_1080p(css: f32) -> f32 {
        css * REF_DPR
    }

    /// Premultiplied gamma-space source-over alpha composite (`fg` over opaque `bg`),
    /// matching `egui` / GL / Chromium sRGB blending against measured 1080p golden pixels.
    #[cfg(test)]
    #[inline]
    pub(crate) fn composite_srgb_over(fg: Color32, bg: Color32) -> Color32 {
        let [pr, pg, pb, a] = fg.to_array();
        let [br, bg_c, bb, _] = bg.to_array();
        let inv = 1.0 - f32::from(a) / 255.0;
        let mix = |p: u8, b: u8| -> u8 {
            (f32::from(p) + f32::from(b) * inv).round().clamp(0.0, 255.0) as u8
        };
        Color32::from_rgb(mix(pr, br), mix(pg, bg_c), mix(pb, bb))
    }

    #[inline]
    pub(crate) fn scale_radius(css_radius: f32, scale: f32) -> CornerRadius {
        primitives::corner_radius(css_radius * primitives::sanitize_scale(scale))
    }

    // -- 1. `/zoo/fieldlayouts` page frame & Field card metrics --
    // Calibrated 1080p @ 1.42x spec: canvas #0e141b, bottom pad 62 CSS, page title y=64 h=28 gap=10,
    // section heading h=36 gap_top=24, footer y=719.5 h=41.5 pad_x=23 glyph=25 text_gap=8 item_gap=16.

    pub(crate) const RAIL_BG: Color32 = SpPalette::PROPERTIES_NAV_BG;
    pub(crate) const PANE_BG: Color32 = SpPalette::PROPERTIES_CONTENT_BG;
    pub(crate) const RAIL_WIDTH_CSS: f32 = 270.5;
    #[cfg(test)]
    pub(crate) const PANE_WIDTH_CSS: f32 = 1083.0;
    pub(crate) const PANE_PAD_TOP_CSS: f32 = 64.0;
    pub(crate) const PANE_PAD_X_CSS: f32 = 38.0;
    #[cfg(test)]
    pub(crate) const FOOTER_BG: Color32 = SpPalette::BAR_TRANSLUCENT_BG;

    pub(crate) const CARD_WIDTH_CSS: f32 = 1007.0;
    pub(crate) const CARD_IDLE_BG: Color32 = SpPalette::GREYNEUTRAL_6;
    pub(crate) const CARD_FOCUSED_BG: Color32 = SpPalette::SETTINGS_FOCUS_END;
    pub(crate) const CARD_RADIUS_CSS: f32 = 2.0;
    pub(crate) const CARD_PAD_CSS: f32 = 12.0;
    pub(crate) const CARD_GAP_CSS: f32 = 6.0;
    #[cfg(test)]
    pub(crate) const FIELD_BELOW_CHILD_GAP_CSS: f32 = 6.0;
    #[cfg(test)]
    pub(crate) const FIELD_ICON_SIZE_CSS: f32 = 20.0;
    #[cfg(test)]
    pub(crate) const FIELD_ICON_GAP_CSS: f32 = 12.0;
    #[cfg(test)]
    pub(crate) const FIELD_ICON_INDENT_CSS: f32 = FIELD_ICON_SIZE_CSS + FIELD_ICON_GAP_CSS;
    #[cfg(test)]
    pub(crate) const FIELD_BELOW_FULL_WIDTH_CSS: f32 = 983.0;
    #[cfg(test)]
    pub(crate) const FIELD_BELOW_INDENTED_WIDTH_CSS: f32 = 951.0;

    #[cfg(test)]
    pub(crate) const CARD_H_SINGLE_TOGGLE_CSS: f32 = 46.0;
    #[cfg(test)]
    pub(crate) const CARD_H_INLINE_SLIDER_CSS: f32 = 48.0;
    #[cfg(test)]
    pub(crate) const CARD_H_GLYPH_ROW_CSS: f32 = 60.0;
    #[cfg(test)]
    pub(crate) const CARD_H_PROGRESS_ROW_CSS: f32 = 62.0;
    #[cfg(test)]
    pub(crate) const CARD_H_STANDARD_ROW_CSS: f32 = 64.0;
    #[cfg(test)]
    pub(crate) const CARD_H_SLIDER_NO_DESC_CSS: f32 = 74.0;
    #[cfg(test)]
    pub(crate) const CARD_H_WRAPPED_INLINE_CSS: f32 = 80.0;
    #[cfg(test)]
    pub(crate) const CARD_H_DISCRETE_SLIDER_CSS: f32 = 89.0;
    #[cfg(test)]
    pub(crate) const CARD_H_BELOW_NO_DESC_CSS: f32 = 90.0;
    #[cfg(test)]
    pub(crate) const CARD_H_SLIDER_WITH_DESC_CSS: f32 = 96.0;
    #[cfg(test)]
    pub(crate) const CARD_H_BELOW_WITH_DESC_CSS: f32 = 112.0;

    #[cfg(test)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ZooFieldLayoutKind {
        Inline,
        Below,
        BelowIconBeforeChildren,
    }

    #[cfg(test)]
    pub(crate) fn field_child_rect(card: Rect, kind: ZooFieldLayoutKind, scale: f32) -> Rect {
        let s = primitives::sanitize_scale(scale);
        let pad = CARD_PAD_CSS * s;
        let inner = Rect::from_min_max(
            pos2(card.left() + pad, card.top() + pad),
            pos2((card.right() - pad).max(card.left() + pad), (card.bottom() - pad).max(card.top() + pad)),
        );
        match kind {
            ZooFieldLayoutKind::Inline => {
                let w = (BUTTON_MIN_WIDTH_CSS * s).min(inner.width());
                let h = (BUTTON_HEIGHT_CSS * s).min(inner.height());
                // Official `/zoo/fieldlayouts` & `/zoo/toggles` top-align inline
                // controls to `card.top + 12 CSS` (`inner.top()`), matching both
                // 64px single-line cards and 80px wrapped-description cards.
                Rect::from_min_size(pos2(inner.right() - w, inner.top()), vec2(w, h))
            }
            ZooFieldLayoutKind::Below => {
                let y = inner.top() + (20.0 + FIELD_BELOW_CHILD_GAP_CSS) * s;
                let h = (BUTTON_HEIGHT_CSS * s).min((inner.bottom() - y).max(0.0));
                Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), h))
            }
            ZooFieldLayoutKind::BelowIconBeforeChildren => {
                let indent = (FIELD_ICON_INDENT_CSS * s).min(inner.width());
                let y = inner.top() + (20.0 + FIELD_BELOW_CHILD_GAP_CSS) * s;
                let h = (BUTTON_HEIGHT_CSS * s).min((inner.bottom() - y).max(0.0));
                Rect::from_min_size(
                    pos2(inner.left() + indent, y),
                    vec2((inner.width() - indent).max(0.0), h),
                )
            }
        }
    }

    pub(crate) fn paint_field_card(p: &Painter, rect: Rect, focused: bool, scale: f32) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let fill = if focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
        p.rect_filled(rect, scale_radius(CARD_RADIUS_CSS, scale), fill);
    }

    // -- 2. `/zoo/modals` & `BasicContextMenuModal` metrics --
    // Calibrated: two-line row 64 CSS, blur 3 CSS, caption offset 26 CSS / size 18 CSS / FIELD_LABEL.

    #[cfg(test)]
    pub(crate) const CONTEXT_MENU_WIDTH_CSS: f32 = 280.0;
    #[cfg(test)]
    pub(crate) const CONTEXT_MENU_ROW_HEIGHT_CSS: f32 = 48.0;
    pub(crate) const CONTEXT_MENU_PAD_CSS: f32 = 14.0;
    #[cfg(test)]
    pub(crate) const CONTEXT_MENU_RADIUS_CSS: f32 = 0.0;
    #[cfg(test)]
    pub(crate) const CONTEXT_MENU_DIVIDER_HEIGHT_CSS: f32 = 2.0;
    #[cfg(test)]
    pub(crate) const CONTEXT_MENU_DIVIDER_COLOR: Color32 = Color32::BLACK;
    pub(crate) const CONTEXT_MENU_BG: Color32 = SpPalette::GREYNEUTRAL_6;
    /// Exact unfocused context menu row ink (`rgb(184, 188, 191)` = `#b8bcbf`)
    /// verified across `home.power-menu.{default,cancel}`, `tb1d1.detail.gear-menu`,
    /// `library.sort-open.default`, and `settings.display.resolution-dropdown`.
    pub(crate) const CONTEXT_MENU_IDLE_INK: Color32 = SpPalette::GREYNEUTRAL_12;
    pub(crate) const CONTEXT_MENU_FOCUSED_BG: Color32 = SpPalette::FOCUS_BG;
    pub(crate) const CONTEXT_MENU_FOCUSED_INK: Color32 = SpPalette::FOCUS_INK;
    pub(crate) const CONTEXT_MENU_SCRIM_ALPHA: u8 = 217; // rgba(0, 0, 0, 0.85)

    #[cfg(test)]
    pub(crate) const MODAL_DIALOG_WIDTH_CSS: f32 = 660.0;
    pub(crate) const MODAL_DIALOG_BG: Color32 = SpPalette::GREYNEUTRAL_2;
    pub(crate) const MODAL_DIALOG_BORDER_COLOR: Color32 = SpPalette::GREYNEUTRAL_6;
    pub(crate) const MODAL_DIALOG_BORDER_CSS: f32 = 2.0;
    pub(crate) const MODAL_DIALOG_RADIUS_CSS: f32 = 2.0;
    pub(crate) const MODAL_BUTTON_ROW_GAP_CSS: f32 = 12.0;
    pub(crate) const MODAL_DUAL_COLUMN_GAP_CSS: f32 = 20.0;

    pub(crate) fn paint_context_menu_row(
        p: &Painter,
        rect: Rect,
        label: &str,
        focused: bool,
        enabled: bool,
        high_contrast: bool,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let fill = if focused && enabled {
            if high_contrast { Color32::WHITE } else { CONTEXT_MENU_FOCUSED_BG }
        } else {
            CONTEXT_MENU_BG
        };
        let ink = if !enabled {
            SpPalette::GREYNEUTRAL_10
        } else if focused {
            if high_contrast { Color32::BLACK } else { CONTEXT_MENU_FOCUSED_INK }
        } else {
            CONTEXT_MENU_IDLE_INK
        };
        p.rect_filled(rect, CornerRadius::ZERO, fill);
        let pad_x = CONTEXT_MENU_PAD_CSS * s;
        let max_w = (rect.width() - pad_x * 2.0).max(1.0);
        super::paint_line(
            &p.with_clip_rect(rect.intersect(p.clip_rect())),
            rect.left() + pad_x,
            rect.center().y,
            label,
            w::font(16.0 * s),
            ink,
            max_w,
        );
    }

    // -- 3. `/zoo/buttons` metrics, tokens & painter --

    pub(crate) const BUTTON_MIN_WIDTH_CSS: f32 = 160.0;
    #[cfg(test)]
    pub(crate) const BUTTON_MAX_WIDTH_CSS: f32 = 250.0;
    pub(crate) const BUTTON_HEIGHT_CSS: f32 = 40.0;
    #[cfg(test)]
    pub(crate) const BUTTON_MULTILINE_HEIGHT_CSS: f32 = 60.0;
    #[cfg(test)]
    pub(crate) const BUTTON_ICON_SQUARE_CSS: f32 = 40.0;
    pub(crate) const BUTTON_PAD_X_CSS: f32 = 24.0;
    pub(crate) const BUTTON_PAD_Y_CSS: f32 = 10.0;
    pub(crate) const BUTTON_RADIUS_CSS: f32 = 2.0;

    /// `rgba(255, 255, 255, 0.15)` -> composites to `#44464d` on `#23262e` card,
    /// `#3c3e42` on `#1a1c21` pane, and `#32373d` on `#0e141b` dialog surface.
    pub(crate) const BUTTON_IDLE_BG: Color32 = SpPalette::SURFACE_TRANSLUCENT_15;
    pub(crate) const BUTTON_IDLE_INK: Color32 = SpPalette::FIELD_LABEL;
    pub(crate) const BUTTON_FOCUSED_BG: Color32 = SpPalette::FOCUS_BG;
    /// Exact `/zoo/buttons` focused button ink (`#23262e`).
    pub(crate) const BUTTON_FOCUSED_INK: Color32 = SpPalette::GREYNEUTRAL_6;
    /// Exact `/zoo/buttons` disabled button fill (`#131418 @ opacity 0.40` -> `#1d1f26` on `#23262e`).
    pub(crate) const BUTTON_DISABLED_BG: Color32 = Color32::from_rgba_unmultiplied_const(0x13, 0x14, 0x18, 102);
    /// Exact `/zoo/buttons` & `/zoo/dropdowns` disabled button ink (`#7b7d82`,
    /// measured `(123, 125, 130)` from CSS group `opacity: 0.40` of `#ffffff` over `#23262e`).
    pub(crate) const BUTTON_DISABLED_INK: Color32 = Color32::from_rgb(0x7b, 0x7d, 0x82);
    /// Unbound muted secondary button fill (`rgba(255,255,255,0.15) @ 0.50` -> `#33363e` on `#23262e`).
    pub(crate) const BUTTON_MUTED_SECONDARY_BG: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 19);
    pub(crate) const BUTTON_MUTED_SECONDARY_INK: Color32 = Color32::from_rgba_unmultiplied_const(0xdc, 0xde, 0xdf, 128);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ZooButtonState {
        Idle,
        Focused,
        Disabled,
        MutedSecondary,
        PrimaryGreen,
        PrimaryBlue,
        DestructiveFocused,
        HighContrastFocused,
    }

    /// Official `/zoo/buttons` focused drop shadow: `box-shadow: 0 4px 4px 0 rgba(0, 0, 0, 0.25)`.
    pub(crate) fn paint_button_focus_shadow(p: &Painter, rect: Rect, scale: f32) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        p.rect_filled(
            rect.translate(vec2(0.0, 4.0 * s)).expand(2.0 * s),
            scale_radius(4.0, s),
            Color32::from_rgba_unmultiplied(0, 0, 0, 22),
        );
        p.rect_filled(
            rect.translate(vec2(0.0, 3.0 * s)).expand(0.5 * s),
            scale_radius(2.5, s),
            Color32::from_rgba_unmultiplied(0, 0, 0, 36),
        );
    }

    pub(crate) fn zoo_button_colors(state: ZooButtonState) -> (Color32, Color32) {
        match state {
            ZooButtonState::Idle => (BUTTON_IDLE_BG, BUTTON_IDLE_INK),
            ZooButtonState::Focused => (BUTTON_FOCUSED_BG, BUTTON_FOCUSED_INK),
            ZooButtonState::Disabled => (BUTTON_DISABLED_BG, BUTTON_DISABLED_INK),
            ZooButtonState::MutedSecondary => (BUTTON_MUTED_SECONDARY_BG, BUTTON_MUTED_SECONDARY_INK),
            ZooButtonState::PrimaryGreen => (SpPalette::PLAY_GREEN, SpPalette::HIGH_EMPHASIS),
            ZooButtonState::PrimaryBlue => (SpPalette::BLUE_8, SpPalette::HIGH_EMPHASIS),
            ZooButtonState::DestructiveFocused => (SpPalette::DESTRUCTIVE_RED, SpPalette::HIGH_EMPHASIS),
            ZooButtonState::HighContrastFocused => (Color32::WHITE, Color32::BLACK),
        }
    }

    pub(crate) fn paint_zoo_button_face(
        p: &Painter,
        rect: Rect,
        state: ZooButtonState,
        scale: f32,
    ) -> Color32 {
        let (fill, ink) = zoo_button_colors(state);
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return ink;
        }
        let s = primitives::sanitize_scale(scale);
        if matches!(
            state,
            ZooButtonState::Focused
                | ZooButtonState::DestructiveFocused
                | ZooButtonState::HighContrastFocused
        ) {
            paint_button_focus_shadow(p, rect, s);
        }
        p.rect_filled(rect, scale_radius(BUTTON_RADIUS_CSS, s), fill);
        ink
    }

    pub(crate) fn paint_zoo_button(
        p: &Painter,
        rect: Rect,
        label: &str,
        state: ZooButtonState,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let ink = paint_zoo_button_face(p, rect, state, s);
        if label.is_empty() {
            return;
        }
        let pad_x = (BUTTON_PAD_X_CSS * s).min(rect.width() * 0.25);
        let pad_y = (BUTTON_PAD_Y_CSS * s).min(rect.height() * 0.25);
        let max_w = (rect.width() - pad_x * 2.0).max(1.0);
        let line_h = 20.0 * s;
        let max_rows = if rect.height() >= 52.0 * s {
            ((rect.height() - pad_y * 2.0) / line_h).floor().max(1.0) as usize
        } else {
            1
        };
        let mut job = LayoutJob::default();
        job.halign = egui::Align::Center;
        job.append(
            label,
            0.0,
            TextFormat {
                font_id: w::font(16.0 * s),
                color: ink,
                line_height: Some(line_h),
                ..Default::default()
            },
        );
        job.wrap.max_width = max_w;
        job.wrap.max_rows = max_rows;
        job.wrap.overflow_character = Some('…');
        let galley = p.layout_job(job);
        let pos = pos2(rect.center().x, rect.center().y - galley.size().y * 0.5);
        p.with_clip_rect(rect.intersect(p.clip_rect()))
            .galley(pos, galley, ink);
    }

    // -- 4. `/zoo/toggles` metrics, tokens & painter --

    pub(crate) const TOGGLE_WIDTH_CSS: f32 = 38.0;
    pub(crate) const TOGGLE_HEIGHT_CSS: f32 = 22.0;
    pub(crate) const TOGGLE_THUMB_DIAMETER_CSS: f32 = 22.0;
    pub(crate) const TOGGLE_TRAVEL_CSS: f32 = 16.0;
    pub(crate) const TOGGLE_FOCUSED_HALO_CSS: f32 = 2.0;
    pub(crate) const TOGGLE_FOCUSED_HALO_COLOR: Color32 = Color32::from_rgb(0x8a, 0x91, 0x99);
    pub(crate) const TOGGLE_FOCUSED_THUMB_W_CSS: f32 = 25.0;
    pub(crate) const TOGGLE_FOCUSED_THUMB_H_CSS: f32 = 26.0;
    pub(crate) const TOGGLE_FOCUSED_THUMB_BORDER_CSS: f32 = 1.41;
    pub(crate) const TOGGLE_FOCUSED_THUMB_BORDER_COLOR: Color32 = SpPalette::GREYNEUTRAL_10;
    pub(crate) const TOGGLE_DISABLED_TRACK_BG: Color32 = SpPalette::GREYNEUTRAL_10;
    pub(crate) const TOGGLE_DISABLED_THUMB_BG: Color32 = SpPalette::GREYNEUTRAL_11;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct ZooToggleState {
        pub on: bool,
        pub focused: bool,
        pub disabled: bool,
    }

    /// Soft radial shadow (`box-shadow: 0 0 5px 0 rgba(0, 0, 0, 0.35)`) shared by
    /// `/zoo/toggles` and `/zoo/sliders` circular handles.
    pub(crate) fn paint_thumb_soft_shadow(p: &Painter, center: Pos2, radius: f32) {
        if !center.x.is_finite() || !center.y.is_finite() || !radius.is_finite() || radius <= 0.0 {
            return;
        }
        for (spread, alpha) in [(1.30_f32, 5_u8), (1.17, 10), (1.07, 13)] {
            p.circle_filled(
                center,
                radius * spread,
                Color32::from_rgba_unmultiplied(0, 0, 0, alpha),
            );
        }
    }

    pub(crate) fn paint_zoo_toggle(
        p: &Painter,
        rect: Rect,
        state: ZooToggleState,
        anim_t: f32,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let track_w = (TOGGLE_WIDTH_CSS * s).min(rect.width());
        let track_h = (TOGGLE_HEIGHT_CSS * s).min(rect.height());
        let track = Rect::from_center_size(rect.center(), vec2(track_w, track_h));
        let pill_r = primitives::corner_radius(track.height() * 0.5);

        let t = if anim_t.is_finite() {
            anim_t.clamp(0.0, 1.0)
        } else if state.on {
            1.0
        } else {
            0.0
        };

        if state.focused && !state.disabled {
            let halo_w = (TOGGLE_FOCUSED_HALO_CSS * s).max(1.0);
            p.rect_stroke(
                track.expand(halo_w * 0.5),
                primitives::corner_radius((track.height() + halo_w) * 0.5),
                Stroke::new(halo_w, TOGGLE_FOCUSED_HALO_COLOR),
                StrokeKind::Outside,
            );
        }

        let track_bg = if state.disabled {
            TOGGLE_DISABLED_TRACK_BG
        } else if state.on {
            SpPalette::BLUE_8
        } else if state.focused {
            SpPalette::GREYNEUTRAL_6
        } else {
            SpPalette::SURFACE_TRANSLUCENT_15
        };
        p.rect_filled(track, pill_r, track_bg);

        let base_d = (TOGGLE_THUMB_DIAMETER_CSS * s).min(track.height()).min(track.width());
        let base_r = base_d * 0.5;
        let max_travel = (track.width() - base_d).max(0.0);
        let travel = (TOGGLE_TRAVEL_CSS * s).min(max_travel);
        let center = pos2(track.left() + base_r + travel * t, track.center().y);

        if state.disabled {
            // Verified in `tb1d3.zoo.toggles.png`: disabled thumb retains the
            // same soft radial drop shadow `(35,38,46) -> (31,33,40)`.
            paint_thumb_soft_shadow(p, center, base_r);
            p.circle_filled(center, base_r, TOGGLE_DISABLED_THUMB_BG);
        } else if state.focused {
            let rx = (TOGGLE_FOCUSED_THUMB_W_CSS * 0.5) * s;
            let ry = (TOGGLE_FOCUSED_THUMB_H_CSS * 0.5) * s;
            paint_thumb_soft_shadow(p, center, rx.max(ry));
            p.add(Shape::Ellipse(egui::epaint::EllipseShape {
                center,
                radius: vec2(rx, ry),
                fill: SpPalette::FOCUS_BG,
                stroke: Stroke::new(
                    (TOGGLE_FOCUSED_THUMB_BORDER_CSS * s).max(1.0),
                    TOGGLE_FOCUSED_THUMB_BORDER_COLOR,
                ),
                angle: 0.0,
            }));
        } else {
            paint_thumb_soft_shadow(p, center, base_r);
            p.circle_filled(center, base_r, SpPalette::FOCUS_BG);
        }
    }

    // -- 5. `/zoo/sliders` metrics, geometry & painter --

    #[cfg(test)]
    pub(crate) const SLIDER_BELOW_WIDTH_CSS: f32 = 983.0;
    #[cfg(test)]
    pub(crate) const SLIDER_INLINE_WIDTH_CSS: f32 = 250.0;
    #[cfg(test)]
    pub(crate) const SLIDER_QAM_WIDTH_CSS: f32 = 240.0;
    #[cfg(test)]
    pub(crate) const SLIDER_TRACK_HEIGHT_CSS: f32 = 6.0;
    #[cfg(test)]
    pub(crate) const SLIDER_TRACK_RADIUS_CSS: f32 = 3.0;
    #[cfg(test)]
    pub(crate) const SLIDER_HANDLE_DIAMETER_CSS: f32 = 24.0;
    #[cfg(test)]
    pub(crate) const SLIDER_NOTCH_SLOT_HEIGHT_CSS: f32 = 39.0;
    #[cfg(test)]
    pub(crate) const SLIDER_NOTCH_PAD_TOP_CSS: f32 = 5.0;
    #[cfg(test)]
    pub(crate) const SLIDER_DEFAULT_TRIANGLE_W_CSS: f32 = 13.4;
    #[cfg(test)]
    pub(crate) const SLIDER_DEFAULT_TRIANGLE_H_CSS: f32 = 7.7;
    #[cfg(test)]
    pub(crate) const SLIDER_DEFAULT_TRIANGLE_GAP_CSS: f32 = 12.0;
    #[cfg(test)]
    pub(crate) const SLIDER_DEFAULT_TRIANGLE_COLOR: Color32 = SpPalette::GREYNEUTRAL_11;

    #[cfg(test)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) struct ZooSliderLayout {
        pub full_track: Rect,
        pub active_fill: Rect,
        pub handle_center: Pos2,
        pub handle_radius: f32,
        pub default_indicator: Option<[Pos2; 3]>,
    }

    /// Compute verbatim `/zoo/sliders` geometry: full-span `6px` track (`r=3px`),
    /// `24x24px` white circular handle traveling across `[left + 12, right - 12]`,
    /// and optional `#8b929a` `13.4x7.7 CSS` default-value inverted triangle.
    #[cfg(test)]
    pub(crate) fn compute_zoo_slider_layout(
        bounds: Rect,
        fraction: f32,
        default_fraction: Option<f32>,
        scale: f32,
    ) -> ZooSliderLayout {
        if !primitives::rect_is_finite(bounds) {
            return ZooSliderLayout {
                full_track: Rect::ZERO,
                active_fill: Rect::ZERO,
                handle_center: Pos2::ZERO,
                handle_radius: 0.0,
                default_indicator: None,
            };
        }
        let s = primitives::sanitize_scale(scale);
        let frac = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        let handle_radius = (SLIDER_HANDLE_DIAMETER_CSS * 0.5 * s).min(bounds.width() * 0.5);
        let track_h = (SLIDER_TRACK_HEIGHT_CSS * s).min(bounds.height()).max(0.0);
        let cy = bounds.top() + handle_radius.min(bounds.height() * 0.5);
        let full_track = Rect::from_min_size(
            pos2(bounds.left(), cy - track_h * 0.5),
            vec2(bounds.width().max(0.0), track_h),
        );
        let travel_left = bounds.left() + handle_radius;
        let travel_right = (bounds.right() - handle_radius).max(travel_left);
        let handle_x = travel_left + (travel_right - travel_left) * frac;
        let handle_center = pos2(handle_x, cy);
        let fill_right = if frac >= 1.0 - 1e-4 { full_track.right() } else { handle_x };
        let active_fill = Rect::from_min_max(
            full_track.min,
            pos2(fill_right.clamp(full_track.left(), full_track.right()), full_track.bottom()),
        );
        let default_indicator = default_fraction.filter(|d| d.is_finite()).map(|d| {
            let df = d.clamp(0.0, 1.0);
            let dx = travel_left + (travel_right - travel_left) * df;
            let top_y = cy - handle_radius - SLIDER_DEFAULT_TRIANGLE_GAP_CSS * s;
            let tip_y = top_y + SLIDER_DEFAULT_TRIANGLE_H_CSS * s;
            let half_w = SLIDER_DEFAULT_TRIANGLE_W_CSS * 0.5 * s;
            [pos2(dx - half_w, top_y), pos2(dx + half_w, top_y), pos2(dx, tip_y)]
        });
        ZooSliderLayout {
            full_track,
            active_fill,
            handle_center,
            handle_radius,
            default_indicator,
        }
    }

    #[cfg(test)]
    pub(crate) fn paint_zoo_slider(
        p: &Painter,
        bounds: Rect,
        fraction: f32,
        default_fraction: Option<f32>,
        notch_labels: Option<(&str, &str)>,
        focused: bool,
        scale: f32,
    ) -> ZooSliderLayout {
        let s = primitives::sanitize_scale(scale);
        let layout = compute_zoo_slider_layout(bounds, fraction, default_fraction, s);
        if !primitives::rect_is_finite(bounds) || !bounds.is_positive() {
            return layout;
        }
        let cr = scale_radius(SLIDER_TRACK_RADIUS_CSS, s);
        p.rect_filled(layout.full_track, cr, SpPalette::SLIDER_TRACK_UNFILLED);
        if layout.active_fill.width() > 0.5 {
            p.rect_filled(layout.active_fill, cr, SpPalette::BLUE_8);
        }
        if let Some(tri) = layout.default_indicator {
            p.add(Shape::convex_polygon(
                tri.to_vec(),
                SLIDER_DEFAULT_TRIANGLE_COLOR,
                Stroke::NONE,
            ));
        }
        if focused {
            let halo_w = (3.0 * s).max(1.0);
            p.circle_stroke(
                layout.handle_center,
                layout.handle_radius + halo_w * 0.5,
                Stroke::new(halo_w, SpPalette::SURFACE_TRANSLUCENT_15),
            );
        }
        paint_thumb_soft_shadow(p, layout.handle_center, layout.handle_radius);
        p.circle_filled(layout.handle_center, layout.handle_radius, SpPalette::FOCUS_BG);

        if let Some((min_label, max_label)) = notch_labels {
            let label_y = layout.handle_center.y + layout.handle_radius + SLIDER_NOTCH_PAD_TOP_CSS * s;
            let max_w = (bounds.width() * 0.45).max(1.0);
            for (text, align, x) in [
                (min_label, Align2::LEFT_TOP, bounds.left()),
                (max_label, Align2::RIGHT_TOP, bounds.right()),
            ] {
                if !text.is_empty() {
                    let job = ZooTypeStyle::MicroCaps.layout_job(text, max_w, s);
                    let galley = p.layout_job(job);
                    let pos = align.anchor_size(pos2(x, label_y), galley.size()).min;
                    p.galley(pos, galley, SpPalette::FIELD_LABEL);
                }
            }
        }
        layout
    }

    // -- 6. `/zoo/dropdowns` metrics, chevron & trigger painter --

    #[cfg(test)]
    pub(crate) const DROPDOWN_WIDTH_CSS: f32 = 250.0;
    #[cfg(test)]
    pub(crate) const DROPDOWN_COMPACT_WIDTH_CSS: f32 = 200.0;
    #[cfg(test)]
    pub(crate) const DROPDOWN_GEAR_GAP_CSS: f32 = 10.0;
    #[cfg(test)]
    pub(crate) const DROPDOWN_HEIGHT_CSS: f32 = 40.0;
    #[cfg(test)]
    pub(crate) const DROPDOWN_PAD_X_CSS: f32 = 16.0;
    #[cfg(test)]
    pub(crate) const DROPDOWN_PAD_Y_CSS: f32 = 10.0;
    #[cfg(test)]
    pub(crate) const DROPDOWN_RADIUS_CSS: f32 = 2.0;
    /// Verified in `tb1d3.zoo.dropdowns.png`: `19x10px` (`13.38x7.04 CSS`) at `25px` (`17.61 CSS`) right inset.
    #[cfg(test)]
    pub(crate) const DROPDOWN_CHEVRON_W_CSS: f32 = 13.4;
    #[cfg(test)]
    pub(crate) const DROPDOWN_CHEVRON_H_CSS: f32 = 7.0;
    #[cfg(test)]
    pub(crate) const DROPDOWN_CHEVRON_RIGHT_INSET_CSS: f32 = 17.6;

    #[cfg(test)]
    pub(crate) fn dropdown_chevron_points(rect: Rect, scale: f32) -> [Pos2; 3] {
        let s = primitives::sanitize_scale(scale);
        let w = DROPDOWN_CHEVRON_W_CSS * s;
        let h = DROPDOWN_CHEVRON_H_CSS * s;
        let right_x = rect.right() - DROPDOWN_CHEVRON_RIGHT_INSET_CSS * s;
        let left_x = right_x - w;
        let top_y = rect.center().y - h * 0.5;
        [
            pos2(left_x, top_y),
            pos2(right_x, top_y),
            pos2(left_x + w * 0.5, top_y + h),
        ]
    }

    #[cfg(test)]
    pub(crate) fn paint_zoo_dropdown_chevron(p: &Painter, rect: Rect, ink: Color32, scale: f32) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        p.add(Shape::convex_polygon(
            dropdown_chevron_points(rect, scale).to_vec(),
            ink,
            Stroke::NONE,
        ));
    }

    #[cfg(test)]
    pub(crate) fn paint_zoo_dropdown_trigger(
        p: &Painter,
        rect: Rect,
        value: &str,
        state: ZooButtonState,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let ink = paint_zoo_button_face(p, rect, state, s);
        paint_zoo_dropdown_chevron(p, rect, ink, s);
        let pad_x = DROPDOWN_PAD_X_CSS * s;
        let chevron_reserve = (DROPDOWN_CHEVRON_W_CSS + DROPDOWN_CHEVRON_RIGHT_INSET_CSS + 8.0) * s;
        let max_w = (rect.width() - pad_x - chevron_reserve).max(1.0);
        super::paint_line(
            &p.with_clip_rect(rect.intersect(p.clip_rect())),
            rect.left() + pad_x,
            rect.center().y,
            value,
            w::font(16.0 * s),
            ink,
            max_w,
        );
    }

    // -- 7. `/zoo/misc` Text Input, Progress Bar & Checkbox --

    #[cfg(test)]
    pub(crate) const TEXT_INPUT_HEIGHT_CSS: f32 = 40.0;
    #[cfg(test)]
    pub(crate) const TEXT_INPUT_RADIUS_CSS: f32 = 0.0;
    pub(crate) const TEXT_INPUT_PAD_X_CSS: f32 = 16.0;
    pub(crate) const TEXT_INPUT_PAD_Y_CSS: f32 = 10.0;
    /// `rgba(255, 255, 255, 0.10)` -> composites to exact `#313338` over `#1a1c21`.
    pub(crate) const TEXT_INPUT_IDLE_BG: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 26);
    /// Exact `/zoo/misc` placeholder ink (`#67707b`, measured `(103, 112, 123)` in `tb1d3.zoo.misc.png`).
    pub(crate) const TEXT_INPUT_PLACEHOLDER_INK: Color32 = SpPalette::GREYNEUTRAL_10;
    /// Exact `/zoo/misc` caption ink below text input (`#acb2b8`, measured `(172, 178, 184)`).
    pub(crate) const TEXT_INPUT_CAPTION_INK: Color32 = Color32::from_rgb(0xac, 0xb2, 0xb8);
    pub(crate) const TEXT_INPUT_FOCUSED_BG: Color32 = SpPalette::FOCUS_BG;
    pub(crate) const TEXT_INPUT_FOCUSED_INK: Color32 = SpPalette::FOCUS_INK;

    #[cfg(test)]
    pub(crate) const PROGRESS_BAR_WIDTH_CSS: f32 = 250.0;
    pub(crate) const PROGRESS_BAR_HEIGHT_CSS: f32 = 8.0;
    pub(crate) const PROGRESS_BAR_RADIUS_CSS: f32 = 10.0;
    pub(crate) const PROGRESS_BAR_TRACK_BG: Color32 = SpPalette::GREYNEUTRAL_8;
    pub(crate) const PROGRESS_BAR_FILL_BG: Color32 = SpPalette::BLUE_8;
    pub(crate) const PROGRESS_BAR_INDETERMINATE_W_CSS: f32 = 100.0;

    pub(crate) const CHECKBOX_SIZE_CSS: f32 = 22.0;
    pub(crate) const CHECKBOX_RADIUS_CSS: f32 = 2.0;
    /// `rgba(0, 0, 0, 0.267)` verified in SteamOS Notifications checkbox tables.
    pub(crate) const CHECKBOX_BG: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 68);
    pub(crate) const CHECKBOX_CHECK_INK: Color32 = SpPalette::HIGH_EMPHASIS;

    pub(crate) fn paint_zoo_text_input(
        p: &Painter,
        rect: Rect,
        text: &str,
        placeholder: &str,
        focused: bool,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let fill = if focused { TEXT_INPUT_FOCUSED_BG } else { TEXT_INPUT_IDLE_BG };
        p.rect_filled(rect, CornerRadius::ZERO, fill);
        let pad_x = TEXT_INPUT_PAD_X_CSS * s;
        let max_w = (rect.width() - pad_x * 2.0).max(1.0);
        let (shown, ink, italics) = if text.is_empty() {
            (
                placeholder,
                if focused { SpPalette::GREYNEUTRAL_10 } else { TEXT_INPUT_PLACEHOLDER_INK },
                true,
            )
        } else {
            (
                text,
                if focused { TEXT_INPUT_FOCUSED_INK } else { SpPalette::FIELD_LABEL },
                false,
            )
        };
        if !shown.is_empty() {
            let mut job = LayoutJob::default();
            job.append(
                shown,
                0.0,
                TextFormat {
                    font_id: w::font(16.0 * s),
                    color: ink,
                    line_height: Some(20.0 * s),
                    italics,
                    ..Default::default()
                },
            );
            job.wrap.max_width = max_w;
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            let galley = p.layout_job(job);
            let pos = Align2::LEFT_CENTER
                .anchor_size(pos2(rect.left() + pad_x, rect.center().y), galley.size())
                .min;
            p.with_clip_rect(rect.intersect(p.clip_rect()))
                .galley(pos, galley, ink);
        }
    }

    pub(crate) fn paint_zoo_progress_bar(
        p: &Painter,
        rect: Rect,
        progress: Option<f32>,
        indeterminate_phase: f32,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let track_h = (PROGRESS_BAR_HEIGHT_CSS * s).min(rect.height()).max(1.0);
        let track = Rect::from_min_size(
            pos2(rect.left(), rect.center().y - track_h * 0.5),
            vec2(rect.width(), track_h),
        );
        let cr = scale_radius(PROGRESS_BAR_RADIUS_CSS, s);
        p.rect_filled(track, cr, PROGRESS_BAR_TRACK_BG);

        let clipped = p.with_clip_rect(track.intersect(p.clip_rect()));
        if let Some(frac) = progress {
            let f = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
            if f > 0.001 {
                let fill = Rect::from_min_size(track.min, vec2(track.width() * f, track.height()));
                clipped.rect_filled(fill, cr, PROGRESS_BAR_FILL_BG);
            }
        } else {
            let phase = if indeterminate_phase.is_finite() {
                indeterminate_phase.rem_euclid(1.0)
            } else {
                0.0
            };
            let seg_w = (PROGRESS_BAR_INDETERMINATE_W_CSS * s).min(track.width());
            let travel = track.width() + seg_w;
            let x = track.left() - seg_w + travel * phase;
            let seg = Rect::from_min_size(pos2(x, track.top()), vec2(seg_w, track.height()));
            clipped.rect_filled(seg, cr, PROGRESS_BAR_FILL_BG);
        }
    }

    pub(crate) fn paint_zoo_checkbox(
        p: &Painter,
        rect: Rect,
        checked: bool,
        focused: bool,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let side = (CHECKBOX_SIZE_CSS * s).min(rect.width()).min(rect.height());
        let box_rect = Rect::from_center_size(rect.center(), vec2(side, side));
        let cr = scale_radius(CHECKBOX_RADIUS_CSS, s);
        p.rect_filled(box_rect, cr, CHECKBOX_BG);
        if focused {
            p.rect_stroke(
                box_rect.expand(1.5 * s),
                cr,
                Stroke::new((2.0 * s).max(1.0), SpPalette::FOCUS_BG),
                StrokeKind::Outside,
            );
        }
        if checked {
            let stroke = Stroke::new((2.0 * s).max(1.5), CHECKBOX_CHECK_INK);
            let pts = vec![
                pos2(box_rect.left() + side * 0.22, box_rect.top() + side * 0.52),
                pos2(box_rect.left() + side * 0.44, box_rect.top() + side * 0.74),
                pos2(box_rect.left() + side * 0.80, box_rect.top() + side * 0.28),
            ];
            p.add(Shape::line(pts, stroke));
        }
    }

    // -- 8. `/zoo/type` complete 13-tier typography ladder --

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ZooTypeStyle {
        #[cfg(test)]
        GiantHeading,
        HeadingEmphasis,
        #[cfg(test)]
        Heading,
        HeadingSmall,
        #[cfg(test)]
        Label,
        SubHeading,
        #[cfg(test)]
        BodyExtrabold,
        BodyEmphasis,
        Body,
        #[cfg(test)]
        BodyItalic,
        BodySmall,
        #[cfg(test)]
        MicroCaps,
        Caption,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) struct ZooTypeSpec {
        pub size_css: f32,
        pub weight: u16,
        pub line_height_css: f32,
        pub letter_spacing_css: f32,
        pub color: Color32,
        pub italics: bool,
        pub uppercase: bool,
    }

    impl ZooTypeStyle {
        #[cfg(test)]
        pub(crate) const ALL: [Self; 13] = [
            Self::GiantHeading,
            Self::HeadingEmphasis,
            Self::Heading,
            Self::HeadingSmall,
            Self::Label,
            Self::SubHeading,
            Self::BodyExtrabold,
            Self::BodyEmphasis,
            Self::Body,
            Self::BodyItalic,
            Self::BodySmall,
            Self::MicroCaps,
            Self::Caption,
        ];

        pub(crate) const fn spec(self) -> ZooTypeSpec {
            match self {
                #[cfg(test)]
                Self::GiantHeading => ZooTypeSpec {
                    size_css: 28.0,
                    weight: 700,
                    line_height_css: 34.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: false,
                },
                Self::HeadingEmphasis => ZooTypeSpec {
                    size_css: 22.0,
                    weight: 700,
                    line_height_css: 28.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: false,
                },
                #[cfg(test)]
                Self::Heading => ZooTypeSpec {
                    size_css: 22.0,
                    weight: 400,
                    line_height_css: 28.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: false,
                },
                Self::HeadingSmall => ZooTypeSpec {
                    size_css: 18.0,
                    weight: 400,
                    line_height_css: 22.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: false,
                },
                #[cfg(test)]
                Self::Label => ZooTypeSpec {
                    size_css: 16.0,
                    weight: 500,
                    line_height_css: 20.0,
                    letter_spacing_css: 1.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: true,
                },
                Self::SubHeading => ZooTypeSpec {
                    size_css: 12.0,
                    weight: 700,
                    line_height_css: 22.0,
                    letter_spacing_css: 0.5,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: true,
                },
                #[cfg(test)]
                Self::BodyExtrabold => ZooTypeSpec {
                    size_css: 16.0,
                    weight: 800,
                    line_height_css: 20.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: false,
                },
                Self::BodyEmphasis => ZooTypeSpec {
                    size_css: 16.0,
                    weight: 500,
                    line_height_css: 20.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: false,
                },
                Self::Body => ZooTypeSpec {
                    size_css: 16.0,
                    weight: 400,
                    line_height_css: 20.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::FIELD_LABEL,
                    italics: false,
                    uppercase: false,
                },
                #[cfg(test)]
                Self::BodyItalic => ZooTypeSpec {
                    size_css: 16.0,
                    weight: 400,
                    line_height_css: 20.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::GREYNEUTRAL_12,
                    italics: true,
                    uppercase: false,
                },
                Self::BodySmall => ZooTypeSpec {
                    size_css: 14.0,
                    weight: 400,
                    line_height_css: 20.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::HIGH_EMPHASIS,
                    italics: false,
                    uppercase: false,
                },
                #[cfg(test)]
                Self::MicroCaps => ZooTypeSpec {
                    size_css: 10.0,
                    weight: 700,
                    line_height_css: 10.0,
                    letter_spacing_css: 0.5,
                    color: SpPalette::FIELD_LABEL,
                    italics: false,
                    uppercase: true,
                },
                Self::Caption => ZooTypeSpec {
                    size_css: 12.0,
                    weight: 400,
                    line_height_css: 16.0,
                    letter_spacing_css: 0.0,
                    color: SpPalette::GREYNEUTRAL_12,
                    italics: false,
                    uppercase: false,
                },
            }
        }

        pub(crate) fn font_id(self, scale: f32) -> FontId {
            let s = primitives::sanitize_scale(scale);
            let spec = self.spec();
            let size = spec.size_css * s;
            match spec.weight {
                700.. => w::font_bold(size),
                600..=699 => w::font_semibold(size),
                500..=599 => w::font_medium(size),
                _ => w::font(size),
            }
        }

        pub(crate) fn layout_job(self, text: &str, max_width: f32, scale: f32) -> LayoutJob {
            let s = primitives::sanitize_scale(scale);
            let spec = self.spec();
            let content = if spec.uppercase {
                text.to_uppercase()
            } else {
                text.to_owned()
            };
            let mut job = LayoutJob::default();
            job.append(
                &content,
                0.0,
                TextFormat {
                    font_id: self.font_id(s),
                    extra_letter_spacing: spec.letter_spacing_css * s,
                    color: spec.color,
                    line_height: Some(spec.line_height_css * s),
                    italics: spec.italics,
                    ..Default::default()
                },
            );
            job.wrap.max_width = max_width.max(1.0);
            job.wrap.max_rows = 1;
            job.wrap.overflow_character = Some('…');
            job
        }
    }

    // -- 9. `/zoo/glyphs` 4-tier size ladder (dynamic controller family safe) --

    #[cfg(test)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ZooGlyphTier {
        Small,
        Medium,
        FooterMedium,
        Large,
        Knockout,
    }

    #[cfg(test)]
    impl ZooGlyphTier {
        /// Exact CSS diameters verified in `tb1d3.zoo.glyphs.png` (`23/31/51/31px @ 1.42x`)
        /// and footer (`25 CSS = 35.5px`).
        pub(crate) const fn size_css(self) -> f32 {
            match self {
                Self::Small => 16.0,
                Self::Medium | Self::Knockout => 22.0,
                Self::FooterMedium => 25.0,
                Self::Large => 36.0,
            }
        }
    }

    /// Paint a controller glyph at one of the 4 official `/zoo/glyphs` tiers while
    /// strictly preserving dynamic `GlyphFamily` switching (`SteamDeck`/`Xbox`/`PlayStation`/`Keyboard`).
    #[cfg(test)]
    pub(crate) fn paint_zoo_glyph_tier(
        p: &Painter,
        center: Pos2,
        glyph: SteamGlyph,
        family: GlyphFamily,
        tier: ZooGlyphTier,
        scale: f32,
    ) {
        if !center.x.is_finite() || !center.y.is_finite() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let h = tier.size_css() * s;
        // Preserve official `/zoo/glyphs` `width: auto` aspect ratio so wide
        // pills (`Steam`/`QuickAccess`/`Lb`/`Rb`/`Lt`/`Rt`/`Menu`/`View`/`KeyCap`)
        // expand horizontally while square face glyphs stay 1:1.
        let w = glyphs::measure_glyph(p, glyph, family, h, s).max(h);
        let rect = Rect::from_center_size(center, vec2(w, h));
        glyphs::paint_glyph(p, rect, glyph, family, GlyphStyle::FooterLight, s);
    }

    // -- 10. `/zoo/notifications`, Left-Rail/Pill Tabs & 5-Style SteamOS Focus --

    #[cfg(test)]
    pub(crate) const NOTIF_FULL_BTN_W_CSS: f32 = 1007.0;
    #[cfg(test)]
    pub(crate) const NOTIF_FULL_BTN_H_CSS: f32 = 40.0;
    #[cfg(test)]
    pub(crate) const NOTIF_FULL_BTN_GAP_Y_CSS: f32 = 20.0;
    #[cfg(test)]
    pub(crate) const NOTIF_GRID_COLS: usize = 5;
    #[cfg(test)]
    pub(crate) const NOTIF_GRID_BTN_W_CSS: f32 = 180.0;
    #[cfg(test)]
    pub(crate) const NOTIF_GRID_BTN_H_CSS: f32 = 40.0;
    #[cfg(test)]
    pub(crate) const NOTIF_GRID_GAP_CSS: f32 = 10.0;

    pub(crate) const RAIL_TAB_HEIGHT_CSS: f32 = 42.0;
    pub(crate) const RAIL_TAB_PAD_X_CSS: f32 = 31.0;
    pub(crate) const RAIL_TAB_BORDER_LEFT_CSS: f32 = 1.41;
    pub(crate) const RAIL_TAB_IDLE_INK: Color32 = SpPalette::GREYNEUTRAL_12;
    pub(crate) const RAIL_TAB_ACTIVE_INK: Color32 = SpPalette::HIGH_EMPHASIS;

    pub(crate) const PILL_TAB_HEIGHT_CSS: f32 = 34.0;
    pub(crate) const PILL_TAB_RADIUS_CSS: f32 = 64.0;
    pub(crate) const PILL_TAB_PAD_X_CSS: f32 = 16.0;
    #[cfg(target_os = "linux")]
    pub(crate) const PILL_TAB_GAP_CSS: f32 = 2.0;

    /// Verified 5-style semantic focus system from SteamOS Game Mode goldens.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ZooFocusStyle {
        /// Left rail tab: `border-left: 1.41 CSS #1a9fff` + `0.40` (focused) or `0.22` (active unfocused) blue fade.
        LeftRailTab { focused: bool },
        /// Settings/Zoo field card: `#383a41` lift (`r = 2 CSS`).
        FieldCard,
        /// Buttons & dropdown triggers: solid `#ffffff` + `0 4px 4px rgba(0,0,0,0.25)` (`r = 2 CSS`).
        #[cfg(test)]
        WhiteInversionButton,
        /// Context menu / dropdown option / OSK key: solid `#ffffff`, `r = 0px`.
        WhiteInversionMenuRow,
        /// Toggle track outer halo: `2 CSS #8a9199` around pill.
        #[cfg(test)]
        ToggleHalo,
        /// Left Main Menu strip: `r = 0`, `rgba(255,255,255,0.10)` focused / `0.20` active+focused + `#1a9fff` pill.
        #[cfg(test)]
        MainMenuBand { active_route: bool },
    }

    pub(crate) fn paint_zoo_focus_ring(
        p: &Painter,
        rect: Rect,
        style: ZooFocusStyle,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        match style {
            ZooFocusStyle::LeftRailTab { focused } => {
                let border_w = if focused {
                    (RAIL_TAB_BORDER_LEFT_CSS * s).min(rect.width())
                } else {
                    0.0
                };
                if border_w > 0.0 {
                    p.rect_filled(
                        Rect::from_min_size(rect.min, vec2(border_w, rect.height())),
                        CornerRadius::ZERO,
                        SpPalette::BLUE_8,
                    );
                }
                let grad_rect = Rect::from_min_max(pos2(rect.left() + border_w, rect.top()), rect.max);
                if grad_rect.is_positive() {
                    let start = if focused {
                        SpPalette::ACTIVE_TAB_BLUE_40
                    } else {
                        SpPalette::ACTIVE_TAB_BLUE_22
                    };
                    w::gradient(p, grad_rect, start, Color32::TRANSPARENT, true);
                }
            }
            ZooFocusStyle::FieldCard => {
                p.rect_filled(rect, scale_radius(CARD_RADIUS_CSS, s), CARD_FOCUSED_BG);
            }
            #[cfg(test)]
            ZooFocusStyle::WhiteInversionButton => {
                paint_button_focus_shadow(p, rect, s);
                p.rect_filled(rect, scale_radius(BUTTON_RADIUS_CSS, s), BUTTON_FOCUSED_BG);
            }
            ZooFocusStyle::WhiteInversionMenuRow => {
                p.rect_filled(rect, CornerRadius::ZERO, CONTEXT_MENU_FOCUSED_BG);
            }
            #[cfg(test)]
            ZooFocusStyle::ToggleHalo => {
                let halo_w = (TOGGLE_FOCUSED_HALO_CSS * s).max(1.0);
                p.rect_stroke(
                    rect.expand(halo_w * 0.5),
                    primitives::corner_radius((rect.height() + halo_w) * 0.5),
                    Stroke::new(halo_w, TOGGLE_FOCUSED_HALO_COLOR),
                    StrokeKind::Outside,
                );
            }
            #[cfg(test)]
            ZooFocusStyle::MainMenuBand { active_route } => {
                let fill = if active_route {
                    SpPalette::SURFACE_TRANSLUCENT_20
                } else {
                    TEXT_INPUT_IDLE_BG
                };
                p.rect_filled(rect, CornerRadius::ZERO, fill);
                if active_route {
                    let bar_w = (5.0 * s).min(rect.width());
                    let bar_h = (25.4 * s).min(rect.height());
                    let bar = Rect::from_min_size(
                        pos2(rect.left(), rect.center().y - bar_h * 0.5),
                        vec2(bar_w, bar_h),
                    );
                    p.rect_filled(bar, CornerRadius::ZERO, SpPalette::BLUE_8);
                }
            }
        }
    }

    pub(crate) fn paint_left_rail_tab(
        p: &Painter,
        rect: Rect,
        label: &str,
        active: bool,
        focused: bool,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        if active || focused {
            paint_zoo_focus_ring(p, rect, ZooFocusStyle::LeftRailTab { focused }, s);
        }
        let ink = if active || focused {
            RAIL_TAB_ACTIVE_INK
        } else {
            RAIL_TAB_IDLE_INK
        };
        let pad_x = RAIL_TAB_PAD_X_CSS * s;
        super::paint_line(
            &p.with_clip_rect(rect.intersect(p.clip_rect())),
            rect.left() + pad_x,
            rect.center().y,
            label,
            w::font(16.0 * s),
            ink,
            (rect.width() - pad_x * 2.0).max(1.0),
        );
    }

    pub(crate) fn paint_pill_tab(
        p: &Painter,
        rect: Rect,
        label: &str,
        active: bool,
        scale: f32,
    ) {
        if !primitives::rect_is_finite(rect) || !rect.is_positive() {
            return;
        }
        let s = primitives::sanitize_scale(scale);
        let cr = scale_radius(PILL_TAB_RADIUS_CSS, s);
        if active {
            p.rect_filled(rect, cr, SpPalette::SURFACE_TRANSLUCENT_15);
        }
        let ink = if active { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
        let pad_x = (PILL_TAB_PAD_X_CSS * s).min(rect.width() * 0.25);
        let max_w = (rect.width() - pad_x * 2.0).max(1.0);
        let mut job = ZooTypeStyle::SubHeading.layout_job(label, max_w, s);
        for sec in &mut job.sections {
            sec.format.color = ink;
        }
        let galley = p.layout_job(job);
        let pos = Align2::CENTER_CENTER
            .anchor_size(rect.center(), galley.size())
            .min;
        p.with_clip_rect(rect.intersect(p.clip_rect()))
            .galley(pos, galley, ink);
    }

    // -- 11. Production `D01` Centered Modal, `PagedSettingsDialog` Shell & Interactive `/zoo/*` Rows --

    /// Official `D01` `GamepadDialogOverlay` centered modal shell:
    /// `rgba(0, 0, 0, 0.85) + blur(3px)` backdrop (`paint_dialog_backdrop` in normal mode,
    /// `CONTEXT_MENU_SCRIM_ALPHA` in high contrast), `#0e141b` (`MODAL_DIALOG_BG`) surface,
    /// `2px #23262e` (`MODAL_DIALOG_BORDER_COLOR`) border, sharp `2px` radius, and
    /// outside-click dismissal hit strips.
    // MT36: mod 2053; 500ms cubic-bezier(.16,.86,.43,.99).
    // Only copy/transform this frame's card commands, never modal state or input.
    pub(crate) fn css_motion_progress(x: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
        if !x.is_finite() || x >= 1.0 { return 1.0; }
        if x <= 0.0 { return 0.0; }
        fn axis(t: f32, p1: f32, p2: f32) -> f32 {
            let s = 1.0 - t;
            3.0 * s * s * t * p1 + 3.0 * s * t * t * p2 + t * t * t
        }
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..16 {
            let mid = (lo + hi) * 0.5;
            if axis(mid,x1,x2) < x { lo = mid; } else { hi = mid; }
        }
        axis((lo + hi)*0.5,y1,y2)
    }

    pub(crate) fn motion_low_power() -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use crate::bigpicture::system::armada_power::{ArmadaPowerProfile,last_requested_profile};
            if last_requested_profile() == Some(ArmadaPowerProfile::Eco) { return true; }
        }
        static SOFTWARE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *SOFTWARE.get_or_init(|| std::env::var("LIBGL_ALWAYS_SOFTWARE").is_ok_and(|s|
            matches!(s.to_ascii_lowercase().as_str(),"1"|"true"|"yes"))
            || std::env::var("GALLIUM_DRIVER").is_ok_and(|s| matches!(s.as_str(),"llvmpipe"|"softpipe")))
    }

    pub(crate) fn native_shape_can_animate(shape: &Shape) -> bool {
        match shape {
            Shape::Callback(_) => false,
            Shape::Vec(items) => items.len() <= 64 && items.iter().all(native_shape_can_animate),
            Shape::Mesh(mesh) => !matches!(mesh.texture_id, egui::TextureId::User(_)),
            _ => true,
        }
    }

    pub(crate) fn fade_native_shape(shape: &mut Shape, alpha: f32) {
        if !native_shape_can_animate(shape) || alpha >= 1.0 { return; }
        if alpha <= 0.0 { *shape=Shape::Noop; return; }
        match shape {
            Shape::Vec(items) => { for item in items { fade_native_shape(item,alpha); } },
            Shape::Text(text) => text.opacity_factor *= alpha,
            _ => egui::epaint::shape_transform::adjust_colors(shape, move |color| {
                if *color != Color32::PLACEHOLDER { *color=color.gamma_multiply(alpha); }
            }),
        }
    }

    const D01_ENTRANCE_SECS: f64 = 0.5;

    #[derive(Clone, Copy)]
    struct EntranceVisit {
        identity: Id,
        frame: u64,
        open_since: f64,
        sampled_through: f64,
        settled: bool,
    }

    impl EntranceVisit {
        fn elapsed(self) -> f64 { self.sampled_through - self.open_since }

        fn continues(self, identity: Id, frame: u64) -> bool {
            self.identity == identity && frame >= self.frame && frame <= self.frame.saturating_add(1)
        }

        fn opacity(self) -> f32 {
            if self.settled {
                1.0
            } else {
                css_motion_progress((self.elapsed() / D01_ENTRANCE_SECS) as f32, 0.16, 0.86, 0.43, 0.99)
            }
        }
    }

    fn entrance_visit(previous: Option<EntranceVisit>, identity: Id, frame: u64, now: f64, enabled: bool)
        -> (EntranceVisit, f32)
    {
        let mut visit = previous.filter(|v| v.continues(identity, frame))
            .unwrap_or(EntranceVisit { identity, frame, open_since: now, sampled_through: now, settled: false });
        visit.frame = frame;
        // A regressed clock cannot rewind or extend the same entrance window.
        // Finish visually, keeping the independent completed-frame review gate.
        let regressed = now < visit.sampled_through;
        visit.sampled_through = visit.sampled_through.max(now);
        visit.settled |= !enabled || !now.is_finite() || regressed
            || visit.elapsed() >= D01_ENTRANCE_SECS;
        (visit, visit.opacity())
    }

    #[test]
    fn w114_d01_legacy_fallback_is_static_and_opt_in_waits_for_completed_entrance() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,200.0));
        let identity=Id::new("synthetic-entrance");
        let legacy=egui::Context::default();
        let mut legacy_textures=crate::test_textures::FrameTextures::default();
        let mut out=legacy.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(1.0),
            focused:true,..Default::default()},|ui| {
            let (shown,_,guard)=paint_d01_entrance(ui,screen,card,1.0,true,identity,true);
            assert_eq!(shown,card);
            assert!(guard.fade.is_none() && guard.presentation.is_none());
        });
        legacy_textures.finish(&mut out);

        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,false);
        let mut run=|now| {
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(now),
                focused:true,..Default::default()}, |ui| {
                let (shown,_,guard)=paint_d01_entrance_gated(ui,screen,card,1.0,true,identity,true,1.0);
                result=Some((shown,guard.confirmation_allowed(),guard.fade.is_some()));
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        let first=run(1.0);
        assert!(!first.1);
        if !motion_low_power() {
            assert!(first.0.top()>card.top() && first.2);
            assert!(!run(1.25).1);
            let settled=run(1.5);
            assert_eq!(settled.0,card);
            assert!(!settled.1 && !settled.2,"settled geometry must first be presented");
            assert!(run(1.516).1);
        } else {
            // Software/Eco test environments suppress the animation, but
            // the same completed-frame review gate remains in force.
            assert_eq!(first.0,card);
            assert!(!first.2);
            run(1.016);
            assert!(run(1.032).1);
        }
    }

    #[test]
    fn w114_d01_review_same_frame_gap_and_identity_changes_are_fail_closed() {
        let a=Id::new("synthetic-a");
        let b=Id::new("synthetic-b");
        let (mut first,ready)=entrance_review(None,a,10,true,false,false);
        assert!(!ready);
        // Only the completed-presentation observer is allowed to do this.
        first.presented_frame=Some(10);
        assert!(!entrance_review(Some(first),a,10,true,false,false).1);
        assert!(entrance_review(Some(first),a,11,true,false,false).1);
        assert!(!entrance_review(Some(first),a,12,true,false,false).1);
        assert!(!entrance_review(Some(first),b,11,true,false,false).1);
        assert!(!entrance_review(Some(first),a,11,false,false,false).1);
        let (mut pointer,ready)=entrance_review(None,a,20,true,true,false);
        assert!(!ready);
        pointer.presented_frame=Some(20);
        let (mut release,ready)=entrance_review(Some(pointer),a,21,true,false,true);
        assert!(!ready);
        release.presented_frame=Some(21);
        assert!(!entrance_review(Some(release),a,21,true,false,false).1);
        assert!(entrance_review(Some(release),a,22,true,false,false).1);
    }

    #[test]
    fn w113_d01_entrance_clock_has_exact_deadline_and_never_restarts_after_cover() {
        let key=Id::new("entrance-fixture");
        let (first,p)=entrance_visit(None,key,10,1.0,true);
        assert_eq!(p,0.0);
        let (middle,p)=entrance_visit(Some(first),key,11,1.25,true);
        assert!((p - 0.917647).abs() < 0.00005);
        let (regressed,p)=entrance_visit(Some(middle),key,12,1.03,true);
        assert!(regressed.settled);
        assert_eq!(p,1.0);
        assert_eq!(entrance_visit(Some(regressed),key,13,1.10,true).1,1.0);
        assert_eq!(entrance_visit(Some(middle),key,12,0.95,true).1,1.0);
        let (settled,p)=entrance_visit(Some(middle),key,12,1.5,true);
        assert_eq!(p,1.0);
        assert!(settled.settled);
        assert_eq!(entrance_visit(Some(settled),key,13,0.95,true).1,1.0);
        let (covered,p)=entrance_visit(Some(first),key,11,1.05,false);
        assert_eq!(p,1.0);
        assert_eq!(entrance_visit(Some(covered),key,12,1.10,true).1,1.0);
        assert_eq!(entrance_visit(Some(first),key,14,1.10,true).1,0.0);
        assert_eq!(entrance_visit(Some(first),Id::new("new-modal"),11,1.10,true).1,0.0);
        assert_eq!(entrance_visit(None,key,20,f64::NAN,true).1,1.0);
    }

    #[test]
    fn w42_d01_extent_reversal_and_exact_geometry_start_a_new_visit() {
        let id=Id::new("synthetic-same-type");
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,200.0));
        let a=d01_geometry_identity(id,screen,card,screen,1.0,1.0);
        for changed in [
            d01_geometry_identity(id,screen,card,screen,1.0,1.5),
            d01_geometry_identity(id,screen,card,screen,1.5,1.0),
            d01_geometry_identity(id,screen,card,screen.shrink(10.0),1.0,1.0),
            d01_geometry_identity(id,screen,card.translate(vec2(5.0,0.0)),screen,1.0,1.0),
        ] {
            assert_ne!(a,changed);
            let (visit,_)=entrance_visit(None,a,10,1.0,true);
            let (settled,p)=entrance_visit(Some(visit),a,11,1.5,true);
            assert_eq!(p,1.0);
            assert_eq!(entrance_visit(Some(settled),changed,12,1.516,true).1,0.0);
            let (mut review,_)=entrance_review(None,a,11,true,false,false);
            review.presented_frame=Some(11);
            assert!(!entrance_review(Some(review),changed,12,true,false,false).1);
        }
        let (open,_)=d01_extent(None,id,10,0.2);
        let (opening,_)=d01_extent(Some(open),id,11,0.75);
        assert!(!opening.closing);
        let (full,_)=d01_extent(Some(opening),id,12,1.0);
        let (closing,reopened)=d01_extent(Some(full),id,13,0.75);
        assert!(closing.closing && !reopened);
        let (still,reopened)=d01_extent(Some(closing),id,14,0.75);
        assert!(still.closing && !reopened);
        let (again,reopened)=d01_extent(Some(still),id,15,0.9);
        assert!(!again.closing && reopened);
        assert!(!d01_extent(Some(again),Id::new("different-target"),15,0.6).0.closing);
    }

    #[test]
    fn w52_scale_exit_d01_fades_outgoing_card_without_fading_next_layer() {
        // A sibling aperture needs its own veil; a nested one shares the
        // already-painted root veil. Both foreground ranges remain independent.
        for (scale, nested, has_glow) in [1.0, 1.15, 1.25, 1.42, 1.5]
            .into_iter().flat_map(|s| [false, true].into_iter()
                .flat_map(move |nested| [false, true].map(|glow| (s, nested, glow))))
        {
            let ctx = egui::Context::default();
            // The original dim-only path still runs; also exercise the real
            // callback transport without invoking it on any graphics device.
            let _owner = has_glow.then(|| super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true));
            let mut textures = crate::test_textures::FrameTextures::default();
            let animated = !motion_low_power();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 390.0));
            let card = Rect::from_center_size(screen.center(), vec2(310.0, 144.0));
            let next_screen = if nested {
                screen.shrink(8.0)
            } else {
                screen.translate(vec2(screen.width(), 0.0)).shrink(8.0)
            };
            let viewport = screen.union(next_screen);
            let next_card = Rect::from_center_size(next_screen.center(), vec2(220.0, 110.0));
            let next_mark = Rect::from_min_size(next_card.min + vec2(20.0, 27.0), vec2(15.0, 15.0));
            let ink = Color32::from_rgb(90, 160, 220);
            let next_ink = Color32::from_rgb(215, 160, 40);
            let mut sample = |time, extent: f32, cover: bool| {
                let mut foreground = Rect::NOTHING;
                let mut marker = Rect::NOTHING;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), time: Some(time), focused: true,
                    ..Default::default()
                }, |ui| {
                    let (shown, chrome, guard) = paint_d01_entrance_gated(
                        ui, screen, card, scale, true, Id::new("synthetic outgoing"), true, extent,
                    );
                    foreground = shown;
                    marker = Rect::from_min_size(shown.min + vec2(4.0, 6.0), vec2(12.0, 12.0));
                    ui.painter().rect_filled(marker, CornerRadius::ZERO, ink);
                    if extent <= 0.4 {
                        assert!(!guard.accepts_input() && !guard.confirmation_allowed());
                        assert!(!chrome.dismissed_outside);
                    }
                    if cover {
                        let (_, _, next) = paint_d01_entrance_gated(
                            ui, next_screen, next_card, scale, true, Id::new("synthetic next"), false, 1.0,
                        );
                        ui.painter().rect_filled(next_mark, CornerRadius::ZERO, next_ink);
                        assert!(!next.confirmation_allowed());
                        drop(next);
                    }
                    drop(guard);
                });
                textures.finish(&mut output);
                let fills = |rect| output.shapes.iter().filter_map(|entry| match &entry.shape {
                    Shape::Rect(shape) if shape.rect == rect && shape.stroke.width == 0.0 => Some(shape.fill),
                    _ => None,
                }).collect::<Vec<_>>();
                let expected_dim = (255.0 * super::super::modal_backdrop_paint::D01_DIM * extent).round() as u8;
                use super::super::modal_backdrop_paint::veil_evidence;
                let veils = veil_evidence::parts(&ctx, &output, |_, r, _|
                    r.corner_radius == CornerRadius::ZERO && r.blur_width == 0.0 && r.stroke.width == 0.0);
                let mut claims = vec![(screen, expected_dim)];
                if cover {
                    claims.push((next_screen, 217));
                    assert_eq!(fills(next_mark), vec![next_ink]);
                }
                veil_evidence::assert_coverage(&veils, viewport, &claims);
                let mut callbacks = Vec::new();
                for (i, entry) in output.shapes.iter().enumerate() {
                    if let Shape::Callback(cb) = &entry.shape {
                        assert!(cb.callback.is::<eframe::egui_glow::CallbackFn>());
                        assert_eq!(cb.rect, entry.clip_rect);
                        callbacks.push(cb.rect);
                        let mut later_ink = veils.iter().filter(|part| part.1.intersect(cb.rect).is_positive());
                        assert!(later_ink.clone().next().is_some() && later_ink.all(|part| i < part.0),
                            "a blur must sample before any overlapping dim, never through the previous veil");
                    }
                }
                let mut wanted_callbacks = Vec::new();
                if has_glow && extent > 0.0 { wanted_callbacks.push(screen); }
                if has_glow && cover && !nested { wanted_callbacks.push(next_screen); }
                assert_eq!(callbacks, wanted_callbacks);
                if cover && nested {
                    // The old owner keeps its scissor and slot. The settled
                    // child raises only its exact intersection, not the rim.
                    assert!(veils.iter().all(|part| part.2 == screen));
                    let strongest: Vec<_> = veils.iter().filter(|part| part.3 == 217).collect();
                    assert_eq!(strongest.len(), 1);
                    assert_eq!(strongest[0].1, next_screen);
                    let mark_index = output.shapes.iter().position(|entry| matches!(&entry.shape,
                        Shape::Rect(r) if r.rect == marker)).expect("outgoing foreground");
                    assert!(veils.iter().all(|part| part.0 < mark_index),
                        "raising strength must not move the old veil over the foreground");
                } else {
                    if extent > 0.0 {
                        assert_eq!(fills(screen), vec![Color32::from_black_alpha(expected_dim)]);
                    } else {
                        assert!(fills(screen).is_empty(), "zero extent leaves no veil");
                    }
                    if cover {
                        assert_eq!(fills(next_screen), vec![Color32::from_black_alpha(217)]);
                    }
                    assert!(veils.iter().all(|part| part.1 == part.2));
                }
                (foreground, fills(marker))
            };
            let _ = sample(2.0, 0.6, false);
            let entered = sample(2.125, 0.8, false);
            let alpha = if animated { css_motion_progress(0.25, 0.16, 0.86, 0.43, 0.99) } else { 1.0 };
            assert_eq!(entered.1, vec![ink.gamma_multiply(alpha)]);
            let alone = sample(2.14, 0.4, false);
            assert_eq!(alone.0, entered.0);
            assert_eq!(alone.1, vec![ink.gamma_multiply(alpha * 0.5)]);
            let half = sample(2.15, 0.4, true);
            assert_eq!(half.0, entered.0, "an early exit keeps the last entry pose");
            assert_eq!(half.1, vec![ink.gamma_multiply(alpha * 0.5)]);
            // Removing the settled child at unchanged host extent must also
            // remove its strength; a sticky inner D9 would darken the old child region.
            let uncovered = sample(2.16, 0.4, false);
            assert_eq!(uncovered.0, half.0);
            assert_eq!(uncovered.1, half.1);
            let quarter = sample(2.17, 0.2, false);
            assert_eq!(quarter.1, vec![ink.gamma_multiply(alpha * 0.25)]);
            assert!(sample(2.19, 0.0, false).1.is_empty(), "zero extent leaves no outgoing card");
        }
    }

    #[test]
    fn w52_egui_take_d01_retires_changed_geometry_during_exit() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 390.0));
        let card = Rect::from_center_size(screen.center(), vec2(310.0, 144.0));
        let moved = card.translate(vec2(8.0, 0.0));
        let identity = Id::new("synthetic d01 exit");
        let mut sample = |time, rect, extent| {
            let mut owned = false;
            let mut ready = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), focused: true, ..Default::default()
            }, |ui| {
                let (_, _, guard) =
                    paint_d01_entrance_gated(ui, screen, rect, 1.0, true, identity, true, extent);
                owned = guard.accepts_input();
                ready = guard.confirmation_allowed();
            });
            textures.finish(&mut out);
            (owned, ready, ctx.data(|data| data.count::<EntranceVisit>()))
        };

        assert_eq!(sample(1.0, card, 1.0), (true, false, 1));
        assert_eq!(sample(1.02, card, 0.75), (false, false, 1), "same card keeps its exit pose");
        assert_eq!(sample(1.04, moved, 0.5), (false, false, 0), "changed geometry drops the old clock");
        assert_eq!(sample(1.06, moved, 0.4), (false, false, 0), "missing clock stays absent");
        assert_eq!(sample(1.08, moved, 1.0), (true, false, 1), "reopen starts a fresh review");
        assert_eq!(sample(1.10, moved, 1.0), (true, true, 1));
    }

    #[test]
    fn w42_d01_only_last_active_modal_receives_completed_review() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,200.0));
        let a=Id::new("synthetic-a");
        let b=Id::new("synthetic-b");
        let mut sample=|time,replace| {
            let mut ready=false;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),
                focused:true,..Default::default()},|ui| {
                let (_,_,old)=paint_d01_entrance_gated(ui,screen,card,1.0,true,a,true,1.0);
                ready=old.confirmation_allowed();
                if replace {
                    let (_,_,new)=paint_d01_entrance_gated(ui,screen,card,1.0,true,b,true,1.0);
                    assert!(!new.confirmation_allowed());
                    drop(new);
                }
                // Delayed old guard must not receive or displace the newer
                // presentation's completed-frame stamp.
                drop(old);
            });
            textures.finish(&mut out);
            ready
        };
        assert!(!sample(1.0,true));
        assert!(!sample(1.016,false));
        assert!(sample(1.032,false));
    }

    #[test]
    fn w42_d01_old_fade_guard_cannot_touch_new_modal_range() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,540.0));
        let old_rect=Rect::from_min_size(pos2(10.0,10.0),vec2(25.0,25.0));
        let new_rect=Rect::from_min_size(pos2(45.0,45.0),vec2(35.0,35.0));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,
            ..Default::default()},|ui| {
            let end=begin_d01_shape_range(ui);
            let start=ctx.graphics_mut(|g|g.entry(ui.layer_id()).next_idx());
            ui.painter().rect_filled(old_rect,CornerRadius::ZERO,Color32::WHITE);
            let old=D01EntrancePaint{fade:Some((ctx.clone(),ui.layer_id(),start,end,0.0,
                ctx.viewport_id(),ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr())),
                presentation:None,confirm_ready:false,input_owned:false};
            let _new=begin_d01_shape_range(ui);
            ui.painter().rect_filled(new_rect,CornerRadius::ZERO,Color32::WHITE);
            drop(old);
        });
        textures.finish(&mut out);
        assert!(!out.shapes.iter().any(|entry|matches!(&entry.shape,Shape::Rect(r) if r.rect==old_rect)));
        assert!(out.shapes.iter().any(|entry|matches!(&entry.shape,Shape::Rect(r)
            if r.rect==new_rect && r.fill==Color32::WHITE)));
    }

    /// A settled frame is only reviewable after that frame has ended. In
    /// particular, multiple egui passes in one frame must not arm confirmation.
    #[derive(Clone, Copy)]
    struct EntranceReview {
        identity: Id,
        frame: u64,
        presented_frame: Option<u64>,
        pointer_blocked: bool,
        release_frame: Option<u64>,
    }

    fn entrance_review(previous: Option<EntranceReview>, identity: Id, frame: u64,
        presented: bool, pointer_down: bool, pointer_released: bool) -> (EntranceReview, bool)
    {
        let mut review = previous.filter(|p| p.identity == identity && frame >= p.frame
            && frame <= p.frame.saturating_add(1))
            .unwrap_or(EntranceReview { identity, frame, presented_frame: None,
                pointer_blocked: false, release_frame: None });
        review.frame = frame;
        if !presented {
            review.presented_frame = None;
        }
        // Only the end-pass observer may credit a completed, undiscarded
        // previous frame. Merely calling the painter cannot arm this gate.
        let previously_presented = frame.checked_sub(1).is_some_and(|previous|
            review.presented_frame == Some(previous));
        // A press begun during the blocked phase may release on a later
        // eligible frame. Drain that release (and every same-frame pass);
        // only a subsequent fresh click may confirm.
        if !previously_presented && pointer_down {
            review.pointer_blocked = true;
        }
        if !pointer_down && (review.pointer_blocked || (!previously_presented && pointer_released)) {
            review.pointer_blocked = false;
            review.release_frame = Some(frame);
        }
        let ready = presented && previously_presented && !review.pointer_blocked
            && review.release_frame != Some(frame);
        (review, ready)
    }

    // Separate the logical visit from the actual presentation mapping.
    // The centered card may change while its title/target stays identical.
    fn d01_geometry_identity(identity: Id, screen: Rect, card: Rect, clip: Rect,
        scale: f32, ppp: f32) -> Id
    {
        fn bits(r: Rect) -> [u32; 4] {
            [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()]
        }
        identity.with((bits(screen), bits(card), bits(clip), scale.to_bits(), ppp.to_bits()))
    }

    #[derive(Clone, Copy)]
    struct D01Extent {
        identity: Id,
        frame: u64,
        extent: f32,
        closing: bool,
        exit_origin: f32,
    }

    impl D01Extent {
        fn exit_weight(self) -> f32 {
            if self.exit_origin > 0.0 {
                (self.extent / self.exit_origin).clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
    }

    // A partial opening may accept Cancel. A partial *exit* is visual-only,
    // even when a legacy host continues to pass active=true. Reversal starts
    // a fresh visit instead of borrowing settled review/entrance progress.
    fn d01_extent(previous: Option<D01Extent>, identity: Id, frame: u64, extent: f32)
        -> (D01Extent, bool)
    {
        let previous=previous.filter(|v| v.identity==identity && frame>=v.frame
            && frame<=v.frame.saturating_add(1));
        let valid=extent.is_finite() && extent>0.0;
        let extent=if valid { extent.clamp(0.0,1.0) } else { 0.0 };
        let reopened=valid && previous.is_some_and(|p| p.closing && extent>p.extent);
        let closing=!valid || previous.is_some_and(|p| !reopened && (p.closing || extent<p.extent));
        let exit_origin = if closing {
            previous.map_or(0.0, |p| if p.closing { p.exit_origin } else { p.extent })
        } else {
            0.0
        };
        (D01Extent { identity, frame, extent, closing, exit_origin }, reopened)
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct D01Presentation {
        review_key: Id,
        identity: Id,
        viewport: egui::ViewportId,
        frame: u64,
        pass: u64,
    }

    fn presentation_queue_key() -> Id {
        Id::new("steam-d01-presentation-pending")
    }

    fn foreground_key(viewport: egui::ViewportId) -> Id {
        Id::new(("steam-d01-current-foreground",viewport))
    }

    // A paint range is bounded at the next D01 shell on the same layer,
    // even if the previous RAII guard is dropped after that shell. The old
    // card's fade never changes the new modal's backdrop or foreground ink.
    type ShapeEnd = std::sync::Arc<std::sync::atomic::AtomicUsize>;
    #[derive(Clone)]
    struct D01ShapeFence {
        frame: u64,
        pass: u64,
        end: ShapeEnd,
    }

    fn begin_d01_shape_range(ui: &Ui) -> ShapeEnd {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ctx=ui.ctx();
        let key=Id::new(("steam-d01-shape-fence",ctx.viewport_id(),ui.layer_id()));
        let frame=ctx.cumulative_frame_nr();
        let pass=ctx.cumulative_pass_nr();
        let start=ctx.graphics_mut(|g|g.entry(ui.layer_id()).next_idx().0);
        let end=std::sync::Arc::new(AtomicUsize::new(usize::MAX));
        ctx.data_mut(|d| {
            if let Some(previous)=d.get_temp::<D01ShapeFence>(key)
                && previous.frame==frame && previous.pass==pass
            {
                previous.end.fetch_min(start,Ordering::Relaxed);
            }
            d.insert_temp(key,D01ShapeFence{frame,pass,end:end.clone()});
        });
        end
    }

    fn install_presentation_observer(ctx: &egui::Context) {
        let installed = Id::new("steam-d01-presentation-observer-installed");
        if ctx.data(|d| d.get_temp::<bool>(installed)).unwrap_or(false) { return; }
        ctx.data_mut(|d| d.insert_temp(installed,true));
        ctx.on_end_pass("steam-d01-completed-presentation", std::sync::Arc::new(|ui| {
            let ctx=ui.ctx();
            let viewport=ctx.viewport_id();
            let frame=ctx.cumulative_frame_nr();
            let pass=ctx.cumulative_pass_nr();
            let discarded=ctx.will_discard();
            ctx.data_mut(|d| {
                let mut pending=d.remove_temp::<Vec<D01Presentation>>(presentation_queue_key())
                    .unwrap_or_default();
                pending.retain(|stamp| {
                    if stamp.viewport!=viewport { return true; }
                    if !discarded && stamp.frame==frame && stamp.pass==pass
                        && d.get_temp::<D01Presentation>(foreground_key(viewport))==Some(*stamp)
                        && let Some(mut review)=d.get_temp::<EntranceReview>(stamp.review_key)
                        && review.identity==stamp.identity && review.frame==frame
                    {
                        review.presented_frame=Some(frame);
                        d.insert_temp(stamp.review_key,review);
                    }
                    false
                });
                if !pending.is_empty() { d.insert_temp(presentation_queue_key(),pending); }
            });
        }));
    }

    // The guard dies in the caller's modal branch, after the actual card and
    // rows are painted. The underlying backdrop stays a single full D01 veil.
    pub(crate) struct D01EntrancePaint {
        fade: Option<(egui::Context,egui::LayerId,egui::layers::ShapeIdx,ShapeEnd,f32,egui::ViewportId,u64,u64)>,
        presentation: Option<(egui::Context,D01Presentation)>,
        confirm_ready: bool,
        input_owned: bool,
    }

    impl D01EntrancePaint {
        /// The caller must still run its button hit logic, consume discarded
        /// confirmation input, and check this before dispatching a positive
        /// action. Never delay/queue blocked input. Cancel is not gated here.
        pub(crate) fn confirmation_allowed(&self) -> bool { self.confirm_ready }
        pub(super) fn accepts_input(&self) -> bool { self.input_owned }
    }
    impl Drop for D01EntrancePaint {
        fn drop(&mut self) {
            if let Some((ctx,layer,start,range_end,alpha,viewport,frame,pass)) = self.fade.take()
                && ctx.viewport_id()==viewport && ctx.cumulative_frame_nr()==frame
                && ctx.cumulative_pass_nr()==pass
            {
                ctx.graphics_mut(|graphics| {
                    let list=graphics.entry(layer);
                    let end=list.next_idx().0.min(range_end.load(std::sync::atomic::Ordering::Relaxed));
                    for i in start.0..end {
                        list.mutate_shape(egui::layers::ShapeIdx(i),|entry| fade_native_shape(&mut entry.shape,alpha));
                    }
                });
            }
            if let Some((ctx,stamp))=self.presentation.take() {
                ctx.data_mut(|d| {
                    if d.get_temp::<D01Presentation>(foreground_key(stamp.viewport))!=Some(stamp) {
                        return;
                    }
                    let pending=d.get_temp_mut_or_default::<Vec<D01Presentation>>(presentation_queue_key());
                    pending.retain(|p| p.review_key!=stamp.review_key);
                    // Fail closed rather than retain an unbounded paint queue.
                    if pending.len()<16 { pending.push(stamp); }
                });
            }
        }
    }

    /// Compatibility entry for callers that have not yet wired their own
    /// affirmative-action gate. Do not make actionable controls invisible:
    /// show the complete static card until the caller explicitly opts in to
    /// the gated entrance and checks its confirmation_allowed result.
    #[track_caller]
    pub(crate) fn paint_d01_entrance(
        ui: &Ui, screen: Rect, card: Rect, scale: f32, active: bool, identity: Id, _allow_motion: bool,
    ) -> (Rect,primitives::SpModalChrome,D01EntrancePaint) {
        let (chrome,_)=paint_d01_shell_inner(ui,screen,screen,card,1.0,scale,active,Some(identity));
        // No fade, presentation observer or animation wake on an unadapted
        // caller: the only safe behavior is the fully visible baseline.
        (card,chrome,D01EntrancePaint{fade:None,presentation:None,confirm_ready:false,input_owned:active})
    }

    /// Animated entry with an explicit affirmative-action contract. Callers
    /// may also use the same presentation barrier with host-owned extent and
    /// static content (including reduced-motion and low-power modes).
    #[track_caller]
    pub(crate) fn paint_d01_entrance_gated(
        ui: &Ui, screen: Rect, card: Rect, scale: f32, active: bool, identity: Id,
        allow_motion: bool, backdrop_extent: f32,
    ) -> (Rect,primitives::SpModalChrome,D01EntrancePaint) {
        paint_d01_entrance_in(ui, screen, screen, card, scale, active, identity, allow_motion, backdrop_extent)
    }

    /// Preserve the host backdrop; only the card, its entrance motion and its
    /// outside hit strips use the real action aperture.
    #[track_caller]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_d01_entrance_in(
        ui: &Ui, screen: Rect, aperture: Rect, card: Rect, scale: f32, active: bool,
        identity: Id, allow_motion: bool, backdrop_extent: f32,
    ) -> (Rect,primitives::SpModalChrome,D01EntrancePaint) {
        let location=std::panic::Location::caller();
        let ctx=ui.ctx();
        let clock=Id::new(("d01-entrance", location.file(), location.line(), ctx.viewport_id(), ui.layer_id()));
        let frame=ctx.cumulative_frame_nr();
        let pass=ctx.cumulative_pass_nr();
        let viewport=ctx.viewport_id();
        let extent_key=clock.with("host-extent");
        let (extent,reopened)=ctx.data_mut(|d| {
            let next=d01_extent(d.get_temp(extent_key),identity,frame,backdrop_extent);
            d.insert_temp(extent_key,next.0);
            next
        });
        let identity=d01_geometry_identity(identity,screen,card,ui.clip_rect().intersect(aperture),scale,ctx.pixels_per_point());
        let input_owned=active && !extent.closing && ui.is_enabled() && ui.is_visible()
            && crate::bigpicture::handoff::focused(ctx);
        let presentable=input_owned && ui.is_rect_visible(card)
            && primitives::rect_is_finite(screen) && screen.is_positive()
            && primitives::rect_is_finite(card) && card.intersect(screen).intersect(ui.clip_rect()).is_positive()
            && ui.opacity()>=0.99;
        let enabled=allow_motion && presentable
            && !crate::bigpicture::paint::is_reduced_motion_ctx(ctx) && !super::contrast_buttons(ui)
            && !motion_low_power();
        let (now,pointer_down,pointer_released)=ctx.input(|i|
            (i.time,i.pointer.any_down(),i.pointer.any_released()));
        install_presentation_observer(ctx);
        let review_key=clock.with("confirmed-presentation");
        let stamp=D01Presentation{review_key,identity,viewport,frame,pass};
        let (visit, entry_alpha, confirm_ready, presented) = ctx.data_mut(|d| {
            // Never credit a covered old callsite merely because its guard
            // survived to end-pass. A true foreground replacement gets a fresh
            // local clock and review, even when its callsite painted last frame.
            let owner=d.get_temp::<D01Presentation>(foreground_key(viewport));
            let replaced=presentable && owner.is_some_and(|old|
                old.review_key!=review_key || old.identity!=identity);
            if presentable { d.insert_temp(foreground_key(viewport),stamp); }
            let reset=reopened || replaced;
            let previous = if reset { None } else { d.get_temp::<EntranceVisit>(clock) };
            let (visit, entry_alpha) = if extent.closing {
                // Keep the last pose for this exact presentation. The exit
                // cannot make a partly entered card jump to full opacity, or
                // show stale content from a different target/clip.
                let held = previous.filter(|v| v.continues(identity, frame)).map(|mut v| {
                    v.frame = frame;
                    v
                });
                (held, held.map_or(0.0, EntranceVisit::opacity))
            } else {
                let (visit, opacity) = entrance_visit(previous, identity, frame, now, enabled);
                (Some(visit), opacity)
            };
            if let Some(visit) = visit {
                d.insert_temp(clock, visit);
            } else {
                d.remove::<EntranceVisit>(clock);
            }
            let presented=presentable && visit.is_some_and(|v| v.settled) && backdrop_extent.is_finite()
                && backdrop_extent>=1.0 && now.is_finite();
            let (review,ready)=entrance_review(if reset { None } else { d.get_temp(review_key) },
                identity,frame,presented,pointer_down,pointer_released);
            d.insert_temp(review_key,review);
            (visit, entry_alpha, ready, presented)
        });
        // Translate the actual card so controls, pointer hit testing and focus
        // registration follow its visual position; do not re-run the modal.
        let dy=(50.0*primitives::sanitize_scale(scale)*(1.0-entry_alpha)).min((aperture.bottom()-card.bottom()).max(0.0));
        let card=card.translate(vec2(0.0,dy));
        let (chrome,card_start)=paint_d01_shell_inner(ui,screen,aperture,card,backdrop_extent,scale,input_owned,Some(identity));
        let has_card=card_start.is_some();
        // The host already drives the backdrop and schedules exit frames. Fade
        // only this frame's card range, never the veil, new layer or hit state.
        let alpha = if extent.closing {
            entry_alpha * extent.exit_weight()
        } else {
            if let Some(visit) = visit.filter(|v| !v.settled) {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                    (D01_ENTRANCE_SECS - visit.elapsed()).clamp(0.0, 1.0 / 60.0),
                ));
            }
            entry_alpha
        };
        let fade = if alpha < 1.0 {
            card_start.map(|(start,end)|(ctx.clone(),ui.layer_id(),start,end,alpha,viewport,frame,pass))
        } else { None };
        // The first completely presented frame must be followed by a frame
        // before arming. Bounded single wake, including the static fallback.
        if presented && !confirm_ready && !pointer_down && !pointer_released {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        let presentation=(presented && has_card).then(|| (ctx.clone(),stamp));
        (card,chrome,D01EntrancePaint{fade,presentation,confirm_ready,input_owned})
    }

    pub(crate) fn paint_d01_modal_shell(
        ui: &Ui,
        screen: Rect,
        card: Rect,
        extent: f32,
        scale: f32,
        active: bool,
    ) -> primitives::SpModalChrome {
        paint_d01_shell_inner(ui,screen,screen,card,extent,scale,active,None).0
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_d01_shell_inner(
        ui: &Ui, screen: Rect, aperture: Rect, card: Rect, extent: f32, scale: f32, active: bool, outside_identity: Option<Id>,
    ) -> (primitives::SpModalChrome,Option<(egui::layers::ShapeIdx,ShapeEnd)>) {
        if !primitives::rect_is_finite(screen) || !primitives::rect_is_finite(card) {
            return (primitives::SpModalChrome {
                content_rect: Rect::ZERO,
                dismissed_outside: false,
            },None);
        }
        let range_end=begin_d01_shape_range(ui);
        let s = primitives::sanitize_scale(scale);
        let e = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
        let p = ui.painter().with_clip_rect(screen);
        if contrast_buttons(ui) {
            let alpha = (f32::from(CONTEXT_MENU_SCRIM_ALPHA) * e).round().clamp(0.0, 255.0) as u8;
            if alpha > 0 {
                p.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(alpha));
            }
        } else {
            super::super::modal_backdrop_gl::paint_dialog_backdrop(&p, screen, s, e);
        }

        let inside = card.intersect(screen);
        let strips = [
            Rect::from_min_max(screen.min, pos2(screen.right(), inside.top())),
            Rect::from_min_max(pos2(screen.left(), inside.bottom()), screen.max),
            Rect::from_min_max(pos2(screen.left(), inside.top()), pos2(inside.left(), inside.bottom())),
            Rect::from_min_max(pos2(inside.right(), inside.top()), pos2(screen.right(), inside.bottom())),
        ];
        let mut dismissed_outside = false;
        if active {
            for (idx, strip) in strips.into_iter().enumerate() {
                let strip = strip.intersect(aperture);
                if strip.is_positive()
                    && ui
                        .interact(
                            strip,
                            outside_identity.map_or_else(|| Id::unique((
                                "zoo-d01-outside",
                                card.min.x.to_bits(),
                                card.min.y.to_bits(),
                                idx,
                            )), |id| Id::unique(("zoo-d01-outside-entry",id,idx))),
                            Sense::click(),
                        )
                        .clicked()
                {
                    dismissed_outside = true;
                }
            }
        }

        let p = p.with_clip_rect(aperture);
        let card_start = ui.ctx().graphics_mut(|g|g.entry(ui.layer_id()).next_idx());
        let cr = scale_radius(MODAL_DIALOG_RADIUS_CSS, s);
        let drop = Shadow {
            offset: [0, (6.0 * s).clamp(0.0, 127.0) as i8],
            blur: (24.0 * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(0, 0, 0, 150),
        };
        p.add(drop.as_shape(card, cr));
        p.rect_filled(card, cr, MODAL_DIALOG_BG);
        p.rect_stroke(
            card,
            cr,
            Stroke::new((MODAL_DIALOG_BORDER_CSS * s).max(1.0), MODAL_DIALOG_BORDER_COLOR),
            StrokeKind::Inside,
        );
        (primitives::SpModalChrome {
            content_rect: card,
            dismissed_outside,
        },Some((card_start,range_end)))
    }

    /// Paint a single line of text with one of the official `/zoo/type` styles.
    pub(crate) fn paint_zoo_line(
        p: &Painter,
        pos: Pos2,
        align: Align2,
        text: &str,
        style: ZooTypeStyle,
        max_width: f32,
        scale: f32,
    ) -> Rect {
        if text.is_empty() || !pos.x.is_finite() || !pos.y.is_finite() {
            return Rect::from_min_size(pos, vec2(0.0, 0.0));
        }
        let job = style.layout_job(text, max_width, scale);
        let color = style.spec().color;
        let galley = p.layout_job(job);
        let rect = align.anchor_size(pos, galley.size());
        p.galley(rect.min, galley, color);
        rect
    }

    /// SteamOS section / page heading replacing Aurora `heading()` under `SteamGameMode`.
    pub(crate) fn paint_zoo_section_heading(
        p: &Painter,
        left: f32,
        y: &mut f32,
        width: f32,
        text: &str,
        major: bool,
        scale: f32,
    ) {
        let s = primitives::sanitize_scale(scale);
        let style = if major {
            ZooTypeStyle::HeadingEmphasis
        } else {
            ZooTypeStyle::SubHeading
        };
        let rect = paint_zoo_line(p, pos2(left, *y), Align2::LEFT_TOP, text, style, width, s);
        *y = rect.bottom() + if major { 12.0 * s } else { 8.0 * s };
        if !major {
            p.line_segment(
                [pos2(left, *y - 4.0 * s), pos2(left + width, *y - 4.0 * s)],
                Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
            );
        }
    }

    /// Official `PagedSettingsDialog` two-column container (`#2b2d33` left rail + `#1a1c21` right pane).
    /// Returns the right content column bounds (horizontal padding applied) so subpages align
    /// cleanly inside the right pane without touching the left rail.
    pub(crate) fn paint_paged_subpage_chrome(
        p: &Painter,
        view: Rect,
        rail_title: &str,
        rail_tabs: &[(&str, bool, bool)],
        scale: f32,
    ) -> Rect {
        if !primitives::rect_is_finite(view) || !view.is_positive() {
            return view;
        }
        let s = primitives::sanitize_scale(scale);
        let rail_w = (RAIL_WIDTH_CSS * s).min(view.width() * 0.28).max(140.0 * s);
        let show_rail = view.width() >= 560.0 * s;
        if show_rail {
            let rail = Rect::from_min_max(view.min, pos2(view.left() + rail_w, view.bottom()));
            let pane = Rect::from_min_max(pos2(rail.right(), view.top()), view.max);
            p.rect_filled(rail, CornerRadius::ZERO, RAIL_BG);
            p.rect_filled(pane, CornerRadius::ZERO, PANE_BG);
            let mut ry = rail.top() + (PANE_PAD_TOP_CSS * 0.35) * s;
            let title_pad_x = RAIL_TAB_PAD_X_CSS * s;
            if !rail_title.is_empty() {
                let r = paint_zoo_line(
                    p,
                    pos2(rail.left() + title_pad_x, ry),
                    Align2::LEFT_TOP,
                    rail_title,
                    ZooTypeStyle::HeadingSmall,
                    (rail.width() - title_pad_x * 1.5).max(1.0),
                    s,
                );
                ry = r.bottom() + 18.0 * s;
            }
            let tab_h = (RAIL_TAB_HEIGHT_CSS * s).max(36.0);
            for &(label, active, focused) in rail_tabs {
                let tab_rect = Rect::from_min_size(pos2(rail.left(), ry), vec2(rail.width(), tab_h));
                paint_left_rail_tab(p, tab_rect, label, active, focused, s);
                ry += tab_h;
            }
            let pad_x = (PANE_PAD_X_CSS * s).min(pane.width() * 0.06);
            let inner_w = (pane.width() - 2.0 * pad_x).min(CARD_WIDTH_CSS * s).max(1.0);
            Rect::from_min_max(
                pos2(pane.left() + pad_x, pane.top()),
                pos2(pane.left() + pad_x + inner_w, pane.bottom()),
            )
        } else {
            p.rect_filled(view, CornerRadius::ZERO, PANE_BG);
            let pad_x = (CARD_PAD_CSS * s).min(view.width() * 0.06);
            Rect::from_min_max(
                pos2(view.left() + pad_x, view.top()),
                pos2((view.right() - pad_x).max(view.left() + pad_x + 1.0), view.bottom()),
            )
        }
    }

    /// Interactive `/zoo/buttons` focus button with sharp `2px` white-inversion focus
    /// (`#ffffff` bg + `#23262e` ink + drop shadow) and `focus.hide_ring()` — ZERO cyan ring.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn zoo_focus_button(
        ui: &Ui,
        focus: &mut Focus,
        id: Id,
        rect: Rect,
        clip: Rect,
        icon: Option<&str>,
        label: &str,
        idle_state: ZooButtonState,
        destructive: bool,
        enabled: bool,
        scale: f32,
    ) -> Hit {
        let s = primitives::sanitize_scale(scale);
        let hit_rect = super::modal_touch_rect(rect);
        let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
        if let Some(resp) = hit.response.take() {
            hit.response = Some(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
        }
        if hit.focused {
            focus.hide_ring();
        }
        let state = if !enabled {
            if hit.focused {
                ZooButtonState::MutedSecondary
            } else {
                ZooButtonState::Disabled
            }
        } else if hit.focused {
            if contrast_buttons(ui) {
                ZooButtonState::HighContrastFocused
            } else if destructive {
                ZooButtonState::DestructiveFocused
            } else {
                ZooButtonState::Focused
            }
        } else {
            idle_state
        };
        let p = ui.painter().with_clip_rect(clip);
        let text = match icon.filter(|i| !i.is_empty()) {
            Some(ic) if !label.is_empty() => format!("{ic}  {label}"),
            Some(ic) => ic.to_owned(),
            None => label.to_owned(),
        };
        paint_zoo_button(&p, rect, &text, state, s);
        if hit.focused && !enabled {
            p.rect_stroke(
                rect,
                scale_radius(BUTTON_RADIUS_CSS, s),
                Stroke::new((1.5 * s).max(1.0), SpPalette::FOCUS_BG),
                StrokeKind::Inside,
            );
        }
        hit
    }

    /// Interactive SteamOS `/zoo/*` flat row with sharp white-bg dark-ink (`#ffffff` / `#0e141b`)
    /// focus inversion and `focus.hide_ring()` — ZERO cyan glow ring.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn zoo_action_row(
        ui: &Ui,
        focus: &mut Focus,
        id: Id,
        rect: Rect,
        clip: Rect,
        icon: Option<&str>,
        label: &str,
        value: &str,
        selected: bool,
        danger: bool,
        scale: f32,
    ) -> Hit {
        let s = primitives::sanitize_scale(scale);
        let hit_rect = super::modal_touch_rect(rect);
        let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
        if let Some(resp) = hit.response.take() {
            hit.response = Some(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
        }
        if hit.focused {
            focus.hide_ring();
        }
        let p = ui.painter().with_clip_rect(clip);
        let strong = contrast_buttons(ui);
        if hit.focused {
            if danger && !strong {
                p.rect_filled(rect, CornerRadius::ZERO, SpPalette::DESTRUCTIVE_RED);
            } else {
                paint_zoo_focus_ring(&p, rect, ZooFocusStyle::WhiteInversionMenuRow, s);
            }
        } else {
            paint_field_card(&p, rect, false, s);
            if selected {
                let bar = Rect::from_min_size(rect.min, vec2((3.0 * s).max(2.0), rect.height()));
                p.rect_filled(bar, CornerRadius::ZERO, SpPalette::BLUE_8);
            }
        }
        p.line_segment(
            [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
            Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
        let (ink, sub_ink, icon_ink) = if hit.focused {
            if strong {
                (Color32::BLACK, Color32::BLACK, Color32::BLACK)
            } else if danger {
                (SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS)
            } else {
                (CONTEXT_MENU_FOCUSED_INK, SpPalette::GREYNEUTRAL_6, CONTEXT_MENU_FOCUSED_INK)
            }
        } else if danger {
            (SpPalette::DESTRUCTIVE_RED, SpPalette::GREYNEUTRAL_11, SpPalette::DESTRUCTIVE_RED)
        } else {
            (
                SpPalette::FIELD_LABEL,
                if selected { SpPalette::BLUE_8 } else { CONTEXT_MENU_IDLE_INK },
                if selected { SpPalette::BLUE_8 } else { SpPalette::GREYNEUTRAL_11 },
            )
        };
        let pad_x = CONTEXT_MENU_PAD_CSS * s;
        let cy = rect.center().y;
        let mut text_x = rect.left() + pad_x;
        if let Some(ic) = icon.filter(|i| !i.is_empty()) {
            p.text(pos2(text_x + 9.0 * s, cy), Align2::CENTER_CENTER, ic, w::font(16.0 * s), icon_ink);
            text_x += 28.0 * s;
        }
        let val_w = if value.is_empty() {
            0.0
        } else {
            let font = w::font(15.0 * s);
            let w_px = p
                .layout_no_wrap(value.to_owned(), font.clone(), sub_ink)
                .size()
                .x
                .min(((rect.width() - pad_x * 2.0) * 0.42).max(1.0));
            super::super::super::paint::line(
                &p,
                pos2(rect.right() - pad_x, cy),
                Align2::RIGHT_CENTER,
                value,
                font,
                sub_ink,
                w_px,
            );
            w_px + 12.0 * s
        };
        if !label.is_empty() {
            super::paint_line(
                &p,
                text_x,
                cy,
                label,
                if hit.focused || selected { w::font_medium(16.0 * s) } else { w::font(16.0 * s) },
                ink,
                (rect.right() - pad_x - val_w - text_x).max(1.0),
            );
        }
        hit
    }

    /// Interactive SteamOS `/zoo/toggles` field card row (`paint_field_card` + `paint_zoo_toggle`).
    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn zoo_toggle_row(
        ui: &Ui,
        focus: &mut Focus,
        id: Id,
        rect: Rect,
        clip: Rect,
        label: &str,
        value_hint: Option<&str>,
        on: bool,
        disabled: bool,
        scale: f32,
    ) -> Hit {
        let s = primitives::sanitize_scale(scale);
        let hit_rect = super::modal_touch_rect(rect);
        let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
        if let Some(resp) = hit.response.take() {
            hit.response = Some(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
        }
        if hit.focused {
            focus.hide_ring();
        }
        let p = ui.painter().with_clip_rect(clip);
        paint_field_card(&p, rect, hit.focused, s);
        p.line_segment(
            [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
            Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
        let pad_x = CARD_PAD_CSS * s;
        let toggle_w = TOGGLE_WIDTH_CSS * s;
        let toggle_h = TOGGLE_HEIGHT_CSS * s;
        let toggle_rect = Rect::from_min_size(
            pos2(rect.right() - pad_x - toggle_w, rect.center().y - toggle_h * 0.5),
            vec2(toggle_w, toggle_h),
        );
        let anim_t = if on { 1.0 } else { 0.0 };
        paint_zoo_toggle(&p, toggle_rect, ZooToggleState { on, focused: hit.focused, disabled }, anim_t, s);
        let mut right_edge = toggle_rect.left() - 12.0 * s;
        if let Some(hint) = value_hint.filter(|v| !v.is_empty()) {
            let font = w::font(14.5 * s);
            let hint_ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { CONTEXT_MENU_IDLE_INK };
            let hw = p.layout_no_wrap(hint.to_owned(), font.clone(), hint_ink).size().x.min(rect.width() * 0.35);
            super::super::super::paint::line(
                &p,
                pos2(right_edge, rect.center().y),
                Align2::RIGHT_CENTER,
                hint,
                font,
                hint_ink,
                hw.max(1.0),
            );
            right_edge -= hw + 12.0 * s;
        }
        let title_ink = if disabled {
            SpPalette::GREYNEUTRAL_10
        } else if hit.focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FIELD_LABEL
        };
        super::paint_line(
            &p,
            rect.left() + pad_x,
            rect.center().y,
            label,
            w::font(16.0 * s),
            title_ink,
            (right_edge - (rect.left() + pad_x)).max(1.0),
        );
        hit
    }

    /// Interactive SteamOS `/zoo/misc` checkbox row (`paint_field_card` + `paint_zoo_checkbox`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn zoo_checkbox_row(
        ui: &Ui,
        focus: &mut Focus,
        id: Id,
        rect: Rect,
        clip: Rect,
        label: &str,
        status: &str,
        checked: bool,
        scale: f32,
    ) -> Hit {
        let s = primitives::sanitize_scale(scale);
        let hit_rect = super::modal_touch_rect(rect);
        let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
        if let Some(resp) = hit.response.take() {
            hit.response = Some(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
        }
        if hit.focused {
            focus.hide_ring();
        }
        let p = ui.painter().with_clip_rect(clip);
        paint_field_card(&p, rect, hit.focused, s);
        if hit.focused {
            paint_zoo_focus_ring(&p, rect, ZooFocusStyle::FieldCard, s);
        }
        p.line_segment(
            [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
            Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
        let pad_x = CONTEXT_MENU_PAD_CSS * s;
        let cb_side = CHECKBOX_SIZE_CSS * s;
        let cb_rect = Rect::from_center_size(pos2(rect.left() + pad_x + cb_side * 0.5, rect.center().y), vec2(cb_side, cb_side));
        paint_zoo_checkbox(&p, cb_rect, checked, hit.focused, s);
        let text_x = cb_rect.right() + 14.0 * s;
        let mut right_edge = rect.right() - pad_x;
        if !status.is_empty() {
            let font = w::font(14.5 * s);
            let sub_ink = if checked { SpPalette::BLUE_8 } else { CONTEXT_MENU_IDLE_INK };
            let sw = p.layout_no_wrap(status.to_owned(), font.clone(), sub_ink).size().x.min(rect.width() * 0.35);
            super::super::super::paint::line(
                &p,
                pos2(right_edge, rect.center().y),
                Align2::RIGHT_CENTER,
                status,
                font,
                sub_ink,
                sw.max(1.0),
            );
            right_edge -= sw + 12.0 * s;
        }
        super::paint_line(
            &p,
            text_x,
            rect.center().y,
            label,
            if hit.focused { w::font_medium(16.0 * s) } else { w::font(16.0 * s) },
            if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL },
            (right_edge - text_x).max(1.0),
        );
        hit
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn modal_target_keeps_fractional_edges_on_each_full_axis() {
        let row = Rect::from_min_max(pos2(377.50153, 455.04), pos2(1123.4984, 520.36));
        assert_ne!(Rect::from_center_size(row.center(), row.size()), row);
        assert_eq!(super::modal_touch_rect(row), row);

        let thin = Rect::from_min_max(pos2(row.left(), 112.0), pos2(row.right(), 126.0));
        let narrow = Rect::from_min_max(pos2(12.0, row.top()), pos2(20.0, row.bottom()));
        assert_eq!(super::modal_touch_rect(thin),
            Rect::from_min_max(pos2(row.left(), 97.0), pos2(row.right(), 141.0)));
        assert_eq!(super::modal_touch_rect(narrow),
            Rect::from_min_max(pos2(-6.0, row.top()), pos2(38.0, row.bottom())));
        assert!(!thin.contains_rect(super::modal_touch_rect(thin)));
        assert!(!narrow.contains_rect(super::modal_touch_rect(narrow)));
    }

    fn draw_pin_modal(ui: &Ui, screen: Rect, s: f32, armed: bool, spec: &PinModalViewSpec<'_>)
        -> PinModalDrawEvents
    {
        super::draw_pin_modal(ui, screen, s, armed, spec,
            PinHostEntrance { opened_frame: 0, active: true, allow_motion: true, feedback_scroll: 0.0 }).0
    }

    #[test]
    fn w34_confirm_actions_stay_in_both_logical_viewports() {
        for height in [720.0_f32, 800.0] {
            let footer = confirm_footer(24.0, height - 24.0, 30.0, 72.0);
            assert_eq!(footer.max, height - 54.0);
            assert_eq!(footer.span(), 72.0);
            assert!(footer.min > 500.0);
        }
        let short = confirm_footer(10.0, 38.0, 30.0, 72.0);
        assert_eq!((short.min, short.span()), (10.0, 28.0));
    }

    #[test]
    fn compact_power_spends_outer_gaps_before_clipping_an_action() {
        let bounds = Rect::from_min_max(pos2(0., 60.), pos2(640., 240.));
        let mut list = FlatContextList::new(bounds, 1.5);
        // A 53-point title at 150% text with the normal caption padding.
        list.caption = 53. + 20. * 1.5;
        let height = list.body_height(6, 2);
        assert!(list.centered(bounds, height).height() < list.row_h);
        let original = list;
        list.reserve_power_row(bounds);
        let card = list.centered(bounds, height);
        assert!(bounds.contains_rect(card));
        assert!(card.height() >= original.row_h);
        assert!(card.top() - list.caption >= bounds.top());
        assert_eq!((list.row_h, list.caption, list.width),
            (original.row_h, original.caption, original.width));

        let roomy = Rect::from_min_max(bounds.min, pos2(640., 480.));
        let mut control = original;
        control.reserve_power_row(roomy);
        assert_eq!(control.centered(roomy, height), original.centered(roomy, height));
    }

    #[test]
    fn frozen_power_rows_anchor_only_at_the_real_scroll_limit() {
        for scale in [0.85, 1.0, 1.42, 1.5, 1.8, 1.9] {
            let screen = Rect::from_min_size(pos2(17.0, 11.0), vec2(660.0, 480.0));
            let list = FlatContextList::new(screen, scale);
            let total = (6, 2);
            let height = list.body_height(total.0, total.1);
            let view = list.centered(screen, height);
            let notes = 1_007.5;
            let limit = notes + height - view.height();
            for offset in [limit - 0.5, limit] {
                let edge = |n| list.row_edge(view.top() + (notes - offset),
                    (offset == limit).then_some(view.bottom()), total, (n, total.1));
                let row = Rect::from_min_max(pos2(view.left(), edge(5)), pos2(view.right(), edge(6)));
                assert_eq!(view.contains_rect(row), offset == limit);
                if offset == limit {
                    assert_eq!(row.bottom(), view.bottom());
                    assert_eq!(row.top(), view.bottom() - list.row_h);
                }
            }
        }
    }

    #[test]
    fn frozen_confirm_scroll_end_preserves_wrapped_tail_and_touch_gap() {
        for scale in [1.0, 1.5] {
            for presentation in [ConfirmPresentation::Standard, ConfirmPresentation::Uninstall] {
                for dock_top in [true, false] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(380.0, 440.0));
                    let h = 144.0 * scale;
                    let live = if dock_top {
                        Rect::from_min_max(pos2(0.0, screen.bottom() - h), screen.max)
                    } else { Rect::from_min_max(screen.min, pos2(screen.right(), h)) };
                    let keyboard = if dock_top {
                        Rect::from_min_max(screen.min, pos2(screen.right(), live.top()))
                    } else { Rect::from_min_max(pos2(0.0, live.bottom()), screen.max) };
                    let mut spec = restart_confirm_spec();
                    spec.title = "Long synthetic disclosure ".repeat(24);
                    let tail = "One visible line\nFinal visible line";
                    spec.body_lines = vec![tail.into()];
                    let mut focus = Focus::default();
                    let mut scroll = Scroller::default();
                    let mut footer = None;
                    for delta in [0.0, 20_000.0] {
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), focused: true, ..Default::default()
                        }, |ui| {
                            crate::bigpicture::osk::reserve_keyboard_rect(ui.ctx(), keyboard);
                            // The opener belongs to the old view. Reading to the
                            // end without a fresh A must never reactivate it.
                            focus.begin(ui, None, delta == 0.0);
                            let result = draw_confirm_modal_with_style(ui, &mut focus, &mut scroll,
                                screen, scale, 1.0, delta, true, &spec, presentation,
                                Some(Id::new("frozen-modal-bounds-tail")));
                            assert!(!result.confirm_activated && !result.cancel_activated);
                            assert!(!focus.take_press());
                            let back = ui.ctx().read_response(spec.cancel_id).unwrap();
                            let accept = ui.ctx().read_response(spec.confirm_id).unwrap();
                            assert_eq!(back.rect, back.interact_rect);
                            assert_eq!(accept.rect, accept.interact_rect);
                            let pair = (back.rect, accept.rect);
                            assert!(live.contains_rect(pair.0) && live.contains_rect(pair.1));
                            assert_eq!(*footer.get_or_insert(pair), pair);
                        });
                        textures.finish(&mut out);
                        if delta == 0.0 { continue; }
                        let (text, clip) = out.shapes.iter().find_map(|entry| match &entry.shape {
                            egui::Shape::Text(t) if t.galley.job.text == tail => Some((t, entry.clip_rect)),
                            _ => None,
                        }).expect("unabridged tail at the actual endpoint");
                        let (back, accept) = footer.unwrap();
                        assert!(live.contains_rect(clip) && clip.bottom() <= back.top().min(accept.top()));
                        assert!(!text.galley.elided && text.galley.rows.len() == 2);
                        assert!(text.pos.y >= clip.top());
                        assert!(text.pos.y + text.galley.size().y < clip.bottom());
                    }
                }
            }
        }
    }

    #[test]
    fn w52_power_auto_root_actual_row_uses_142_and_same_top_without_action() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let drawer=Rect::from_min_max(screen.min,pos2(1920.0,1021.0));
        let body=Rect::from_min_max(pos2(0.0,56.8),drawer.max);
        let model=PowerModalModel {
            in_game:false,power_supported:true,sleep_available:true,shutdown_available:true,
            restart_available:true,show_exit_big_picture:false,show_unavailable_client_lifecycle:false,
            desktop_switch_available:true,status_notes:Vec::new(),
        };
        let mut focus=Focus::default();
        let mut scroll=Scroller::default();
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            super::super::chrome::publish_root_launcher_geometry(ui.ctx(),screen,
                Some(ViewScalePreference::Auto{restore:1.3}),1.38);
            let root=launcher_power_root_geometry(ui,drawer,body,true,true).unwrap();
            assert!((root.scale-1.42).abs()<0.001 && (root.header_h-56.8).abs()<0.01);
            assert!(launcher_power_root_geometry(ui,drawer,body,false,true).is_none());
            assert!(launcher_power_root_geometry(ui,drawer,body,true,false).is_none());
            focus.current=Some(power_row_id(PowerAction::Sleep));
            focus.begin(ui,None,false);
            assert_eq!(draw_power_modal_for_client_root(ui,&mut focus,&mut scroll,drawer,
                1.15,1.38,1.0,0.0,true,&model,[false;2],Some(root)),(None,false));
            let row=ui.ctx().read_response(power_row_id(PowerAction::Sleep)).expect("native sleep").interact_rect;
            assert!((row.width()-397.6).abs()<0.5 && (row.height()-68.16).abs()<0.5);
            assert!(row.top()>=body.top() && !row.contains(row.right_center()+vec2(1.0,0.0)));
        });
        textures.finish(&mut out);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert!(launcher_power_root_geometry(ui,drawer,body,true,true).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn power_shell_tracks_picture_scale_without_changing_actions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true, shutdown_available: true,
            restart_available: true, show_exit_big_picture: false, show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let rows = build_power_modal_rows(&model);
        assert_eq!(rows.len(), 6);
        let disabled_restart = menu_id("restart-steam");
        assert!(rows.iter().all(|r| r.id != disabled_restart));
        assert_eq!(launcher_power_picture_scale(1.8, false), Some(1.8));
        assert_eq!(launcher_power_picture_scale(1.8, true), None);
        assert_eq!(launcher_power_picture_scale(1.9, false), Some(1.9));
        let mut draw = |scale, press| {
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut outcome = (None, false);
            let mut sleep = Rect::NOTHING;
            let mut cancel = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(power_row_id(PowerAction::Sleep));
                focus.begin(ui, None, press);
                outcome = draw_power_modal(
                    ui, &mut focus, &mut scroll, screen, scale, scale, 1.0, 0.0, true, &model,
                );
                sleep = ui.ctx().read_response(power_row_id(PowerAction::Sleep)).unwrap().interact_rect;
                assert!(ui.ctx().read_response(disabled_restart).is_none());
                cancel = ui.ctx().read_response(menu_id("power-cancel")).is_some();
            });
            textures.finish(&mut out);
            let pane = out.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6 && r.rect.height() > 400.0 => Some(r.rect),
                _ => None,
            }).expect("actual shell");
            (pane, sleep, outcome, cancel)
        };
        let (old, old_row, idle, old_cancel) = draw(1.8, false);
        let (native, native_row, selected, native_cancel) = draw(1.9, true);
        assert!((old.width() - 280.0 * 1.8).abs() < 0.01);
        assert!((native.width() - 280.0 * 1.9).abs() < 0.01);
        assert!((old_row.height() - 86.4).abs() < 0.01);
        assert!((native_row.height() - 91.2).abs() < 0.01);
        assert!(old_cancel && native_cancel);
        assert_eq!(idle, (None, false));
        assert_eq!(selected, (Some(PowerModalItemAction::ConfirmSystem(PowerAction::Sleep)), false));
    }


    use super::*;

    fn screen() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))
    }

    fn flatten<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
        if let egui::Shape::Vec(children) = shape {
            for child in children {
                flatten(child, out);
            }
        } else {
            out.push(shape);
        }
    }

    fn flat_shapes(out: &egui::FullOutput) -> Vec<&egui::Shape> {
        let mut flat = Vec::new();
        for clipped in &out.shapes {
            flatten(&clipped.shape, &mut flat);
        }
        flat
    }

    fn assert_finite(shapes: &[&egui::Shape]) {
        for shape in shapes {
            match shape {
                egui::Shape::Rect(r) => assert!(primitives::rect_is_finite(r.rect)),
                egui::Shape::Circle(c) => {
                    assert!(c.center.x.is_finite() && c.center.y.is_finite() && c.radius >= 0.0)
                }
                egui::Shape::Text(t) => assert!(t.pos.x.is_finite() && t.pos.y.is_finite()),
                _ => {}
            }
        }
    }

    #[test]
    fn w02_power_unavailable_desktop_is_not_registered_or_activated() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = screen();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let model = PowerModalModel {
            in_game: false, power_supported: false, sleep_available: false,
            shutdown_available: false, restart_available: false,
            show_exit_big_picture: false, show_unavailable_client_lifecycle: false, desktop_switch_available: false,
            status_notes: vec![t!("No trusted desktop handoff is available.").to_owned()],
        };
        let blocked = build_power_modal_rows(&model);
        let desktop = blocked.iter().find(|r| r.id == menu_id("leave")).unwrap();
        assert!(!desktop.enabled);
        assert_eq!(desktop.trailing_value, Some(t!("Unavailable")));
        let available = PowerModalModel { desktop_switch_available: true, ..model.clone() };
        let mut center = Pos2::ZERO;
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(menu_id("leave"));
            focus.begin(ui, None, false);
            assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 1.0, 0.0, true, &available), (None, false));
            center = ui.ctx().read_response(menu_id("leave")).unwrap().rect.center();
        });
        textures.finish(&mut frame);
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(menu_id("leave"));
            focus.begin(ui, None, true);
            assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 1.0, 0.0, true, &available),
                (Some(PowerModalItemAction::SwitchToDesktop), false));
        });
        textures.finish(&mut frame);
        // Capability disappears: stale A must not activate a replacement row.
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(menu_id("leave"));
            focus.begin(ui, None, true);
            assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 1.0, 0.0, true, &model), (None, false));
            assert!(!focus.exists(menu_id("leave")));
            assert_eq!(focus.current, Some(menu_id("power-cancel")));
        });
        textures.finish(&mut frame);
        for pressed in [true, false] {
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                events: vec![egui::Event::PointerMoved(center), egui::Event::PointerButton {
                    pos: center, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }], ..Default::default() }, |ui| {
                    focus.begin(ui, None, false);
                    assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 1.0, 0.0, true, &model), (None, false));
                    assert!(!focus.exists(menu_id("leave")));
            });
            textures.finish(&mut frame);
        }
    }

    #[test]
    fn s07_10_power_lists_only_implemented_commands_and_defaults_to_sleep() {
        use PowerModalItemAction::*;
        let model = PowerModalModel {
            in_game: false,
            power_supported: true,
            sleep_available: true,
            shutdown_available: true,
            restart_available: true,
            show_exit_big_picture: false, show_unavailable_client_lifecycle: false,
            desktop_switch_available: true, status_notes: Vec::new(),
        };
        let rows = build_power_modal_rows(&model);
        assert_eq!(rows.iter().map(|row| row.action).collect::<Vec<_>>(), [
            ConfirmSystem(PowerAction::Sleep),
            ConfirmSystem(PowerAction::ShutDown),
            ConfirmSystem(PowerAction::Restart),
            ChangeAccount, SwitchToDesktop, Back,
        ]);
        assert!(rows[2].divider_after && rows[4].divider_after);
        let desktop = PowerModalModel { show_exit_big_picture: true, show_unavailable_client_lifecycle: false, ..model.clone() };
        assert_eq!(build_power_modal_rows(&desktop).iter().map(|row| row.action).collect::<Vec<_>>(), [
            ConfirmSystem(PowerAction::Sleep), ConfirmSystem(PowerAction::ShutDown),
            ConfirmSystem(PowerAction::Restart), ChangeAccount, ExitBigPicture,
            SwitchToDesktop, Back,
        ]);
        let in_game = PowerModalModel { in_game: true, ..desktop };
        assert_eq!(build_power_modal_rows(&in_game).iter().map(|row| row.action).collect::<Vec<_>>(), [ReturnToGame]);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let screen = screen();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let result = draw_power_modal(ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 1.0, 0.0, true, &model);
            assert_eq!(focus.current, Some(power_row_id(PowerAction::Sleep)));
            assert!(!focus.exists(menu_id("restart-steam")));
            assert_eq!(result, (None, false));
        });
        textures.finish(&mut out);
        assert_finite(&flat_shapes(&out));
        assert!(!flat_shapes(&out).iter().any(|shape| matches!(shape, egui::Shape::Text(text)
            if text.galley.text() == t!("Restart Steam"))));
    }

    #[test]
    fn ui_w07_native_managed_client_rows_are_separate_and_unavailable() {
        use PowerModalItemAction::*;
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true, show_exit_big_picture: false,
            show_unavailable_client_lifecycle: true, desktop_switch_available: true,
            status_notes: Vec::new(),
        };
        let rows = build_power_modal_rows(&model);
        assert_eq!(rows.iter().map(|row| row.action).collect::<Vec<_>>(), [
            ConfirmSystem(PowerAction::Sleep), ConfirmSystem(PowerAction::ShutDown),
            ConfirmSystem(PowerAction::Restart), ChangeAccount, QuitClient, RestartClient,
            SwitchToDesktop, Back,
        ]);
        assert_eq!(rows.iter().enumerate().filter_map(|(i, row)| row.divider_after.then_some(i))
            .collect::<Vec<_>>(), [2, 5, 6]);
        assert_ne!(rows[2].id, rows[5].id);
        assert!(rows[2].enabled && rows[6].enabled);
        for (index, key) in [(4, "quit-client"), (5, "restart-steam")] {
            assert_eq!(rows[index].id, menu_id(key));
            assert!(!rows[index].enabled);
            assert_eq!(rows[index].trailing_value, Some(t!("Unavailable")));
        }
        let hidden = PowerModalModel { in_game: true, ..model.clone() };
        assert_eq!(build_power_modal_rows(&hidden).iter().map(|row| row.action).collect::<Vec<_>>(),
            [ReturnToGame]);

        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1021.0));
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll,
                    viewport, scale, scale, 1.0, 0.0, true, &model), (None, false));
                assert_eq!(focus.current, Some(power_row_id(PowerAction::Sleep)));
                assert!(!focus.exists(menu_id("quit-client")));
                assert!(!focus.exists(menu_id("restart-steam")));
                let sleep = ui.ctx().read_response(power_row_id(PowerAction::Sleep)).unwrap().rect;
                let signout = ui.ctx().read_response(menu_id("signout")).unwrap().rect;
                let desktop = ui.ctx().read_response(menu_id("leave")).unwrap().rect;
                let cancel = ui.ctx().read_response(menu_id("power-cancel")).unwrap().rect;
                assert!((sleep.width() - 280.0 * scale).abs() < 0.01);
                assert!((desktop.top() - signout.bottom() - 98.0 * scale).abs() < 0.01);
                assert!((cancel.top() - desktop.bottom() - 2.0 * scale).abs() < 0.01);
                assert!(viewport.contains_rect(cancel));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w15_power_flat_launcher_paints_real_groups_and_keeps_safe_default() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1003.0));
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true,
            show_exit_big_picture: true, show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, viewport, 1.9, 1.9, 1.0, 0.0, true, &model), (None, false));
            assert_eq!(focus.current, Some(power_row_id(PowerAction::Sleep)));
            assert!(!focus.exists(menu_id("restart-steam")));
            let initial = ui.ctx().read_response(power_row_id(PowerAction::Sleep)).unwrap().rect;
            assert!((initial.width() - 280.0 * 1.9).abs() < 1e-3);
            assert!((initial.height() - 91.2).abs() < 1e-3);
            let restart = ui.ctx().read_response(power_row_id(PowerAction::Restart)).unwrap().rect;
            let change = ui.ctx().read_response(menu_id("signout")).unwrap().rect;
            assert!((change.top() - restart.bottom() - 3.8).abs() < 1e-3);
        });
        textures.finish(&mut out);
        assert_eq!(flat_shapes(&out).iter().filter(|shape| matches!(shape, egui::Shape::Rect(rect)
            if rect.fill == Color32::BLACK && (rect.rect.width() - 280.0 * 1.9).abs() < 1e-3
                && (rect.rect.height() - 3.8).abs() < 1e-3)).count(), 2);
    }

    #[test]
    fn d01_launcher_power_keeps_card_geometry_and_dims_full_viewport() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1020.0));
        let page_scale = 1.5;
        let picture_scale = 1.8;
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true,
            show_exit_big_picture: false, show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, viewport, page_scale, picture_scale, 1.0, 0.0, true, &model), (None, false));
            assert_eq!(focus.current, Some(power_row_id(PowerAction::Sleep)));
            assert!(!focus.exists(menu_id("exit-big-picture")));
            assert!(!focus.exists(menu_id("restart-steam")));
            let row = ui.ctx().read_response(power_row_id(PowerAction::Sleep)).unwrap().rect;
            assert!((row.width() - 280.0 * 1.8).abs() < 1e-3);
            assert!((row.center().x - viewport.center().x).abs() < 0.5);
            assert!((row.height() - 86.4).abs() < 1e-3);
        });
        textures.finish(&mut out);
        assert!(flat_shapes(&out).iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.fill == Color32::from_black_alpha(217) && r.rect == viewport)));
        assert!(!flat_shapes(&out).iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.fill == Color32::from_black_alpha(188))));
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, viewport, page_scale, picture_scale, 1.0, 0.0, true, &model), (None, false));
        });
        textures.finish(&mut out);
        assert!(flat_shapes(&out).iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.fill == Color32::from_black_alpha(188) && r.rect.top() == 60.0 && r.rect.bottom() == viewport.bottom())));
    }

    #[test]
    fn m33a_power_d01_extends_beneath_root_footer_without_expanding_card_or_hits() {
        use egui::{Event, Modifiers, PointerButton};
        let d01 = Color32::from_black_alpha(217);
        let contrast = Color32::from_black_alpha(188);
        let footer_ink = Color32::from_black_alpha(128);

        for size in [vec2(1353.5, 761.5), vec2(761.5, 1353.5)] {
            let root = Rect::from_min_size(Pos2::ZERO, size);
            let drawer = Rect::from_min_max(root.min, pos2(root.right(), root.bottom() - 42.0));
            let footer = Rect::from_min_max(pos2(root.left(), drawer.bottom()), root.max);
            for s in [1.0, 1.42, 1.5] {
                // The official screenshot has more lifecycle rows; use the
                // actual smaller supported model so every row fits all scales.
                for (high_contrast, in_game, crop, nested) in [
                    (false, false, false, false),
                    (true, false, false, false),
                    (false, true, false, false),
                    (false, false, true, false),
                    (false, false, false, true),
                ] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    ctx.data_mut(|d| d.insert_temp(
                        Id::unique("aurora_decky_live_high_contrast"), high_contrast,
                    ));
                    let screen = if nested {
                        Rect::from_min_max(drawer.min + vec2(12.0, 12.0), drawer.max - vec2(12.0, 0.0))
                    } else {
                        drawer
                    };
                    let model = PowerModalModel {
                        in_game, power_supported: true, sleep_available: true, shutdown_available: true,
                        restart_available: true, show_exit_big_picture: false,
                        show_unavailable_client_lifecycle: false,
                        desktop_switch_available: true, status_notes: Vec::new(),
                    };
                    let mut focus = Focus::default();
                    let mut scroll = Scroller::default();
                    let cancel = if in_game { menu_id("leave") } else { menu_id("power-cancel") };
                    focus.current = Some(cancel);
                    let full_material = !high_contrast && !in_game && !crop && !nested;
                    let footer_point = footer.center();
                    let button = |pressed| Event::PointerButton {
                        pos: footer_point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                    };
                    let mut old_rows: Option<(Rect, Option<Rect>)> = None;

                    // Include actual footer down/up, not just static geometry.
                    for events in [
                        vec![],
                        vec![Event::PointerMoved(footer_point), button(true)],
                        vec![button(false)],
                    ] {
                        let mut action = None;
                        let mut observed = None;
                        let mut strips = Vec::new();
                        let mut live_root = Rect::NOTHING;
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(root), events, focused: true, ..Default::default()
                        }, |ui| {
                            super::super::settings_paint::publish_native_text_scale(ui.ctx(), 100);
                            live_root = ui.ctx().content_rect();
                            if crop { ui.set_clip_rect(drawer); }
                            focus.begin(ui, None, false);
                            action = Some(draw_power_modal(
                                ui, &mut focus, &mut scroll, screen, s, s,
                                1.0, 0.0, true, &model,
                            ));
                            observed = ui.ctx().read_response(cancel).map(|last| (
                                last.interact_rect,
                                ui.ctx().read_response(power_row_id(PowerAction::Sleep))
                                    .map(|first| first.interact_rect),
                            ));
                            if !in_game {
                                strips = (0usize..4).filter_map(|i| ui.ctx().read_response(
                                    Id::unique(("steam-flat-context-outside", i)),
                                ).map(|r| r.interact_rect)).collect();
                            }
                            if !crop {
                                // A later transparent footer is composited over
                                // the real modal shapes without enrolling new hits.
                                ui.painter().rect_filled(footer, CornerRadius::ZERO, footer_ink);
                            }
                        });
                        textures.finish(&mut out);
                        assert_eq!(live_root, root);
                        assert_eq!(action, Some((None, false)), "footer cannot dismiss or activate Power");
                        assert_eq!(focus.current, Some(cancel));
                        let (last, first) = observed.expect("live complete safe row");
                        assert!(screen.contains_rect(last));
                        assert_eq!(*old_rows.get_or_insert((last, first)), (last, first));
                        assert_eq!((scroll.pos, scroll.target), (0.0, 0.0),
                            "fitting Power rows must not scroll during footer contact: {size:?}, {s}");
                        if let Some(first) = first {
                            assert!(screen.contains_rect(first));
                            assert!((first.center().x - screen.center().x).abs() < 0.01);
                            assert!(strips.len() == 4 && strips.iter().all(|r| screen.contains_rect(*r)));
                            let header_h = super::super::chrome::header_height(screen, s);
                            let flat = Rect::from_min_max(
                                pos2(screen.left(), screen.top() + header_h), screen.max,
                            );
                            let list = FlatContextList::new(flat, s);
                            let specs = build_power_modal_rows(&model);
                            let groups = specs.iter().take(specs.len()-1).filter(|row| row.divider_after).count();
                            let card = list.centered(flat, list.body_height(specs.len(), groups));
                            assert!((first.top() - card.top()).abs() < 0.5);
                            assert!((first.width() - card.width()).abs() < 0.5);
                            assert!((last.bottom() - card.bottom()).abs() < 0.5);
                        } else {
                            assert!(in_game, "launcher Sleep row cannot disappear");
                            assert!(strips.is_empty());
                        }

                        let veils: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, e)| match &e.shape {
                            egui::Shape::Rect(r) if r.fill == d01 => Some((i, r.rect, e.clip_rect)),
                            _ => None,
                        }).collect();
                        if high_contrast || in_game {
                            assert!(veils.is_empty(), "legacy contrast or in-game paths do not use D01");
                            let ink = if high_contrast { contrast } else { SpPalette::MODAL_SCRIM_40 };
                            let draws: Vec<_> = out.shapes.iter().filter_map(|e| match &e.shape {
                                egui::Shape::Rect(r) if r.fill == ink => Some(r.rect.intersect(e.clip_rect)),
                                _ => None,
                            }).collect();
                            assert_eq!(draws.len(), 1);
                            assert!(screen.contains_rect(draws[0]) && !footer.intersect(draws[0]).is_positive());
                        } else {
                            let expected = if full_material { root } else { screen };
                            assert_eq!(veils.len(), 1, "one D01 material, never a second dim pass");
                            let (at, rect, clip) = veils[0];
                            assert_eq!(rect, expected);
                            assert!(clip.contains_rect(expected), "material must be painted, not merely sized");
                            if full_material {
                                assert!(rect.contains_rect(footer));
                                assert!(out.shapes.iter().enumerate().any(|(i,e)| i > at && matches!(&e.shape,
                                    egui::Shape::Rect(r) if r.rect == footer && r.fill == footer_ink
                                )), "D01 remains beneath the later footer");
                            } else {
                                assert!(!rect.intersect(footer).is_positive());
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w16_in_game_power_ignores_launcher_scale_and_keeps_only_return() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1020.0));
        let model = PowerModalModel {
            in_game: true, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true,
            show_exit_big_picture: true, show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, viewport, 1.0, 1.8, 1.0, 0.0, true, &model), (None, false));
            assert_eq!(focus.current, Some(menu_id("leave")));
            assert!(!focus.exists(menu_id("power-cancel")));
            assert!(!focus.exists(power_row_id(PowerAction::Sleep)));
            assert_eq!(ui.ctx().read_response(menu_id("leave")).unwrap().rect.width(), CONFIRM_CARD_WIDTH);
        });
        textures.finish(&mut out);
        assert_finite(&flat_shapes(&out));
    }

    #[test]
    fn w17_reference_power_baseline_preserves_width_safety_and_measured_center() {
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1003.0));
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true,
            show_exit_big_picture: true, show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let action = draw_power_modal(ui, &mut focus, &mut scroll, viewport, 1.9, 1.9, 1.0, 0.0, true, &model);
            assert_eq!(action, (None, false));
            assert_eq!(focus.current, Some(power_row_id(PowerAction::Sleep)));
            assert!(!focus.exists(menu_id("restart-steam")));
            let first = ui.ctx().read_response(power_row_id(PowerAction::Sleep)).unwrap().rect;
            let bounds = Rect::from_min_max(pos2(viewport.left(), viewport.top() + super::super::chrome::header_height(viewport, 1.9)), viewport.max);
            let list = FlatContextList::new(bounds, 1.9);
            let expected = list.centered(bounds, list.body_height(build_power_modal_rows(&model).len(), 2));
            assert!((first.top() - expected.top()).abs() < 0.5, "actual first row: {first:?}");
            assert!((first.width() - 280.0 * 1.9).abs() < 1e-3);
        });
        textures.finish(&mut out);
        assert_finite(&flat_shapes(&out));
    }

    #[test]
    fn w38_enabled_power_rows_publish_static_labels_without_activation() {
        use super::super::super::paint;
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: true,
            shutdown_available: true, restart_available: true, show_exit_big_picture: true, show_unavailable_client_lifecycle: false, desktop_switch_available: true, status_notes: Vec::new(),
        };
        let rows = build_power_modal_rows(&model);
        let rect = Rect::from_min_size(pos2(4.0, 8.0), vec2(240.0, 48.0));
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
            for row in &rows {
                paint::qa_begin_frame(true);
                let mut f = Focus::default();
                f.current = Some(row.id);
                f.begin(ui, None, false);
                assert!(!paint_power_row(ui, &mut f, rect, rect, row, true, 1.0, false, false));
                assert_eq!(f.current, Some(row.id));
                assert_eq!(paint::qa_menu_label(row.id, rect).as_deref(), Some(row.label.as_str()));
            }
            paint::qa_record_menu_control(ui.painter(), rows[0].id, rect, "/home/private/profile");
            assert!(paint::qa_menu_label(rows[0].id, rect).is_none());
            paint::qa_begin_frame(false);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w17_power_long_unavailable_status_cannot_overrun_the_action_column() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let row_rect = Rect::from_min_size(pos2(20.0, 45.0), vec2(215.0, 48.0));
        let row = PowerModalRowSpec {
            id: power_row_id(PowerAction::Restart), icon: icons::REFRESH, label: "Restart".into(),
            trailing_value: Some("Unavailable because this session does not support restarting the desktop client"),
            enabled: false, danger: false, divider_after: false,
            action: PowerModalItemAction::ConfirmSystem(PowerAction::Restart),
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            focus.current = Some(row.id);
            focus.begin(ui, None, true);
            assert!(!paint_power_row(ui, &mut focus, view, row_rect, &row, true, 1.0, true, false));
            assert!(!focus.exists(row.id));
        });
        textures.finish(&mut out);
        let all = flat_shapes(&out);
        let which = |prefix| all.iter().find_map(|s| match s {
            egui::Shape::Text(t) if t.galley.text().starts_with(prefix) =>
                Some(Rect::from_min_size(t.pos, t.galley.size())),
            _ => None,
        }).unwrap();
        let label = which("Restart");
        let status = which("Unavail");
        assert!(status.left() > label.right());
        assert!(row_rect.contains_rect(status));
    }

    #[test]
    fn w53_power_context_list_retires_complete_foreground_without_arming_controls() {
        use crate::bigpicture::paint::set_reduced_motion_ctx;
        // Both true production entries, launcher / in-game / SystemPower,
        // in the two supported motion modes, text sizes and languages.
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for text_pct in [100, 150] {
                    for mode in 0..4 {
                        for reduced in [false, true] {
                            let ctx = egui::Context::default();
                            let mut textures = crate::test_textures::FrameTextures::default();
                            ui::install_fonts(&ctx);
                            set_reduced_motion_ctx(&ctx, reduced);
                            let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
                            let screen = Rect::from_min_max(full.min, pos2(1920.0, 1021.0));
                            let high_contrast = mode == 3;
                            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
                            let selected = match mode {
                                0 | 3 => power_row_id(PowerAction::Sleep),
                                1 => menu_id("leave"),
                                _ => menu_id("back"),
                            };
                            let title = if mode == 2 { t!("System power") } else { t!("Power") };
                            let label = match mode {
                                0 | 3 => t!("Sleep"),
                                1 => t!("Return to game"),
                                _ => t!("Back"),
                            };
                            let mut focus = Focus::default();
                            let mut scroll = Scroller::default();
                            let mut row_rect = Rect::NOTHING;
                            let mut card_rect = Rect::NOTHING;
                            let mut title_color = Color32::TRANSPARENT;
                            let mut label_color = Color32::TRANSPARENT;
                            let frames: &[(f32, bool, bool)] = if reduced {
                                &[(1.0, true, false), (0.0, false, false), (1.0, true, true)]
                            } else {
                                &[(1.0, true, false), (1.0, false, false),
                                  (0.75, false, false), (0.3, false, false),
                                  (0.05, false, false), (0.0, false, false), (1.0, true, true)]
                            };
                            for (index, &(extent, active, reopened)) in frames.iter().enumerate() {
                                let note = if reopened { "New visit" } else { "Old visit" };
                                let power = PowerModalModel {
                                    in_game: mode == 1, power_supported: true, sleep_available: true,
                                    shutdown_available: true, restart_available: true,
                                    show_exit_big_picture: true, show_unavailable_client_lifecycle: true,
                                    desktop_switch_available: true, status_notes: vec![note.into()],
                                };
                                let system = SystemPowerModalModel {
                                    available_actions: vec![(power_row_id(PowerAction::Restart),
                                        icons::REFRESH, "Synthetic restart".into(), true, PowerAction::Restart)],
                                    pending_focus_id: None, notes: vec![note.into()],
                                };
                                // Press and release on the old selected row while
                                // retiring; a separate outside click is not Back.
                                let events = match (active, extent) {
                                    (false, 0.75) => vec![w18_touch(1, egui::TouchPhase::Start, row_rect.center()),
                                        w18_primary(true, row_rect.center())],
                                    (false, 0.3) => vec![w18_touch(1, egui::TouchPhase::End, row_rect.center()),
                                        w18_primary(false, row_rect.center())],
                                    (false, 0.05) => vec![w18_primary(true, pos2(3.0, 3.0)),
                                        w18_primary(false, pos2(3.0, 3.0)),
                                        egui::Event::Key { key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
                                            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE },
                                        egui::Event::Key { key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
                                            pressed: false, repeat: false, modifiers: egui::Modifiers::NONE }],
                                    _ => Vec::new(),
                                };
                                let mut result = (None, false);
                                let mut registered = false;
                                let mut press_left = false;
                                let mut out = ctx.run_ui(egui::RawInput {
                                    screen_rect: Some(full), focused: true, events, ..Default::default()
                                }, |ui| {
                                    super::super::settings_paint::publish_native_text_scale(ui.ctx(), text_pct);
                                    if index == 0 || reopened { focus.current = Some(selected); }
                                    focus.begin(ui, None, !active);
                                    if mode == 2 {
                                        result = draw_system_power_modal(ui, &mut focus, &mut scroll,
                                            screen, 1.42, extent, 0.0, active, &system);
                                    } else {
                                        let root = (mode == 0 && text_pct == 100).then_some(
                                            PowerRootGeometry { scale: 1.42, header_h: 56.8 });
                                        result = draw_power_modal_for_client_root(ui, &mut focus, &mut scroll,
                                            screen, 1.42, 1.42, extent, 0.0, active, &power, [false; 2], root);
                                    }
                                    registered = focus.exists(selected);
                                    press_left = focus.take_press();
                                    if index == 0 {
                                        row_rect = ui.ctx().read_response(selected).map_or(Rect::NOTHING, |r| r.rect);
                                    }
                                });
                                textures.finish(&mut out);
                                assert_eq!(result, (None, false), "mode {mode}, extent {extent}");
                                assert_eq!(registered, active);
                                assert!(!press_left, "retired A must not replay");
                                assert!(row_rect.is_positive());
                                let shapes = flat_shapes(&out);
                                if mode == 0 {
                                    let alpha = (255.0 * 0.85 * extent).round() as u8;
                                    let veils: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                                        egui::Shape::Rect(r) if r.rect == full && r.fill.r() == 0
                                            && r.fill.g() == 0 && r.fill.b() == 0 && r.fill.a() > 0 =>
                                            Some(r.fill.a()),
                                        _ => None,
                                    }).collect();
                                    assert_eq!(veils, if alpha > 0 { vec![alpha] } else { vec![] },
                                        "D01 is independent of the foreground and input admission");
                                }
                                let text_ink = |value: &str| shapes.iter().find_map(|shape| match shape {
                                    egui::Shape::Text(t) if t.galley.job.text == value => Some(t.fallback_color),
                                    _ => None,
                                });
                                if index == 0 {
                                    card_rect = shapes.iter().find_map(|shape| match shape {
                                        egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6
                                            && r.rect.contains_rect(row_rect) => Some(r.rect),
                                        _ => None,
                                    }).expect("actual foreground card");
                                    title_color = text_ink(title).expect("actual title");
                                    label_color = text_ink(label).expect("actual selected label");
                                }
                                if extent == 0.0 {
                                    assert!(text_ink(title).is_none() && text_ink(label).is_none()
                                        && text_ink(note).is_none(), "zero extent has no foreground text");
                                    assert!(!shapes.iter().any(|shape| matches!(shape,
                                        egui::Shape::Rect(r) if r.rect == card_rect || r.rect == row_rect)),
                                        "zero extent has no foreground material");
                                    continue;
                                }
                                assert_eq!(text_ink(title), Some(title_color.gamma_multiply(extent)));
                                assert_eq!(text_ink(label), Some(label_color.gamma_multiply(extent)));
                                assert!(text_ink(note).is_some());
                                assert_eq!(text_ink("Old visit").is_some(), !reopened);
                                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                                    if r.rect == card_rect && r.fill == SpPalette::GREYNEUTRAL_6.gamma_multiply(extent))));
                                let selected_fill = if high_contrast { Color32::WHITE } else { SpPalette::FOCUS_BG };
                                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                                    if r.rect == row_rect && r.fill == selected_fill.gamma_multiply(extent))));
                                if mode == 0 || mode == 3 {
                                    assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                                        if (r.rect.width() - card_rect.width()).abs() < 0.1
                                            && r.rect.height() <= 4.0
                                            && r.fill == Color32::BLACK.gamma_multiply(extent))));
                                } else {
                                    assert!(shapes.iter().any(|shape| matches!(shape,
                                        egui::Shape::LineSegment { points, stroke }
                                            if (points[1].x - points[0].x - card_rect.width()).abs() < 0.1
                                                && stroke.color == SpPalette::FIELD_SEPARATOR.gamma_multiply(extent))));
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w53_power_modal_first_open_and_cancel_keep_full_backdrop_veil_and_gl_blur() {
        use eframe::egui_glow::CallbackFn;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for text_pct in [100, 150] {
                    for ppp in [1.0, 1.42] {
                        for has_glow in [false, true] {
                            for power_opt_in in [false, true] {
                                for inherited_opacity in [1.0, 0.5] {
                                    let ctx = egui::Context::default();
                                    let mut textures = crate::test_textures::FrameTextures::default();
                                    ui::install_fonts(&ctx);
                                    // An in-memory renderer registration; never run a GL callback.
                                    let _owner = super::super::modal_backdrop_gl::PowerBackdrop::new_for_power_test(
                                        &ctx, has_glow, power_opt_in);
                                    let full = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
                                    let screen = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - 42.0));
                                    let model = PowerModalModel {
                                        in_game: false, power_supported: true, sleep_available: true,
                                        shutdown_available: true, restart_available: true,
                                        show_exit_big_picture: false, show_unavailable_client_lifecycle: false,
                                        desktop_switch_available: true, status_notes: Vec::new(),
                                    };
                                    let mut focus = Focus::default();
                                    let mut scroll = Scroller::default();
                                    let selected = power_row_id(PowerAction::Sleep);
                                    let mut row = Rect::NOTHING;
                                    // Parent root fence, explicit input fence, settled, cancellation
                                    // start/middle/zero. Retire a synthetic old press and release.
                                    for (index, (extent, active, root_fenced)) in [
                                        (1.0, true, true), (1.0, false, false), (1.0, true, false),
                                        (1.0, false, false), (0.5, false, false), (0.0, false, false),
                                    ].into_iter().enumerate() {
                                        let effective_active = active && !root_fenced && extent > 0.0;
                                        let events = match index {
                                            3 => vec![w18_touch(1, egui::TouchPhase::Start, row.center()),
                                                w18_primary(true, row.center())],
                                            4 => vec![w18_touch(1, egui::TouchPhase::End, row.center()),
                                                w18_primary(false, row.center())],
                                            _ => Vec::new(),
                                        };
                                        let mut result = (None, false);
                                        let mut registered = false;
                                        let mut press_left = false;
                                        let mut parent = (false, 0.0);
                                        let mut current_ppp = 0.0;
                                        let mut live_root = Rect::NOTHING;
                                        let mut raw = egui::RawInput {
                                            screen_rect: Some(full), focused: true, events, ..Default::default()
                                        };
                                        raw.viewports.entry(egui::ViewportId::ROOT).or_default()
                                            .native_pixels_per_point = Some(ppp);
                                        let mut out = ctx.run_ui(raw, |ui| {
                                            super::super::settings_paint::publish_native_text_scale(ui.ctx(), text_pct);
                                            if root_fenced { ui.disable(); }
                                            ui.set_opacity(inherited_opacity);
                                            live_root = ui.ctx().content_rect();
                                            current_ppp = ui.ctx().pixels_per_point();
                                            focus.current = Some(selected);
                                            focus.begin(ui, None, !effective_active);
                                            result = draw_power_modal_for_client_root(
                                                ui, &mut focus, &mut scroll, screen, 1.0, 1.0, extent, 0.0,
                                                active, &model, [false; 2], Some(PowerRootGeometry {
                                                    scale: 1.0, header_h: 40.0,
                                                }));
                                            registered = focus.exists(selected);
                                            press_left = focus.take_press();
                                            parent = (ui.is_enabled(), ui.opacity());
                                            if effective_active {
                                                row = ui.ctx().read_response(selected).map_or(Rect::NOTHING, |r| r.rect);
                                            }
                                        });
                                        textures.finish(&mut out);
                                        assert_eq!(live_root, full);
                                        assert_eq!(current_ppp, ppp);
                                        assert_eq!(parent, (!root_fenced, inherited_opacity));
                                        assert_eq!(result, (None, false));
                                        assert_eq!(registered, effective_active);
                                        assert!(!press_left, "old A must not survive the input fence");
                                        if effective_active { assert!(row.is_positive() && screen.contains_rect(row)); }
                                        let raw_alpha = (255.0_f32 * 0.85 * extent).round() as u8;
                                        let expected = Color32::from_black_alpha(raw_alpha)
                                            .gamma_multiply(inherited_opacity);
                                        let veils: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, s)| match &s.shape {
                                            egui::Shape::Rect(r) if r.rect == full && r.fill.r() == 0
                                                && r.fill.g() == 0 && r.fill.b() == 0 && r.fill.a() > 0 =>
                                                Some((i, r.fill, s.clip_rect)),
                                            _ => None,
                                        }).collect();
                                        let callbacks: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, s)| match &s.shape {
                                            egui::Shape::Callback(cb) => Some((i, cb, s.clip_rect)),
                                            _ => None,
                                        }).collect();
                                        assert_eq!(veils.len(), usize::from(raw_alpha > 0));
                                        if let Some((_, fill, clip)) = veils.first() {
                                            assert_eq!(*fill, expected, "frame {index}: only the inherited fade applies");
                                            assert!(clip.contains_rect(full));
                                        }
                                        assert_eq!(callbacks.len(), usize::from(
                                            has_glow && power_opt_in && inherited_opacity >= 0.999 && extent > 0.0),
                                            "frame {index}: visual lifetime, not input lifetime");
                                        if let Some((at, cb, clip)) = callbacks.first() {
                                            assert!(cb.callback.is::<CallbackFn>());
                                            assert_eq!(cb.rect, full);
                                            assert!(clip.contains_rect(full));
                                            assert!(*at < veils[0].0, "sample before the one D01 veil");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w14_power_cancel_can_be_reached_and_emits_only_explicit_back() {
        use super::super::super::focus::Dir;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 270.0));
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: false,
            shutdown_available: false, restart_available: true, show_exit_big_picture: false, show_unavailable_client_lifecycle: false,
            desktop_switch_available: true, status_notes: vec![t!("Unavailable").to_owned()],
        };
        let mut frame = |dir, accept, active| {
            let mut result = ((None, false), false, None);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, dir, accept, |_| false, false);
                let intent = draw_power_modal(ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 1.0, 0.0, active, &model);
                let visible = ui.ctx().read_response(menu_id("power-cancel"))
                    .is_some_and(|response| response.interact_rect.height() >= super::super::super::paint::MIN_HIT_TARGET_PX - 1e-3);
                assert!(!focus.exists(menu_id("restart-steam")));
                assert!(!focus.exists(menu_id("exit-big-picture")));
                assert!(!focus.exists(power_row_id(PowerAction::Sleep)));
                result = (intent, visible, focus.current);
            });
            textures.finish(&mut out);
            result
        };
        assert_eq!(frame(None, false, true).2, Some(menu_id("power-cancel")));
        assert_eq!(frame(Some(Dir::Up), false, true).2, Some(menu_id("leave")));
        assert_eq!(frame(Some(Dir::Down), false, true).2, Some(menu_id("power-cancel")));
        let laid_out = frame(None, false, true);
        assert_eq!(laid_out.0, (None, false));
        assert!(laid_out.1, "focused Cancel must be wholly reachable in the scrolled viewport");
        assert_eq!(frame(None, true, false).0, (None, false));
        assert_eq!(frame(None, true, true).0, (Some(PowerModalItemAction::Back), false));
    }

    #[test]
    fn w53_power_cancel_short_release_must_end_in_current_full_row() {
        // The real flat painter and Focus/Scroller consume projected input;
        // the fake sink observes intents only, never calls any power service.
        for (scale, high_contrast, chinese) in [(1.42, false, false), (1.25, false, true), (1.42, true, true)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let model = PowerModalModel {
                in_game: false, power_supported: true, sleep_available: false,
                shutdown_available: false, restart_available: true,
                show_exit_big_picture: false, show_unavailable_client_lifecycle: false,
                desktop_switch_available: true, status_notes: Vec::new(),
            };
            let mut rows = build_power_modal_rows(&model);
            let cancel = menu_id("power-cancel");
            if chinese {
                for row in &mut rows {
                    if row.id == cancel { row.label = "取消".to_owned(); }
                    else if row.id == menu_id("leave") { row.label = "切换至桌面".to_owned(); }
                    else if row.id == menu_id("signout") { row.label = "更换帐户".to_owned(); }
                    else if row.id == power_row_id(PowerAction::Restart) { row.label = "重新启动".to_owned(); }
                }
            }
            let title = if chinese { "电源" } else { "Power" };
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
            let narrower = Rect::from_min_size(Pos2::ZERO, vec2(1180.0, 900.0));
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut tick = 0_u32;
            let mut frame = |screen, events: Vec<egui::Event>, accept, reopen| {
                if reopen {
                    focus = Focus::default();
                    scroll = Scroller::default();
                }
                tick += 1;
                let mut got = ((None, false), false, Rect::NOTHING, Rect::NOTHING);
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true,
                    time: Some(f64::from(tick) * 0.016), events, ..Default::default()
                }, |ui| {
                    ui.ctx().data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
                    let underlying = ui.interact(screen, Id::new("m35k-fake-host"), Sense::click()).clicked();
                    focus.begin_drawer(ui, None, accept, |_| false, false);
                    let intent = draw_context_menu_modal(ui, &mut focus, &mut scroll, screen,
                        scale, 1.0, 0.0, true, title, &[], &rows, cancel,
                        Some(scale), None, false);
                    let hit = ui.ctx().read_response(cancel);
                    let (rect, clipped) = hit.map_or((Rect::NOTHING, Rect::NOTHING), |r| (r.rect, r.interact_rect));
                    got = (intent, underlying, rect, clipped);
                });
                textures.finish(&mut output);
                assert!(!got.1, "fake host received a modal contact");
                got
            };
            let mut row = Rect::NOTHING;
            for _ in 0..3 {
                let settled = frame(screen, vec![], false, false);
                assert_eq!(settled.0, (None, false));
                row = settled.2;
                assert!(row.is_positive() && settled.3.contains_rect(row));
            }
            let down = pos2(row.left() + 2.0, row.center().y);
            let outside = pos2(row.left() - 2.0, row.center().y);
            let inside = pos2(row.left() + 6.0, row.center().y);
            let pointer = |pressed, pos| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            let press = |pos| vec![egui::Event::PointerMoved(pos), pointer(true, pos)];
            let lift = |pos| vec![egui::Event::PointerMoved(pos), pointer(false, pos)];
            let back = (Some(PowerModalItemAction::Back), false);
            assert_eq!(frame(screen, press(down), false, false).0, (None, false));
            assert_eq!(frame(screen, lift(outside), false, false).0, (None, false),
                "4pt outside up must not activate Cancel, scrim or another row");
            // The next independent contact with the same 4pt displacement stays valid.
            assert_eq!(frame(screen, press(down), false, false).0, (None, false));
            assert_eq!(frame(screen, lift(inside), false, false).0, back);
            // Reflow while held: old ID at a new geometry must not receive a release.
            let center = row.center();
            assert_eq!(frame(screen, press(center), false, false).0, (None, false));
            let reflow = frame(narrower, vec![], false, false);
            assert_ne!(row, reflow.2);
            assert!(reflow.2.contains(center));
            assert_eq!(frame(narrower, lift(center), false, false).0, (None, false));
            // A fresh independent background down/up still dismisses only the scrim.
            let bg = pos2(reflow.2.left() - 20.0, reflow.2.center().y);
            assert_eq!(frame(narrower, press(bg), false, false).0, (None, false));
            assert_eq!(frame(narrower, lift(bg), false, false).0, (None, true));
            // An old terminal up on the reopened same ID must be drained.
            let p = reflow.2.center();
            assert_eq!(frame(narrower, press(p), false, false).0, (None, false));
            assert_eq!(frame(narrower, vec![], false, true).0, (None, false));
            assert_eq!(frame(narrower, lift(p), false, false).0, (None, false));
            assert_eq!(frame(narrower, press(p), false, false).0, (None, false));
            assert_eq!(frame(narrower, lift(p), false, false).0, back);
            assert_eq!(frame(narrower, vec![], false, false).0, (None, false));
            assert_eq!(frame(narrower, vec![], true, false).0, back);
            // Native touch and primary projection share one actual contact;
            // End supplies the projected up, not a second independent click.
            let edge = pos2(reflow.2.left() + 2.0, p.y);
            let out = pos2(reflow.2.left() - 2.0, p.y);
            let within = pos2(reflow.2.left() + 6.0, p.y);
            assert_eq!(frame(narrower, vec![w18_touch(70, egui::TouchPhase::Start, edge),
                pointer(true, edge)], false, false).0, (None, false));
            assert_eq!(frame(narrower, vec![w18_touch(70, egui::TouchPhase::End, out),
                pointer(false, out)], false, false).0, (None, false));
            assert_eq!(frame(narrower, vec![w18_touch(71, egui::TouchPhase::Start, edge),
                pointer(true, edge)], false, false).0, (None, false));
            assert_eq!(frame(narrower, vec![w18_touch(71, egui::TouchPhase::End, within),
                pointer(false, within)], false, false).0, back);
        }
    }


    #[test]
    fn steam_ui_chrome_and_modals_keep_40px_bars_and_cancel_first_focus_at_150pct() {
        use super::super::chrome::{header_height, footer_height};
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(560.0, 480.0));
        let scale = 1.5;
        assert_eq!(header_height(viewport, scale), 40.0 * scale);
        assert_eq!(footer_height(viewport, scale), 40.0 * scale);
        assert_eq!(pin_error_shake_offset_px(0.05, true), 0.0);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let spec = uninstall_confirm_spec(42, "Fixture", "1 MB", String::new(), false);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let intent = draw_uninstall_confirm_modal(ui, &mut focus, &mut scroll, viewport, scale, 1.0, 0.0, true, &spec);
                assert_eq!(focus.current, Some(spec.cancel_id));
                assert!(!intent.confirm_focused && !intent.confirm_activated && !intent.cancel_activated);
            });
            textures.finish(&mut out);
            assert_finite(&flat_shapes(&out));
        }
    }


    fn w18_touch(id: u64, phase: egui::TouchPhase, pos: Pos2) -> egui::Event {
        egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(id), phase, pos, force: None,
        }
    }

    fn w18_primary(pressed: bool, pos: Pos2) -> egui::Event {
        egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w18_uninstall_touch_retires_multicontact_scope_resize_focus_and_projected_release() {
        use egui::TouchPhase::{Cancel, End, Move, Start};
        let clip = Rect::from_min_max(pos2(20.0, 20.0), pos2(380.0, 280.0));
        let view = UninstallTouchView {
            review: Id::new("anonymous-review"), disclosure: Id::new("anonymous-copy"),
            body_clip: clip, viewport: screen(), scale: 1.50, pixels_per_point: 1.0,
        };
        let origin = pos2(80.0, 170.0);
        let moved = pos2(80.0, 100.0);
        let footer = pos2(340.0, 310.0);
        let mut drag = UninstallBodyTouch::default();
        let mut tick = |frame, view, focused, accepts, raw: &[egui::Event]| {
            drag.read(frame, view, focused, accepts, raw)
        };
        let blocked = UninstallTouchSample { scroll: 0.0, block_activation: true };
        assert_eq!(tick(1, view, true, true, &[w18_touch(7, Start, origin)]), blocked);
        assert_eq!(tick(2, view, true, true, &[w18_touch(7, Move, pos2(82.0, 165.0))]), blocked);
        assert_eq!(tick(3, view, true, true, &[w18_touch(7, Move, moved)]).scroll, 70.0);
        assert_eq!(tick(3, view, true, true, &[w18_touch(7, Move, moved)]), blocked, "no egui replay");
        assert_eq!(tick(4, view, true, true,
            &[w18_touch(7, Move, pos2(80.0, 90.0)), w18_touch(8, Start, footer)]), blocked);
        assert_eq!(tick(5, view, true, true, &[w18_touch(7, Move, origin), w18_touch(8, Cancel, footer)]), blocked);
        assert_eq!(tick(6, view, true, true, &[w18_touch(7, End, footer)]), blocked);
        assert_eq!(tick(7, view, true, true, &[w18_primary(false, footer)]), blocked);
        assert_eq!(tick(8, view, true, true, &[w18_primary(true, footer), w18_touch(9, Start, footer)]).block_activation, false);
        assert_eq!(tick(9, view, true, true, &[w18_touch(9, End, footer), w18_primary(false, footer)]).block_activation, false);

        for (new_view, focused) in [
            (UninstallTouchView { review: view.review.with("replacement"), ..view }, true),
            (UninstallTouchView { body_clip: clip.shrink(5.0), scale: 1.42, ..view }, true),
            (UninstallTouchView { pixels_per_point: 1.42, ..view }, true),
            (view, false),
        ] {
            let mut drag = UninstallBodyTouch::default();
            assert_eq!(drag.read(1, view, true, true, &[w18_touch(7, Start, origin)]), blocked);
            assert_eq!(drag.read(2, new_view, focused, focused, &[w18_touch(7, Move, moved)]), blocked);
            assert_eq!(drag.read(3, new_view, true, true,
                &[w18_touch(7, End, footer), w18_primary(false, footer)]), blocked);
        }

        let mut drag = UninstallBodyTouch::default();
        assert_eq!(drag.read(1, view, true, true, &[w18_touch(7, Start, origin)]), blocked);
        assert_eq!(drag.read(2, view, true, true, &[w18_touch(7, Move, footer)]), blocked);
        assert_eq!(drag.read(3, view, true, true, &[w18_touch(7, Move, moved)]), blocked);
        assert_eq!(drag.read(4, view, true, true, &[w18_touch(7, End, footer)]), blocked);
        assert_eq!(drag.read(8, view, true, true, &[]), UninstallTouchSample::default());
    }

    #[allow(clippy::too_many_arguments)]
    fn w18_uninstall_fixture_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        focus: &mut Focus, scroll: &mut Scroller, spec: &SpConfirmModalSpec,
        scale: f32, events: Vec<egui::Event>, axis_and_wheel: f32, accept: bool,
    ) -> (SpConfirmOutcome, Rect, Option<Rect>, egui::FullOutput) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 400.0));
        let mut frame = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            focus.begin(ui, None, accept);
            let result = draw_scoped_uninstall_confirm_modal(
                ui, focus, scroll, screen, scale, 1.0, axis_and_wheel, true, spec,
                Id::new("W18 anonymous reviewed copy"),
            );
            let id = review_touch_key(ui, true);
            let (_, view) = ctx.data(|d| d.get_temp::<UninstallBodyTouch>(id))
                .and_then(|touch| touch.previous)
                .expect("actual scoped uninstall touch geometry on this layer");
            frame = Some((result, view.body_clip, ctx.read_response(spec.confirm_id).map(|r| r.rect)));
        });
        textures.finish(&mut out);
        let (outcome, body, button) = frame.unwrap();
        (outcome, body, button, out)
    }

    #[test]
    fn w18_uninstall_touch_reads_five_long_paths_at_150_and_auto_without_wheel() {
        use egui::TouchPhase::{End, Move, Start};
        let paths = ["anonymous-folder", "匿名文件夹fixture", "анонимный-каталог", "dossier-anonyme", "directorio-anónimo"];
        for scale in [1.42, 1.50] {
            for directory in paths {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                let mut focus = Focus::default();
                let mut scroll = Scroller::default();
                scroll.target = f32::MAX;
                let path = format!("fixture/{}/end", format!("{directory}/").repeat(36));
                let spec = uninstall_confirm_spec(42, "Fixture", "1 MB", path, false);
                let (outcome, body, button, _) = w18_uninstall_fixture_frame(
                    &ctx, &mut textures, &mut focus, &mut scroll, &spec, scale, vec![], 0.0, false,
                );
                assert!(!outcome.confirm_activated && !outcome.cancel_activated);
                assert_eq!(focus.current, Some(spec.cancel_id));
                let limit = scroll.pos;
                let button = button.expect("real footer stays registered");
                assert!(limit > 0.0 && body.is_positive());
                let high = pos2(body.center().x, body.top() + 6.0);
                let low = pos2(body.center().x, body.bottom() - 6.0);
                for (origin, end, expected) in [(high, low, 0.0), (low, high, limit)] {
                    for _ in 0..20 {
                        w18_uninstall_fixture_frame(&ctx, &mut textures, &mut focus, &mut scroll, &spec, scale,
                            vec![w18_touch(1, Start, origin), w18_touch(1, Move, end), w18_touch(1, End, end)],
                            0.0, false);
                        if scroll.pos == expected { break; }
                    }
                    assert_eq!(scroll.pos, expected, "{directory} @ {scale}");
                    let (_, _, last, out) = w18_uninstall_fixture_frame(
                        &ctx, &mut textures, &mut focus, &mut scroll, &spec, scale, vec![], 0.0, false,
                    );
                    assert_eq!(last, Some(button));
                    let visible = if expected == 0.0 { spec.title.to_uppercase() } else { spec.warning_callout.clone().unwrap() };
                    assert!(out.shapes.iter().any(|clipped| matches!(&clipped.shape, egui::Shape::Text(t)
                        if t.galley.job.text == visible
                            && clipped.clip_rect.intersect(Rect::from_min_size(t.pos, t.galley.size())).is_positive())));
                }
            }
        }
    }

    #[test]
    fn w18_uninstall_touch_preserves_cancel_and_eats_cross_footer_confirm() {
        use egui::TouchPhase::{End, Move, Start};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let spec = uninstall_confirm_spec(
            42, "Fixture", "1 MB", format!("fixture/{}/end", "anonymous-folder/".repeat(36)), false,
        );
        let (_, body, confirm, _) = w18_uninstall_fixture_frame(
            &ctx, &mut textures, &mut focus, &mut scroll, &spec, 1.42, vec![], 0.0, false,
        );
        let a = pos2(body.center().x, body.center().y + 30.0);
        let b = pos2(a.x, a.y - 40.0);
        let confirm = confirm.unwrap().center();
        let (outcome, _, _, _) = w18_uninstall_fixture_frame(
            &ctx, &mut textures, &mut focus, &mut scroll, &spec, 1.42, vec![
                w18_primary(true, a), w18_touch(1, Start, a), w18_touch(1, Move, b),
            ], 17.0 - 5.0, false,
        );
        assert!(!outcome.confirm_activated && !outcome.cancel_activated);
        assert_eq!(scroll.pos, 52.0, "touch, stick and wheel compose once");
        focus.current = Some(spec.confirm_id);
        let (outcome, _, _, _) = w18_uninstall_fixture_frame(
            &ctx, &mut textures, &mut focus, &mut scroll, &spec, 1.42, vec![
                egui::Event::PointerMoved(confirm), w18_touch(1, Move, confirm),
                w18_touch(1, End, confirm), w18_primary(false, confirm),
            ], 0.0, true,
        );
        assert!(!outcome.confirm_activated && !outcome.confirm_clicked_primary && !outcome.cancel_activated);
        assert!(!focus.take_press(), "same-batch controller accept cannot replay");
        focus.current = Some(spec.confirm_id);
        assert!(w18_uninstall_fixture_frame(
            &ctx, &mut textures, &mut focus, &mut scroll, &spec, 1.42, vec![], 0.0, true,
        ).0.confirm_activated, "a fresh button press remains available");

        let short = uninstall_confirm_spec(42, "Fixture", "1 MB", "fixture/copy".into(), false);
        focus.current = Some(short.cancel_id);
        let (_, body, _, _) = w18_uninstall_fixture_frame(
            &ctx, &mut textures, &mut focus, &mut scroll, &short, 1.42, vec![], 0.0, false,
        );
        let a = body.center();
        let b = pos2(a.x, body.top() + 1.0);
        let (outcome, _, _, _) = w18_uninstall_fixture_frame(
            &ctx, &mut textures, &mut focus, &mut scroll, &short, 1.42,
            vec![w18_touch(2, Start, a), w18_touch(2, Move, b), w18_touch(2, End, b)], 2000.0, true,
        );
        assert_eq!(scroll.pos, 0.0);
        assert!(outcome.cancel_activated && !outcome.confirm_activated);
    }

    #[test]
    fn steam_uninstall_draw_uses_shared_shell_and_cancel_first_without_dispatch() {
        let spec = uninstall_confirm_spec(42, "Fixture app", "1 GB", "fixture/copy".to_owned(), false);
        assert_eq!(spec.confirm_id, Id::unique(("bp-manage-uninst-go", 42_u32)));
        assert_eq!(spec.cancel_id, Id::unique(("bp-manage-uninst-cancel", 42_u32)));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        for (active, pressed) in [(false, true), (true, false), (true, true)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen()), ..Default::default() }, |ui| {
                focus.begin(ui, None, pressed);
                let intent = draw_uninstall_confirm_modal(ui, &mut focus, &mut scroll, screen(), 1.0, 1.0, 0.0, active, &spec);
                assert_eq!(focus.current, Some(spec.cancel_id));
                assert!(!intent.confirm_activated);
                assert_eq!(intent.cancel_activated, active && pressed);
            });
            textures.finish(&mut out);
            // Wave 26 disables the child Ui when !active for Uninstall as well,
            // which dims GREYNEUTRAL_2 via egui's disabled opacity; active frames
            // still paint the exact GREYNEUTRAL_2 shell.
            assert!(flat_shapes(&out).iter().any(|shape| matches!(shape, egui::Shape::Rect(rect)
                if (rect.rect.width() - CONFIRM_CARD_WIDTH).abs() < 1.0
                    && if active {
                        rect.fill == SpPalette::GREYNEUTRAL_2
                    } else {
                        rect.fill != Color32::TRANSPARENT && rect.fill != SpPalette::GREYNEUTRAL_2
                    })));
        }
    }

    #[test]
    fn w24_uninstall_paints_official_shape_without_changing_the_safe_default() {
        let spec = uninstall_confirm_spec(42, "Fixture title", "72 MB", "games/fixture-copy".to_owned(), false);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.792_f32;
        // Focus::end determines the initial ID after the first draw.
        // Sample a second frame with that same ID actually being painted.
        let mut out = None;
        for _ in 0..2 {
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let intent = draw_uninstall_confirm_modal(ui, &mut focus, &mut scroll, screen, s, 1.0, 0.0, true, &spec);
                assert_eq!(focus.current, Some(spec.cancel_id));
                assert!(!intent.cancel_activated && !intent.confirm_activated);
            });
            textures.finish(&mut frame);
            out = Some(frame);
        }
        let out = out.unwrap();
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        let shell = shapes.iter().find_map(|shape| match shape {
            egui::Shape::Rect(rect) if rect.fill == SpPalette::GREYNEUTRAL_2 => Some(rect.rect),
            _ => None,
        }).expect("uninstall shell");
        assert!((shell.width() - CONFIRM_CARD_WIDTH * s).abs() < 2.0, "actual width {}", shell.width());
        assert_eq!(shell.center(), screen.center());
        let mut buttons = [SpPalette::FOCUS_BG, Color32::from_rgb(0x32, 0x37, 0x3d)].map(|color| {
            shapes.iter().find_map(|shape| match shape {
                egui::Shape::Rect(rect) if rect.fill == color && rect.rect.width() > 300.0 => Some(rect.rect),
                _ => None,
            }).expect("flat button")
        });
        buttons.sort_by(|a, b| a.left().total_cmp(&b.left()));
        assert!((buttons[1].left() - buttons[0].right() - 53.0).abs() < 2.0);
        assert!((buttons[0].height() - 76.0).abs() < 2.0);
        assert!((buttons[0].width() - buttons[1].width()).abs() < 0.01);
        assert!((buttons[0].left() - shell.left() - 57.0).abs() < 2.0);
        assert!(shell.contains_rect(buttons[0]) && shell.contains_rect(buttons[1]));
        let texts: Vec<_> = shapes.iter().filter_map(|shape| match shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(texts.contains(&spec.title.to_uppercase().as_str()));
        assert!(texts.iter().any(|t| t.contains("Fixture title") && t.contains("72 MB")));
        assert!(texts.contains(&"games/fixture-copy"));
        assert!(texts.contains(&spec.warning_callout.as_deref().unwrap()));
        assert!(shapes.iter().all(|shape| !matches!(shape, egui::Shape::Rect(r)
            if r.fill == SpPalette::GREYNEUTRAL_5)));
        assert_eq!(shapes.iter().filter(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.rect == screen && r.fill == Color32::from_black_alpha(217))).count(), 1);
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.rect == screen && r.fill == Color32::from_black_alpha(191))));

        // Moving the focus may show danger red but cannot accept automatically.
        focus.current = Some(spec.confirm_id);
        let mut moved = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            let intent = draw_uninstall_confirm_modal(ui, &mut focus, &mut scroll, screen, s, 1.0, 0.0, true, &spec);
            assert!(intent.confirm_focused && !intent.confirm_activated);
        });
        textures.finish(&mut moved);
        assert!(flat_shapes(&moved).iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.fill == SpPalette::DESTRUCTIVE_RED)));
    }

    #[test]
    fn w24_uninstall_narrow_scroller_can_reveal_focus_without_hiding_warning_text() {
        let path = format!("fixture/copy/{}/last", "deep-folder/".repeat(40));
        let spec = uninstall_confirm_spec(43, "Narrow fixture", "1 MB", path.clone(), false);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 300.0));
        for dy in [0.0, 2000.0, 0.0] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let intent = draw_uninstall_confirm_modal(ui, &mut focus, &mut scroll, screen, 1.2, 1.0, dy, true, &spec);
                assert_eq!(focus.current, Some(spec.cancel_id));
                assert!(!intent.confirm_activated);
            });
            textures.finish(&mut out);
            let shapes = flat_shapes(&out);
            assert_finite(&shapes);
            if dy == 0.0 && scroll.pos == 0.0 {
                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                    if t.galley.job.text.as_str() == path && !t.galley.elided)));
            }
            if dy > 0.0 {
                assert!(scroll.pos > 0.0);
                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                    if t.galley.job.text.as_str() == spec.warning_callout.as_deref().unwrap()
                        && t.pos.y >= 0.0 && t.pos.y + t.galley.size().y <= screen.bottom())));
                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                    if r.fill == SpPalette::FOCUS_BG && screen.contains_rect(r.rect)
                        && r.rect.height() >= super::super::super::paint::MIN_HIT_TARGET_PX
                        && r.rect.width() >= r.rect.height())));
            }
        }
    }

    #[test]
    fn steam_handoff_draw_keeps_native_consent_and_orders_two_660px_buttons() {
        use super::super::super::handoff::{Consent, Input};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut consent = Consent::default();
        let mut cancel = Rect::ZERO;
        let mut decision = None;
        let mut found_shell = false;
        // Sample after the native modal Area has finished fading in, so the exact palette is visible.
        let dt = f64::from(egui::RawInput::default().predicted_dt);
        let settled = f64::from(ctx.global_style().animation_time) + 2.0 * dt;
        for time in [0.0, dt, settled, settled + dt] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen()), time: Some(time), ..Default::default() }, |_| {
                let modal = draw_handoff_modal(&ctx, Id::unique(("confirm-steam-handoff", false, 7_u64)),
                    "Open the official Steam client?", "Fixture message", Some("One launch only."), "Cancel", "Open Steam this time", &mut Input::default());
                cancel = modal.inner.0.rect;
                assert!(modal.inner.0.rect.right() <= modal.inner.1.rect.left());
                assert_eq!(modal.inner.0.rect.height(), 48.0);
                assert!(consent.decide_for_request(7, Input::default(), &modal, SpPalette::FOCUS_BG).is_none());
            });
            textures.finish(&mut out);
            found_shell |= flat_shapes(&out).iter().any(|shape| matches!(shape, egui::Shape::Rect(rect)
                if rect.fill == SpPalette::GREYNEUTRAL_2 && (rect.rect.width() - 660.0).abs() < 3.0));
        }
        assert!(found_shell);
        let shell_left = screen().center().x - 330.0;
        assert!((cancel.left() - shell_left - 38.0).abs() <= 1.0, "2px border + rounded 2.8vw");
        let point = cancel.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        for events in [vec![egui::Event::PointerMoved(point), pointer(true)], vec![pointer(false)]] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen()), events, ..Default::default() }, |_| {
                let modal = draw_handoff_modal(&ctx, Id::unique(("confirm-steam-handoff", false, 7_u64)),
                    "Open the official Steam client?", "Fixture message", Some("One launch only."), "Cancel", "Open Steam this time", &mut Input::default());
                decision = decision.or_else(|| consent.decide_for_request(7, Input::default(), &modal, SpPalette::FOCUS_BG));
            });
            textures.finish(&mut out);
        }
        assert_eq!(decision, Some(false));
    }

    #[test]
    fn w38_standard_warning_keeps_full_copy_and_the_fixed_action_row_in_reach() {
        let mut spec = restart_confirm_spec();
        spec.body_lines = vec!["Normal line before the warning.\nOne more line.".into()];
        let warning = format!(
            "Review before continuing.\nhttps://fixture.invalid/{}?end=last\nLast line.",
            "0123456789abcdef".repeat(65),
        );
        spec.warning_callout = Some(warning.clone());
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            super::super::super::paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(510.0, 320.0));
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut initial_footer = None;
            let mut limit = 0.0;
            for (frame, delta) in [0.0, 20_000.0, 20_000.0, -20_000.0].into_iter().enumerate() {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, false);
                    let hit = draw_confirm_modal(ui, &mut focus, &mut scroll, screen, scale, 1.0, delta, true, &spec);
                    assert!(!hit.cancel_activated && !hit.confirm_activated);
                    assert_eq!(focus.current, Some(spec.cancel_id));
                });
                textures.finish(&mut out);
                let footer = flat_shapes(&out).into_iter().find_map(|shape| match shape {
                    egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG && r.rect.width() > r.rect.height() => Some(r.rect),
                    _ => None,
                }).expect("actual Cancel button");
                assert!(screen.contains_rect(footer));
                assert_eq!(*initial_footer.get_or_insert(footer), footer);
                if frame == 1 || frame == 2 {
                    let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text.as_str() == warning.as_str() => Some((t, shape.clip_rect)),
                        _ => None,
                    }).expect("full warning, not an ellipsized replacement label");
                    assert!(!text.galley.elided && text.galley.rows.len() > 3);
                    assert!(text.galley.size().x <= text.galley.job.wrap.max_width + 1.0);
                    let end = text.pos.y + text.galley.size().y;
                    assert!(end > clip.top() && end <= clip.bottom() + 1.0, "last line is reachable at {scale}");
                    assert!(clip.bottom() < footer.top());
                    assert!(scroll.pos > 0.0);
                    if frame == 1 { limit = scroll.pos; } else { assert_eq!(scroll.pos, limit); }
                } else {
                    assert_eq!(scroll.pos, 0.0);
                }
            }
        }
    }

    #[test]
    fn m43q_compact_force_stop_exposes_complete_warning_tail_and_keeps_cancel_live() {
        let warning = "Unsaved game progress may be lost.";
        for s in [1.0_f32, 1.25, 1.5] {
            for text_pct in [100_u8, 150] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(510.0 * s, 114.0 * s));
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let mut scroll = Scroller::default();
                let mut spec = restart_confirm_spec();
                spec.title = "Stop".into();
                spec.confirm_label = "Stop".into();
                spec.warning_callout = Some(warning.into());
                spec.body_lines = vec![
                    "Offline game fixture\nError details unavailable.\n".repeat(8),
                ];
                let mut first_actions = None;
                let mut first_scroll = None;
                for (frame, delta, pressed) in [
                    (0, 0.0, false), (1, 40_000.0, false), (2, 40_000.0, false),
                    (3, 0.0, true), (4, 0.0, false),
                ] {
                    let mut actual = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), text_pct);
                        focus.begin(ui, None, pressed);
                        let (hit, ready) = draw_stop_confirm_modal(
                            ui, &mut focus, &mut scroll, screen, s, 1.0, delta, true, &spec, None,
                        );
                        actual = Some((hit, ready, ui.ctx().read_response(spec.cancel_id),
                            ui.ctx().read_response(spec.confirm_id), focus.current));
                    });
                    textures.finish(&mut out);
                    let (hit, ready, cancel, confirm, current) = actual.expect("drawn Stop modal");
                    assert!(!ready && !hit.confirm_activated, "clipped Stop cannot authorize at {s}/{text_pct}");
                    assert_eq!(hit.cancel_activated, pressed, "only a fresh Cancel at {s}/{text_pct}");
                    assert_eq!(current, Some(spec.cancel_id));
                    let cancel = cancel.expect("live Cancel").interact_rect;
                    let confirm = confirm.expect("fixed Stop").interact_rect;
                    assert!(cancel.is_positive() && confirm.is_positive());
                    assert!(cancel.right() < confirm.left());
                    assert_eq!(*first_actions.get_or_insert((cancel, confirm)), (cancel, confirm));
                    if frame > 0 {
                        let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Text(t) if t.galley.job.text == warning => Some((t, shape.clip_rect)),
                            _ => None,
                        }).expect("painted full Stop warning");
                        let row = text.galley.rows.last().expect("final warning row");
                        let logical = row.rect().translate(text.pos.to_vec2());
                        let ink = row.visuals.mesh_bounds.translate((text.pos + row.pos.to_vec2()).to_vec2());
                        assert!(!text.galley.elided);
                        assert!(clip.expand(0.01).contains_rect(logical),
                            "full final warning row at {s}/{text_pct}: row={logical:?} clip={clip:?}");
                        assert!(!ink.is_positive() || clip.expand(0.01).contains_rect(ink),
                            "full final warning ink at {s}/{text_pct}: ink={ink:?} clip={clip:?}");
                        assert!(clip.bottom() <= cancel.top().min(confirm.top()));
                        assert!(scroll.pos > 0.0);
                        assert_eq!(*first_scroll.get_or_insert(scroll.pos), scroll.pos);
                    }
                }
            }
        }
    }

    #[test]
    fn w46_compact_exit_review_keeps_a_complete_line_and_fixed_actions() {
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            // Keep room for the normal hit height plus one text row, not for
            // both full-size padding margins and the original footer gap.
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(380.0, 116.0 * scale));
            let mut spec = restart_confirm_spec();
            spec.title = "Quit Aurora?".to_owned();
            let heading = spec.title.to_uppercase();
            let name = format!("{} LAST", "Very-long.synthetic-北站_".repeat(45));
            spec.body_lines = vec![name.clone()];
            spec.warning_callout = None;
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut footer = None;

            for (frame, delta) in [0.0, 20_000.0, 0.0].into_iter().enumerate() {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, false);
                    let outcome = draw_confirm_modal(
                        ui, &mut focus, &mut scroll, screen, scale, 1.0, delta, true, &spec,
                    );
                    assert!(!outcome.cancel_activated && !outcome.confirm_activated);
                    let cancel = ui.ctx().read_response(spec.cancel_id).expect("live Cancel");
                    let confirm = ui.ctx().read_response(spec.confirm_id).expect("live action");
                    assert!(screen.contains_rect(cancel.rect) && screen.contains_rect(confirm.rect));
                    assert!(cancel.rect.right() < confirm.rect.left());
                    assert_eq!(*footer.get_or_insert((cancel.rect, confirm.rect)), (cancel.rect, confirm.rect));
                });
                textures.finish(&mut out);
                let sought = if frame == 0 { &heading } else { &name };
                let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text.as_str() == sought.as_str() => {
                        Some((text, shape.clip_rect))
                    }
                    _ => None,
                }).expect("production disclosure paint");
                let bottom = text.pos.y + text.galley.size().y;
                assert!(clip.top() < bottom && bottom <= clip.bottom() + 1.0, "review endpoint at {scale}");
                assert!(clip.bottom() <= footer.unwrap().0.top(), "text cannot overlay actions");
                assert!(!text.galley.elided);
                if frame > 0 {
                    assert!(scroll.pos > 0.0 && scroll.target == scroll.pos);
                }
            }
        }
    }

    #[test]
    fn w52_scale_exit_long_title_scroll_keeps_complete_actions_and_blocks_old_press() {
        for scale in [1.0, 1.15, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(pos2(10.0, 12.0), vec2(380.0, 144.0 * scale));
            let mut spec = restart_confirm_spec();
            spec.title = "Synthetic long game title ".repeat(18);
            let heading = spec.title.to_uppercase();
            let tail = "Last line of synthetic disclosure".to_owned();
            spec.body_lines = vec![tail.clone()];
            spec.warning_callout = None;
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut footer = None;
            for (frame, delta) in [0.0, 20_000.0, 0.0].into_iter().enumerate() {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    if frame == 1 { focus.current = Some(spec.confirm_id); }
                    if frame == 2 { focus.current = Some(spec.cancel_id); }
                    focus.begin(ui, None, frame != 0);
                    let outcome = draw_confirm_modal(
                        ui, &mut focus, &mut scroll, screen, scale, 1.0, delta, true, &spec,
                    );
                    assert!(!outcome.confirm_activated, "a reading press is not approval");
                    assert_eq!(outcome.cancel_activated, frame == 2);
                    if frame == 0 { assert_eq!(focus.current, Some(spec.cancel_id)); }
                    let cancel = ui.ctx().read_response(spec.cancel_id).expect("complete Cancel");
                    let confirm = ui.ctx().read_response(spec.confirm_id).expect("complete affirmative button");
                    assert!(screen.contains_rect(cancel.rect) && screen.contains_rect(confirm.rect));
                    assert!(cancel.rect.right() < confirm.rect.left());
                    assert_eq!(cancel.interact_rect, cancel.rect);
                    assert_eq!(confirm.interact_rect, confirm.rect);
                    let pair = (cancel.rect, confirm.rect);
                    assert_eq!(*footer.get_or_insert(pair), pair);
                });
                textures.finish(&mut out);
                let sought = if frame == 0 { &heading } else { &tail };
                let (shape, clip) = out.shapes.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(text) if text.galley.job.text.as_str() == sought.as_str() => {
                        Some((text, entry.clip_rect))
                    }
                    _ => None,
                }).expect("actual disclosure paint");
                assert!(!shape.galley.elided);
                assert!(clip.bottom() < footer.unwrap().0.top());
                if frame == 0 {
                    assert!(shape.galley.rows.len() > 3, "the heading must actually wrap");
                } else {
                    assert!(shape.pos.y >= clip.top() && shape.pos.y + shape.galley.size().y <= clip.bottom() + 1.0);
                    assert!(scroll.pos > 0.0 && scroll.target == scroll.pos);
                }
            }
        }
    }

    #[test]
    fn w52_stop_review_requires_current_complete_copy_and_fixed_actions() {
        for s in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(pos2(22.0, 14.0), vec2(720.0, 247.0 * s));
            let mut spec = restart_confirm_spec();
            spec.title = "Stop game".into();
            spec.confirm_label = "Stop game".into();
            spec.body_lines = vec!["Fixture game".into(), "Normal exit is available.".into()];
            spec.warning_callout = None;
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut run = |time, spec: &SpConfirmModalSpec, delta, press, cancel| {
                let mut shown = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), focused: true, ..Default::default()
                }, |ui| {
                    focus.current = Some(if cancel { spec.cancel_id } else { spec.confirm_id });
                    focus.begin(ui, None, press);
                    let result = draw_stop_confirm_modal(
                        ui, &mut focus, &mut scroll, screen, s, 1.0, delta, true, spec,
                        Some(Id::unique("synthetic-stop-review")),
                    );
                    if result.1 {
                        let cancel = ui.ctx().read_response(spec.cancel_id).expect("live Cancel");
                        let confirm = ui.ctx().read_response(spec.confirm_id).expect("live Stop");
                        assert!(screen.contains_rect(cancel.rect) && screen.contains_rect(confirm.rect));
                        assert_eq!(cancel.rect, cancel.interact_rect);
                        assert_eq!(confirm.rect, confirm.interact_rect);
                    }
                    shown = Some(result);
                });
                textures.finish(&mut out);
                shown.unwrap()
            };
            assert!(!run(1.0, &spec, 0.0, false, true).1);
            assert!(run(1.55, &spec, 0.0, false, true).1, "fully shown compact review at {s}");
            assert!(run(1.58, &spec, 0.0, true, false).0.confirm_activated);
            let long = "Synthetic exit failure details. ".repeat(120) + "LAST";
            spec.body_lines.push(long);
            let replaced = run(1.60, &spec, 0.0, true, false);
            assert!(!replaced.1 && !replaced.0.confirm_activated);
            let scrolled = run(2.15, &spec, 80_000.0, true, false);
            assert!(!scrolled.1 && !scrolled.0.confirm_activated);
            let cancel = run(2.18, &spec, 0.0, true, true);
            assert!(!cancel.1 && !cancel.0.confirm_activated && cancel.0.cancel_activated);
        }
    }

    #[test]
    fn w52_guide_stop_information_one_fixed_back_for_long_copy_and_fresh_touch() {
        for s in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(pos2(22.0, 14.0), vec2(720.0, 247.0 * s));
            let mut spec = restart_confirm_spec();
            spec.title = "Exit status".into();
            spec.body_lines = vec!["Synthetic exit detail. ".repeat(120) + "LAST"];
            spec.warning_callout = None;
            spec.cancel_label = "Back".into();
            spec.destructive = false;
            let mut focus = Focus::default();
            focus.current = Some(spec.confirm_id);
            let mut scroll = Scroller::default();
            let mut run = |time, delta, press, armed, events| {
                let mut drawn = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), focused: true, events,
                    ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    let result = draw_stop_information_modal(
                        ui, &mut focus, &mut scroll, screen, s, 1.0, delta, true, &spec,
                        Id::unique("guide-info-fixture"), armed,
                    );
                    assert!(!result.0.confirm_activated);
                    assert!(ui.ctx().read_response(spec.confirm_id).is_none());
                    assert_eq!(focus.current, Some(spec.cancel_id));
                    let rect = ui.ctx().read_response(spec.cancel_id).map(|r| r.rect);
                    drawn = Some((result, rect, scroll.pos));
                });
                textures.finish(&mut out);
                drawn.unwrap()
            };
            assert!(!run(1.0, 0.0, true, false, vec![]).0.0.cancel_activated);
            let ((shown, live), unarmed, _) = run(1.55, 0.0, false, false, vec![]);
            assert!(live && !shown.cancel_activated);
            assert!(unarmed.is_none(), "visible disclosure is not yet an input target");
            let ((armed, live), rect, _) = run(1.57, 0.0, false, true, vec![]);
            assert!(live && !armed.cancel_activated);
            let rect = rect.expect("the only fixed action");
            assert!(screen.contains_rect(rect));
            let ((reading, _), _, offset) = run(1.60, 80_000.0, true, true, vec![]);
            assert!(offset > 0.0 && !reading.cancel_activated, "scroll cannot spend A");
            let ((settled, live), scrolled_rect, _) = run(1.62, 0.0, false, true, vec![]);
            assert!(live && !settled.cancel_activated);
            assert_eq!(scrolled_rect, Some(rect));
            assert!(!run(1.63, 0.0, true, false, vec![]).0.0.cancel_activated);
            assert!(run(1.68, 0.0, true, true, vec![]).0.0.cancel_activated);

            let pos = rect.center();
            let touch = |pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(3),
                    id: egui::TouchId(4),
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                    pos, force: None,
                },
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            assert!(!run(1.75, 0.0, false, false, touch(true)).0.0.cancel_activated);
            assert!(!run(1.78, 0.0, false, true, touch(false)).0.0.cancel_activated);
            run(1.82, 0.0, false, true, vec![]);
            assert!(!run(1.85, 0.0, false, true, touch(true)).0.0.cancel_activated);
            assert!(run(1.89, 0.0, false, true, touch(false)).0.0.cancel_activated);
        }
    }

    #[test]
    fn w52_stop_long_title_fixed_actions_and_same_copy_replacement_at_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(pos2(22.0, 14.0), vec2(720.0, 370.5));
        let mut spec = restart_confirm_spec();
        spec.title = "Stop game".into();
        spec.confirm_label = "Stop game".into();
        spec.body_lines = vec!["A long synthetic game title ".repeat(80), "Normal exit is available.".into()];
        spec.warning_callout = None;
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut run = |time, scope, press, cancel, delta, check_actions| {
            let mut shown = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), focused: true, ..Default::default()
            }, |ui| {
                focus.current = Some(if cancel { spec.cancel_id } else { spec.confirm_id });
                focus.begin(ui, None, press);
                let result = draw_stop_confirm_modal(
                    ui, &mut focus, &mut scroll, screen, 1.5, 1.0, delta, true, &spec, Some(scope),
                );
                if check_actions {
                    let left = ui.ctx().read_response(spec.cancel_id).expect("live Cancel");
                    let right = ui.ctx().read_response(spec.confirm_id).expect("live Stop");
                    for button in [&left, &right] {
                        assert!(button.rect.is_positive() && screen.contains_rect(button.rect));
                        assert_eq!(button.rect, button.interact_rect);
                    }
                    assert!(left.rect.right() < right.rect.left(), "independent fixed actions");
                }
                shown = Some(result);
            });
            textures.finish(&mut out);
            shown.unwrap()
        };
        let old = Id::unique("synthetic-stop-old-instance");
        let new = Id::unique("synthetic-stop-new-instance");
        assert!(!run(1.0, old, false, true, 0.0, false).1);
        let (_, complete) = run(1.55, old, false, true, 0.0, true);
        assert!(!complete, "the full long title is not magically disclosed");
        let scrolled = run(1.6, old, true, false, 80_000.0, true);
        assert!(!scrolled.1 && !scrolled.0.confirm_activated);
        // Same copy with a new opening identity cannot replay a prior press.
        let replaced = run(1.7, new, true, false, 0.0, false);
        assert!(!replaced.0.confirm_activated);
        assert!(!run(2.25, new, false, true, 0.0, false).1);
        let cancel = run(2.3, new, true, true, 0.0, true);
        assert!(cancel.0.cancel_activated && !cancel.0.confirm_activated);
    }

    #[test]
    fn w52_compact_confirm_uses_live_clip_and_keyboard_without_cropping_actions() {
        let cases = [0.85, 1.0, 1.15, 1.25, 1.42, 1.5].map(|s| (s, 0.0, 116.0));
        // A fractional nested viewport forces the footer's inverse arithmetic
        // to round differently. Both real actions must still be registered.
        for (scale, inset, height_at_1x) in cases.into_iter().chain([(1.15, 31.3, 87.0)]) {
            for presentation in [ConfirmPresentation::Standard, ConfirmPresentation::Uninstall] {
                for keyboard_at_top in [None, Some(false), Some(true)] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 450.0));
                    let box_height = height_at_1x * scale;
                    let top = screen.top() + inset;
                    let bottom = screen.bottom() - inset;
                    let left = screen.left() + 18.0;
                    let right = screen.right() - 22.0;
                    let live = match keyboard_at_top {
                        Some(true) => Rect::from_min_max(
                            pos2(left, bottom - box_height), pos2(right, bottom),
                        ),
                        _ => Rect::from_min_max(pos2(left, top), pos2(right, top + box_height)),
                    };
                    let owner_clip = if keyboard_at_top.is_some() {
                        Rect::from_min_max(pos2(left, top), pos2(right, bottom))
                    } else { live };
                    let keyboard = keyboard_at_top.map(|top| {
                        if top {
                            Rect::from_min_max(screen.min, pos2(screen.right(), live.top()))
                        } else {
                            Rect::from_min_max(pos2(screen.left(), live.bottom()), screen.max)
                        }
                    });
                    let mut spec = restart_confirm_spec();
                    spec.title = "Review device and path".to_owned();
                    let path = format!("synthetic/{}/END-E52", "long-\u{5317}\u{7ad9}-".repeat(100));
                    let error = "Test device E-27: finish".to_owned();
                    spec.body_lines = vec![path, error.clone()];
                    spec.warning_callout = None;
                    let mut focus = Focus::default();
                    let mut scroll = Scroller::default();
                    let mut footer = None;
                    for (frame, delta) in [0.0, 20_000.0, 0.0].into_iter().enumerate() {
                        let mut samples = Vec::new();
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), focused: true, ..Default::default()
                        }, |ui| {
                            ui.set_clip_rect(owner_clip);
                            if let Some(keyboard) = keyboard {
                                crate::bigpicture::osk::reserve_keyboard_rect(ui.ctx(), keyboard);
                            }
                            focus.begin(ui, None, false);
                            let hit = draw_confirm_modal_with_style(
                                ui, &mut focus, &mut scroll, screen, scale, 1.0, delta, true,
                                &spec, presentation, Some(Id::new("synthetic reviewed copy")),
                            );
                            samples.push((hit, focus.current, ui.ctx().read_response(spec.cancel_id),
                                ui.ctx().read_response(spec.confirm_id)));
                        });
                        textures.finish(&mut out);
                        assert!(!samples.is_empty(), "modal drawn");
                        for (hit, current, cancel, action) in samples {
                            assert!(!hit.cancel_activated && !hit.confirm_activated);
                            assert_eq!(current, Some(spec.cancel_id));
                            let cancel = cancel.expect("live cancel");
                            let action = action.expect("live action");
                            assert!(live.contains_rect(cancel.rect) && live.contains_rect(action.rect));
                            assert!(cancel.rect.right() <= action.rect.left());
                            assert_eq!(cancel.interact_rect, cancel.rect);
                            assert_eq!(action.interact_rect, action.rect);
                            let pair = (cancel.rect, action.rect);
                            assert_eq!(*footer.get_or_insert(pair), pair);
                        }
                        let sought = if frame == 0 { "REVIEW DEVICE AND PATH" } else { error.as_str() };
                        let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.job.text.as_str() == sought =>
                                Some((text, shape.clip_rect)),
                            _ => None
                        }).expect("production disclosure text");
                        let bottom = text.pos.y + text.galley.size().y;
                        assert!(text.pos.y >= clip.top() - 1.0 && bottom <= clip.bottom() + 1.0,
                            "complete disclosure line at {scale}, frame {frame}");
                        let (cancel, action) = footer.expect("live footer");
                        assert!(live.contains_rect(clip) && clip.bottom() <= cancel.top(),
                            "disclosure outside owner or over Cancel: scale={scale} frame={frame} inset={inset} clip={clip:?} cancel={cancel:?}");
                        assert!(clip.bottom() <= action.top(),
                            "disclosure over Confirm: scale={scale} frame={frame} inset={inset} clip_bottom={} confirm_top={}", clip.bottom(), action.top());
                        assert!(!text.galley.elided);
                    }
                }
            }
        }
    }

    #[test]
    fn w52_compact_confirm_long_heading_exposes_every_row_without_moving_actions() {
        let scale = 1.5;
        for presentation in [ConfirmPresentation::Standard, ConfirmPresentation::Uninstall] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 450.0));
            let live = Rect::from_min_max(pos2(18.0, 0.0), pos2(598.0, 116.0 * scale));
            let owner_clip = Rect::from_min_max(live.min, pos2(live.right(), screen.bottom()));
            let keyboard = Rect::from_min_max(pos2(screen.left(), live.bottom()), screen.max);
            let mut spec = restart_confirm_spec();
            spec.title = "Verify the precise device and path before changing the selected copy ".repeat(7)
                + "Final heading marker";
            let heading = spec.title.to_uppercase();
            let error = "Synthetic final action detail".to_owned();
            spec.body_lines = vec![error.clone()];
            spec.warning_callout = None;
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut footer = None;
            let mut row_tops: Vec<f32> = Vec::new();
            let mut frame = 0;
            loop {
                let at_tail = frame > 0 && frame == row_tops.len();
                let delta = if frame == 0 { 0.0 } else if at_tail { 20_000.0 }
                    else { row_tops[frame] - row_tops[frame - 1] };
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(owner_clip);
                    crate::bigpicture::osk::reserve_keyboard_rect(ui.ctx(), keyboard);
                    focus.begin(ui, None, false);
                    let hit = draw_confirm_modal_with_style(
                        ui, &mut focus, &mut scroll, screen, scale, 1.0, delta, true,
                        &spec, presentation, Some(Id::new("synthetic reviewed long heading")),
                    );
                    assert!(!hit.cancel_activated && !hit.confirm_activated);
                    assert_eq!(focus.current, Some(spec.cancel_id));
                    let cancel = ui.ctx().read_response(spec.cancel_id).expect("live Cancel");
                    let action = ui.ctx().read_response(spec.confirm_id).expect("live action");
                    assert!(live.contains_rect(cancel.rect) && live.contains_rect(action.rect));
                    assert_eq!(cancel.interact_rect, cancel.rect);
                    assert_eq!(action.interact_rect, action.rect);
                    assert!(cancel.rect.right() <= action.rect.left());
                    assert_eq!(*footer.get_or_insert((cancel.rect, action.rect)), (cancel.rect, action.rect));
                });
                textures.finish(&mut out);
                let sought = if at_tail { error.as_str() } else { heading.as_str() };
                let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == sought => Some((text, shape.clip_rect)),
                    _ => None,
                }).expect("production unelided disclosure");
                assert!(!text.galley.elided);
                let (cancel, _) = footer.unwrap();
                assert!(live.contains_rect(clip) && clip.bottom() <= cancel.top());
                if frame == 0 {
                    row_tops = text.galley.rows.iter().map(|row| row.pos.y).collect();
                    assert!(row_tops.len() > 2);
                    assert!(text.galley.size().y > live.height() - cancel.height(),
                        "fixture is genuinely taller than the available review space");
                }
                if at_tail {
                    assert!(scroll.pos > 0.0);
                    assert!(text.pos.y >= clip.top() - 1.0
                        && text.pos.y + text.galley.size().y <= clip.bottom() + 1.0);
                    break;
                }
                let row = &text.galley.rows[frame];
                let logical = row.rect().translate(text.pos.to_vec2());
                let ink = row.visuals.mesh_bounds.translate((text.pos + row.pos.to_vec2()).to_vec2());
                assert!(clip.expand(1.0).contains_rect(logical), "full heading row {frame}");
                assert!(!ink.is_positive() || clip.expand(1.0).contains_rect(ink),
                    "full heading ink {frame}");
                frame += 1;
            }
        }
    }

    #[test]
    fn w52_unreadable_confirm_consumes_affirmative_and_preserves_cancel() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 450.0));
        let short = Rect::from_min_size(screen.min, vec2(620.0, 80.0));
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut spec = restart_confirm_spec();
        spec.body_lines = vec!["synthetic warning E-52".repeat(80)];
        for (bounds, focused, press, cancel, confirm) in [
            (short, spec.confirm_id, false, false, false),
            (short, spec.confirm_id, true, false, false),
            (short, spec.cancel_id, true, true, false),
            (screen, spec.confirm_id, true, false, false), // new geometry has not been reviewed
            (screen, spec.confirm_id, false, false, false),
            (screen, spec.confirm_id, true, false, true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(bounds);
                focus.current = Some(focused);
                focus.begin(ui, None, press);
                let hit = draw_confirm_modal(ui, &mut focus, &mut scroll, screen, 1.5, 1.0, 0.0, true, &spec);
                assert_eq!((hit.cancel_activated, hit.confirm_activated), (cancel, confirm));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w50_keyboard_pages_long_exit_copy_without_arming_the_footer() {
        use egui::{Event, Key, Modifiers};

        for (heading, copy) in [
            ("退出 Aurora？", "这个合成测试的下载仍在进行。这里只核对离线对话的正文。"),
            ("Выйти из Aurora?", "Проверка показывает длинное предупреждение о приостановке загрузки. "),
        ] {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 330.0));
                let mut spec = restart_confirm_spec();
                spec.title = heading.to_owned();
                let body = format!("{} END", copy.repeat(14));
                spec.body_lines = vec![body.clone()];
                spec.warning_callout = None;
                let mut focus = Focus::default();
                let mut scroll = Scroller::default();
                let mut footer_rects = None;
                let mut tail_seen = false;

                for frame in 0..80 {
                    let key_edge = |key, pressed: bool| Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    };
                    let page_down = (4..44).contains(&frame);
                    let page_up = (46..78).contains(&frame);
                    let events = if page_down || page_up {
                        vec![key_edge(if page_down { Key::PageDown } else { Key::PageUp }, frame % 2 == 0)]
                    } else { Vec::new() };
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, events, ..Default::default()
                    }, |ui| {
                        // As in production, global keyboard routing consumes each mapped key.
                        let _ = crate::bigpicture::input::keyboard(ui.ctx(), false);
                        let coincident_confirm = frame == 4;
                        if coincident_confirm {
                            focus.current = Some(spec.confirm_id);
                        } else if frame == 5 {
                            focus.current = Some(spec.cancel_id);
                        }
                        focus.begin(ui, None, coincident_confirm);
                        let result = draw_confirm_modal(ui, &mut focus, &mut scroll, screen,
                            scale, 1.0, 0.0, true, &spec);
                        assert!(!result.confirm_activated && !result.cancel_activated);
                        if frame > 2 {
                            let cancel = ui.ctx().read_response(spec.cancel_id).expect("visible Cancel");
                            let confirm = ui.ctx().read_response(spec.confirm_id).expect("visible confirmation");
                            assert!(screen.contains_rect(cancel.rect) && screen.contains_rect(confirm.rect));
                            assert_eq!(*footer_rects.get_or_insert((cancel.rect, confirm.rect)), (cancel.rect, confirm.rect));
                            if !coincident_confirm { assert_eq!(focus.current, Some(spec.cancel_id)); }
                        }
                    });
                    textures.finish(&mut out);
                    if let Some((text, clip)) = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == body => Some((text, shape.clip_rect)),
                        _ => None,
                    }) {
                        assert!(!text.galley.elided);
                        let tail = text.pos.y + text.galley.size().y;
                        tail_seen |= scroll.pos > 0.0 && tail > clip.top() && tail <= clip.bottom() + 1.0;
                    }
                }
                assert!(tail_seen, "Page Down must expose the last disclosure line at {scale}");
                assert_eq!(scroll.pos, 0.0, "Page Up must return to the start at {scale}");
            }
        }
    }

    #[test]
    fn w46_exit_review_replacement_discards_old_scroll_and_cancel_is_default() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(490.0, 286.0));
        let mut original = restart_confirm_spec();
        original.title = "A download is in progress".to_owned();
        original.body_lines = Vec::new();
        original.warning_callout = Some("First fixture download notice. ".repeat(150));
        let mut next = original.clone();
        next.warning_callout = Some("Other fixture download notice. ".repeat(150));
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();

        for (frame, delta) in [0.0, 20_000.0, 50.0, 0.0, 80.0].into_iter().enumerate() {
            let spec = if frame < 2 { &original } else { &next };
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                if frame == 2 { focus.current = Some(spec.confirm_id); }
                focus.begin(ui, None, frame == 2);
                let outcome = draw_confirm_modal(
                    ui, &mut focus, &mut scroll, screen, 1.42, 1.0, delta, true, spec,
                );
                assert!(!outcome.cancel_activated && !outcome.confirm_activated);
                assert_eq!(focus.current, Some(spec.cancel_id));
                assert!(!focus.take_press(), "old press cannot survive a disclosure replacement");
            });
            textures.finish(&mut out);
            if matches!(frame, 1 | 4) {
                assert!(scroll.pos > 0.0, "body keeps normal scrolling");
            } else {
                assert_eq!(scroll.pos, 0.0, "new disclosure starts at the top");
                assert_eq!(scroll.target, 0.0);
            }
        }
    }

    #[test]
    fn w52_review_wheel_has_one_owner_and_keeps_event_free_inertia() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(640., 400.));
        for (raw, smooth, expected) in [(true, -6., 6.), (false, -3., 3.), (true, 0., 24.)] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(bounds), focused: true,
                events: vec![egui::Event::PointerMoved(bounds.center())], ..Default::default()
            }, |ui| {
                ui.input_mut(|i| {
                    i.smooth_scroll_delta.y = smooth;
                    if raw {
                        i.events.push(egui::Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Point, delta: vec2(0., -24.),
                            phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                });
                assert_eq!(take_confirm_wheel(ui, bounds, 1.5), expected);
                assert_eq!(take_confirm_wheel(ui, bounds, 1.5), 0.);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_reading_long_disclosure_does_not_confirm_or_replay() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(510., 320.));
        let mut spec = restart_confirm_spec();
        spec.body_lines.push("Long disclosure in the scrollable review. ".repeat(90));
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        for frame in 0..7 {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(bounds), focused: true, ..Default::default()
            }, |ui| {
                if frame == 4 { focus.current = Some(spec.confirm_id); }
                focus.begin(ui, None, frame == 4);
                let movement = if frame == 4 { 30.0 } else { 0.0 };
                let result = draw_confirm_modal(ui, &mut focus, &mut scroll, bounds, 1.5, 1.0, movement, true, &spec);
                assert!(!result.confirm_activated && !result.cancel_activated);
                if frame >= 4 {
                    assert!(scroll.pos > 0.0);
                    assert!(!focus.take_press());
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_standard_actions_keep_full_translations_across_dpi_and_auto_return() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(510., 320.));
        let mut spec = restart_confirm_spec();
        spec.cancel_label = "Abbrechen".into();
        spec.confirm_label = "Aurora neu starten".into();
        spec.confirm_icon = Some(icons::WARNING);
        let mut focus = Focus::default();
        for ppp in [1.0, 2.0] {
            for s in [0.85, 1.0, 1.15, 1.25, 1.3, 1.5, 1.42] {
                let row = Rect::from_min_size(pos2(50., 180.), vec2(410., modal_button_height(s)));
                let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                let mut out = ctx.run_ui(raw, |ui| {
                    assert!((ui.ctx().pixels_per_point() - ppp).abs() < 0.01);
                    focus.current = Some(spec.cancel_id);
                    focus.begin(ui, None, false);
                    let (result, _) = paint_cancel_confirm_pair(ui, &mut focus, screen, row,
                        spec.cancel_id, &spec.cancel_label, spec.confirm_id, spec.confirm_icon, &spec.confirm_label,
                        true, true, true, s, ConfirmPresentation::Standard, false);
                    assert!(!result.confirm_activated);
                });
                textures.finish(&mut out);
                for label in [&spec.cancel_label, &spec.confirm_label] {
                    let found = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text.as_str() == label.as_str() => Some(t),
                        _ => None,
                    }).expect("painted full action");
                    assert!(!found.galley.elided);
                    assert!(row.expand(1.).contains_rect(Rect::from_min_size(found.pos, found.galley.size())));
                }
            }
        }
    }

    #[test]
    fn w52_unreadable_standard_action_cannot_spend_or_replay_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let spec = restart_confirm_spec();
        let mut focus = Focus::default();
        let row = Rect::from_min_size(pos2(50., 180.), vec2(410., 72.));
        let impossible = "long".repeat(150);
        for (label, pressed, allowed) in [
            (impossible.as_str(), true, false),
            (spec.confirm_label.as_str(), false, false),
            (spec.confirm_label.as_str(), true, true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen()), focused: true, ..Default::default()
            }, |ui| {
                focus.current = Some(spec.confirm_id);
                focus.begin(ui, None, pressed);
                let (result, _) = paint_cancel_confirm_pair(ui, &mut focus, screen(), row,
                    spec.cancel_id, &spec.cancel_label, spec.confirm_id, None, label, true, true, true,
                    1.5, ConfirmPresentation::Standard, false);
                assert_eq!(result.confirm_activated, allowed);
                assert!(!result.cancel_activated);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m41w_standard_quit_cancel_requires_release_in_the_current_complete_button() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let spec = SpConfirmModalSpec {
            title: "Quit Aurora?".into(), body_lines: vec!["Quit the client?".into()],
            warning_callout: None, cancel_id: menu_id("cancel"), cancel_label: "Cancel".into(),
            confirm_id: menu_id("confirm-client-quit"), confirm_icon: Some(icons::SIGN_OUT),
            confirm_label: "Quit Aurora".into(), destructive: true,
        };
        let first = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 640.0));
        let taller = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let edge = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut frame = |bounds, events| {
            let mut outcome = None;
            let mut raw = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(bounds), events, focused: true, ..Default::default()
            }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, false);
                outcome = Some(draw_confirm_modal(ui, &mut focus, &mut scroll, bounds,
                    1.0, 1.0, 0.0, true, &spec));
                raw = ui.ctx().read_response(spec.cancel_id).zip(ui.ctx().read_response(spec.confirm_id));
            });
            textures.finish(&mut out);
            let (cancel, confirm) = raw.expect("both real Standard buttons are registered");
            assert!(bounds.contains_rect(cancel.rect) && cancel.rect == cancel.interact_rect);
            assert!(bounds.contains_rect(confirm.rect) && confirm.rect == confirm.interact_rect);
            let outcome = outcome.unwrap();
            assert!(!outcome.confirm_activated && !outcome.dismissed_outside);
            (outcome.cancel_activated, cancel, confirm.rect)
        };
        frame(first, vec![]);
        let (_, initial, _) = frame(first, vec![]);
        let old = initial.rect.center();
        let (cancelled, pressed, _) = frame(first, vec![Event::PointerMoved(old), edge(old, true)]);
        assert!(!cancelled && pressed.is_pointer_button_down_on());
        // Reflow the same open confirmation while the native mouse stays still.
        let (cancelled, moved, confirm) = frame(taller, vec![]);
        assert!(!cancelled && !moved.rect.contains(old) && !confirm.contains(old));
        let (stale, _, _) = frame(taller, vec![edge(old, false)]);
        assert!(!stale, "old up outside the current Cancel must not return to Power");
        let fresh = moved.rect.center();
        let (cancelled, pressed, _) = frame(taller, vec![Event::PointerMoved(fresh), edge(fresh, true)]);
        assert!(!cancelled && pressed.is_pointer_button_down_on());
        assert!(frame(taller, vec![edge(fresh, false)]).0, "fresh Cancel works without a dead frame");
        assert!(!frame(taller, vec![]).0, "one press produces one Cancel");
    }


    #[test]
    fn m49s_replaced_disclosure_retires_old_footer_touch_and_keeps_fresh_actions() {
        use egui::TouchPhase::{End, Start};

        for scale in [1.0_f32, 1.42, 1.5] {
            for (action, same_frame) in [(0, false), (1, false), (0, true), (1, true)] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let mut tracker = UninstallBodyTouch::default();
                let spec = restart_confirm_spec();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(680., 390.));
                let buttons = Rect::from_min_size(pos2(90., 280.), vec2(500., 48. * scale));
                let targets = confirm_button_rects(buttons, scale, ConfirmPresentation::Standard);
                let target = targets[action].center();
                let old = UninstallTouchView {
                    review: Id::new("synthetic-owner"),
                    disclosure: Id::new("earlier-status"),
                    body_clip: Rect::from_min_max(pos2(90., 60.), pos2(590., 260.)),
                    viewport: screen,
                    scale,
                    pixels_per_point: 1.,
                };
                let new = UninstallTouchView { disclosure: Id::new("updated-status"), ..old };
                let down = |id| vec![w18_touch(id, Start, target), w18_primary(true, target)];
                let up = |id| vec![w18_touch(id, End, target), w18_primary(false, target)];
                let frames = [vec![], vec![], down(41), vec![], up(41), down(42), up(42), vec![]];
                for (i, events) in frames.into_iter().enumerate() {
                    let mut result = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        focused: true, screen_rect: Some(screen), events, ..Default::default()
                    }, |ui| {
                        if i == 0 { focus.current = Some(spec.cancel_id); }
                        focus.begin(ui, None, false);
                        let frame = ui.ctx().cumulative_frame_nr();
                        let sample = ui.input(|input| {
                            let view = if i >= 3 { new } else { old };
                            let first = tracker.read(frame, view, true, true, &input.events);
                            // A retry can publish the replacement on the same input frame.
                            // It may revoke the edge, but not replay a native touch.
                            if same_frame && i == 2 {
                                tracker.read(frame, new, true, true, &input.events)
                            } else { first }
                        });
                        let (hit, _) = paint_cancel_confirm_pair(
                            ui, &mut focus, screen, buttons, spec.cancel_id, &spec.cancel_label,
                            spec.confirm_id, None, &spec.confirm_label, spec.destructive,
                            true, !sample.block_activation, scale, ConfirmPresentation::Standard,
                            sample.block_activation,
                        );
                        result = Some((sample, hit.cancel_activated, hit.confirm_activated));
                    });
                    textures.finish(&mut out);
                    let (sample, cancel, confirm) = result.unwrap();
                    if i == 4 {
                        assert!(sample.block_activation, "old footer up must retire after replacement: scale {scale} same_frame {same_frame}");
                    }
                    assert_eq!((cancel, confirm), (i == 6 && action == 0, i == 6 && action == 1),
                        "footer action at frame {i}: scale {scale} same_frame {same_frame}");
                }
            }
        }
    }


    #[test]
    fn m47u_fresh_touch_after_body_release_keeps_both_fixed_actions() {
        use egui::TouchPhase::{End, Move, Start};

        for scale in [0.85_f32, 1.0, 1.42, 1.5] {
            for action in [0, 1] {
                for gone in [false, true] {
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                    let mut focus = Focus::default();
                    let mut tracker = UninstallBodyTouch::default();
                    let spec = restart_confirm_spec();
                    let cancel = spec.cancel_id;
                    let confirm = spec.confirm_id;
                    let bounds = Rect::from_min_size(Pos2::ZERO, vec2(680., 360.));
                    let buttons = Rect::from_min_size(pos2(90., 270.), vec2(500., 48. * scale.max(1.)));
                    let body = Rect::from_min_max(pos2(90., 60.), pos2(590., 260.));
                    let targets = confirm_button_rects(buttons, scale, ConfirmPresentation::Standard);
                    let start = pos2(340., 200.);
                    let end = pos2(340., 160.);
                    let target = targets[action].center();
                    let view = UninstallTouchView {
                        review: cancel,
                        disclosure: confirm,
                        body_clip: body,
                        viewport: bounds,
                        scale,
                        pixels_per_point: 1.,
                    };
                    let mut drain = vec![w18_touch(1, End, end), w18_primary(false, end)];
                    let mut tap = vec![w18_touch(2, End, target), w18_primary(false, target)];
                    if gone {
                        drain.push(egui::Event::PointerGone);
                        tap.push(egui::Event::PointerGone);
                    }
                    // No idle paint between the body release and the next tap.
                    let frames = [
                        vec![],
                        vec![],
                        vec![w18_touch(1, Start, start), w18_primary(true, start)],
                        vec![w18_touch(1, Move, end), egui::Event::PointerMoved(end)],
                        drain,
                        vec![w18_touch(2, Start, target), w18_primary(true, target)],
                        tap,
                        vec![],
                        vec![],
                    ];
                    let mut settled = None;
                    let mut live_after_release = None;
                    let mut activations = Vec::new();
                    for (i, events) in frames.into_iter().enumerate() {
                        let mut out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(bounds),
                                focused: true,
                                events,
                                ..Default::default()
                            },
                            |ui| {
                                if i == 0 {
                                    focus.current = Some(cancel);
                                }
                                focus.begin(ui, None, false);
                                let frame = ui.ctx().cumulative_frame_nr();
                                let sample = ui.input(|input| {
                                    tracker.read(frame, view, true, true, &input.events)
                                });
                                let (hit, complete) = paint_cancel_confirm_pair(
                                    ui,
                                    &mut focus,
                                    bounds,
                                    buttons,
                                    cancel,
                                    &spec.cancel_label,
                                    confirm,
                                    None,
                                    &spec.confirm_label,
                                    true,
                                    true,
                                    i >= 1,
                                    scale,
                                    ConfirmPresentation::Standard,
                                    sample.block_activation,
                                );
                                if i == 3 {
                                    assert_eq!(sample.scroll, 40.);
                                }
                                if i == 4 {
                                    assert!(sample.block_activation && !complete);
                                }
                                if hit.cancel_activated || hit.confirm_activated {
                                    activations.push((
                                        i,
                                        hit.cancel_activated,
                                        hit.confirm_clicked_primary,
                                    ));
                                }
                            },
                        );
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        if i == 1 || i == 4 {
                            let live = [cancel, confirm].map(|id| {
                                crate::test_textures::last_pass_widget(&ctx, id)
                                    .filter(|widget| widget.enabled)
                                    .map(|widget| widget.interact_rect)
                            });
                            if i == 1 {
                                settled = Some(live);
                            } else {
                                live_after_release = Some(live);
                            }
                        }
                    }
                    assert_eq!(
                        activations,
                        vec![(6, action == 0, action == 1)],
                        "scale={scale} action={action} gone={gone} hit={live_after_release:?}",
                    );
                    assert!(settled.is_some_and(|hits| hits.iter().all(Option::is_some)));
                    assert_eq!(live_after_release, settled);
                }
            }
        }
    }

    #[test]
    fn w38_standard_cancel_does_not_execute_or_replay_a_from_a_clipped_row() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let spec = restart_confirm_spec();
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 400.0));
        let row = Rect::from_min_size(pos2(140.0, 270.0), vec2(360.0, 48.0));
        let clipped = Rect::from_min_max(bounds.min, pos2(bounds.right(), row.top() + 1.0));
        let mut focus = Focus::default();
        for (clip, press, allowed) in [(clipped, true, false), (bounds, false, false), (bounds, true, true)] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(bounds), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(clip);
                focus.current = Some(spec.cancel_id);
                focus.begin(ui, None, press);
                let (hit, _) = paint_cancel_confirm_pair(ui, &mut focus, bounds, row,
                    spec.cancel_id, &spec.cancel_label, spec.confirm_id, spec.confirm_icon, &spec.confirm_label,
                    spec.destructive, true, true, 1.0, ConfirmPresentation::Standard, false);
                assert_eq!(hit.cancel_activated, allowed);
                assert!(!hit.confirm_activated);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn steam_handoff_long_en_zh_review_scrolls_but_keeps_footer_at_auto_and_fixed_zoom() {
        use super::super::super::handoff::{Consent, Input};
        let title_en = format!("{}END EN", "A very long synthetic game title ".repeat(100));
        let title_zh = format!("{}末尾", "很长的合成游戏标题".repeat(140));
        let url = format!("https://fixture.invalid/{}?end=last", "samecontiguousword".repeat(120));
        for message in [&title_en, &title_zh, &url] {
            for zoom in [None, Some(1.0_f32), Some(1.25), Some(1.5)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let native = if zoom.is_none() { 1.42 } else { 1.0 };
                let effective_scale = native * zoom.unwrap_or(1.0);
                if let Some(zoom) = zoom {
                    ctx.set_zoom_factor(zoom);
                }
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 360.0) / effective_scale);
                let mut consent = Consent::default();
                let mut footer = (Rect::NOTHING, Rect::NOTHING);
                let mut initial_y = None;
                let mut body_pointer = None;
                let mut scrolled = false;
                let mut default_cancel_seen = false;
                for frame in 0..14 {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(frame as f64 * 0.033),
                        ..Default::default()
                    };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(native);
                    if frame == 6 && let Some(point) = body_pointer {
                        raw.events = vec![
                            egui::Event::PointerMoved(point),
                            egui::Event::MouseWheel {
                                unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -240.0),
                                phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ];
                    }
                    let mut out = ctx.run_ui(raw, |_| {
                        let mut input = Input::default();
                        let modal = draw_handoff_modal(
                            &ctx, Id::unique("scrolled-steam-handoff"),
                            "Open the official Steam client?", message, Some("End of review"), "Cancel", "Open Steam this time",
                            &mut input,
                        );
                        assert!(consent.decide_for_request(21, input, &modal, SpPalette::FOCUS_BG).is_none());
                        if frame >= 4 {
                            assert!((ctx.pixels_per_point() - effective_scale).abs() < 0.01);
                            let pair = (modal.inner.0.rect, modal.inner.1.rect);
                            assert!(ctx.content_rect().contains_rect(pair.0) && ctx.content_rect().contains_rect(pair.1));
                            assert!(modal.inner.0.interact_rect.contains_rect(pair.0));
                            assert!(modal.inner.1.interact_rect.contains_rect(pair.1));
                            assert!(pair.0.right() <= pair.1.left());
                            default_cancel_seen |= modal.inner.0.has_focus() && !modal.inner.1.has_focus();
                            if frame == 4 { footer = pair; } else { assert_eq!(footer, pair, "body must not move footer"); }
                        }
                    });
                    textures.finish(&mut out);
                    if frame >= 4 {
                        let (y, clip, height) = out.shapes.iter().find_map(|shape| {
                            let egui::Shape::Text(t) = &shape.shape else { return None };
                            (t.galley.job.text.as_str() == message.as_str())
                                .then_some((t.pos.y, shape.clip_rect, t.galley.size().y))
                        }).expect("actual long wrapped body paint");
                        assert!(height > clip.height(), "body must have a bounded scroll viewport");
                        assert!(clip.bottom() <= footer.0.top(), "body clip must end before the fixed footer");
                        if frame == 4 {
                            initial_y = Some(y);
                            body_pointer = Some(clip.center());
                        }
                        scrolled |= initial_y.is_some_and(|top| y < top - 4.0);
                    }
                }
                assert!(default_cancel_seen, "Cancel is the default action");
                assert!(scrolled, "a wheel over the review must move the long text only");
            }
        }
    }

    #[test]
    fn w52_handoff_compact_gap_yields_before_review_rows_and_full_action_ink() {
        let normal = handoff_review_space(260.0, 3.0, 88.0, 28.0);
        assert_eq!((normal.body_h, normal.button_h, normal.footer_gap), (143.0, 88.0, 20.0));

        // The old 20-point gap and nominal 16-point reservation cap the
        // action row at 83, even though full labels and a real line fit.
        let compact = handoff_review_space(128.0, 3.0, 88.0, 28.0);
        assert_eq!((compact.body_h, compact.button_h, compact.footer_gap), (28.0, 88.0, 3.0));

        // A truly tiny view cannot make the complete disclosure visible.
        // Cancel retains its minimum row; don't claim that consent can arm.
        let tiny = handoff_review_space(77.0, 3.0, 88.0, 28.0);
        assert_eq!((tiny.button_h, tiny.footer_gap), (48.0, 0.0));
        assert!(tiny.body_h < 28.0);
    }

    #[test]
    fn w52_handoff_pad_reads_past_long_heading_then_a_cancels_at_narrow_scale() {
        use crate::bigpicture::{BigPicture, Dir, Press, handoff::{Consent, Input}};
        let title = "Synthetic long review heading ".repeat(17);
        let heading = title.to_uppercase();
        let message = "Review the pending work before deciding.";
        let detail = "Synthetic disclosure end.";
        for (native, zoom) in [(1.42, 1.0), (1.0, 1.25), (1.0, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            ctx.set_zoom_factor(zoom);
            let bounds = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 360.0) / (native * zoom));
            let mut bp = BigPicture::default();
            bp.active = true;
            let mut consent = Consent::default();
            let mut fixed_actions = None;
            let mut heading_only = false;
            let mut body_visible = false;
            let mut detail_visible = false;
            let mut cancelled = false;
            let dt = 0.033;
            let settled = f64::from(ctx.global_style().animation_time) + 3.0 * dt;
            for frame in 0..170 {
                let should_cancel = detail_visible;
                if should_cancel {
                    bp.queued.push(Press::A);
                } else if frame >= 8 && frame % 5 == 3 {
                    bp.queued.push(Press::Move(Dir::Down));
                    if frame == 8 {
                        // A competing A in the reading batch cannot activate
                        // either action, and cannot leak into the next frame.
                        bp.queued.push(Press::A);
                    }
                }
                let mut input = Input::take(&mut bp);
                let mut decision = None;
                let mut raw = egui::RawInput {
                    screen_rect: Some(bounds),
                    focused: true,
                    time: Some(if frame < 3 { frame as f64 * dt } else { settled + (frame - 3) as f64 * dt }),
                    ..Default::default()
                };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(native);
                let mut out = ctx.run_ui(raw, |_| {
                    let modal = draw_handoff_modal(
                        &ctx, Id::unique("w52-narrow-handoff-pad"), &title, message, Some(detail),
                        "Keep Steam open", "Checked, exit Steam", &mut input,
                    );
                    decision = decision.or_else(|| {
                        consent.decide_for_request(52, std::mem::take(&mut input), &modal, SpPalette::FOCUS_BG)
                    });
                    if frame >= 5 {
                        let (back, open) = (&modal.inner.0, &modal.inner.1);
                        assert!(back.enabled() && open.enabled());
                        assert!(back.has_focus() && !open.has_focus());
                        assert!(ctx.content_rect().contains_rect(back.rect.union(open.rect)));
                        assert!(back.interact_rect.contains_rect(back.rect));
                        assert!(open.interact_rect.contains_rect(open.rect));
                        let pair = (back.rect, open.rect);
                        assert_eq!(*fixed_actions.get_or_insert(pair), pair);
                    }
                });
                textures.finish(&mut out);
                if should_cancel {
                    assert_eq!(decision, Some(false), "a fresh A stays on Cancel at {native} x {zoom}");
                    cancelled = true;
                    break;
                }
                assert!(decision.is_none(), "reading must not cancel or confirm");
                if frame >= 5 {
                    let painted = |copy: &str, full: bool| out.shapes.iter().any(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return false };
                        if text.galley.job.text.as_str() != copy { return false; }
                        let ink = text.galley.rect.translate(text.pos.to_vec2());
                        if full { shape.clip_rect.expand(0.5).contains_rect(ink) }
                        else { shape.clip_rect.intersects(ink) }
                    });
                    if frame < 8 {
                        heading_only |= painted(&heading, false) && !painted(message, false);
                    }
                    body_visible |= painted(message, true);
                    detail_visible |= body_visible && painted(detail, true);
                }
            }
            assert!(heading_only && body_visible && detail_visible && cancelled,
                "controller must read beyond the visible title and be able to cancel at {native} x {zoom}");
        }
    }

    #[test]
    fn w51_handoff_localized_actions_keep_all_ink_and_fixed_footer_at_narrow_scales() {
        use super::super::super::handoff::{Consent, Input};
        for (cancel, confirm) in [
            ("Keep Steam open", "Checked, exit Steam"),
            ("Не закрывать Steam", "Проверено, выйти из Steam"),
            ("Garder Steam ouvert", "Vérifié, quitter Steam"),
        ] {
            for (native, zoom) in [(1.42, 1.0), (1.0, 1.0), (1.0, 1.25), (1.0, 1.5)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                ctx.set_zoom_factor(zoom);
                let effective = native * zoom;
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 360.0) / effective);
                let title = "Exit the official Steam client?";
                let heading = title.to_uppercase();
                let message = "Synthetic pending sync review. ".repeat(30);
                let mut consent = Consent::default();
                let mut footer = None;
                let mut body_point = None;
                let mut initial_text_y = None;
                let mut scrolled = false;
                let mut read_to = 0.0_f32;
                let mut tail_visible = false;
                let mut wrapped = false;
                // Area measures invisibly, then fades in. Give Consent a complete,
                // fully opaque layout pass before checking its default focus.
                let dt = 0.033;
                let settled = f64::from(ctx.global_style().animation_time) + 3.0 * dt;
                for frame in 0..128 {
                    let time = if frame < 3 { frame as f64 * dt } else { settled + (frame - 3) as f64 * dt };
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen), time: Some(time), ..Default::default()
                    };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(native);
                    if frame >= 7 && let Some(point) = body_point {
                        raw.events = vec![
                            egui::Event::PointerMoved(point),
                            egui::Event::MouseWheel {
                                unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -16.0),
                                phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ];
                    }
                    let mut rects = None;
                    let mut out = ctx.run_ui(raw, |_| {
                        let mut input = Input::default();
                        let modal = draw_handoff_modal(
                            &ctx, Id::unique("w51-handoff-localized-actions"),
                            title, &message, None, cancel, confirm, &mut input,
                        );
                        assert!(consent.decide_for_request(21, input, &modal, SpPalette::FOCUS_BG).is_none());
                        if frame == 1 {
                            assert!(!modal.inner.1.enabled(), "no consent during the native fade");
                        }
                        if frame >= 4 {
                            assert!((ctx.pixels_per_point() - effective).abs() < 0.01);
                            assert!(modal.inner.0.enabled() && modal.inner.1.enabled());
                            let pair = (modal.inner.0.rect, modal.inner.1.rect);
                            assert!(ctx.content_rect().contains_rect(pair.0) && ctx.content_rect().contains_rect(pair.1));
                            assert!(modal.inner.0.interact_rect.contains_rect(pair.0));
                            assert!(modal.inner.1.interact_rect.contains_rect(pair.1));
                            assert!(pair.0.right() <= pair.1.left());
                            assert_eq!(pair.0.height(), pair.1.height());
                            assert!(modal.inner.0.has_focus() && !modal.inner.1.has_focus());
                            assert_eq!(*footer.get_or_insert(pair), pair, "scroll cannot move the action row");
                            rects = Some(pair);
                        }
                    });
                    textures.finish(&mut out);
                    if let Some((left, right)) = rects {
                        for (label, rect) in [(cancel, left), (confirm, right)] {
                            let (galley, clip, pos) = out.shapes.iter().find_map(|shape| {
                                let egui::Shape::Text(text) = &shape.shape else { return None };
                                (text.galley.job.text == label).then_some((&text.galley, shape.clip_rect, text.pos))
                            }).expect("actual complete action label paint");
                            assert!(!galley.elided, "action meaning must not be ellipsized: {label}");
                            let ink_rect = galley.rect.translate(pos.to_vec2());
                            assert!(rect.expand(0.5).contains_rect(ink_rect));
                            assert!(clip.expand(0.5).contains_rect(ink_rect));
                            wrapped |= galley.rows.len() > 1;
                        }
                        // egui culls a Label entirely outside its ScrollArea.
                        // The heading and message are separate labels. Start
                        // the wheel over whichever is visible, then require
                        // uninterrupted coverage of the entire message.
                        let painted = |label: &str| out.shapes.iter().find_map(|shape| {
                            let egui::Shape::Text(text) = &shape.shape else { return None };
                            (text.galley.job.text == label).then_some((text, shape.clip_rect))
                        });
                        let body = painted(&message);
                        let (text, body_clip) = body.or_else(|| painted(&heading))
                            .expect("visible disclosure heading or message");
                        assert!(body_clip.is_positive() && !text.galley.elided);
                        assert!(body_clip.bottom() <= left.top());
                        body_point.get_or_insert(body_clip.center());
                        let ink = text.galley.rect.translate(text.pos.to_vec2());
                        assert!(ink.intersects(body_clip));
                        if body.is_none() {
                            assert!(initial_text_y.is_none(), "message disappeared while scrolling");
                            let gap = 12.0 + ctx.global_style().spacing.item_spacing.y;
                            assert!(ink.bottom() + gap + 1.0 >= body_clip.bottom(),
                                "message missing despite visible space below heading");
                        } else {
                            assert!(text.galley.rows.len() > 1 && ink.height() > body_clip.height());
                            let initial = *initial_text_y.get_or_insert(ink.top());
                            scrolled |= ink.top() < initial - 4.0;
                            assert!(body_clip.top() - ink.top() <= read_to + 1.0,
                                "wheel skipped part of the disclosure");
                            read_to = read_to.max(body_clip.bottom() - ink.top());
                            if ink.bottom() <= body_clip.bottom() + 1.0 {
                                tail_visible = true;
                                break;
                            }
                        }
                    }
                }
                assert!(scrolled && tail_visible, "actual wrapped disclosure must scroll to its end: {confirm} at {effective}");
                if effective >= 1.4 {
                    assert!(wrapped, "narrow scaled footer must allocate multiple real lines");
                    assert!(footer.unwrap().0.height() > 48.0);
                }
            }
        }
    }

    #[test]
    fn w51_handoff_unrenderable_action_never_arms_but_escape_remains_available() {
        use super::super::super::handoff::{Consent, Input};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 250.0));
        let impossible = "Synthetic action meaning. ".repeat(100);
        let mut consent = Consent::default();
        let mut back_seen = false;
        for frame in 0..8 {
            let events = if frame == 7 {
                vec![egui::Event::Key {
                    key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
                }]
            } else { Vec::new() };
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |_| {
                let mut input = Input::default();
                let modal = draw_handoff_modal(
                    &ctx, Id::unique("w51-handoff-impossible-text"), "Synthetic review",
                    "Synthetic long review body", None, "Cancel", &impossible, &mut input,
                );
                if frame >= 4 {
                    assert!(modal.inner.0.enabled());
                    assert!(!modal.inner.1.enabled(), "unrenderable action must not be armed");
                }
                let decision = consent.decide_for_request(21, input, &modal, SpPalette::FOCUS_BG);
                assert_ne!(decision, Some(true));
                if frame < 7 { assert!(decision.is_none()); }
                back_seen |= decision == Some(false);
            });
            textures.finish(&mut out);
        }
        assert!(back_seen, "true Escape remains a safe Back even with impossible copy bounds");
    }

    #[test]
    fn confirm_modal_defaults_cancel_and_renders_660px_shell_with_download_warning() {
        let spec = SpConfirmModalSpec {
            title: "Quit Aurora?".to_owned(),
            body_lines: vec!["A game is still running.".to_owned()],
            warning_callout: Some("Download in progress".to_owned()),
            cancel_id: Id::unique("test-cancel"),
            cancel_label: "Cancel".to_owned(),
            confirm_id: Id::unique("test-confirm"),
            confirm_icon: Some(icons::POWER),
            confirm_label: "Quit Aurora".to_owned(),
            destructive: true,
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut outcome = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen()),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                outcome = Some(draw_confirm_modal(
                    ui,
                    &mut focus,
                    &mut scroll,
                    screen(),
                    1.0,
                    1.0,
                    0.0,
                    true,
                    &spec,
                ));
            },
        );
        textures.finish(&mut out);
        let outcome = outcome.unwrap();
        assert!(!outcome.cancel_activated && !outcome.confirm_activated);
        assert_eq!(
            focus.current,
            Some(spec.cancel_id),
            "Cancel default-focused"
        );

        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        let shell = shapes.iter().find_map(|shape| match shape {
            egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_2 => Some(r.clone()),
            _ => None,
        });
        let shell = shell.expect("660px #0e141b dialog shell painted");
        assert!((shell.rect.width() - 660.0).abs() < 0.5);
        let header = shapes.iter().find_map(|shape| match shape {
            egui::Shape::Text(t) if t.galley.job.text == "QUIT AURORA?" => Some(t.pos),
            _ => None,
        }).expect("centered shell contains the actual heading");
        assert!((header.x - shell.rect.left() - 37.84).abs() <= 1.0);
        assert!((header.y - shell.rect.top() - 32.0).abs() <= 1.0);
        // The canonical M4 shell emits its dark fill and the inside border
        // as two primitives. Check the border at the same geometry.
        assert!(shapes.iter().any(|shape| matches!(shape,
            egui::Shape::Rect(r) if r.rect == shell.rect
                && r.stroke.color == SpPalette::GREYNEUTRAL_6
                && (r.stroke.width - 2.0).abs() < 0.01
        )), "660px shell uses its separate 2px inside border");
        assert!(
            shapes.iter().any(|shape| matches!(
                shape,
                egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_5
            )),
            "warning callout painted"
        );

        // Destructive confirm paints #de3618 when focused.
        focus.current = Some(spec.confirm_id);
        let mut outcome2 = None;
        let mut out2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen()),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                outcome2 = Some(draw_confirm_modal(
                    ui,
                    &mut focus,
                    &mut scroll,
                    screen(),
                    1.0,
                    1.0,
                    0.0,
                    true,
                    &spec,
                ));
            },
        );
        textures.finish(&mut out2);
        assert!(outcome2.unwrap().confirm_focused);
        assert!(
            flat_shapes(&out2).iter().any(|shape| matches!(
                shape,
                egui::Shape::Rect(r) if r.fill == SpPalette::DESTRUCTIVE_RED
            )),
            "destructive #de3618 focus fill"
        );
    }


    fn restart_confirm_spec() -> SpConfirmModalSpec {
        SpConfirmModalSpec {
            title: "Restart?".into(),
            body_lines: Vec::new(),
            warning_callout: None,
            cancel_id: Id::unique("safe-test-cancel"),
            cancel_label: "Cancel".into(),
            confirm_id: Id::unique("safe-test-restart"),
            confirm_icon: None,
            confirm_label: "Restart".into(),
            destructive: true,
        }
    }

    #[test]
    fn w52_flat_power_reads_full_recovery_and_requires_fresh_visible_activation() {
        let note = format!(
            "Sleep was refused.\n{}\nDo not repeat Sleep.",
            "Read the public recovery detail first. ".repeat(30),
        );
        let restart = power_row_id(PowerAction::Restart);
        let cancel = menu_id("power-cancel");
        let model = PowerModalModel {
            in_game: false, power_supported: true, sleep_available: false,
            shutdown_available: false, restart_available: true,
            show_exit_big_picture: false, show_unavailable_client_lifecycle: false,
            desktop_switch_available: true, status_notes: vec![note.clone()],
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(660.0, 480.0));
        let clip = Rect::from_min_max(pos2(20.0, 15.0), pos2(640.0, 450.0));
        for scale in [0.85, 1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            for (frame, (target, press, delta, expected)) in [
                (restart, true, 0.0, (None, false)), // off-clip A merely reveals
                (restart, false, 0.0, (None, false)),
                (restart, true, 0.0, (Some(PowerModalItemAction::ConfirmSystem(PowerAction::Restart)), false)),
                (cancel, true, 20_000.0, (None, false)), // A while manually reading
                (cancel, false, 0.0, (None, false)),
                (cancel, true, 0.0, (Some(PowerModalItemAction::Back), false)),
            ].into_iter().enumerate() {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    focus.current = Some(target);
                    focus.begin_drawer(ui, None, press, |_| false, false);
                    assert_eq!(draw_power_modal(ui, &mut focus, &mut scroll, screen,
                        scale, scale, 1.0, delta, true, &model), expected,
                        "frame {frame} at {scale}");
                    assert_eq!(focus.current, Some(target));
                    assert!(!focus.take_press());
                    if matches!(frame, 1 | 2 | 4 | 5) {
                        let hit = ui.ctx().read_response(target).expect("fully revealed row");
                        assert!(clip.contains_rect(hit.rect));
                        assert!(hit.interact_rect.contains_rect(hit.rect));
                    }
                });
                textures.finish(&mut out);
                if frame == 0 {
                    let (text, body) = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text.as_str() == note.as_str() =>
                            Some((t, shape.clip_rect)),
                        _ => None,
                    }).expect("fully laid out recovery reason");
                    assert!(!text.galley.elided && text.galley.rows.len() > 4);
                    assert!(clip.contains_rect(body));
                    let ink = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(ink.bottom() > body.bottom());
                    assert!(ink.left() >= body.left() && ink.right() <= body.right() + 1.0);
                }
            }
        }
    }

    #[test]
    fn w52_system_power_retains_full_recovery_copy_and_a_live_back() {
        let note = format!(
            "The recovery request is not confirmed.\n{}\n{}\nDo not repeat the request.",
            "Read this recovery detail, then keep reading. ".repeat(45),
            "fixture-recovery-token_".repeat(16),
        );
        let back_id = menu_id("back");
        let restart_id = power_row_id(PowerAction::Restart);
        let model = SystemPowerModalModel {
            available_actions: vec![(
                restart_id, icons::REFRESH, "Restart".into(), true, PowerAction::Restart,
            )],
            pending_focus_id: None,
            notes: vec![note.clone()],
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 380.0));
        let clip = Rect::from_min_size(pos2(16.0, 10.0), vec2(360.0, 330.0));
        for scale in [0.85, 1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut fixed_back = None;
            for (frame, (target, press, delta, expected)) in [
                (None, false, 0.0, None),
                (Some(restart_id), true, 0.0, None), // clipped A must be consumed
                (Some(back_id), true, 20_000.0, None), // A while reading
                (Some(back_id), false, 0.0, None), // no replay after scrolling
                (Some(restart_id), true, 0.0, Some(PowerModalItemAction::ConfirmSystem(PowerAction::Restart))),
                (Some(back_id), true, 0.0, Some(PowerModalItemAction::Back)),
            ].into_iter().enumerate() {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    focus.current = target;
                    focus.begin_drawer(ui, None, press, |_| false, false);
                    let (action, outside) = draw_system_power_modal(
                        ui, &mut focus, &mut scroll, screen, scale, 1.0, delta, true, &model,
                    );
                    assert_eq!(focus.current, target.or(Some(back_id)));
                    assert_eq!(action, expected, "frame {frame} at {scale}");
                    assert!(!outside && !focus.take_press());
                    let back = ui.ctx().read_response(back_id).expect("live Back");
                    assert!(clip.contains_rect(back.rect));
                    assert!(back.interact_rect.contains_rect(back.rect));
                    assert_eq!(*fixed_back.get_or_insert(back.rect), back.rect);
                });
                textures.finish(&mut out);
                let (text, body) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text.as_str() == note.as_str() =>
                        Some((t, shape.clip_rect)),
                    _ => None,
                }).expect("system diagnostic should be painted as complete copy");
                let ink = text.galley.rect.translate(text.pos.to_vec2());
                assert!(!text.galley.elided && text.galley.rows.len() > 4);
                assert!(body.is_positive() && body.top() >= fixed_back.unwrap().bottom());
                assert!(ink.left() >= body.left() && ink.right() <= body.right() + 1.0);
                if frame < 2 {
                    assert!(ink.bottom() > body.bottom());
                } else {
                    assert!(scroll.pos > 0.0 && ink.bottom() <= body.bottom() + 1.0);
                    assert!(ink.bottom() > body.top() + SpTypography::ACTIVITY_META * scale,
                        "last recovery line is reachable at {scale}");
                }
            }
        }
    }

    #[test]
    fn focused_cancel_and_power_back_emit_only_safe_actions() {
        let spec = restart_confirm_spec();
        let model = SystemPowerModalModel {
            available_actions: vec![(
                power_row_id(PowerAction::Restart), icons::REFRESH, "Restart".into(),
                true, PowerAction::Restart,
            )],
            pending_focus_id: None,
            notes: Vec::new(),
        };
        for is_power in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            // The standard review pauses geometry while inactive. Its first
            // uncovered pass restores the actual Cancel row, never an old A.
            // The simple Power list has its own existing active Back route.
            for (press, active, resumed) in [
                (false, true, false), (true, false, false), (true, true, true),
                (false, true, false), (true, true, false),
            ] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen()), ..Default::default() },
                    |ui| {
                        focus.begin(ui, None, press);
                        if is_power {
                            let (action, outside) = draw_system_power_modal(
                                ui, &mut focus, &mut scroll, screen(), 1.0, 1.0, 0.0,
                                active, &model,
                            );
                            assert_eq!(focus.current, Some(menu_id("back")));
                            assert_eq!(action, (active && press).then_some(PowerModalItemAction::Back));
                            assert!(!outside);
                        } else {
                            let outcome = draw_confirm_modal(
                                ui, &mut focus, &mut scroll, screen(), 1.0, 1.0, 0.0,
                                active, &spec,
                            );
                            assert_eq!(focus.current, Some(spec.cancel_id));
                            assert_eq!(outcome.cancel_activated, active && press && !resumed);
                            assert!(!outcome.confirm_activated && !outcome.confirm_clicked_primary);
                        }
                    },
                );
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn inactive_review_repaints_only_cancel_and_discards_the_old_press() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let spec = restart_confirm_spec();
        let mut focus = Focus::default();
        focus.current = Some(spec.confirm_id);
        let mut scroll = Scroller::default();
        for style in [ConfirmPresentation::Standard, ConfirmPresentation::Uninstall] {
            focus.current = Some(spec.confirm_id);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen()), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, true);
                    let result = draw_confirm_modal_with_style(ui, &mut focus, &mut scroll,
                        screen(), 1.0, 1.0, 0.0, false, &spec, style, None);
                    assert_eq!(focus.current, Some(spec.cancel_id));
                    assert!(!result.confirm_focused && !result.confirm_activated && !result.cancel_activated);
                    assert!(!focus.take_press());
                },
            );
            textures.finish(&mut out);
        }
    }

    #[test]
    fn tc7_covered_and_zero_extent_layers_do_not_register_live_hits_or_replay_a() {
        let spec = restart_confirm_spec();
        let model = SystemPowerModalModel {
            available_actions: vec![(power_row_id(PowerAction::Restart), icons::REFRESH,
                "Restart".into(), true, PowerAction::Restart)],
            pending_focus_id: None, notes: Vec::new(),
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (active, extent) in [(false, 1.0), (true, 0.0)] {
            let mut parent = Focus::default();
            parent.current = Some(power_row_id(PowerAction::Restart));
            let mut scroll = Scroller::default();
            let mut child = Focus::default();
            child.current = Some(spec.confirm_id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen()), ..Default::default() }, |ui| {
                parent.begin(ui, None, true);
                assert_eq!(draw_system_power_modal(ui, &mut parent, &mut scroll, screen(),
                    1.0, extent, 0.0, active, &model), (None, false));
                assert!(!parent.exists(power_row_id(PowerAction::Restart)) && !parent.exists(menu_id("back")));
                assert!(!parent.take_press());
                child.begin(ui, None, true);
                let outcome = draw_confirm_modal(ui, &mut child, &mut scroll, screen(),
                    1.0, extent, 0.0, active, &spec);
                assert!(!outcome.confirm_activated && !outcome.cancel_activated);
                assert!(!child.exists(spec.cancel_id) && !child.exists(spec.confirm_id));
                assert_eq!(child.current, Some(spec.cancel_id));
                assert!(!child.take_press());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w114_d01_actual_review_blocks_until_a_completed_presentation_and_consumes_press() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let spec=restart_confirm_spec(); // synthetic outcome only, no dispatch
        let mut focus=Focus::default();
        let mut scroll=Scroller::default();
        let mut run=|now,extent,press,cancel| {
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen()), time:Some(now),
                focused:true,..Default::default() },|ui| {
                focus.current=Some(if cancel {spec.cancel_id} else {spec.confirm_id});
                focus.begin(ui,None,press);
                result=Some(draw_confirm_modal(ui,&mut focus,&mut scroll,screen(),1.0,
                    extent,0.0,true,&spec));
                assert!(!focus.take_press(),"the blocked confirmation must not remain queued");
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert!(!run(1.0,0.25,true,false).confirm_activated);
        assert!(!run(1.25,0.75,true,false).confirm_activated);
        assert!(run(1.26,0.75,true,true).cancel_activated,"Cancel remains usable during entrance");
        assert!(!run(1.5,1.0,true,false).confirm_activated,"first fully painted frame is not yet a review");
        assert!(!run(1.516,1.0,false,false).confirm_activated,"no blocked input replay");
        assert!(run(1.533,1.0,true,false).confirm_activated,"fresh input after completed review");
    }

    #[test]
    fn w42_d01_scoped_same_copy_text_new_target_and_exit_never_confirm_stale() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let spec=uninstall_confirm_spec(42,"Synthetic","72 MB","fixture-copy".to_owned(),false);
        let mut focus=Focus::default();
        let mut scroll=Scroller::default();
        let a=Id::new("synthetic-reviewed-copy-a");
        let b=Id::new("synthetic-reviewed-copy-b");
        let mut run=|now,scope,extent,press,cancel,scale| {
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen()),time:Some(now),
                focused:true,..Default::default()},|ui| {
                focus.current=Some(if cancel {spec.cancel_id} else {spec.confirm_id});
                focus.begin(ui,None,press);
                result=Some(draw_scoped_uninstall_confirm_modal(ui,&mut focus,&mut scroll,screen(),
                    scale,extent,0.0,true,&spec,scope));
                assert!(!focus.take_press(),"never replay the opener/exit press");
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert!(!run(1.0,a,1.0,true,false,1.0).confirm_activated);
        assert!(run(1.016,a,1.0,true,false,1.0).confirm_activated);
        assert!(!run(1.032,b,1.0,true,false,1.0).confirm_activated);
        assert!(run(1.048,b,1.0,true,false,1.0).confirm_activated);
        assert!(!run(1.064,b,1.0,true,false,1.5).confirm_activated);
        assert!(run(1.080,b,1.0,true,false,1.5).confirm_activated);
        let exiting=run(1.096,b,0.75,true,true,1.5);
        assert!(!exiting.cancel_activated && !exiting.confirm_activated);
        assert!(!run(1.112,b,1.0,true,false,1.5).confirm_activated);
        assert!(run(1.128,b,1.0,true,false,1.5).confirm_activated);
    }

    #[test]
    fn w114_d01_cross_boundary_pointer_release_is_discarded_not_delayed() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let spec=restart_confirm_spec();
        let mut focus=Focus::default();
        let mut scroll=Scroller::default();
        let mut run=|now, extent, events| {
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen()), time:Some(now),
                events,focused:true,..Default::default() }, |ui| {
                focus.current=Some(spec.confirm_id);
                focus.begin(ui,None,false);
                result=Some(draw_confirm_modal(ui,&mut focus,&mut scroll,screen(),1.0,
                    extent,0.0,true,&spec));
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert!(!run(1.0,0.25,vec![]).confirm_activated);
        let confirm=ctx.read_response(spec.confirm_id).expect("synthetic confirm hit").rect.center();
        let pointer=|pressed|egui::Event::PointerButton { pos:confirm,
            button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE };
        assert!(!run(1.1,0.5,vec![egui::Event::PointerMoved(confirm),pointer(true)]).confirm_activated);
        assert!(!run(1.5,1.0,vec![]).confirm_activated);
        let release=run(1.516,1.0,vec![pointer(false)]);
        assert!(!release.confirm_activated && !release.confirm_clicked_primary);
        assert!(!run(1.533,1.0,vec![]).confirm_activated);
        assert!(!run(1.55,1.0,vec![pointer(true)]).confirm_activated);
        let fresh=run(1.566,1.0,vec![pointer(false)]);
        assert!(fresh.confirm_activated && fresh.confirm_clicked_primary,
            "only a fresh complete click may confirm after the discarded release");
    }

    #[test]
    fn w114_d01_reduced_motion_and_discarded_pass_still_require_review() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        ctx.options_mut(|opts|opts.max_passes=std::num::NonZeroUsize::new(2).unwrap());
        let spec=restart_confirm_spec();
        let mut focus=Focus::default();
        let mut scroll=Scroller::default();
        let mut passes=0;
        // Draw in a discarded pass only. The renderer was called, but the
        // final pass never painted the dialog, so the review is not armed.
        let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen()),time:Some(1.0),
            focused:true,..Default::default()}, |ui| {
            passes+=1;
            if ctx.current_pass_index()==0 {
                focus.current=Some(spec.confirm_id);
                focus.begin(ui,None,true);
                let outcome=draw_confirm_modal(ui,&mut focus,&mut scroll,screen(),1.0,
                    1.0,0.0,true,&spec);
                assert!(!outcome.confirm_activated);
                ctx.request_discard("synthetic discarded D01 pass");
            }
        });
        textures.finish(&mut out);
        assert_eq!(passes,2);
        for (now,expected) in [(1.016,false),(1.032,true)] {
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen()),time:Some(now),
                focused:true,..Default::default()}, |ui| {
                focus.current=Some(spec.confirm_id);
                focus.begin(ui,None,true);
                let outcome=draw_confirm_modal(ui,&mut focus,&mut scroll,screen(),1.0,
                    1.0,0.0,true,&spec);
                assert_eq!(outcome.confirm_activated,expected);
                assert!(!focus.take_press());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn outside_release_beats_a_same_frame_destructive_confirm() {
        let spec = restart_confirm_spec();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let pos = pos2(40.0, 40.0);
        let pointer = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for (events, outside) in [
            (vec![], false),
            (vec![egui::Event::PointerMoved(pos), pointer(true)], false),
            (vec![pointer(false)], true),
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen()), events, ..Default::default() },
                |ui| {
                    focus.current = Some(spec.confirm_id);
                    focus.begin(ui, None, outside);
                    let outcome = draw_confirm_modal(
                        ui, &mut focus, &mut scroll, screen(), 1.0, 1.0, 0.0, true, &spec,
                    );
                    assert_eq!(outcome.dismissed_outside, outside);
                    assert!(!outcome.cancel_activated && !outcome.confirm_activated);
                    assert!(!outcome.confirm_clicked_primary);
                },
            );
            textures.finish(&mut out);
        }
    }
    #[test]
    fn steam_pin_setup_labels_follow_stage_and_input_mode() {
        use PinInputMode::{Numeric, QuickPin};
        use PinModalPurpose::{ConfigureNew, Unlock, VerifyToDisable};

        assert_eq!(pin_modal_prompt(ConfigureNew, false, Numeric), t!("Choose a 4-6 digit PIN"));
        assert_eq!(pin_modal_prompt(ConfigureNew, false, QuickPin), t!("Choose 4-6 controller buttons for your PIN"));
        assert_eq!(pin_modal_prompt(ConfigureNew, true, Numeric), t!("Repeat the same digits to confirm"));
        assert_eq!(pin_modal_prompt(ConfigureNew, true, QuickPin), t!("Repeat the same controller buttons to confirm"));
        for confirmation in [false, true] {
            assert_eq!(pin_modal_prompt(Unlock, confirmation, Numeric), t!("Enter your 4-6 digit PIN to unlock"));
            assert_eq!(pin_modal_prompt(Unlock, confirmation, QuickPin), t!("Enter your controller-button PIN to unlock"));
            assert_eq!(pin_modal_prompt(VerifyToDisable, confirmation, Numeric), t!("Enter your 4-6 digit PIN to remove it"));
            assert_eq!(pin_modal_prompt(VerifyToDisable, confirmation, QuickPin), t!("Enter your controller-button PIN to remove it"));
        }
    }

    #[test]
    fn family_pin_prompt_paints_each_context_without_owning_input_or_feedback() {
        use PinInputMode::{Numeric, QuickPin};
        use PinModalPurpose::{ConfigureNew, Unlock, VerifyToDisable};
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        crate::builtin::with_language(i18n::Lang::English, || {
            for (purpose, stage, mode) in [
                (ConfigureNew, false, Numeric), (ConfigureNew, false, QuickPin),
                (ConfigureNew, true, Numeric), (ConfigureNew, true, QuickPin),
                (Unlock, false, Numeric), (Unlock, false, QuickPin),
                (VerifyToDisable, false, Numeric), (VerifyToDisable, false, QuickPin),
            ] {
                for scale in [1.0, 1.25, 1.5] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let expected = pin_modal_prompt(purpose, stage, mode);
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        let spec = PinModalViewSpec {
                            mandatory: false, purpose, confirm_second_stage: stage, input_mode: mode,
                            entered_len: 0, focused_cell: KeypadCell::Cancel, locked_out: false,
                            feedback: None, error_shake_elapsed_secs: None, family: GlyphFamily::SteamDeck,
                        };
                        let (events, ready) = super::draw_pin_modal(ui, screen, scale, false, &spec,
                            PinHostEntrance { opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 0.0 });
                        assert_eq!(events, Default::default());
                        assert!(!ready, "the first visible prompt frame is not a confirmed presentation");
                    });
                    textures.finish(&mut out);
                    let (prompt, clip) = out.shapes.iter().find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None };
                        (text.galley.job.text == expected).then_some((text, shape.clip_rect))
                    }).expect("the chosen purpose and mode must be painted");
                    assert!(!prompt.galley.elided);
                    assert!(clip.expand(0.5).contains_rect(prompt.galley.rect.translate(prompt.pos.to_vec2())));

                    let alternate_band = Rect::from_min_size(pos2(24.0, 36.0), vec2(392.0 * scale, 26.0 * scale));
                    let alt = egui::Context::default();
                    let mut alt_textures = crate::test_textures::FrameTextures::default();
                    let mut painted = alt.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        paint_pin_label(ui.painter(), alternate_band, expected, w::font(15.0 * scale), Color32::WHITE);
                    });
                    alt_textures.finish(&mut painted);
                    let (label, band_clip) = painted.shapes.iter().find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None };
                        (text.galley.job.text == expected).then_some((text, shape.clip_rect))
                    }).expect("alternate prompt band must paint the same context");
                    assert!(!label.galley.elided);
                    assert!(band_clip.expand(0.5).contains_rect(label.galley.rect.translate(label.pos.to_vec2())));
                }
            }
        });
    }

    #[test]
    fn pin_feedback_clock_has_a_finite_window_and_respects_reduced_motion() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let middle = start + Duration::from_millis(50);
        assert_eq!(active_pin_error_secs(None, middle, false), None);
        assert_eq!(active_pin_error_secs(Some(middle), start, false), None);
        assert_eq!(active_pin_error_secs(Some(start), middle, true), None);
        assert_eq!(active_pin_error_secs(Some(start), start + Duration::from_millis(500), false), None);
        let elapsed = active_pin_error_secs(Some(start), middle, false).unwrap();
        assert!(pin_error_shake_offset_px(elapsed, false).abs() > 0.0);
    }

    #[test]
    fn w120_d01_confirm_content_entrance_keeps_single_full_backdrop_and_review_gate() {
        let bounds = screen();
        let spec = restart_confirm_spec();
        for reduced in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, reduced);
            let _backdrop = super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let animated = !reduced && !zoo::motion_low_power();
            let mut sample = |now, press| {
                let mut approved = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), time: Some(now),
                    focused: true, ..Default::default() }, |ui| {
                    focus.current = Some(spec.confirm_id);
                    focus.begin(ui, None, press);
                    let result = draw_confirm_modal(ui, &mut focus, &mut scroll, bounds, 1.0,
                        1.0, 0.0, true, &spec);
                    approved = result.confirm_activated;
                    assert!(!focus.take_press(), "blocked confirm must not carry into the next frame");
                });
                textures.finish(&mut out);
                let shapes = flat_shapes(&out);
                let callbacks: Vec<_> = shapes.iter().enumerate().filter_map(|(i, shape)| {
                    matches!(shape, egui::Shape::Callback(cb) if cb.rect == bounds
                        && cb.callback.is::<eframe::egui_glow::CallbackFn>()).then_some(i)
                }).collect();
                let veils: Vec<_> = shapes.iter().enumerate().filter_map(|(i, shape)| {
                    matches!(shape, egui::Shape::Rect(r) if r.rect == bounds
                        && r.fill == Color32::from_black_alpha(217)).then_some(i)
                }).collect();
                assert_eq!(callbacks.len(), 1);
                assert_eq!(veils.len(), 1);
                assert!(callbacks[0] < veils[0]);
                let card = shapes.iter().find_map(|shape| match shape {
                    // The preceding shadow can have the same width and is
                    // black throughout the fade, unlike the slate card fill.
                    egui::Shape::Rect(r) if (r.rect.width() - CONFIRM_CARD_WIDTH).abs() < 0.5
                        && r.fill.b() > 0 && r.stroke.width == 0.0 => Some((r.rect, r.fill)),
                    _ => None,
                });
                (approved, card)
            };
            let first = sample(1.0, true);
            let middle = sample(1.125, false);
            let end = sample(1.5, animated);
            let fresh = sample(1.516, true);
            assert!(!first.0 && !middle.0 && !end.0);
            assert!(fresh.0, "only a new press after a completed settled frame can confirm");
            let (settled_rect, settled_color) = end.1.expect("settled card");
            assert_eq!(settled_color, SpPalette::GREYNEUTRAL_2);
            if animated {
                assert_eq!(first.1, None, "opening content begins transparent");
                let (rect, color) = middle.1.expect("in-flight card");
                assert!((rect.top() - settled_rect.top() - 50.0 * (1.0 - 0.711145)).abs() < 0.03);
                assert_eq!(color, settled_color.gamma_multiply(0.711145));
            } else {
                assert_eq!(first.1, end.1, "reduced-motion card is immediately visible");
                assert_eq!(middle.1, end.1);
            }
        }
    }

    #[test]
    fn w120_pin_entrance_moves_only_masked_content_and_requires_a_fresh_click() {
        let bounds = screen();
        let pt = pos2(640.0, 607.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: pt, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        for reduced in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, reduced);
            let _gl = super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
            let animated = !reduced && !zoo::motion_low_power();
            let spec = PinModalViewSpec { mandatory: false, purpose: PinModalPurpose::ConfigureNew,
                confirm_second_stage: false, input_mode: PinInputMode::Numeric, entered_len: 4,
                focused_cell: KeypadCell::Confirm, locked_out: false, feedback: None,
                error_shake_elapsed_secs: None, family: GlyphFamily::SteamDeck };
            let mut sample = |time, events, opened_frame| {
                let mut result = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), time: Some(time),
                    events, focused: true, ..Default::default() }, |ui| {
                    result = Some(super::draw_pin_modal(ui, bounds, 1.0, true, &spec, PinHostEntrance {
                        opened_frame, active: true, allow_motion: true, feedback_scroll: 0.0,
                    }));
                });
                textures.finish(&mut out);
                let shapes = flat_shapes(&out);
                let blurs: Vec<_> = shapes.iter().enumerate().filter_map(|(i, s)|
                    matches!(s, egui::Shape::Callback(cb) if cb.rect == bounds
                        && cb.callback.is::<eframe::egui_glow::CallbackFn>()).then_some(i)).collect();
                let veils: Vec<_> = shapes.iter().enumerate().filter_map(|(i, s)|
                    matches!(s, egui::Shape::Rect(r) if r.rect == bounds
                        && r.fill == Color32::from_black_alpha(217)).then_some(i)).collect();
                assert_eq!((blurs.len(), veils.len()), (1, 1));
                assert!(blurs[0] < veils[0]);
                let card = shapes.iter().find_map(|shape| match shape {
                    egui::Shape::Rect(r) if (r.rect.width() - CONFIRM_CARD_WIDTH).abs() < 0.5
                        && r.fill.b() > 0 && r.stroke.width == 0.0 => Some((r.rect, r.fill)),
                    _ => None,
                });
                (result.unwrap(), card)
            };
            let first = sample(1.0, vec![egui::Event::PointerMoved(pt), button(true)], 10);
            let mid = sample(1.125, vec![], 10);
            let settled = sample(1.5, vec![], 10);
            let release = sample(1.516, vec![button(false)], 10);
            for frame in [&first, &mid, &settled, &release] {
                assert_eq!(frame.0, (PinModalDrawEvents::default(), false));
            }
            let (rest, color) = settled.1.expect("settled PIN");
            if animated {
                assert!(first.1.is_none());
                let (rect, ink) = mid.1.expect("moving PIN");
                assert!((rect.top() - rest.top() - 50.0 * (1.0 - 0.711145)).abs() < 0.03);
                assert_eq!(ink, color.gamma_multiply(0.711145));
            } else {
                assert_eq!(first.1, settled.1);
                assert_eq!(mid.1, settled.1);
            }
            assert!(sample(1.55, vec![button(true)], 10).0.1);
            assert_eq!(sample(1.57, vec![button(false)], 10).0.0.clicked_cell, Some(KeypadCell::Confirm));
            assert!(!sample(1.6, vec![], 20).0.1, "new host cannot reuse an old presentation");
        }
    }

    #[test]
    fn w112_d01_confirm_and_pin_submit_one_real_blur_before_one_veil() {
        // Check paint-list ordering and the no-Glow fallback, not GPU output.
        let bounds = screen();
        let spec = uninstall_confirm_spec(42, "Fixture", "72 MB", "fixture-copy".to_owned(), false);
        let pin = PinModalViewSpec {
            mandatory: false,
            purpose: PinModalPurpose::Unlock, confirm_second_stage: false,
            input_mode: PinInputMode::Numeric, entered_len: 0,
            focused_cell: KeypadCell::Digit(5), locked_out: false,
            feedback: None, error_shake_elapsed_secs: None, family: GlyphFamily::SteamDeck,
        };
        for (view, has_glow) in (0..3).flat_map(|v| [(v, true), (v, false)]) {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let _backdrop = super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, has_glow);
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
                if view == 2 {
                    // The opening input is not armed, but the first visible
                    // PIN frame must already have the correct backdrop.
                    let event = draw_pin_modal(ui, bounds, 1.0, false, &pin);
                    assert!(event.clicked_cell.is_none() && !event.dismissed_outside);
                } else {
                    focus.begin(ui, None, false);
                    let draw = if view == 0 { draw_confirm_modal } else { draw_uninstall_confirm_modal };
                    let event = draw(ui, &mut focus, &mut scroll, bounds, 1.0, 1.0, 0.0, true, &spec);
                    assert!(!event.confirm_activated && !event.cancel_activated);
                }
            });
            textures.finish(&mut out);
            let shapes = flat_shapes(&out);
            let callbacks: Vec<_> = shapes.iter().enumerate().filter_map(|(i, shape)| {
                matches!(shape, egui::Shape::Callback(cb) if cb.rect == bounds
                    && cb.callback.is::<eframe::egui_glow::CallbackFn>()).then_some(i)
            }).collect();
            let veils: Vec<_> = shapes.iter().enumerate().filter_map(|(i, shape)| {
                matches!(shape, egui::Shape::Rect(r) if r.rect == bounds && r.fill == Color32::from_black_alpha(217)).then_some(i)
            }).collect();
            assert_eq!(callbacks.len(), usize::from(has_glow), "view {view}: callback count");
            assert_eq!(veils.len(), 1, "view {view}: veil count");
            if let Some(&callback) = callbacks.first() {
                assert!(callback < veils[0], "blur must sample the undimmed frame");
            }
        }
    }

    #[test]
    fn pin_modal_renders_masked_dots_3x4_numeric_vector_quick_pin_and_500ms_shake() {
        // Shake decays to exactly 0.0 at/after 0.50s and under reduced motion.
        assert_eq!(pin_error_shake_offset_px(0.50, false), 0.0);
        assert_eq!(pin_error_shake_offset_px(1.0, false), 0.0);
        assert_eq!(pin_error_shake_offset_px(0.10, true), 0.0);
        assert_eq!(pin_error_shake_offset_px(f32::NAN, false), 0.0);
        assert!(pin_error_shake_offset_px(0.05, false).abs() > 0.0);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        // This fixture asserts exact settled geometry/ink; MT36 has its own clock regression.
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let numeric = PinModalViewSpec {
            mandatory: false,
            purpose: PinModalPurpose::Unlock,
            confirm_second_stage: false,
            input_mode: PinInputMode::Numeric,
            entered_len: 2,
            focused_cell: KeypadCell::Digit(5),
            locked_out: false,
            feedback: Some(("Incorrect PIN", SpPalette::DESTRUCTIVE_RED)),
            error_shake_elapsed_secs: Some(0.10),
            family: GlyphFamily::SteamDeck,
        };
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen()),
                ..Default::default()
            },
            |ui| {
                let events = draw_pin_modal(ui, screen(), 1.0, true, &numeric);
                assert!(events.clicked_cell.is_none());
            },
        );
        textures.finish(&mut out);
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        let filled_dots = shapes
            .iter()
            .filter(|shape| matches!(shape, egui::Shape::Circle(c) if c.fill == SpPalette::BLUE_8))
            .count();
        assert_eq!(filled_dots, 2, "2 masked filled dots");
        let ring_dots = shapes
            .iter()
            .filter(|shape| {
                matches!(shape, egui::Shape::Circle(c) if c.fill == Color32::TRANSPARENT && c.stroke.color == SpPalette::GREYNEUTRAL_10)
            })
            .count();
        assert_eq!(ring_dots, 2, "2 unfilled dot rings (4 slots)");
        let tall_cells = shapes
            .iter()
            .filter(|shape| {
                matches!(shape, egui::Shape::Rect(r) if r.rect.height() >= 48.0 && r.rect.width() >= 48.0)
            })
            .count();
        assert!(tall_cells >= 12, "3x4 keypad cells >= 48px: {tall_cells}");

        // Quick-PIN paints vector glyph badges (white silhouettes), not raw
        // text buttons.
        let quick = PinModalViewSpec {
            input_mode: PinInputMode::QuickPin,
            entered_len: 6,
            error_shake_elapsed_secs: None,
            ..numeric.clone()
        };
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen()),
                ..Default::default()
            },
            |ui| {
                let _ = draw_pin_modal(ui, screen(), 1.0, true, &quick);
            },
        );
        textures.finish(&mut out);
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        let badges = shapes
            .iter()
            .filter(|shape| {
                matches!(shape, egui::Shape::Rect(r) if r.fill == SpPalette::HIGH_EMPHASIS)
                    || matches!(shape, egui::Shape::Circle(c) if c.fill == SpPalette::HIGH_EMPHASIS)
            })
            .count();
        assert!(badges >= 8, "8 vector Quick-PIN badges: {badges}");
        let filled_dots = shapes
            .iter()
            .filter(|shape| matches!(shape, egui::Shape::Circle(c) if c.fill == SpPalette::BLUE_8))
            .count();
        assert_eq!(filled_dots, 4, "longer PINs do not move or add circles");
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t) if t.galley.text() == "+2")));
    }


    #[test]
    fn pin_mouse_intents_follow_availability_without_changing_back_semantics() {
        // All inputs are synthetic UI presses. The painter only receives a
        // length and returns typed events; no controller or PIN store is used.
        for (mode, pt, cell, quick) in [
            (PinInputMode::Numeric, pos2(500.0, 367.0), Some(KeypadCell::Digit(1)), None),
            (PinInputMode::Numeric, pos2(500.0, 547.0), Some(KeypadCell::Backspace), None),
            (PinInputMode::Numeric, pos2(780.0, 547.0), Some(KeypadCell::Cancel), None),
            (PinInputMode::Numeric, pos2(640.0, 607.0), Some(KeypadCell::Confirm), None),
            (PinInputMode::QuickPin, pos2(535.0, 517.0), Some(KeypadCell::Backspace), None),
            (PinInputMode::QuickPin, pos2(745.0, 517.0), Some(KeypadCell::Cancel), None),
            (PinInputMode::QuickPin, pos2(640.0, 577.0), Some(KeypadCell::Confirm), None),
            (PinInputMode::QuickPin, pos2(587.5, 397.0), None, Some(PinInputKey::B)),
        ] {
            for (armed, locked_out, entered_len) in [
                (true, false, 0), (true, false, 3), (true, false, 4),
                (true, false, 6), (false, false, 4), (true, true, 4),
            ] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                // This fixture asserts exact settled geometry/ink; MT36 has its own clock regression.
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
                let spec = PinModalViewSpec {
                    mandatory: false,
                    purpose: PinModalPurpose::Unlock,
                    confirm_second_stage: false,
                    input_mode: mode,
                    entered_len,
                    focused_cell: cell.unwrap_or(KeypadCell::Cancel),
                    locked_out,
                    feedback: None,
                    error_shake_elapsed_secs: None,
                    family: GlyphFamily::SteamDeck,
                };
                let allowed = match cell {
                    Some(KeypadCell::Cancel | KeypadCell::SwitchMode) => true,
                    Some(KeypadCell::Backspace) => entered_len != 0,
                    Some(KeypadCell::Confirm) => !locked_out && entered_len >= 4,
                    Some(KeypadCell::Digit(_)) | None => !locked_out && entered_len != 6,
                };
                let pointer = |pressed| egui::Event::PointerButton {
                    pos: pt, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                for (events, release) in [
                    (vec![], false),
                    (vec![egui::Event::PointerMoved(pt), pointer(true)], false),
                    (vec![pointer(false)], true),
                ] {
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen()), events, ..Default::default() },
                        |ui| {
                            let actual = draw_pin_modal(ui, screen(), 1.0, armed, &spec);
                            let clicked = release && armed && allowed;
                            assert_eq!(actual.clicked_cell, cell.filter(|_| clicked), "{mode:?} {cell:?} length={entered_len}");
                            assert_eq!(actual.clicked_quick_key, quick.filter(|_| clicked), "{mode:?} length={entered_len}");
                            if release && !allowed {
                                assert_eq!(actual.hovered_cell, None);
                            }
                        },
                    );
                    textures.finish(&mut out);
                }
            }
        }
    }

    #[test]
    fn pin_cooldown_retains_cancel_focus_but_disables_confirmation() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        // This fixture asserts exact settled geometry/ink; MT36 has its own clock regression.
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        for (cell, pt, fill) in [
            (KeypadCell::Cancel, pos2(780.0, 547.0), SpPalette::FOCUS_BG),
            (KeypadCell::Confirm, pos2(640.0, 607.0), SpPalette::GREYNEUTRAL_5),
        ] {
            let spec = PinModalViewSpec {
                mandatory: false,
                purpose: PinModalPurpose::Unlock, confirm_second_stage: false,
                input_mode: PinInputMode::Numeric, entered_len: 4, focused_cell: cell,
                locked_out: true, feedback: None, error_shake_elapsed_secs: None,
                family: GlyphFamily::SteamDeck,
            };
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen()), ..Default::default() },
                |ui| {
                    let events = draw_pin_modal(ui, screen(), 1.0, true, &spec);
                    assert_eq!(events, PinModalDrawEvents::default());
                },
            );
            textures.finish(&mut out);
            assert!(flat_shapes(&out).iter().any(|shape| matches!(
                shape, egui::Shape::Rect(rect)
                    if rect.fill == fill && rect.rect.contains(pt)
                        && (rect.rect.height() - 52.0).abs() < 0.5
            )), "{cell:?}");
        }
    }


    #[test]
    fn w32_pin_safe_rectangle_across_density_clear_and_short_viewports() {
        for (width, height, ppp) in [(1920.0, 1080.0, 1.0), (960.0, 540.0, 2.0), (960.0, 452.0, 1.0), (480.0, 375.0, 1.0)] {
            for user_scale in [1.0_f32, 1.1, 1.2, 1.3, 1.4, 1.5, 1.42 / 1.38] {
                // Density-boosted manual scales plus the Auto 1.42 reference.
                let raw = user_scale * 1.38;
                let clear_cap = (0.15_f32 * height).max(48.0_f32.min(0.25 * height));
                let clear_height = (48.0 * raw).max(48.0).min(clear_cap);
                let screen = Rect::from_min_size(pos2(7.0, 13.0), vec2(width, height));
                let bounds = Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom() - clear_height));
                for (mode, rows, columns) in [(PinInputMode::Numeric, 4.0, 3.0), (PinInputMode::QuickPin, 3.0, 4.0)] {
                    let layout = pin_card_layout(bounds, raw, mode).expect("supported viewport");
                    let confirm = layout.confirm(layout.card);
                    let cancel_row = confirm.translate(vec2(0.0, -(layout.cell_h + layout.gap)));
                    let grid = Rect::from_min_max(
                        pos2(confirm.left(), confirm.top() - rows * (layout.cell_h + layout.gap)),
                        pos2(confirm.right(), cancel_row.bottom()),
                    );
                    assert!(pin_fully_visible(layout.card, bounds));
                    assert!(pin_fully_visible(confirm, bounds) && pin_fully_visible(grid, bounds));
                    assert!(cancel_row.bottom() < confirm.top() && confirm.bottom() < bounds.bottom());
                    assert!(layout.cell_h * ppp >= 34.0);
                    assert!((layout.inner_w - (columns - 1.0) * layout.gap) / columns >= 34.0);
                    let clipped = Rect::from_min_max(bounds.min, pos2(bounds.right(), confirm.bottom() - 1.0));
                    assert!(!pin_fully_visible(confirm, clipped), "a residual hit fragment is not a target");
                }
            }
        }
        let too_short = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 180.0));
        assert!(pin_card_layout(too_short, 2.07, PinInputMode::Numeric).is_none());
    }

    #[test]
    fn w32_pin_held_touch_cannot_follow_resize_or_stage_but_fresh_click_can() {
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let point = |scale| {
            let layout = pin_card_layout(bounds, scale, PinInputMode::Numeric).unwrap();
            layout.confirm(layout.card).center()
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let mut frame = |scale, second_stage, events| {
            let spec = PinModalViewSpec {
                mandatory: false,
                purpose: PinModalPurpose::ConfigureNew, confirm_second_stage: second_stage,
                input_mode: PinInputMode::Numeric, entered_len: MIN_PIN_LEN,
                focused_cell: KeypadCell::Confirm, locked_out: false, feedback: None,
                error_shake_elapsed_secs: None, family: GlyphFamily::SteamDeck,
            };
            let mut result = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), focused: true, events,
                ..Default::default() }, |ui| {
                result = Some(super::draw_pin_modal(ui, bounds, scale, true, &spec, PinHostEntrance {
                    opened_frame: 0, active: true, allow_motion: true, feedback_scroll: 0.0,
                }));
            });
            textures.finish(&mut output);
            result.unwrap()
        };
        let (old, new) = (point(1.38), point(2.07));
        frame(1.38, false, vec![]);
        frame(1.38, false, vec![egui::Event::PointerMoved(old), pointer(old, true)]);
        let (events, ready) = frame(2.07, false, vec![pointer(new, false), egui::Event::PointerGone]);
        assert!(!ready && events.clicked_cell.is_none());
        frame(2.07, false, vec![]);
        frame(2.07, false, vec![egui::Event::PointerMoved(new), pointer(new, true)]);
        let (events, ready) = frame(2.07, true, vec![pointer(new, false)]);
        assert!(!ready && events.clicked_cell.is_none());
        frame(2.07, true, vec![]);
        frame(2.07, true, vec![egui::Event::PointerMoved(new), pointer(new, true)]);
        let (events, ready) = frame(2.07, true, vec![pointer(new, false), egui::Event::PointerGone]);
        assert!(ready);
        assert_eq!(events.clicked_cell, Some(KeypadCell::Confirm));
    }

    #[test]
    fn w32_pin_long_feedback_scrolls_inside_its_clip_without_moving_actions() {
        for text in [
            "This anonymous synthetic authentication feedback repeats enough words to wrap across several lines. ".repeat(8),
            "\u{5f53}\u{524d}\u{53cd}\u{9988}\u{5fc5}\u{987b}\u{5728}\u{72ec}\u{7acb}\u{533a}\u{57df}\u{663e}\u{793a}".repeat(20),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
            let bounds = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 448.0));
            let layout = pin_card_layout(bounds, 2.07, PinInputMode::Numeric).unwrap();
            let confirm = layout.confirm(layout.card);
            let mut identity_result = |scroll| {
                let mut offset = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), focused: true,
                    ..Default::default() }, |ui| {
                    let spec = PinModalViewSpec {
                        mandatory: false,
                        purpose: PinModalPurpose::ConfigureNew, confirm_second_stage: false,
                        input_mode: PinInputMode::Numeric, entered_len: MIN_PIN_LEN,
                        focused_cell: KeypadCell::Confirm, locked_out: false,
                        feedback: Some((text.as_str(), Color32::WHITE)), error_shake_elapsed_secs: None,
                        family: GlyphFamily::SteamDeck,
                    };
                    let (_, ready) = super::draw_pin_modal(ui, bounds, 2.07, true, &spec,
                        PinHostEntrance { opened_frame: 0, active: true, allow_motion: true,
                            feedback_scroll: scroll });
                    let key = Id::new(("bp-pin-feedback-offset", ui.layer_id()));
                    offset = ui.ctx().data(|d| d.get_temp::<(Id, f32)>(key)).map(|(_, y)| (y, ready));
                });
                textures.finish(&mut out);
                assert!(flat_shapes(&out).iter().any(|shape| matches!(shape,
                    egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG
                        && r.rect.min.distance(confirm.min) < 0.5 && r.rect.max.distance(confirm.max) < 0.5)));
                offset.unwrap()
            };
            let (first, _) = identity_result(0.0);
            let (middle, ready) = identity_result(28.0);
            assert!(ready && middle > first);
            let (again, _) = identity_result(0.0);
            assert_eq!(middle, again);
        }
    }

    #[test]
    fn m26e_pin_long_error_reaches_tail_in_live_clip_and_restarts_at_new_text_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 480.0));
        let region = Rect::from_min_size(pos2(50.0, 50.0), vec2(420.0, 72.0));
        let clip = Rect::from_min_size(pos2(66.0, 69.0), vec2(210.0, 28.0));
        let text = "LongErrorWithNoWordBreaks".repeat(35);
        let mut run = |text_pct, delta| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), text_pct);
                let p = ui.painter().with_clip_rect(clip);
                paint_pin_feedback(ui, &p, region, Id::new("m26e-pin-long-error"),
                    &text, Color32::WHITE, 1.25, true, delta);
                let key = Id::new(("bp-pin-feedback-offset", ui.layer_id()));
                result = ui.ctx().data(|d| d.get_temp::<(Id, f32)>(key)).map(|(_, offset)| offset);
            });
            textures.finish(&mut out);
            let mut bottom = None;
            for shape in &out.shapes {
                if let egui::Shape::Text(g) = &shape.shape {
                    if g.galley.size().y > clip.height() {
                        assert_eq!(shape.clip_rect, clip);
                        bottom = Some(g.pos.y + g.galley.size().y);
                    }
                }
            }
            (result.unwrap(), bottom.unwrap())
        };
        for text_pct in [100, 125, 150] {
            assert_eq!(run(text_pct, 0.0).0, 0.0);
            let (offset, bottom) = run(text_pct, 1.0e6);
            assert!(offset > 0.0 && (bottom - clip.bottom()).abs() < 0.5);
        }
    }

    #[test]
    fn pin_dismisses_only_on_released_outside_of_the_same_clamped_card() {
        // Small viewport forces the shared card helper to clamp its height.
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(472.0, 376.0));
        let outside = pos2(7.0, 7.0);
        let inside = pos2(235.0, 48.0);
        for (armed, touch_projection, point, expected) in [
            (true, false, outside, true),
            (true, false, inside, false),
            (false, false, outside, false),
            (true, true, outside, true),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            // This fixture asserts exact settled geometry/ink; MT36 has its own clock regression.
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
            let spec = PinModalViewSpec {
                mandatory: false,
                purpose: PinModalPurpose::Unlock,
                confirm_second_stage: false,
                input_mode: PinInputMode::Numeric,
                entered_len: 4,
                focused_cell: KeypadCell::Confirm,
                locked_out: true,
                feedback: None,
                error_shake_elapsed_secs: None,
                family: GlyphFamily::SteamDeck,
            };
            let pointer = |pressed| egui::Event::PointerButton {
                pos: point, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let mut release = vec![pointer(false)];
            if touch_projection {
                // This is the toolkit primary-pointer projection of a tap,
                // not an assertion about physical touch handling on Odin.
                release.push(egui::Event::PointerGone);
            }
            for (events, end) in [
                (vec![], false),
                (vec![egui::Event::PointerMoved(point), pointer(true)], false),
                (release, true),
                (vec![], false),
            ] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        let event = draw_pin_modal(ui, screen, 1.0, armed, &spec);
                        assert_eq!(event.dismissed_outside, end && expected);
                        assert_eq!(event.clicked_cell, None);
                        assert_eq!(event.clicked_quick_key, None);
                    },
                );
                textures.finish(&mut out);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Wave 91-B7: 10 official `/zoo/*` golden parity & modal calibration tests
    // -----------------------------------------------------------------------

    fn zoo_viewport() -> Rect {
        Rect::from_min_size(
            Pos2::ZERO,
            vec2(zoo::REF_VIEWPORT_WIDTH_CSS, zoo::REF_VIEWPORT_HEIGHT_CSS),
        )
    }

    fn text_shape_has_ink(t: &egui::epaint::TextShape, expected: Color32) -> bool {
        t.fallback_color == expected
            && t.galley
                .job
                .sections
                .first()
                .is_some_and(|sec| sec.format.color == expected)
    }

    #[test]
    fn w91_zoo_1_fieldlayouts_tokens_geometry_and_card_paint() {
        assert!((zoo::css_to_1080p(zoo::REF_VIEWPORT_WIDTH_CSS) - 1921.97).abs() < 2.5);
        assert!((zoo::css_to_1080p(zoo::REF_VIEWPORT_HEIGHT_CSS) - 1081.33).abs() < 2.0);
        assert!((zoo::RAIL_WIDTH_CSS + zoo::PANE_WIDTH_CSS - zoo::REF_VIEWPORT_WIDTH_CSS).abs() < 1e-4);
        assert!((zoo::PANE_WIDTH_CSS - 2.0 * zoo::PANE_PAD_X_CSS - zoo::CARD_WIDTH_CSS).abs() < 1e-4);
        assert_eq!(zoo::CARD_PAD_CSS, 12.0);
        assert_eq!(zoo::CARD_GAP_CSS, 6.0);
        assert_eq!(zoo::CARD_RADIUS_CSS, 2.0);
        assert_eq!(zoo::CARD_IDLE_BG, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(zoo::CARD_FOCUSED_BG, Color32::from_rgb(0x38, 0x3a, 0x41));
        assert_eq!(zoo::RAIL_BG, Color32::from_rgb(0x2b, 0x2d, 0x33));
        assert_eq!(zoo::PANE_BG, Color32::from_rgb(0x1a, 0x1c, 0x21));
        assert_eq!(zoo::CARD_H_SINGLE_TOGGLE_CSS, 46.0);
        assert_eq!(zoo::CARD_H_INLINE_SLIDER_CSS, 48.0);
        assert_eq!(zoo::CARD_H_GLYPH_ROW_CSS, 60.0);
        assert_eq!(zoo::CARD_H_PROGRESS_ROW_CSS, 62.0);
        assert_eq!(zoo::CARD_H_STANDARD_ROW_CSS, 64.0);
        assert_eq!(zoo::CARD_H_SLIDER_NO_DESC_CSS, 74.0);
        assert_eq!(zoo::CARD_H_WRAPPED_INLINE_CSS, 80.0);
        assert_eq!(zoo::CARD_H_DISCRETE_SLIDER_CSS, 89.0);
        assert_eq!(zoo::CARD_H_BELOW_NO_DESC_CSS, 90.0);
        assert_eq!(zoo::CARD_H_SLIDER_WITH_DESC_CSS, 96.0);
        assert_eq!(zoo::CARD_H_BELOW_WITH_DESC_CSS, 112.0);

        // Exact composited translucent footer RGB verified from `tb1d3.zoo.modals.png`.
        assert_eq!(
            zoo::composite_srgb_over(zoo::FOOTER_BG, zoo::RAIL_BG),
            Color32::from_rgb(0x15, 0x16, 0x19)
        );
        assert_eq!(
            zoo::composite_srgb_over(zoo::FOOTER_BG, zoo::PANE_BG),
            Color32::from_rgb(0x0d, 0x0e, 0x10)
        );

        let card_inline = Rect::from_min_size(pos2(308.5, 102.0), vec2(zoo::CARD_WIDTH_CSS, 64.0));
        let child_inline = zoo::field_child_rect(card_inline, zoo::ZooFieldLayoutKind::Inline, 1.0);
        assert!((child_inline.left() - 1143.5).abs() < 1e-3);
        assert!((child_inline.width() - 160.0).abs() < 1e-3);
        assert!((child_inline.height() - 40.0).abs() < 1e-3);

        let card_below = Rect::from_min_size(pos2(308.5, 172.0), vec2(zoo::CARD_WIDTH_CSS, 90.0));
        let child_below = zoo::field_child_rect(card_below, zoo::ZooFieldLayoutKind::Below, 1.0);
        assert!((child_below.left() - 320.5).abs() < 1e-3);
        assert!((child_below.top() - 210.0).abs() < 1e-3);
        assert!((child_below.width() - zoo::FIELD_BELOW_FULL_WIDTH_CSS).abs() < 1e-3);

        let card_icon = Rect::from_min_size(pos2(308.5, 558.0), vec2(zoo::CARD_WIDTH_CSS, 112.0));
        let child_icon = zoo::field_child_rect(
            card_icon,
            zoo::ZooFieldLayoutKind::BelowIconBeforeChildren,
            1.0,
        );
        assert!((child_icon.left() - 352.5).abs() < 1e-3);
        assert!((child_icon.width() - zoo::FIELD_BELOW_INDENTED_WIDTH_CSS).abs() < 1e-3);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_field_card(ui.painter(), card_inline, false, 1.0);
                zoo::paint_field_card(ui.painter(), card_below, true, 1.0);
            },
        );
        textures.finish(&mut out);
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == card_inline && r.fill == zoo::CARD_IDLE_BG
                && r.corner_radius == CornerRadius::same(2)
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == card_below && r.fill == zoo::CARD_FOCUSED_BG
                && r.corner_radius == CornerRadius::same(2)
        )));
    }

    #[test]
    fn w91_zoo_2_modals_and_context_menu_parity() {
        // Verify exact `home.power-menu.{default,cancel}` and `settings.display.resolution-dropdown`
        // unfocused `#b8bcbf` (`GREYNEUTRAL_12`) ink and `r = 0px` white-inverted focused row.
        assert_eq!(zoo::CONTEXT_MENU_WIDTH_CSS, 280.0);
        assert_eq!(zoo::CONTEXT_MENU_ROW_HEIGHT_CSS, 48.0);
        assert_eq!(zoo::CONTEXT_MENU_PAD_CSS, 14.0);
        assert_eq!(zoo::CONTEXT_MENU_RADIUS_CSS, 0.0);
        assert_eq!(zoo::CONTEXT_MENU_DIVIDER_HEIGHT_CSS, 2.0);
        assert_eq!(zoo::CONTEXT_MENU_DIVIDER_COLOR, Color32::BLACK);
        assert_eq!(zoo::CONTEXT_MENU_IDLE_INK, Color32::from_rgb(0xb8, 0xbc, 0xbf));
        assert_eq!(zoo::CONTEXT_MENU_FOCUSED_BG, Color32::WHITE);
        assert_eq!(zoo::CONTEXT_MENU_FOCUSED_INK, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(zoo::CONTEXT_MENU_SCRIM_ALPHA, 217);
        assert_eq!(zoo::MODAL_DIALOG_WIDTH_CSS, 660.0);
        assert_eq!(zoo::MODAL_BUTTON_ROW_GAP_CSS, 12.0);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let model = PowerModalModel {
            in_game: false,
            power_supported: true,
            sleep_available: true,
            shutdown_available: true,
            restart_available: true,
            show_exit_big_picture: false, show_unavailable_client_lifecycle: false,
            desktop_switch_available: true, status_notes: Vec::new(),
        };
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
            |ui| {
                focus.current = Some(power_row_id(PowerAction::Sleep));
                focus.begin(ui, None, false);
                let _ = draw_power_modal(
                    ui, &mut focus, &mut scroll, viewport, 1.0, 1.0, 1.0, 0.0, true, &model,
                );
            },
        );
        textures.finish(&mut out);
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        // Focused Sleep row uses white fill `#ffffff` with `r = 0` and `#0e141b` ink.
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG && r.corner_radius == CornerRadius::ZERO
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Text(t) if t.galley.job.text == t!("Sleep")
                && text_shape_has_ink(t, SpPalette::FOCUS_INK)
        )));
        // Unfocused Shut Down row uses official `#b8bcbf` (`GREYNEUTRAL_12`), not `#dcdedf`.
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Text(t) if t.galley.job.text == t!("Shut Down")
                && text_shape_has_ink(t, SpPalette::GREYNEUTRAL_12)
        )));

        // Direct `paint_context_menu_row` helper emits exact `r = 0` geometry and inks.
        let r0 = Rect::from_min_size(pos2(537.0, 188.0), vec2(280.0, 48.0));
        let r1 = Rect::from_min_size(pos2(537.0, 236.0), vec2(280.0, 48.0));
        let mut out_ctx = ctx.run_ui(
            egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
            |ui| {
                zoo::paint_context_menu_row(ui.painter(), r0, "Sleep", true, true, false, 1.0);
                zoo::paint_context_menu_row(ui.painter(), r1, "Shut Down", false, true, false, 1.0);
            },
        );
        textures.finish(&mut out_ctx);
        let shapes_ctx = flat_shapes(&out_ctx);
        assert!(shapes_ctx.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == r0 && r.fill == SpPalette::FOCUS_BG && r.corner_radius == CornerRadius::ZERO
        )));
        assert!(shapes_ctx.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == r1 && r.fill == SpPalette::GREYNEUTRAL_6 && r.corner_radius == CornerRadius::ZERO
        )));
        assert!(shapes_ctx.iter().any(|s| matches!(
            s, egui::Shape::Text(t) if t.galley.job.text == "Shut Down"
                && text_shape_has_ink(t, zoo::CONTEXT_MENU_IDLE_INK)
        )));

        // Handoff dialog uses calibrated `/zoo/buttons` idle fill (`SURFACE_TRANSLUCENT_15`).
        let hctx = egui::Context::default();
        let mut htextures = crate::test_textures::FrameTextures::default();
        let dt = f64::from(egui::RawInput::default().predicted_dt);
        let settled = f64::from(hctx.global_style().animation_time) + 2.0 * dt;
        let mut saw_zoo_handoff_btn = false;
        for time in [0.0, dt, settled, settled + dt] {
            let mut hout = hctx.run_ui(
                egui::RawInput { screen_rect: Some(viewport), time: Some(time), ..Default::default() },
                |_| {
                    let _ = draw_handoff_modal(
                        &hctx,
                        Id::unique("w91-handoff-zoo-check"),
                        "Confirm",
                        "Body copy",
                        None,
                        "Cancel",
                        "Continue",
                        &mut crate::bigpicture::handoff::Input::default(),
                    );
                },
            );
            htextures.finish(&mut hout);
            saw_zoo_handoff_btn |= flat_shapes(&hout).iter().any(|s| matches!(
                s, egui::Shape::Rect(r) if r.fill == zoo::BUTTON_IDLE_BG
                    && r.corner_radius == CornerRadius::same(2)
                    && (r.rect.height() - 48.0).abs() < 0.5
            ));
        }
        assert!(saw_zoo_handoff_btn, "handoff buttons must use calibrated /zoo/buttons idle surface");
    }

    #[test]
    fn w91_zoo_3_buttons_all_states_composited_rgb_and_shadow() {
        // Exact composited sRGB parity against `tb1d3.zoo.{buttons,modals,notifications}.png`.
        assert_eq!(
            zoo::composite_srgb_over(zoo::BUTTON_IDLE_BG, zoo::CARD_IDLE_BG),
            Color32::from_rgb(0x44, 0x46, 0x4d)
        );
        assert_eq!(
            zoo::composite_srgb_over(zoo::BUTTON_IDLE_BG, zoo::PANE_BG),
            Color32::from_rgb(0x3c, 0x3e, 0x42)
        );
        assert_eq!(
            zoo::composite_srgb_over(zoo::BUTTON_IDLE_BG, zoo::MODAL_DIALOG_BG),
            UNINSTALL_BUTTON_IDLE
        );
        assert_eq!(
            zoo::composite_srgb_over(zoo::BUTTON_DISABLED_BG, zoo::CARD_IDLE_BG),
            Color32::from_rgb(0x1d, 0x1f, 0x26)
        );
        assert_eq!(
            zoo::composite_srgb_over(zoo::BUTTON_MUTED_SECONDARY_BG, zoo::CARD_IDLE_BG),
            Color32::from_rgb(0x33, 0x36, 0x3e)
        );
        assert_eq!(zoo::BUTTON_MIN_WIDTH_CSS, 160.0);
        assert_eq!(zoo::BUTTON_MAX_WIDTH_CSS, 250.0);
        assert_eq!(zoo::BUTTON_HEIGHT_CSS, 40.0);
        assert_eq!(zoo::BUTTON_MULTILINE_HEIGHT_CSS, 60.0);
        assert_eq!(zoo::BUTTON_PAD_X_CSS, 24.0);
        assert_eq!(zoo::BUTTON_PAD_Y_CSS, 10.0);
        assert_eq!(zoo::BUTTON_RADIUS_CSS, 2.0);
        assert_eq!(zoo::BUTTON_FOCUSED_INK, Color32::from_rgb(0x23, 0x26, 0x2e));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(pos2(100.0, 100.0), vec2(160.0, 40.0));
        for state in [
            zoo::ZooButtonState::Idle,
            zoo::ZooButtonState::Focused,
            zoo::ZooButtonState::Disabled,
            zoo::ZooButtonState::MutedSecondary,
            zoo::ZooButtonState::PrimaryGreen,
            zoo::ZooButtonState::PrimaryBlue,
            zoo::ZooButtonState::DestructiveFocused,
            zoo::ZooButtonState::HighContrastFocused,
        ] {
            let (expected_fill, expected_ink) = zoo::zoo_button_colors(state);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
                |ui| {
                    zoo::paint_zoo_button(ui.painter(), rect, "Click me", state, 1.0);
                },
            );
            textures.finish(&mut out);
            let shapes = flat_shapes(&out);
            assert_finite(&shapes);
            assert!(shapes.iter().any(|s| matches!(
                s, egui::Shape::Rect(r) if r.rect == rect && r.fill == expected_fill
                    && r.corner_radius == CornerRadius::same(2)
            )), "button fill mismatch for {state:?}");
            assert!(shapes.iter().any(|s| matches!(
                s, egui::Shape::Text(t) if t.galley.job.text == "Click me"
                    && text_shape_has_ink(t, expected_ink)
            )), "button ink mismatch for {state:?}");
            let has_shadow = shapes.iter().any(|s| matches!(
                s, egui::Shape::Rect(r) if r.rect.min.y > rect.min.y && r.fill == Color32::from_rgba_unmultiplied(0, 0, 0, 36)
            ));
            let expect_shadow = matches!(
                state,
                zoo::ZooButtonState::Focused
                    | zoo::ZooButtonState::DestructiveFocused
                    | zoo::ZooButtonState::HighContrastFocused
            );
            assert_eq!(has_shadow, expect_shadow, "shadow mismatch for {state:?}");
        }
    }

    #[test]
    fn w91_zoo_4_toggles_on_off_focused_and_disabled_states() {
        assert_eq!(zoo::TOGGLE_WIDTH_CSS, 38.0);
        assert_eq!(zoo::TOGGLE_HEIGHT_CSS, 22.0);
        assert_eq!(zoo::TOGGLE_THUMB_DIAMETER_CSS, 22.0);
        assert_eq!(zoo::TOGGLE_TRAVEL_CSS, 16.0);
        assert_eq!(zoo::TOGGLE_FOCUSED_HALO_COLOR, Color32::from_rgb(0x8a, 0x91, 0x99));
        assert_eq!(zoo::TOGGLE_DISABLED_TRACK_BG, Color32::from_rgb(0x67, 0x70, 0x7b));
        assert_eq!(zoo::TOGGLE_DISABLED_THUMB_BG, Color32::from_rgb(0x8b, 0x92, 0x9a));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(pos2(1261.5, 114.0), vec2(38.0, 22.0));

        // ON idle: `#1a9fff` track + `#ffffff` thumb at right (+16 CSS travel) + soft shadow.
        let mut out_on = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_zoo_toggle(
                    ui.painter(),
                    rect,
                    zoo::ZooToggleState { on: true, focused: false, disabled: false },
                    1.0,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_on);
        let on_shapes = flat_shapes(&out_on);
        assert_finite(&on_shapes);
        assert!(on_shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == SpPalette::BLUE_8 && (r.rect.width() - 38.0).abs() < 1e-3
        )));
        let on_thumb = on_shapes.iter().find_map(|s| match s {
            egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(*c),
            _ => None,
        }).expect("ON white thumb");
        assert!((on_thumb.radius - 11.0).abs() < 1e-3);
        assert!((on_thumb.center.x - (rect.left() + 11.0 + 16.0)).abs() < 1e-3);

        // OFF idle: translucent track (`#44464d` over `#23262e`) + thumb at left edge.
        let mut out_off = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_zoo_toggle(
                    ui.painter(),
                    rect,
                    zoo::ZooToggleState { on: false, focused: false, disabled: false },
                    0.0,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_off);
        let off_shapes = flat_shapes(&out_off);
        assert!(off_shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15
        )));
        let off_thumb = off_shapes.iter().find_map(|s| match s {
            egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(*c),
            _ => None,
        }).expect("OFF white thumb");
        assert!((on_thumb.center.x - off_thumb.center.x - 16.0).abs() < 1e-3);

        // Focused ON: `#8a9199` outer halo + expanded `25x26` white ellipse with `#67707b` border.
        let mut out_focus = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_zoo_toggle(
                    ui.painter(),
                    rect,
                    zoo::ZooToggleState { on: true, focused: true, disabled: false },
                    1.0,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_focus);
        let focus_shapes = flat_shapes(&out_focus);
        assert!(focus_shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.stroke.color == zoo::TOGGLE_FOCUSED_HALO_COLOR
        )));
        assert!(focus_shapes.iter().any(|s| matches!(
            s, egui::Shape::Ellipse(e) if e.fill == SpPalette::FOCUS_BG
                && (e.radius.x * 2.0 - 25.0).abs() < 1e-3
                && (e.radius.y * 2.0 - 26.0).abs() < 1e-3
                && e.stroke.color == zoo::TOGGLE_FOCUSED_THUMB_BORDER_COLOR
        )));

        // Disabled OFF: `#67707b` track + `#8b929a` thumb + soft shadow rings (verified in `tb1d3.zoo.toggles.png`).
        let mut out_dis = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_zoo_toggle(
                    ui.painter(),
                    rect,
                    zoo::ZooToggleState { on: false, focused: false, disabled: true },
                    0.0,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_dis);
        let dis_shapes = flat_shapes(&out_dis);
        assert!(dis_shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == zoo::TOGGLE_DISABLED_TRACK_BG
        )));
        let dis_circles: Vec<_> = dis_shapes.iter().filter_map(|s| match s {
            egui::Shape::Circle(c) => Some(*c),
            _ => None,
        }).collect();
        assert_eq!(dis_circles.len(), 4, "disabled toggle paints 3 soft shadow rings + thumb");
        assert_eq!(dis_circles.last().unwrap().fill, zoo::TOGGLE_DISABLED_THUMB_BG);
    }

    #[test]
    fn w91_zoo_5_sliders_track_fill_thumb_notches_and_default_triangle() {
        assert_eq!(zoo::SLIDER_BELOW_WIDTH_CSS, 983.0);
        assert_eq!(zoo::SLIDER_INLINE_WIDTH_CSS, 250.0);
        assert_eq!(zoo::SLIDER_QAM_WIDTH_CSS, 240.0);
        assert_eq!(zoo::SLIDER_TRACK_HEIGHT_CSS, 6.0);
        assert_eq!(zoo::SLIDER_TRACK_RADIUS_CSS, 3.0);
        assert_eq!(zoo::SLIDER_HANDLE_DIAMETER_CSS, 24.0);
        assert_eq!(zoo::SLIDER_NOTCH_SLOT_HEIGHT_CSS, 39.0);

        let bounds = Rect::from_min_size(pos2(320.5, 140.0), vec2(983.0, 39.0));
        let layout = zoo::compute_zoo_slider_layout(bounds, 0.5, Some(0.25), 1.0);
        assert!((layout.full_track.width() - 983.0).abs() < 1e-3);
        assert!((layout.full_track.height() - 6.0).abs() < 1e-3);
        assert!((layout.full_track.top() - 149.0).abs() < 1e-3);
        assert!((layout.handle_radius - 12.0).abs() < 1e-3);
        assert!((layout.handle_center.y - 152.0).abs() < 1e-3);
        let tri = layout.default_indicator.expect("default triangle");
        assert!(((tri[1].x - tri[0].x) - zoo::SLIDER_DEFAULT_TRIANGLE_W_CSS).abs() < 1e-3);
        assert!(((tri[2].y - tri[0].y) - zoo::SLIDER_DEFAULT_TRIANGLE_H_CSS).abs() < 1e-3);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                let _ = zoo::paint_zoo_slider(
                    ui.painter(),
                    bounds,
                    0.5,
                    Some(0.25),
                    Some(("45", "90")),
                    true,
                    1.0,
                );
            },
        );
        textures.finish(&mut out);
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == layout.full_track
                && r.fill == SpPalette::SLIDER_TRACK_UNFILLED
                && r.corner_radius == CornerRadius::same(3)
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == layout.active_fill && r.fill == SpPalette::BLUE_8
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Path(p) if p.fill == zoo::SLIDER_DEFAULT_TRIANGLE_COLOR && p.points.len() == 3
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG && (c.radius - 12.0).abs() < 1e-3
                && c.stroke == Stroke::NONE
        )), "slider handle uses soft shadow, not a harsh solid border stroke");
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t) if t.galley.job.text == "45")));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t) if t.galley.job.text == "90")));

        // NaN bounds safety: never panics or emits non-finite shapes.
        let nan_layout = zoo::compute_zoo_slider_layout(
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(250.0, 24.0)),
            f32::NAN,
            Some(f32::NAN),
            f32::NAN,
        );
        assert_eq!(nan_layout.full_track, Rect::ZERO);
    }

    #[test]
    fn w91_zoo_6_dropdowns_trigger_chevron_and_disabled_state() {
        assert_eq!(zoo::DROPDOWN_WIDTH_CSS, 250.0);
        assert_eq!(
            zoo::DROPDOWN_COMPACT_WIDTH_CSS + zoo::DROPDOWN_GEAR_GAP_CSS + zoo::BUTTON_ICON_SQUARE_CSS,
            zoo::DROPDOWN_WIDTH_CSS
        );
        assert_eq!(zoo::DROPDOWN_HEIGHT_CSS, 40.0);
        assert_eq!(zoo::DROPDOWN_PAD_X_CSS, 16.0);
        assert_eq!(zoo::DROPDOWN_PAD_Y_CSS, 10.0);
        assert_eq!(zoo::DROPDOWN_RADIUS_CSS, 2.0);

        let rect = Rect::from_min_size(pos2(1053.5, 114.0), vec2(250.0, 40.0));
        let pts = zoo::dropdown_chevron_points(rect, 1.0);
        assert!(((pts[1].x - pts[0].x) - zoo::DROPDOWN_CHEVRON_W_CSS).abs() < 1e-3);
        assert!(((pts[2].y - pts[0].y) - zoo::DROPDOWN_CHEVRON_H_CSS).abs() < 1e-3);
        assert!(((rect.right() - pts[1].x) - zoo::DROPDOWN_CHEVRON_RIGHT_INSET_CSS).abs() < 1e-3);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (state, expected_ink) in [
            (zoo::ZooButtonState::Idle, zoo::BUTTON_IDLE_INK),
            (zoo::ZooButtonState::Focused, zoo::BUTTON_FOCUSED_INK),
            (zoo::ZooButtonState::Disabled, zoo::BUTTON_DISABLED_INK),
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
                |ui| {
                    zoo::paint_zoo_dropdown_trigger(ui.painter(), rect, "Two", state, 1.0);
                },
            );
            textures.finish(&mut out);
            let shapes = flat_shapes(&out);
            assert_finite(&shapes);
            assert!(shapes.iter().any(|s| matches!(
                s, egui::Shape::Path(p) if p.fill == expected_ink && p.points.len() == 3
            )), "chevron triangle ink mismatch for {state:?}");
            assert!(shapes.iter().any(|s| matches!(
                s, egui::Shape::Text(t) if t.galley.job.text == "Two"
                    && text_shape_has_ink(t, expected_ink)
            )));
        }
    }

    #[test]
    fn w91_zoo_7_misc_text_input_progress_bar_and_checkbox() {
        assert_eq!(
            zoo::composite_srgb_over(zoo::TEXT_INPUT_IDLE_BG, zoo::PANE_BG),
            Color32::from_rgb(0x31, 0x33, 0x38)
        );
        assert_eq!(zoo::TEXT_INPUT_HEIGHT_CSS, 40.0);
        assert_eq!(zoo::TEXT_INPUT_RADIUS_CSS, 0.0);
        assert_eq!(zoo::PROGRESS_BAR_WIDTH_CSS, 250.0);
        assert_eq!(zoo::PROGRESS_BAR_HEIGHT_CSS, 8.0);
        assert_eq!(zoo::PROGRESS_BAR_RADIUS_CSS, 10.0);
        assert_eq!(zoo::PROGRESS_BAR_TRACK_BG, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(zoo::PROGRESS_BAR_FILL_BG, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(zoo::CHECKBOX_SIZE_CSS, 22.0);
        assert_eq!(zoo::CHECKBOX_RADIUS_CSS, 2.0);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let input_rect = Rect::from_min_size(pos2(308.5, 226.0), vec2(1007.0, 40.0));
        let prog_rect = Rect::from_min_size(pos2(1053.5, 376.0), vec2(250.0, 8.0));
        let check_rect = Rect::from_min_size(pos2(400.0, 500.0), vec2(22.0, 22.0));

        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_zoo_text_input(ui.painter(), input_rect, "", "Type here", false, 1.0);
                zoo::paint_zoo_progress_bar(ui.painter(), prog_rect, Some(0.6), 0.0, 1.0);
                zoo::paint_zoo_progress_bar(
                    ui.painter(),
                    prog_rect.translate(vec2(0.0, 68.0)),
                    None,
                    0.35,
                    1.0,
                );
                zoo::paint_zoo_checkbox(ui.painter(), check_rect, true, true, 1.0);
            },
        );
        textures.finish(&mut out);
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == input_rect
                && r.fill == zoo::TEXT_INPUT_IDLE_BG
                && r.corner_radius == CornerRadius::ZERO
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Text(t) if t.galley.job.text == "Type here"
                && text_shape_has_ink(t, zoo::TEXT_INPUT_PLACEHOLDER_INK)
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == prog_rect
                && r.fill == zoo::PROGRESS_BAR_TRACK_BG
                && r.corner_radius == CornerRadius::same(10)
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == zoo::PROGRESS_BAR_FILL_BG
                && (r.rect.width() - 150.0).abs() < 1e-3
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == zoo::PROGRESS_BAR_FILL_BG
                && (r.rect.width() - zoo::PROGRESS_BAR_INDETERMINATE_W_CSS).abs() < 1e-3
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == check_rect && r.fill == zoo::CHECKBOX_BG
        )));
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Path(p) if p.points.len() == 3
        )));

        // Focused text input inverts to `#ffffff` bg + `#0e141b` ink.
        let mut out_f = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_zoo_text_input(ui.painter(), input_rect, "TUNIC", "Type here", true, 1.0);
            },
        );
        textures.finish(&mut out_f);
        let f_shapes = flat_shapes(&out_f);
        assert!(f_shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == input_rect && r.fill == SpPalette::FOCUS_BG
        )));
        assert!(f_shapes.iter().any(|s| matches!(
            s, egui::Shape::Text(t) if t.galley.job.text == "TUNIC"
                && text_shape_has_ink(t, SpPalette::FOCUS_INK)
        )));
    }

    #[test]
    fn w91_zoo_8_typography_all_13_steamos_tiers() {
        let expected: [(zoo::ZooTypeStyle, f32, u16, f32, f32, Color32); 13] = [
            (zoo::ZooTypeStyle::GiantHeading, 28.0, 700, 34.0, 0.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::HeadingEmphasis, 22.0, 700, 28.0, 0.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::Heading, 22.0, 400, 28.0, 0.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::HeadingSmall, 18.0, 400, 22.0, 0.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::Label, 16.0, 500, 20.0, 1.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::SubHeading, 12.0, 700, 22.0, 0.5, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::BodyExtrabold, 16.0, 800, 20.0, 0.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::BodyEmphasis, 16.0, 500, 20.0, 0.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::Body, 16.0, 400, 20.0, 0.0, SpPalette::FIELD_LABEL),
            (zoo::ZooTypeStyle::BodyItalic, 16.0, 400, 20.0, 0.0, SpPalette::GREYNEUTRAL_12),
            (zoo::ZooTypeStyle::BodySmall, 14.0, 400, 20.0, 0.0, SpPalette::HIGH_EMPHASIS),
            (zoo::ZooTypeStyle::MicroCaps, 10.0, 700, 10.0, 0.5, SpPalette::FIELD_LABEL),
            (zoo::ZooTypeStyle::Caption, 12.0, 400, 16.0, 0.0, SpPalette::GREYNEUTRAL_12),
        ];
        assert_eq!(zoo::ZooTypeStyle::ALL.len(), expected.len());
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen()), ..Default::default() },
            |ui| {
                for (i, (style, size, weight, lh, ls, color)) in expected.into_iter().enumerate() {
                    let spec = style.spec();
                    assert_eq!(spec.size_css, size, "{style:?} size");
                    assert_eq!(spec.weight, weight, "{style:?} weight");
                    assert_eq!(spec.line_height_css, lh, "{style:?} line_height");
                    assert_eq!(spec.letter_spacing_css, ls, "{style:?} letter_spacing");
                    assert_eq!(spec.color, color, "{style:?} color");
                    let job = style.layout_job("Sample text", 600.0, zoo::REF_DPR);
                    if spec.uppercase {
                        assert_eq!(job.text, "SAMPLE TEXT");
                    }
                    let galley = ui.painter().layout_job(job);
                    ui.painter().galley(pos2(20.0, 20.0 + i as f32 * 40.0), galley, color);
                }
            },
        );
        textures.finish(&mut out);
        assert_finite(&flat_shapes(&out));
    }

    #[test]
    fn w91_zoo_9_glyphs_4_tiers_preserve_dynamic_controller_families() {
        assert_eq!(zoo::ZooGlyphTier::Small.size_css(), 16.0);
        assert_eq!(zoo::ZooGlyphTier::Medium.size_css(), 22.0);
        assert_eq!(zoo::ZooGlyphTier::FooterMedium.size_css(), 25.0);
        assert_eq!(zoo::ZooGlyphTier::Large.size_css(), 36.0);
        assert_eq!(zoo::ZooGlyphTier::Knockout.size_css(), 22.0);

        // Dynamic controller icon switching across all 4 families without ever hardcoding STEAM.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut emitted = Vec::new();
        for family in [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Keyboard,
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen()), ..Default::default() },
                |ui| {
                    for (idx, tier) in [
                        zoo::ZooGlyphTier::Small,
                        zoo::ZooGlyphTier::Medium,
                        zoo::ZooGlyphTier::Large,
                        zoo::ZooGlyphTier::Knockout,
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        zoo::paint_zoo_glyph_tier(
                            ui.painter(),
                            pos2(100.0 + idx as f32 * 80.0, 100.0),
                            SteamGlyph::FaceConfirm,
                            family,
                            tier,
                            1.0,
                        );
                    }
                },
            );
            textures.finish(&mut out);
            let shapes = flat_shapes(&out);
            assert_finite(&shapes);
            assert!(shapes.len() >= 4, "all 4 glyph tiers painted for {family:?}");
            assert!(
                !shapes.iter().any(|s| matches!(s, egui::Shape::Text(t) if t.galley.job.text == "STEAM")),
                "FaceConfirm must never hardcode a STEAM pill for {family:?}"
            );
            emitted.push(shapes.len());
        }
        assert!(emitted.iter().all(|&n| n >= 4));
    }

    #[test]
    fn w91_zoo_10_notifications_tabs_and_5_focus_styles() {
        // `/zoo/notifications` grid geometry.
        assert_eq!(zoo::NOTIF_FULL_BTN_W_CSS, 1007.0);
        assert_eq!(zoo::NOTIF_FULL_BTN_H_CSS, 40.0);
        assert_eq!(zoo::NOTIF_FULL_BTN_GAP_Y_CSS, 20.0);
        assert_eq!(zoo::NOTIF_GRID_COLS, 5);
        assert_eq!(zoo::NOTIF_GRID_BTN_W_CSS, 180.0);
        assert_eq!(zoo::NOTIF_GRID_BTN_H_CSS, 40.0);
        assert_eq!(zoo::NOTIF_GRID_GAP_CSS, 10.0);

        // Left-rail active focused tab start gradient composites to `#245b85` over `#2b2d33`
        // (within 1 LSB of `#245a85` measured in `tb1d3.zoo.modals.png`).
        let tab_left = zoo::composite_srgb_over(SpPalette::ACTIVE_TAB_BLUE_40, zoo::RAIL_BG);
        assert_eq!(tab_left, Color32::from_rgb(0x24, 0x5b, 0x85));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let tab_rect = Rect::from_min_size(pos2(0.0, 124.0), vec2(zoo::RAIL_WIDTH_CSS, zoo::RAIL_TAB_HEIGHT_CSS));
        let pill_rect = Rect::from_min_size(pos2(200.0, 52.0), vec2(120.0, zoo::PILL_TAB_HEIGHT_CSS));
        let card_rect = Rect::from_min_size(pos2(308.5, 138.0), vec2(400.0, 64.0));
        let btn_rect = Rect::from_min_size(pos2(320.5, 150.0), vec2(160.0, 40.0));
        let menu_rect = Rect::from_min_size(pos2(0.0, 200.0), vec2(240.0, 48.0));
        let toggle_rect = Rect::from_min_size(pos2(500.0, 200.0), vec2(38.0, 22.0));

        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen()), ..Default::default() },
            |ui| {
                zoo::paint_left_rail_tab(ui.painter(), tab_rect, "Modals", true, true, 1.0);
                zoo::paint_left_rail_tab(
                    ui.painter(),
                    tab_rect.translate(vec2(0.0, 42.0)),
                    "Buttons",
                    false,
                    false,
                    1.0,
                );
                zoo::paint_pill_tab(ui.painter(), pill_rect, "RECOMMENDED", true, 1.0);
                zoo::paint_zoo_focus_ring(ui.painter(), card_rect, zoo::ZooFocusStyle::FieldCard, 1.0);
                zoo::paint_zoo_focus_ring(ui.painter(), btn_rect, zoo::ZooFocusStyle::WhiteInversionButton, 1.0);
                zoo::paint_zoo_focus_ring(ui.painter(), menu_rect, zoo::ZooFocusStyle::WhiteInversionMenuRow, 1.0);
                zoo::paint_zoo_focus_ring(ui.painter(), toggle_rect, zoo::ZooFocusStyle::ToggleHalo, 1.0);
                zoo::paint_zoo_focus_ring(
                    ui.painter(),
                    menu_rect.translate(vec2(0.0, 60.0)),
                    zoo::ZooFocusStyle::MainMenuBand { active_route: true },
                    1.0,
                );
            },
        );
        textures.finish(&mut out);
        let shapes = flat_shapes(&out);
        assert_finite(&shapes);
        // Active+focused left rail tab paints `1.41 CSS` `#1a9fff` border + blue gradient mesh.
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == SpPalette::BLUE_8
                && (r.rect.width() - zoo::RAIL_TAB_BORDER_LEFT_CSS).abs() < 1e-3
                && (r.rect.height() - zoo::RAIL_TAB_HEIGHT_CSS).abs() < 1e-3
        )));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Mesh(_))));
        // Active pill tab paints translucent pill with `r = 64`.
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.rect == pill_rect
                && r.fill == SpPalette::SURFACE_TRANSLUCENT_15
                && r.corner_radius == CornerRadius::same(64)
        )));
        // MainMenu active band paints `SURFACE_TRANSLUCENT_20` + `#1a9fff` left indicator.
        assert!(shapes.iter().any(|s| matches!(
            s, egui::Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_20
                && r.corner_radius == CornerRadius::ZERO
        )));
    }

    #[test]
    fn w91_zoo_software_pixel_smoke_verifies_composited_rgb_buffers() {
        // Software-composite emitted `Shape::Rect` primitives into a small RGBA buffer
        // and verify pixel-level RGB parity against measured 1080p `/zoo/*` golden samples.
        const W: usize = 320;
        const H: usize = 160;
        let render_rects = |bg: Color32, draw: &dyn Fn(&Painter)| -> Vec<Color32> {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let canvas = Rect::from_min_size(Pos2::ZERO, vec2(W as f32, H as f32));
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(canvas), ..Default::default() },
                |ui| draw(ui.painter()),
            );
            textures.finish(&mut out);
            let mut buf = vec![bg; W * H];
            for shape in flat_shapes(&out) {
                if let egui::Shape::Rect(r) = shape {
                    if r.fill != Color32::TRANSPARENT {
                        let x0 = (r.rect.left().ceil() as isize).clamp(0, W as isize) as usize;
                        let x1 = (r.rect.right().floor() as isize).clamp(0, W as isize) as usize;
                        let y0 = (r.rect.top().ceil() as isize).clamp(0, H as isize) as usize;
                        let y1 = (r.rect.bottom().floor() as isize).clamp(0, H as isize) as usize;
                        for y in y0..y1 {
                            for x in x0..x1 {
                                buf[y * W + x] = zoo::composite_srgb_over(r.fill, buf[y * W + x]);
                            }
                        }
                    }
                }
            }
            buf
        };

        let buf = render_rects(zoo::PANE_BG, &|p| {
            let card = Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, 90.0));
            zoo::paint_field_card(p, card, false, 1.0);
            zoo::paint_zoo_button(
                p,
                Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 40.0)),
                "Click me",
                zoo::ZooButtonState::Idle,
                1.0,
            );
            zoo::paint_zoo_button(
                p,
                Rect::from_min_size(pos2(160.0, 20.0), vec2(120.0, 40.0)),
                "Can't click",
                zoo::ZooButtonState::Disabled,
                1.0,
            );
            zoo::paint_zoo_text_input(
                p,
                Rect::from_min_size(pos2(10.0, 110.0), vec2(300.0, 40.0)),
                "",
                "Type here",
                false,
                1.0,
            );
        });
        let px = |x: usize, y: usize| buf[y * W + x];
        // Card surface `#23262e`, idle button `#44464d`, disabled button `#1d1f26`, text input `#313338`.
        assert_eq!(px(15, 80), Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(px(80, 40), Color32::from_rgb(0x44, 0x46, 0x4d));
        assert_eq!(px(220, 40), Color32::from_rgb(0x1d, 0x1f, 0x26));
        assert_eq!(px(150, 130), Color32::from_rgb(0x31, 0x33, 0x38));
    }

    #[test]
    fn w93_zoo_and_pin_modal_final_audit_regressions() {
        // 1. Wrapped 80px inline field card (`tb1d3.zoo.fieldlayouts.png`) top-aligns
        // its inline control to `card.top + 12 CSS` rather than drifting downward.
        let wrapped_card = Rect::from_min_size(pos2(308.5, 268.0), vec2(zoo::CARD_WIDTH_CSS, zoo::CARD_H_WRAPPED_INLINE_CSS));
        let inline_child = zoo::field_child_rect(wrapped_card, zoo::ZooFieldLayoutKind::Inline, 1.0);
        assert!((inline_child.top() - 280.0).abs() < 1e-3, "expected y=280.0, got {}", inline_child.top());
        assert!((inline_child.left() - 1143.5).abs() < 1e-3);

        // 2. Exact pixel-measured inks for disabled buttons/dropdowns (`#7b7d82`)
        // and text input placeholder (`#67707b`) + caption (`#acb2b8`).
        assert_eq!(zoo::BUTTON_DISABLED_INK, Color32::from_rgb(0x7b, 0x7d, 0x82));
        assert_eq!(zoo::TEXT_INPUT_PLACEHOLDER_INK, Color32::from_rgb(0x67, 0x70, 0x7b));
        assert_eq!(zoo::TEXT_INPUT_CAPTION_INK, Color32::from_rgb(0xac, 0xb2, 0xb8));

        // 3. Multiline 60px `/zoo/modals` button wraps to 2 centered lines without
        // single-line truncation, while 40px buttons stay single-line.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let multi_rect = Rect::from_min_size(pos2(1053.5, 150.0), vec2(210.0, zoo::BUTTON_MULTILINE_HEIGHT_CSS));
        let single_rect = Rect::from_min_size(pos2(320.5, 150.0), vec2(160.0, zoo::BUTTON_HEIGHT_CSS));
        let mut out_btn = ctx.run_ui(
            egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
            |ui| {
                zoo::paint_zoo_button(
                    ui.painter(),
                    multi_rect,
                    "GenericConfirmDialog Dialog",
                    zoo::ZooButtonState::Idle,
                    1.0,
                );
                zoo::paint_zoo_button(
                    ui.painter(),
                    single_rect,
                    "A very long single line button label that must ellipsize",
                    zoo::ZooButtonState::Idle,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_btn);
        let btn_shapes = flat_shapes(&out_btn);
        assert_finite(&btn_shapes);
        let multi_text = btn_shapes.iter().find_map(|s| match s {
            egui::Shape::Text(t) if t.galley.job.text == "GenericConfirmDialog Dialog" => Some(t),
            _ => None,
        }).expect("multiline button text");
        assert!(multi_text.galley.rows.len() >= 2, "60px button must wrap across 2 rows");
        assert!(!multi_text.galley.elided, "60px button label must not ellipsize on line 1");
        let single_text = btn_shapes.iter().find_map(|s| match s {
            egui::Shape::Text(t) if t.galley.job.text.starts_with("A very long single") => Some(t),
            _ => None,
        }).expect("single-line button text");
        assert_eq!(single_text.galley.rows.len(), 1, "40px button stays single-line");

        // 4. Wide `/zoo/glyphs` pills preserve `width: auto` aspect ratio across all
        // 4 controller families without hardcoding STEAM.
        for family in [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Keyboard,
        ] {
            let mut out_g = ctx.run_ui(
                egui::RawInput { screen_rect: Some(zoo_viewport()), ..Default::default() },
                |ui| {
                    zoo::paint_zoo_glyph_tier(
                        ui.painter(),
                        pos2(200.0, 200.0),
                        SteamGlyph::Lb,
                        family,
                        zoo::ZooGlyphTier::Large,
                        1.0,
                    );
                },
            );
            textures.finish(&mut out_g);
            let g_shapes = flat_shapes(&out_g);
            assert_finite(&g_shapes);
            let wide_bg = g_shapes.iter().find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect.width() > r.rect.height() + 4.0 => Some(r.rect),
                _ => None,
            });
            assert!(wide_bg.is_some(), "wide bumper glyph must keep width > height for {family:?}");
        }

        // 5. Quick-PIN Backspace/Cancel row aligns flush with Switch Mode, 2x4 grid,
        // and Confirm CTA (fixes prior 100 CSS px leftward shift on 1280x800 / 1080p).
        let pin_spec = PinModalViewSpec {
            mandatory: false,
            purpose: PinModalPurpose::Unlock,
            confirm_second_stage: false,
            input_mode: PinInputMode::QuickPin,
            entered_len: 4,
            focused_cell: KeypadCell::Cancel,
            locked_out: false,
            feedback: None,
            error_shake_elapsed_secs: None,
            family: GlyphFamily::Xbox,
        };
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        for vp in [
            Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)),
            Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)),
        ] {
            let mut out_pin = ctx.run_ui(
                egui::RawInput { screen_rect: Some(vp), ..Default::default() },
                |ui| {
                    let _ = draw_pin_modal(ui, vp, 1.0, true, &pin_spec);
                },
            );
            textures.finish(&mut out_pin);
            let pin_shapes = flat_shapes(&out_pin);
            assert_finite(&pin_shapes);
            let expected_left = vp.center().x - 0.5 * 412.0;
            let expected_right = vp.center().x + 0.5 * 412.0;
            // Cancel is focused -> FOCUS_BG fill; its right edge must align flush with Confirm CTA.
            let cancel_rect = pin_shapes.iter().find_map(|s| match s {
                egui::Shape::Rect(r)
                    if r.fill == SpPalette::FOCUS_BG
                        && (r.rect.height() - 52.0).abs() < 0.5
                        && (r.rect.width() - 202.0).abs() < 1.0 =>
                {
                    Some(r.rect)
                }
                _ => None,
            }).expect("focused Quick-PIN Cancel button");
            let confirm_rect = pin_shapes.iter().find_map(|s| match s {
                egui::Shape::Rect(r)
                    if r.fill == zoo::BUTTON_IDLE_BG
                        && (r.rect.height() - 52.0).abs() < 0.5
                        && (r.rect.width() - 412.0).abs() < 1.0 =>
                {
                    Some(r.rect)
                }
                _ => None,
            }).expect("Quick-PIN Confirm button");
            assert!((confirm_rect.left() - expected_left).abs() < 0.5);
            assert!((confirm_rect.right() - expected_right).abs() < 0.5);
            assert!(
                (cancel_rect.right() - confirm_rect.right()).abs() < 0.5,
                "Quick-PIN Cancel right {} must align with Confirm right {}",
                cancel_rect.right(),
                confirm_rect.right()
            );
        }
    }

    #[test]
    fn w52_m28j_confirm_modal_scale_and_large_text_keeps_scroll_cancel_and_touch_clip() {
        for presentation in [ConfirmPresentation::Standard, ConfirmPresentation::Uninstall] {
            for scale in [1.0_f32, 1.25, 1.5] {
                let mut prev_heading_h = 0.0_f32;
                for text_pct in [100_u8, 125, 150] {
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(680.0, 360.0));
                    let mut spec = restart_confirm_spec();
                    spec.title = "Confirm dangerous action".to_owned();
                    let heading = spec.title.to_uppercase();
                    let tail = "Synthetic tail marker M28J-END".to_owned();
                    spec.body_lines = vec![
                        format!("{} {}", "Long synthetic risk review copy ".repeat(40), tail),
                    ];
                    spec.warning_callout = Some(
                        "Synthetic warning: unsaved progress and active downloads may be interrupted."
                            .to_owned(),
                    );
                    let mut focus = Focus::default();
                    let mut scroll = Scroller::default();
                    let mut footer = None;
                    let mut heading_h = 0.0_f32;
                    for (frame, delta) in [0.0, 40_000.0, 0.0].into_iter().enumerate() {
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen),
                            focused: true,
                            ..Default::default()
                        }, |ui| {
                            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(
                                ui.ctx(),
                                text_pct,
                            );
                            focus.begin(ui, None, false);
                            let hit = draw_confirm_modal_with_style(
                                ui,
                                &mut focus,
                                &mut scroll,
                                screen,
                                scale,
                                1.0,
                                delta,
                                true,
                                &spec,
                                presentation,
                                Some(Id::new(("m28j-confirm", scale.to_bits(), text_pct))),
                            );
                            assert!(!hit.cancel_activated && !hit.confirm_activated);
                            assert_eq!(focus.current, Some(spec.cancel_id));
                            let cancel = ui.ctx().read_response(spec.cancel_id).expect("live Cancel");
                            let confirm = ui.ctx().read_response(spec.confirm_id).expect("live Confirm");
                            assert!(screen.contains_rect(cancel.rect) && screen.contains_rect(confirm.rect));
                            assert!(cancel.rect.right() < confirm.rect.left());
                            assert_eq!(cancel.interact_rect, cancel.rect);
                            assert_eq!(confirm.interact_rect, confirm.rect);
                            let pair = (cancel.rect, confirm.rect);
                            assert_eq!(*footer.get_or_insert(pair), pair);
                        });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        if frame == 0 {
                            let (title_text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Text(t) if t.galley.job.text.as_str() == heading.as_str() => {
                                    Some((t, shape.clip_rect))
                                }
                                _ => None,
                            }).expect("painted confirm heading");
                            assert!(!title_text.galley.elided);
                            assert!(clip.bottom() <= footer.unwrap().0.top());
                            heading_h = title_text.galley.size().y;
                        } else if frame == 1 {
                            assert!(scroll.pos > 0.0, "long copy must scroll at {scale} / {text_pct}%");
                        }
                    }
                    assert!(
                        heading_h >= prev_heading_h,
                        "heading must scale up with text_pct: {heading_h} vs {prev_heading_h} at {scale}/{text_pct}%"
                    );
                    prev_heading_h = heading_h;
                }
            }
        }

        // Changing text_pct mid-review (100% -> 150%) resets scroll, restores default Cancel,
        // and blocks any stale confirm press on the replacement frame.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 320.0));
        let mut spec = restart_confirm_spec();
        spec.body_lines = vec!["Long synthetic disclosure line. ".repeat(80)];
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        for (frame, text_pct, delta, arm_confirm) in [
            (0, 100_u8, 0.0, false),
            (1, 100, 40_000.0, false),
            (2, 150, 0.0, true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                focused: true,
                ..Default::default()
            }, |ui| {
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(
                    ui.ctx(),
                    text_pct,
                );
                if arm_confirm {
                    focus.current = Some(spec.confirm_id);
                }
                focus.begin(ui, None, arm_confirm);
                let hit = draw_confirm_modal(
                    ui, &mut focus, &mut scroll, screen, 1.25, 1.0, delta, true, &spec,
                );
                assert!(!hit.confirm_activated && !hit.cancel_activated);
                assert_eq!(focus.current, Some(spec.cancel_id));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            if frame == 1 {
                assert!(scroll.pos > 0.0);
            } else {
                assert_eq!(scroll.pos, 0.0);
                assert_eq!(scroll.target, 0.0);
            }
        }
    }

    #[test]
    fn w52_m28j_handoff_modal_scale_and_large_text_keeps_scroll_and_fixed_actions() {
        use super::super::super::handoff::{Consent, Input};
        let message = format!("{} M28J-TAIL", "Long synthetic handoff disclosure ".repeat(45));
        for zoom in [1.0_f32, 1.25, 1.5] {
            for text_pct in [100_u8, 125, 150] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.set_zoom_factor(zoom);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 600.0) / zoom);
                let mut consent = Consent::default();
                let mut footer = None;
                let mut default_cancel_seen = false;
                let dt = 0.033;
                let settled = f64::from(ctx.global_style().animation_time) + 3.0 * dt;
                for frame in 0..8 {
                    let time = if frame < 3 {
                        frame as f64 * dt
                    } else {
                        settled + (frame - 3) as f64 * dt
                    };
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen),
                        focused: true,
                        time: Some(time),
                        ..Default::default()
                    }, |_| {
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(
                            &ctx,
                            text_pct,
                        );
                        let mut input = Input::default();
                        let modal = draw_handoff_modal(
                            &ctx,
                            Id::unique(("m28j-handoff", zoom.to_bits(), text_pct)),
                            "Open the official Steam client?",
                            &message,
                            Some("One launch only."),
                            "Cancel",
                            "Open Steam this time",
                            &mut input,
                        );
                        assert!(consent.decide_for_request(
                            99,
                            input,
                            &modal,
                            SpPalette::FOCUS_BG,
                        ).is_none());
                        if frame >= 4 {
                            let (cancel, open) = (&modal.inner.0, &modal.inner.1);
                            assert!(cancel.enabled());
                            assert!(ctx.content_rect().contains_rect(cancel.rect));
                            assert!(ctx.content_rect().contains_rect(open.rect));
                            assert!(cancel.rect.right() <= open.rect.left());
                            assert!(cancel.interact_rect.contains_rect(cancel.rect));
                            assert!(open.interact_rect.contains_rect(open.rect));
                            default_cancel_seen |= cancel.has_focus() && !open.has_focus();
                            let pair = (cancel.rect, open.rect);
                            assert_eq!(*footer.get_or_insert(pair), pair);
                        }
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                }
                assert!(
                    default_cancel_seen,
                    "Cancel must remain default-focused at zoom={zoom}, text_pct={text_pct}"
                );
            }
        }
    }

    #[test]
    fn w52_m28j_system_power_modal_large_text_keeps_pinned_back_and_unclipped_rows() {
        for scale in [1.0_f32, 1.25, 1.5] {
            for text_pct in [100_u8, 125, 150] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 320.0));
                let model = SystemPowerModalModel {
                    available_actions: vec![
                        (power_row_id(PowerAction::Sleep), icons::CLOCK, "Sleep".into(), false, PowerAction::Sleep),
                        (power_row_id(PowerAction::Restart), icons::REFRESH, "Restart".into(), true, PowerAction::Restart),
                        (power_row_id(PowerAction::ShutDown), icons::POWER, "Shut Down".into(), true, PowerAction::ShutDown),
                    ],
                    pending_focus_id: None,
                    notes: vec![
                        "Synthetic host power disclosure note ".repeat(24),
                    ],
                };
                let mut focus = Focus::default();
                let mut scroll = Scroller::default();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    ..Default::default()
                }, |ui| {
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(
                        ui.ctx(),
                        text_pct,
                    );
                    focus.begin(ui, None, false);
                    let (action, dismissed) = draw_system_power_modal(
                        ui,
                        &mut focus,
                        &mut scroll,
                        screen,
                        scale,
                        1.0,
                        120.0,
                        true,
                        &model,
                    );
                    assert!(action.is_none() && !dismissed);
                    assert_eq!(focus.current, Some(menu_id("back")));
                    let back = ui.ctx().read_response(menu_id("back")).expect("pinned Back row");
                    assert!(screen.contains_rect(back.rect));
                    assert_eq!(back.interact_rect, back.rect);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
        }
    }

    #[test]
    fn m29h_uninstall_modal_shield_scroll_reading_and_text_scale() {
        let locales = [
            (
                "de",
                "Deinstallieren",
                "Abbrechen",
                "Deinstallieren",
                format!("Pfad/{}/Ende", "Verzeichnis-Langname-Test/".repeat(48)),
                "Spielstände im Installationsordner werden ebenfalls gelöscht. Steam-Cloud-Spielstände bleiben erhalten.",
            ),
            (
                "ja",
                "アンインストール",
                "キャンセル",
                "アンインストール",
                format!("パス/{}/終端", "日本語インストールパス検証用ディレクトリ/".repeat(36)),
                "ゲームフォルダ内に保存されたセーブデータも削除されます。Steamクラウドのセーブは影響を受けません。",
            ),
            (
                "zh",
                "卸载",
                "取消",
                "卸载",
                format!("路径/{}/末尾", "简体中文长路径卸载确认测试目录/".repeat(40)),
                "保存在游戏文件夹内的存档也会一并删除。Steam 云存档不受影响。",
            ),
        ];

        for size in [vec2(680.0, 360.0), vec2(1280.0, 720.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            for (tag, title, cancel_lbl, confirm_lbl, long_path, warning) in &locales {
                let mut spec = uninstall_confirm_spec(420, "Fixture", "2.4 GB", long_path.clone(), false);
                spec.title = (*title).to_owned();
                spec.cancel_label = (*cancel_lbl).to_owned();
                spec.confirm_label = (*confirm_lbl).to_owned();
                spec.warning_callout = Some((*warning).to_owned());

                // 1. Uninstall buttons scale up from 100% -> 150% without elision.
                let mut button_sizes = Vec::new();
                for text_pct in [100_u8, 150] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                    let mut focus = Focus::default();
                    let mut scroll = Scroller::default();
                    let mut confirm_rect = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen),
                        focused: true,
                        ..Default::default()
                    }, |ui| {
                        super::super::settings_paint::publish_native_text_scale(ui.ctx(), text_pct);
                        focus.begin(ui, None, false);
                        let _ = draw_scoped_uninstall_confirm_modal(
                            ui, &mut focus, &mut scroll, screen, 1.0, 1.0, 0.0, true, &spec,
                            Id::new(("m29h-uninst-scale", *tag, size.x as i32, text_pct)),
                        );
                        confirm_rect = ctx.read_response(spec.confirm_id).expect("confirm btn").rect;
                    });
                    textures.finish(&mut out);
                    let confirm_text = flat_shapes(&out).into_iter().find_map(|s| match s {
                        egui::Shape::Text(t)
                            if t.galley.job.text == *confirm_lbl
                                && confirm_rect.expand(1.0).contains_rect(t.galley.rect.translate(t.pos.to_vec2())) =>
                        {
                            Some(t)
                        }
                        _ => None,
                    }).expect("painted uninstall confirm button label");
                    assert!(!confirm_text.galley.elided, "{tag} @{size:?} {text_pct}% must not elide");
                    button_sizes.push(confirm_text.galley.job.sections[0].format.font_id.size);
                }
                assert!(
                    button_sizes[1] > button_sizes[0],
                    "uninstall button font must grow at 150% ({tag} @{size:?}): {button_sizes:?}"
                );

                // 2. Card shield blocks click-through, wheel is scoped to body_clip,
                //    and reading (wheel / PageDown / stick) prevents Confirm misfire.
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                let scope = Id::new(("m29h-uninst-live", *tag, size.x as i32));
                let mut focus = Focus::default();
                let mut scroll = Scroller::default();
                struct UninstallFrameSample {
                    outcome: SpConfirmOutcome,
                    body_clip: Rect,
                    cancel_rect: Rect,
                    confirm_rect: Rect,
                    scroll_pos: f32,
                    underlying_clicked: bool,
                    remaining_wheel: f32,
                    press_leftover: bool,
                }
                let mut tick = 0_u32;
                let mut run_frame = |events: Vec<egui::Event>,
                                     injected_wheel: f32,
                                     stick: f32,
                                     accept: bool,
                                     focus_confirm: bool,
                                     shield_probe: Option<Rect>| {
                    tick += 1;
                    let mut outcome = SpConfirmOutcome::dismissed(false);
                    let mut body_clip = Rect::NOTHING;
                    let mut cancel_rect = Rect::NOTHING;
                    let mut confirm_rect = Rect::NOTHING;
                    let mut underlying_clicked = false;
                    let mut remaining_wheel = 0.0_f32;
                    let mut press_leftover = false;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(f64::from(tick) * 0.02),
                        focused: true,
                        events,
                        ..Default::default()
                    }, |ui| {
                        super::super::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                        if injected_wheel != 0.0 {
                            ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = injected_wheel);
                        }
                        if let Some(probe) = shield_probe {
                            underlying_clicked = ui
                                .interact(probe, Id::new(("m29h-behind-uninstall", *tag)), Sense::click())
                                .clicked();
                        }
                        if focus_confirm {
                            focus.current = Some(spec.confirm_id);
                        }
                        focus.begin(ui, None, accept);
                        outcome = draw_scoped_uninstall_confirm_modal(
                            ui, &mut focus, &mut scroll, screen, 1.0, 1.0, stick, true, &spec, scope,
                        );
                        press_leftover = focus.take_press();
                        remaining_wheel = ui.input(|i| i.smooth_scroll_delta.y);
                        let key = review_touch_key(ui, true);
                        body_clip = ctx.data(|d| d.get_temp::<UninstallBodyTouch>(key))
                            .and_then(|touch| touch.previous)
                            .map_or(Rect::NOTHING, |(_, v)| v.body_clip);
                        cancel_rect = ctx.read_response(spec.cancel_id).map_or(Rect::NOTHING, |r| r.rect);
                        confirm_rect = ctx.read_response(spec.confirm_id).map_or(Rect::NOTHING, |r| r.rect);
                    });
                    textures.finish(&mut out);
                    UninstallFrameSample {
                        outcome,
                        body_clip,
                        cancel_rect,
                        confirm_rect,
                        scroll_pos: scroll.pos,
                        underlying_clicked,
                        remaining_wheel,
                        press_leftover,
                    }
                };

                // Settle entrance across two frames and register underlying probe before clicking.
                let _ = run_frame(vec![], 0.0, 0.0, false, false, None);
                let settled = run_frame(vec![], 0.0, 0.0, false, false, None);
                let body_clip = settled.body_clip;
                assert!(body_clip.is_positive() && settled.cancel_rect.is_positive() && settled.confirm_rect.is_positive());
                let _ = run_frame(vec![], 0.0, 0.0, false, false, Some(body_clip));

                // Click inside card body: confirm-card-shield absorbs click so underlying widget is never hit.
                let probe_pt = body_clip.center();
                let ptr = |pos, pressed| egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                };
                let down = run_frame(
                    vec![egui::Event::PointerMoved(probe_pt), ptr(probe_pt, true)],
                    0.0, 0.0, false, false, Some(body_clip),
                );
                let up = run_frame(
                    vec![ptr(probe_pt, false)],
                    0.0, 0.0, false, false, Some(body_clip),
                );
                assert!(
                    !down.underlying_clicked && !up.underlying_clicked,
                    "confirm-card-shield must block click-through ({tag} @{size:?})"
                );
                assert!(!down.outcome.dismissed_outside && !up.outcome.dismissed_outside);
                assert!(!up.outcome.cancel_activated && !up.outcome.confirm_activated);

                // Wheel outside body_clip must neither scroll nor consume global smooth_scroll_delta.y.
                let outside_pt = pos2(4.0, 4.0);
                let outside_wheel = run_frame(
                    vec![egui::Event::PointerMoved(outside_pt)],
                    -48.0, 0.0, false, true, None,
                );
                assert_eq!(outside_wheel.scroll_pos, 0.0, "wheel outside body_clip must not scroll ({tag} @{size:?})");
                assert_eq!(outside_wheel.remaining_wheel, -48.0, "wheel outside body_clip must not be consumed ({tag} @{size:?})");

                // Wheel inside body_clip scrolls, consumes delta, and sets reading=true to block Confirm.
                let wheel_read = run_frame(
                    vec![egui::Event::PointerMoved(probe_pt)],
                    -48.0, 0.0, true, true, None,
                );
                assert!(wheel_read.scroll_pos > 0.0, "wheel inside body_clip must scroll ({tag} @{size:?})");
                assert_eq!(wheel_read.remaining_wheel, 0.0, "wheel inside body_clip must be consumed ({tag} @{size:?})");
                assert!(
                    !wheel_read.outcome.confirm_activated && !wheel_read.press_leftover,
                    "wheel reading frame must block Confirm ({tag})"
                );

                // PageDown scrolls and blocks simultaneous Confirm press.
                let page_read = run_frame(
                    vec![egui::Event::Key {
                        key: egui::Key::PageDown,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    0.0, 0.0, true, true, None,
                );
                assert!(
                    page_read.scroll_pos > wheel_read.scroll_pos,
                    "PageDown must scroll uninstall disclosure ({tag} @{size:?})"
                );
                assert!(
                    !page_read.outcome.confirm_activated && !page_read.press_leftover,
                    "PageDown reading must block Confirm ({tag})"
                );

                // PageDown may already reach the last line (e.g. zh at 720p).
                // Move away from that edge before proving forward stick motion.
                let stick_up = run_frame(vec![], 0.0, -40.0, true, true, None);
                assert!(stick_up.scroll_pos >= 0.0 && stick_up.scroll_pos < page_read.scroll_pos);
                assert!(!stick_up.outcome.confirm_activated && !stick_up.press_leftover);
                let stick_read = run_frame(vec![], 0.0, 40.0, true, true, None);
                assert!(
                    stick_read.scroll_pos > stick_up.scroll_pos,
                    "stick must scroll uninstall disclosure ({tag} @{size:?})"
                );
                assert!(
                    !stick_read.outcome.confirm_activated && !stick_read.press_leftover,
                    "stick reading must block Confirm ({tag})"
                );

                // At the real layout limit, another reading edge must neither
                // overscroll nor leak the simultaneous affirmative press.
                let end = run_frame(vec![], 0.0, f32::MAX, true, true, None);
                let held = run_frame(vec![], 0.0, 40.0, true, true, None);
                assert!(end.scroll_pos.is_finite() && end.scroll_pos >= stick_read.scroll_pos);
                assert_eq!(held.scroll_pos, end.scroll_pos);
                assert!(!end.outcome.confirm_activated && !end.press_leftover);
                assert!(!held.outcome.confirm_activated && !held.press_leftover);

                // Fresh non-scrolling frame still allows explicit Confirm.
                let clean = run_frame(vec![], 0.0, 0.0, true, true, None);
                assert!(clean.outcome.confirm_activated, "fresh settled press must still confirm ({tag} @{size:?})");

                // 3. Partially clipped / sub-MIN_HIT_TARGET_PX Uninstall buttons must not activate
                //    when modal_touch_rect extends outside live_clip.
                let clipped_screen = Rect::from_min_size(Pos2::ZERO, vec2(size.x, 36.0));
                let clip_ctx = egui::Context::default();
                let mut clip_textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&clip_ctx);
                crate::bigpicture::paint::set_reduced_motion_ctx(&clip_ctx, true);
                let mut clip_focus = Focus::default();
                let mut clip_scroll = Scroller::default();
                for target_id in [spec.cancel_id, spec.confirm_id] {
                    for frame_i in 0..3 {
                        let mut out = clip_ctx.run_ui(egui::RawInput {
                            screen_rect: Some(clipped_screen),
                            time: Some(f64::from(frame_i) * 0.02),
                            focused: true,
                            ..Default::default()
                        }, |ui| {
                            super::super::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                            clip_focus.current = Some(target_id);
                            clip_focus.begin(ui, None, frame_i == 2);
                            let outcome = draw_scoped_uninstall_confirm_modal(
                                ui, &mut clip_focus, &mut clip_scroll, clipped_screen,
                                1.0, 1.0, 0.0, true, &spec,
                                Id::new(("m29h-uninst-touch-clip", *tag, size.x as i32)),
                            );
                            assert!(
                                !outcome.cancel_activated && !outcome.confirm_activated,
                                "sub-MIN_HIT_TARGET_PX clipped button must not activate ({tag} @{size:?})"
                            );
                        });
                        clip_textures.finish(&mut out);
                    }
                }
            }
        }
    }

    #[test]
    fn m29h_power_flat_menu_100_parity_and_150_i18n_width() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;

        // 1. Official 100% parity at CSS 1353.5x761.5 @ 1.0 and 1920x1080 @ 1.42 ROOT.
        {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
            let drawer = Rect::from_min_max(viewport.min, pos2(viewport.right(), 719.5));
            let model = PowerModalModel {
                in_game: false,
                power_supported: true,
                sleep_available: true,
                shutdown_available: true,
                restart_available: true,
                show_exit_big_picture: false,
                show_unavailable_client_lifecycle: true,
                desktop_switch_available: true,
                status_notes: Vec::new(),
            };
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut first_row = Rect::NOTHING;
            let mut cancel_row = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport),
                focused: true,
                ..Default::default()
            }, |ui| {
                super::super::settings_paint::publish_native_text_scale(ui.ctx(), 100);
                focus.begin(ui, None, false);
                assert_eq!(
                    draw_power_modal(ui, &mut focus, &mut scroll, drawer, 1.0, 1.0, 1.0, 0.0, true, &model),
                    (None, false),
                );
                first_row = ctx.read_response(power_row_id(PowerAction::Sleep)).expect("Sleep row").rect;
                cancel_row = ctx.read_response(menu_id("power-cancel")).expect("Cancel row").rect;
            });
            textures.finish(&mut out);
            let shapes = flat_shapes(&out);
            assert_finite(&shapes);
            assert!((first_row.width() - 280.0).abs() < 0.01, "100% width must stay 280, got {}", first_row.width());
            assert!((first_row.height() - 48.0).abs() < 0.01, "100% row height must stay 48, got {}", first_row.height());
            assert!((cancel_row.width() - 280.0).abs() < 0.01);
            assert!((cancel_row.height() - 48.0).abs() < 0.01);
            let caption = shapes.iter().find_map(|s| match s {
                egui::Shape::Text(t) if t.galley.job.text == t!("Power") => Some(t),
                _ => None,
            }).expect("100% external Power caption");
            assert!((caption.galley.job.sections[0].format.font_id.size - 18.0).abs() < 0.01);
            let caption_cy = caption.pos.y + caption.galley.size().y * 0.5;
            assert!((caption_cy - (first_row.top() - 26.0)).abs() < 1.0);
            let sep_count = shapes.iter().filter(|s| matches!(
                s,
                egui::Shape::Rect(r)
                    if r.fill == Color32::BLACK
                        && (r.rect.width() - 280.0).abs() < 0.01
                        && (r.rect.height() - 2.0).abs() < 0.01
            )).count();
            assert_eq!(sep_count, 3, "official 8-item Power menu paints three 280x2 black separators");

            // 1920x1080 @ 1.42 ROOT parity.
            let root_ctx = egui::Context::default();
            let mut root_textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&root_ctx);
            let full_1080 = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let drawer_1080 = Rect::from_min_max(full_1080.min, pos2(1920.0, 1021.0));
            let body_1080 = Rect::from_min_max(pos2(0.0, 56.8), drawer_1080.max);
            let mut rf = Focus::default();
            let mut rs = Scroller::default();
            let mut root_row = Rect::NOTHING;
            let mut out_root = root_ctx.run_ui(egui::RawInput {
                screen_rect: Some(full_1080),
                focused: true,
                ..Default::default()
            }, |ui| {
                super::super::settings_paint::publish_native_text_scale(ui.ctx(), 100);
                super::super::chrome::publish_root_launcher_geometry(
                    ui.ctx(), full_1080, Some(ViewScalePreference::Auto { restore: 1.3 }), 1.38,
                );
                let root = launcher_power_root_geometry(ui, drawer_1080, body_1080, true, true).unwrap();
                rf.begin(ui, None, false);
                assert_eq!(
                    draw_power_modal_for_client_root(
                        ui, &mut rf, &mut rs, drawer_1080, 1.15, 1.38, 1.0, 0.0, true, &model, [false; 2], Some(root),
                    ),
                    (None, false),
                );
                root_row = root_ctx.read_response(power_row_id(PowerAction::Sleep)).unwrap().rect;
            });
            root_textures.finish(&mut out_root);
            assert!((root_row.width() - 397.6).abs() < 0.5, "1.42x width must stay 397.6, got {}", root_row.width());
            assert!((root_row.height() - 68.16).abs() < 0.5, "1.42x height must stay 68.16, got {}", root_row.height());
        }

        // 2. 150% large text with German / Japanese / Chinese: the required measured
        //    width, not a locale's assumed glyph advance, decides if 280px is enough.
        //    Keep the real short Japanese labels and add a deliberately long mixed
        //    Japanese/Latin witness, whose bundled Latin face also guarantees overflow
        //    when the platform CJK face has narrower advances.
        let ja_labels = [
            "スリープ",
            "シャットダウン",
            "再起動",
            "アカウントを変更",
            "Big Pictureモードを終了",
            "Steamを再起動",
            "デスクトップに切り替え",
            "キャンセル",
        ];
        let mut ja_long_labels = ja_labels;
        ja_long_labels[6] = "デスクトップに切り替え (Switch to Desktop and leave Big Picture Mode)";
        let i18n_menus: [(&str, &str, bool, [&str; 8]); 4] = [
            (
                "de",
                "Energie",
                true,
                [
                    "Ruhezustand",
                    "Herunterfahren",
                    "Neu starten",
                    "Benutzerkonto wechseln",
                    "Big-Picture-Modus beenden",
                    "Steam neu starten",
                    "Zum Desktop wechseln",
                    "Abbrechen",
                ],
            ),
            ("ja", "電源", false, ja_labels),
            ("ja-long", "電源", true, ja_long_labels),
            (
                "zh",
                "电源",
                false,
                [
                    "睡眠",
                    "关机",
                    "重启",
                    "更改帐户",
                    "退出大屏幕模式",
                    "重启 Steam",
                    "切换至桌面",
                    "取消",
                ],
            ),
        ];

        let build_rows = |labels: &[&str; 8]| -> Vec<PowerModalRowSpec> {
            let specs = [
                (power_row_id(PowerAction::Sleep), icons::CLOCK, false, false, PowerModalItemAction::ConfirmSystem(PowerAction::Sleep)),
                (power_row_id(PowerAction::ShutDown), icons::POWER, true, false, PowerModalItemAction::ConfirmSystem(PowerAction::ShutDown)),
                (power_row_id(PowerAction::Restart), icons::REFRESH, true, true, PowerModalItemAction::ConfirmSystem(PowerAction::Restart)),
                (menu_id("signout"), icons::SIGN_OUT, false, false, PowerModalItemAction::ChangeAccount),
                (menu_id("exit-big-picture"), icons::SIGN_OUT, false, false, PowerModalItemAction::ExitBigPicture),
                (menu_id("restart-steam"), icons::REFRESH, false, true, PowerModalItemAction::RestartClient),
                (menu_id("leave"), icons::DESKTOP, false, true, PowerModalItemAction::SwitchToDesktop),
                (menu_id("power-cancel"), icons::BACK, false, false, PowerModalItemAction::Back),
            ];
            specs.into_iter().zip(labels.iter()).map(|((id, icon, danger, divider_after, action), label)| {
                PowerModalRowSpec {
                    id,
                    icon,
                    label: (*label).to_owned(),
                    trailing_value: None,
                    enabled: true,
                    danger,
                    divider_after,
                    action,
                }
            }).collect()
        };

        let desktop_vp = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let header_top = super::super::chrome::header_height(desktop_vp, 1.0);
        for (tag, title, must_overflow_base, labels) in &i18n_menus {
            let rows = build_rows(labels);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut first_rect = Rect::NOTHING;
            let mut required_width = 280.0_f32;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(desktop_vp),
                focused: true,
                ..Default::default()
            }, |ui| {
                super::super::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                // Measure unconstrained text independently of the actual card/row
                // responses. The known 14px row insets, 4px spare width and 16px
                // title allowance are part of this 1x flat-list contract.
                let painter = ui.painter();
                let caption_w = painter.layout_no_wrap((*title).to_owned(), w::font(27.0), Color32::WHITE).size().x;
                required_width = required_width.max((caption_w + 16.0).ceil());
                for label in labels {
                    let label_w = painter.layout_no_wrap((*label).to_owned(), w::font(24.0), Color32::WHITE).size().x;
                    required_width = required_width.max((label_w + 32.0).ceil());
                }
                focus.begin(ui, None, false);
                assert_eq!(
                    draw_context_menu_modal(
                        ui, &mut focus, &mut scroll, desktop_vp, 1.0, 1.0, 0.0, true,
                        title, &[], &rows, rows[0].id, Some(1.0), None, false,
                    ),
                    (None, false),
                );
                first_rect = ctx.read_response(rows[0].id).expect("top power row").rect;
            });
            textures.finish(&mut out);
            let shapes = flat_shapes(&out);
            assert_finite(&shapes);
            let max_safe_w = desktop_vp.width() - 32.0;
            assert!(first_rect.width() <= max_safe_w + 0.01, "{tag} width exceeded safe viewport");
            assert!(required_width.is_finite() && required_width >= 280.0 && required_width <= max_safe_w,
                "{tag} fixture must fit the safe viewport, required {required_width}");
            assert!((first_rect.width() - required_width).abs() < 0.01,
                "{tag} 150% width must accommodate actual unwrapped text, required {required_width}, got {}", first_rect.width());
            if *must_overflow_base {
                assert!(required_width > 280.0, "{tag} fixture must genuinely overflow the base width");
            }
            if required_width > 280.0 || *must_overflow_base {
                assert!(
                    first_rect.width() > 280.0,
                    "{tag} 150% flat menu must expand beyond 280px, got {}",
                    first_rect.width()
                );
            } else {
                assert!(first_rect.width() >= 280.0);
            }
            for (idx, row) in rows.iter().enumerate() {
                let row_rect = ctx.read_response(row.id).expect("visible power row").rect;
                assert!((row_rect.width() - first_rect.width()).abs() < 0.01, "{tag} row {idx} width mismatch");
                let text = shapes.iter().find_map(|s| match s {
                    egui::Shape::Text(t) if t.galley.job.text == row.label => Some(t),
                    _ => None,
                }).unwrap_or_else(|| panic!("missing row label `{}` for {tag}", row.label));
                assert!(!text.galley.elided, "{tag} 150% row `{}` must not truncate", row.label);
                assert!((text.galley.job.sections[0].format.font_id.size - 24.0).abs() < 0.01);
                assert!(row_rect.expand(0.5).contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
            }
            let caption = shapes.iter().find_map(|s| match s {
                egui::Shape::Text(t) if t.galley.job.text == *title => Some(t),
                _ => None,
            }).expect("150% external Power caption");
            assert!(!caption.galley.elided, "{tag} 150% caption must not truncate");
            assert!((caption.galley.job.sections[0].format.font_id.size - 27.0).abs() < 0.01);
            let caption_rect = caption.galley.rect.translate(caption.pos.to_vec2());
            assert!(caption_rect.top() >= header_top, "{tag} 150% caption must clear top header");
            assert!(
                caption_rect.bottom() <= first_rect.top() - 13.0,
                "{tag} 150% caption must keep clearance above top row ({} vs {})",
                caption_rect.bottom(),
                first_rect.top()
            );
        }

        // 3. Compact overflowing viewport at 150%: scroll reveals expanded Cancel row whose
        //    interactive hit target aligns with the painted row and activates Back on click.
        let compact_vp = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let de_rows = build_rows(&i18n_menus[0].3);
        let cancel_id = menu_id("power-cancel");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut step = 0_u32;
        let mut run_compact = |stick: f32, events: Vec<egui::Event>| {
            step += 1;
            let mut result = (None, false);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(compact_vp),
                time: Some(f64::from(step) * 0.02),
                focused: true,
                events,
                ..Default::default()
            }, |ui| {
                super::super::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                focus.begin(ui, None, false);
                result = draw_context_menu_modal(
                    ui, &mut focus, &mut scroll, compact_vp, 1.0, 1.0, stick, true,
                    "Energie", &[], &de_rows, de_rows[0].id, Some(1.0), None, false,
                );
            });
            textures.finish(&mut out);
            (result, scroll.pos, out)
        };
        let _ = run_compact(0.0, vec![]);
        let (_, scrolled_pos, _) = run_compact(10_000.0, vec![]);
        assert!(scrolled_pos > 0.0, "150% German power menu must scroll on 640x360");
        let (_, _, settled_out) = run_compact(0.0, vec![]);
        let cancel_resp = ctx.read_response(cancel_id).expect("scrolled Cancel hit rect");
        assert_eq!(cancel_resp.rect, cancel_resp.interact_rect);
        assert!(cancel_resp.rect.width() > 280.0 && cancel_resp.rect.width() <= compact_vp.width() - 32.0);
        let cancel_text = flat_shapes(&settled_out).into_iter().find_map(|s| match s {
            egui::Shape::Text(t) if t.galley.job.text == "Abbrechen" => Some(t),
            _ => None,
        }).expect("painted scrolled Cancel text");
        assert!(cancel_resp.rect.expand(0.5).contains_rect(cancel_text.galley.rect.translate(cancel_text.pos.to_vec2())));
        let hit_pt = cancel_resp.rect.center();
        let ptr = |pressed| egui::Event::PointerButton {
            pos: hit_pt, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(run_compact(0.0, vec![egui::Event::PointerMoved(hit_pt), ptr(true)]).0, (None, false));
        assert_eq!(run_compact(0.0, vec![ptr(false)]).0, (Some(PowerModalItemAction::Back), false));
    }

    #[test]
    fn m55x_compact_disclosure_back_page_and_wheel_have_distinct_input_owners() {
        use egui::{Event, Key, Modifiers, MouseWheelUnit, TouchPhase};
        let key = |key, repeat| Event::Key {
            key, physical_key: Some(key), pressed: true, repeat, modifiers: Modifiers::NONE,
        };
        let release = |key| Event::Key {
            key, physical_key: Some(key), pressed: false, repeat: false, modifiers: Modifiers::NONE,
        };
        let wheel = |unit, y, modifiers| Event::MouseWheel {
            unit, delta: vec2(0.0, y), phase: TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown, modifiers,
        };
        for (ppp, scale) in [(1.0_f32, 1.25_f32), (1.42, 1.42), (1.5, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            // Fractional translated aperture, larger text and an unbroken
            // synthetic cause path. The same real footer/touch geometry
            // bounds the local review input, not the entire parent viewport.
            let screen = Rect::from_min_size(pos2(23.25, 17.5), vec2(530.0, 330.0));
            let card = Rect::from_center_size(screen.center(),
                vec2(confirm_card_width(screen, scale), screen.height() - 32.0 * scale));
            let padding = 12.0 * scale;
            let footer = confirm_footer(card.top(), card.bottom(), padding, 64.0 * scale);
            let row = Rect::from_min_max(pos2(card.left() + padding, footer.min),
                pos2(card.right() - padding, footer.max));
            let [cancel, confirm] = confirm_button_rects(row, scale, ConfirmPresentation::Standard);
            let body = Rect::from_min_max(card.min,
                pos2(card.right(), (footer.min - 20.0 * scale)
                    .min(modal_touch_rect(cancel).top()).min(modal_touch_rect(confirm).top())));
            assert!(body.is_positive() && card.contains_rect(modal_touch_rect(cancel))
                && card.contains_rect(modal_touch_rect(confirm)));
            assert!(body.bottom() < modal_touch_rect(cancel).top()
                && body.bottom() < modal_touch_rect(confirm).top());

            let text = format!("Synthetic conflict disclosure.\n{}\nEND OF CAUSE",
                "synthetic-long-path-segment_".repeat(60));
            let raw_plain = wheel(MouseWheelUnit::Line, -2.0, Modifiers::NONE);
            let raw_ctrl = wheel(MouseWheelUnit::Line, -3.0, Modifiers::CTRL);
            let frames = [
                (body.center(), vec![], 0i8),
                (body.center(), vec![key(Key::Escape, false), key(Key::PageDown, false)], 0),
                (body.center(), vec![release(Key::Escape), release(Key::PageDown), key(Key::PageDown, false), key(Key::Escape, false)], 0),
                (body.center(), vec![key(Key::PageDown, true)], 0),
                (body.center(), vec![release(Key::PageDown), release(Key::Escape), key(Key::PageDown, false)], 1),
                (body.center(), vec![key(Key::PageUp, false)], -1),
                (body.center(), vec![], 0),
                (confirm.center(), vec![], 0),
            ];
            let mut scroll = Scroller::default();
            for (frame, (pointer, mut events, expected_page)) in frames.into_iter().enumerate() {
                events.insert(0, Event::PointerMoved(pointer));
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), focused: true,
                    time: Some(frame as f64 * 0.1), events, ..Default::default()
                };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                let mut output = ctx.run_ui(raw, |ui| {
                    let galley = review_copy(ui.painter(), body.width() - 2.0 * padding,
                        &text, FontId::proportional(16.0 * scale * 1.5), Color32::WHITE);
                    assert!(!galley.elided && galley.size().y > 2.0 * body.height());
                    assert_eq!(galley.job.text, text);
                    assert!(galley.size().x <= body.width() - 2.0 * padding + 0.5);
                    let content_height = galley.size().y;
                    let mut wheel_delta = 0.0;
                    // The preceding keyboard owner may have removed Escape
                    // from processed events. The physical raw batch still
                    // proves Back and must veto the PageDown in both orders.
                    if frame == 1 || frame == 2 {
                        ui.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key {
                            key: Key::Escape, .. })));
                    }
                    assert_eq!(review_page_key(ui), expected_page, "frame {frame}, scale {scale}");
                    let page_delta = review_page_distance(body, expected_page, scale);
                    if expected_page == 0 {
                        assert_eq!(page_delta, 0.0);
                    } else {
                        assert_eq!(page_delta.signum(), f32::from(expected_page));
                        assert!(page_delta.abs() >= body.height() * 0.5 && page_delta.abs() < body.height());
                    }
                    if frame == 6 || frame == 7 {
                        // Inject the actual processed/raw-unit edge and an
                        // independent Ctrl-wheel gesture. At footer position
                        // the body must not steal them; in the body, only
                        // the plain vertical review stream is consumed.
                        ui.input_mut(|i| {
                            i.smooth_scroll_delta.y = 0.0;
                            i.events.push(raw_plain.clone());
                            i.events.push(raw_ctrl.clone());
                        });
                        let delta = take_confirm_wheel(ui, body, scale);
                        wheel_delta = delta;
                        if frame == 6 {
                            assert_eq!(delta, 48.0 * scale);
                            assert_eq!(take_confirm_wheel(ui, body, scale), 0.0);
                            assert!(ui.input(|i| !i.events.contains(&raw_plain)
                                && i.events.contains(&raw_ctrl) && i.smooth_scroll_delta.y == 0.0));
                        } else {
                            assert_eq!(delta, 0.0);
                            assert!(ui.input(|i| i.events.contains(&raw_plain) && i.events.contains(&raw_ctrl)));
                        }
                    }
                    let offset = scroll_offset(&mut scroll, page_delta + wheel_delta, content_height, body.height());
                    if frame < 4 || frame == 5 {
                        assert_eq!(offset, 0.0, "Back/held key cannot move body");
                    } else if frame == 4 {
                        assert_eq!(offset, page_delta);
                    } else {
                        assert_eq!(offset, 48.0 * scale, "footer does not scroll the review");
                    }
                    ui.painter().with_clip_rect(body).galley(
                        pos2(body.left() + padding, body.top() - offset), galley, Color32::WHITE);
                    assert_eq!(confirm_footer(card.top(), card.bottom(), padding, 64.0 * scale), footer);
                });
                textures.finish(&mut output);
            }
        }
    }
}
