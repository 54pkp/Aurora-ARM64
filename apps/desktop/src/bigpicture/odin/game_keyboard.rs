//! Guide + X or Steamworks `ISteamUtils` in-game keyboard.
//!
//! Composes into a local draft and delivers either:
//! - a typed Steamworks callback (`GamepadTextInputDismissed_t` / `FloatingGamepadTextInputDismissed_t`),
//! - a direct `zwp_input_method_v2` UTF-8 commit, or
//! - an atomic `odin_layer` `zwp_virtual_keyboard_v1` / `zwlr_data_control_v1` fallback commit
//!   (never InputPlumber `SendEvent`, never `/usr/bin/xdotool`).
use super::super::{
    Press, is_steam_skin_ctx,
    osk::{self, OskInput, OskState},
    osk_draft_text::{DraftEdit, DraftTextInput},
    osk_prefs::{OskInputLanguage, OskPositionSurface, OskPreferences, OskThemePreset},
    paint,
    steam_skin_osk::OskSkinColors,
};
use super::pinyin_probe;
use crate::odin_layer::{TextRequestKey, text::Status};
use crate::odin_sway::text_target::FloatingPlacement;
use client::ingame::{TextInputRequest, TextInputSession};
use egui::{Align2, Color32, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use std::{fmt, path::PathBuf};
use std::time::{Instant, SystemTime};
use ui::{Theme, widgets as w};

const OSK_PREFS_CTX_KEY: &str = "aurora_osk_prefs";

// Even 1000 four-byte characters fit in the Wayland 4000 byte payload.
const MAX_CHARS: usize = 1000;
// Brief settle window before assuming an XWayland/Proton window does not
// expose zwp_text_input_v3 and switching to Wayland virtual-keyboard fallback.
const FALLBACK_WAIT_SECS: f64 = 0.18;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SteamworksTextInputRequest {
    pub app_id: model::AppId,
    pub token: String,
    pub pid: u32,
    pub request_id: u64,
    pub floating: bool,
    pub password: bool,
    pub multiline: bool,
    pub description: String,
    pub char_max: u32,
    pub existing_text: String,
    pub rect: Option<(i32, i32, i32, i32)>,
}

impl SteamworksTextInputRequest {
    pub(super) fn key(&self) -> TextRequestKey {
        TextRequestKey {
            app_id: self.app_id, token: self.token.clone(), pid: self.pid, request_id: self.request_id,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct SteamworksTextReply {
    pub key: TextRequestKey,
    pub floating: bool,
    pub submitted: bool,
    pub text: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Submission {
    pub is_password: bool,
    pub wayland_commit: Option<String>,
    pub virtual_keyboard_commit: Option<String>,
    pub steamworks_reply: Option<SteamworksTextReply>,
}

// Logging a local session must never disclose its launch token, description,
// an in-flight composition, or either the original or submitted text.
impl fmt::Debug for SteamworksTextInputRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteamworksTextInputRequest").field("app_id", &self.app_id)
            .field("request_id", &self.request_id).field("floating", &self.floating).finish_non_exhaustive()
    }
}

impl fmt::Debug for SteamworksTextReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteamworksTextReply").field("key", &self.key)
            .field("floating", &self.floating).field("submitted", &self.submitted).finish_non_exhaustive()
    }
}

impl fmt::Debug for Submission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Submission").field("steamworks_reply", &self.steamworks_reply).finish_non_exhaustive()
    }
}

struct SteamworksSession {
    key: TextRequestKey,
    rect: Option<(i32, i32, i32, i32)>,
    placement: Option<FloatingPlacement>,
    session: TextInputSession,
}

// The Steamworks rectangle is already relative to the game window in pixels.
// Do not reapply in-game pillarboxing or letterboxing. The verified Sway
// origin is output-relative, and the only remaining conversion is to egui points.
fn floating_field(
    placement: FloatingPlacement,
    (x, y, width, height): (i32, i32, i32, i32),
    screen: Rect,
    ppp: f32,
) -> Option<Rect> {
    if !ppp.is_finite() || ppp <= 0.0 || !screen.is_finite() || !screen.is_positive() {
        return None;
    }
    let extent = screen.size() * ppp;
    let [layer_w, layer_h] = placement.output_size_px;
    if !extent.x.is_finite() || !extent.y.is_finite()
        || (extent.x - layer_w as f32).abs() > 0.5
        || (extent.y - layer_h as f32).abs() > 0.5
    {
        return None;
    }
    let [left, top, right, bottom] = client::text_request::floating_client_bounds(
        (x, y, width, height), placement.window_size_px, placement.max_game_pixel_scale)?;
    let [ox, oy] = placement.window_origin_px.map(f64::from);
    // Cover both edges of fractional physical pixels before converting to
    // points: at 150% an odd pixel must not disappear behind the draft bar.
    let min = vec2((ox + left).floor() as f32, (oy + top).floor() as f32);
    let max = vec2((ox + right).ceil() as f32, (oy + bottom).ceil() as f32);
    let field = Rect::from_min_max(screen.min + min / ppp, screen.min + max / ppp).intersect(screen);
    (field.is_finite() && field.is_positive()).then_some(field)
}

// Reserve the actual candidate-aware keyboard height first. If a large IME
// leaves less room than the normal draft bar, shrink only the bar; if even
// one usable line won't fit, leave the field visible instead of covering it.
fn draft_band(screen: Rect, keyboard: f32, desired: f32, top: bool,
              avoid: Option<Rect>, scale: f32) -> Option<Rect> {
    if !screen.is_finite() || !screen.is_positive() || !keyboard.is_finite()
        || !desired.is_finite() || !scale.is_finite() || scale <= 0.0 { return None; }
    let keyboard = keyboard.clamp(0.0, screen.height());
    let field = avoid.map(|r| r.intersect(screen)).filter(|r| r.is_finite() && r.is_positive());
    let (start, end) = if top {
        let start = screen.top() + keyboard;
        let limit = field.map_or(screen.bottom(), |r| r.top() - 4.0 * scale);
        (start, (start + desired).min(limit).min(screen.bottom()))
    } else {
        let end = screen.bottom() - keyboard;
        let limit = field.map_or(screen.top(), |r| r.bottom() + 4.0 * scale);
        ((end - desired).max(limit).max(screen.top()), end)
    };
    (end - start >= 40.0 * scale).then(|| Rect::from_min_max(
        pos2(screen.left(), start), pos2(screen.right(), end),
    ))
}

/// Keep the previous side within the exact editor during a near tie. A clear
/// replacement, or a material reduction if neither dock can clear the field,
/// takes precedence over stability. The draft can already shrink or hide.
fn stable_floating_dock(
    screen: Rect, field: Rect, panels: [Rect; 2], desired_draft: f32, draft_scale: f32,
    preferred: bool, previous: Option<bool>,
) -> bool {
    let Some(current) = previous else { return preferred };
    let next = !current;
    let overlap = |top: bool| {
        let covered = panels[usize::from(top)].intersect(field);
        if covered.is_positive() { covered.height() } else { 0.0 }
    };
    let (old_overlap, new_overlap) = (overlap(current), overlap(next));
    // Do not dance between two almost equally obstructing choices. A small
    // field uses a proportionally smaller margin so it can never be buried.
    let margin = (field.height() * 0.25).min(8.0);
    let next_panel = panels[usize::from(next)];
    let clearance = if next { field.top() - next_panel.bottom() } else { next_panel.top() - field.bottom() };
    if old_overlap - new_overlap > margin || old_overlap > 0.0 && clearance >= margin {
        return next;
    }
    if old_overlap == 0.0 && new_overlap == 0.0 {
        let available_draft = |top: bool| draft_band(
            screen, panels[usize::from(top)].height(), desired_draft, top, Some(field), draft_scale,
        );
        // Do not move for an extra few points on a draft line that already fits.
        if available_draft(current).is_none()
            && available_draft(next).is_some_and(|band| band.height() >= 48.0 * draft_scale)
        {
            return next;
        }
    }
    current
}

/// The last row carries Cancel. When an extremely short native floating
/// viewport clips the top dock's tail, keep the bottom dock's tail instead.
/// This doesn't squash keys or claim visibility below the physical hit floor.
fn floating_dock_with_visible_tail(clip: Rect, panels: [Rect; 2], top: bool) -> bool {
    if top && clip.is_finite() && clip.is_positive()
        && panels[1].bottom() > clip.bottom()
        && panels[0].bottom() <= clip.bottom() && panels[0].bottom() > clip.top()
    {
        false
    } else {
        top
    }
}

/// read_response alone can fall back to the preceding pass for a moved or
/// now-clipped cap. The native cancel owner needs the current registration.
fn current_cancel_response(ctx: &egui::Context, id: Id) -> Option<egui::Response> {
    let registered = ctx.viewport(|v| v.this_pass.widgets.get(id).copied())?;
    if !registered.enabled || !registered.visible || !registered.rect.is_finite()
        || !registered.rect.is_positive() || registered.interact_rect != registered.rect
    {
        return None;
    }
    let response = ctx.read_response(id)?;
    (response.enabled() && response.rect == registered.rect
        && response.interact_rect == registered.interact_rect).then_some(response)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DraftBarMetrics {
    compact: bool,
    pad_y: f32,
    inner_pad_y: f32,
    header_font: f32,
    field_font: f32,
}

/// Keep the draft bar's inner input field readable when `draft_band` shrinks
/// near an active game field (down to `40.0 * s`), while preserving exact
/// full-height metrics whenever the bar fits normally (`>= 92.0 * s`).
fn draft_bar_metrics(box_h: f32, s: f32, multiline: bool) -> DraftBarMetrics {
    let compact = box_h < 92.0 * s - 0.5;
    let pad_y = if compact {
        ((box_h - 28.0 * s) * 0.5).clamp(4.0 * s, 14.0 * s)
    } else {
        14.0 * s
    };
    let field_h = (box_h - 2.0 * pad_y).max(0.0);
    let inner_pad_y = if multiline {
        if compact {
            ((field_h - 20.0 * s) * 0.5).clamp(2.0 * s, 10.0 * s)
        } else {
            10.0 * s
        }
    } else {
        2.0 * s
    };
    let header_font = if compact {
        (24.0 * s).min((box_h * 0.50).max(12.0 * s))
    } else {
        24.0 * s
    };
    let base_field_font = if multiline { 22.0 * s } else { 23.0 * s };
    let field_font = if compact {
        base_field_font.min((field_h - 2.0 * inner_pad_y).max(12.0 * s))
    } else {
        base_field_font
    };
    DraftBarMetrics { compact, pad_y, inner_pad_y, header_font, field_font }
}

fn xwayland_fallback_allowed() -> bool {
    std::env::var_os("AURORA_ISOLATED_PROBE").is_none()
        // The fallback is a Wayland virtual keyboard, never an X11 injector.
        // The worker still verifies the same game target at delivery time.
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

struct OskPrefsCache {
    path: Option<PathBuf>,
    last_mtime: Option<SystemTime>,
    cached: Option<OskPreferences>,
    last_applied: Option<OskPreferences>,
}

impl OskPrefsCache {
    fn new() -> Self {
        // Tests use an in-memory default unless a fixture explicitly owns a
        // temporary file via for_path. An empty cache without a path would
        // still call load_or_default and read the host user's preferences.
        #[cfg(test)]
        let (path, cached) = (None, Some(OskPreferences::default()));
        #[cfg(not(test))]
        let (path, cached) = (OskPreferences::default_store_path(), None);
        Self {
            path,
            last_mtime: None,
            cached,
            last_applied: None,
        }
    }

    #[cfg(test)]
    fn for_path(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            last_mtime: None,
            cached: None,
            last_applied: None,
        }
    }

    /// Resolve OSK preferences from the live `egui::Context` temp store first,
    /// falling back to an mtime-cached `osk_prefs.json` disk read so Odin's
    /// isolated Wayland layer-shell `egui::Context` honors user Pinyin and
    /// language settings regardless of UI locale.
    fn resolve(&mut self, ctx: &egui::Context) -> OskPreferences {
        if let Some(ctx_prefs) = ctx.data(|d| {
            d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))
                .map(OskPreferences::sanitized)
        }) {
            return ctx_prefs;
        }
        if let Some(path) = &self.path {
            let mtime = std::fs::symlink_metadata(path)
                .ok()
                .and_then(|m| m.modified().ok());
            if let Some(cached) = &self.cached
                && self.last_applied.is_some()
                && mtime == self.last_mtime
            {
                return cached.clone();
            }
            let loaded = OskPreferences::load_from_path(path);
            self.last_mtime = mtime;
            self.cached = Some(loaded.clone());
            loaded
        } else {
            if let Some(cached) = &self.cached {
                return cached.clone();
            }
            let loaded = OskPreferences::load_or_default();
            self.cached = Some(loaded.clone());
            loaded
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GameKeyboardSkin {
    steam_skin: bool,
    toast_bg: Color32,
    toast_border: Option<Color32>,
    toast_radius: f32,
    toast_text: Color32,
    bar_bg: Color32,
    bar_seam: Option<Color32>,
    header_text: Color32,
    hint_text: Color32,
    field_bg: Color32,
    field_radius: f32,
    field_border: Option<Color32>,
    field_text: Color32,
    field_placeholder: Color32,
    field_accent: Color32,
}

impl GameKeyboardSkin {
    fn resolve(steam_skin: bool, preset: OskThemePreset, t: &Theme) -> Self {
        if steam_skin {
            let colors = OskSkinColors::for_preset(preset);
            Self {
                steam_skin: true,
                toast_bg: colors.shell_bg,
                toast_border: Some(colors.border_subtle),
                toast_radius: 4.0,
                toast_text: colors.key_text,
                bar_bg: colors.shell_bg,
                bar_seam: Some(colors.border_subtle),
                header_text: colors.key_text,
                hint_text: colors.key_secondary_text,
                field_bg: colors.key_idle,
                field_radius: 4.0,
                field_border: Some(colors.key_accent),
                field_text: colors.key_text,
                field_placeholder: colors.key_secondary_text,
                field_accent: colors.key_accent,
            }
        } else {
            Self {
                steam_skin: false,
                toast_bg: t.surface,
                toast_border: None,
                toast_radius: 16.0,
                toast_text: t.text,
                bar_bg: t.bg,
                bar_seam: None,
                header_text: t.text,
                hint_text: t.text_dim,
                field_bg: t.surface,
                field_radius: 12.0,
                field_border: None,
                field_text: t.text,
                field_placeholder: t.text_faint,
                field_accent: t.accent,
            }
        }
    }

    fn field_theme(&self, base: &Theme) -> Theme {
        let mut themed = base.clone();
        if self.steam_skin {
            themed.text = self.field_text;
            themed.text_faint = self.field_placeholder;
            themed.accent = self.field_accent;
        }
        themed
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_multiline_field(
    p: &egui::Painter,
    inner: Rect,
    text: &str,
    placeholder: &str,
    font: egui::FontId,
    t: &Theme,
    now: f64,
    active: bool,
    caret: usize,
    selected_all: bool,
) -> Option<(std::sync::Arc<egui::Galley>, egui::Pos2)> {
    if inner.width() < 4.0 || inner.height() < 4.0 { return None; }
    let mut ink = None;
    let clip = p.with_clip_rect(inner.expand2(vec2(4.0, 2.0)));
    let (caret_pos, line_h) = if text.is_empty() {
        let g = p.layout(placeholder.to_string(), font.clone(), t.text_faint, inner.width());
        let lh = g.size().y.max(20.0);
        clip.galley(inner.left_top(), g, t.text_faint);
        (inner.left_top(), lh)
    } else {
        let char_len = text.chars().count();
        let caret = caret.min(char_len);
        let galley = p.layout(text.to_string(), font.clone(), t.text, inner.width());
        let cursor_rect = galley.pos_from_cursor(egui::text::CCursor::new(caret));
        let lh = cursor_rect.height().max(20.0);
        let overflow_y = (galley.size().y - inner.height() + 4.0).max(0.0);
        let scroll_y = if overflow_y <= 0.0 {
            0.0
        } else {
            (cursor_rect.max.y - inner.height() * 0.75).clamp(0.0, overflow_y)
        };
        let origin = pos2(inner.left(), inner.top() - scroll_y);
        if selected_all {
            let sel = Rect::from_min_size(
                origin,
                vec2(galley.size().x.min(inner.width()), galley.size().y),
            );
            clip.rect_filled(sel, paint::radius(4.0), t.accent.gamma_multiply(0.35));
        }
        ink = Some((std::sync::Arc::clone(&galley), origin));
        clip.galley(origin, galley, t.text);
        (
            pos2(
                (origin.x + cursor_rect.min.x).clamp(inner.left(), inner.right()),
                (origin.y + cursor_rect.min.y)
                    .clamp(inner.top(), (inner.bottom() - lh).max(inner.top())),
            ),
            lh,
        )
    };
    if active {
        let blink = if ((now * 2.0) as u64).is_multiple_of(2) { 1.0 } else { 0.25 };
        clip.vline(
            caret_pos.x + 1.0,
            caret_pos.y..=(caret_pos.y + line_h),
            Stroke::new(2.5, t.accent.gamma_multiply(blink)),
        );
    }
    ink
}

// The game-layer owner retains the concrete Cancel cap that actually
// captured a primary pointer press. A valid raw click can finish that same
// gesture even if an egui layout pass loses the widget activation. This is
// not a synthetic click: an abandoned/retired/changed cap never authorizes
// cancellation and the captured gesture owns competing RT/edit edges.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GameCancelCap {
    rect: Rect,
    screen: Rect,
    scale: f32,
    pixels_per_point: f32,
    steam_skin: bool,
}

#[derive(Clone, Copy, Debug)]
struct GameCancelTouch {
    cap: GameCancelCap,
    valid: bool,
}

impl GameCancelTouch {
    fn still_on(self, cap: Option<GameCancelCap>, pos: Option<egui::Pos2>) -> bool {
        self.valid && cap == Some(self.cap) && pos.is_some_and(|p| self.cap.rect.contains(p))
    }

    fn clicked(self, cap: Option<GameCancelCap>, pos: Option<egui::Pos2>,
        pressed: bool, released: bool, clicked: bool) -> bool {
        released && !pressed && clicked && self.still_on(cap, pos)
    }
}

// A lost pointer before its primary release (or a native Touch::Cancel)
// cannot be repaired by a later projected click in the same input frame.
fn game_cancel_touch_interrupted(events: &[egui::Event]) -> bool {
    let mut released = false;
    for event in events {
        match event {
            egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed, .. } => {
                // A previous Up -> Gone does not license a later Down -> Gone
                // when two sequences are drained in the same rendered frame.
                released = !*pressed;
            }
            egui::Event::PointerGone if !released => return true,
            egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => return true,
            _ => {}
        }
    }
    false
}

// A repeat is a continuation of the down edge actually adopted by this
// editor, never permission to move from local spelling into committed text.
// Only UI-state witnesses are retained; no text/candidate bytes.
#[derive(Clone,Copy,PartialEq,Eq)]
struct GameBackspaceDomain {
    language:&'static str, local:bool, caret:usize, selected_all:bool, symbols:bool, emoji:bool,
}
impl GameBackspaceDomain {
    fn current(osk:&OskState)->Self {
        Self { language:osk.qa_language(), local:osk.composing(),caret:osk.caret,selected_all:osk.selected_all,
            symbols:osk.symbols,emoji:osk.emoji_mode }
    }
}


// The editor, not the shared painted cap, owns a native primary release.
// The shared pointer guard may clear after a neutral paint, but a late UP
// after focus loss or a replacement still needs this editor's own DOWN.
#[derive(Default)]
struct GameReleaseOwner {
    frame: Option<(egui::ViewportId, u64)>,
    held: bool,
    rejected: bool,
}
impl GameReleaseOwner {
    fn retire(&mut self) {
        self.held = false;
    }

    fn reject_orphan(&mut self, ctx: &egui::Context) -> bool {
        let stamp = (ctx.viewport_id(), ctx.cumulative_frame_nr());
        if self.frame == Some(stamp) {
            return self.rejected;
        }
        let held = self.held && self.frame.is_some_and(|(view, frame)|
            view == stamp.0 && frame.checked_add(1) == Some(stamp.1));
        let projection = ctx.input(|i|
            super::super::input::primary_projection(&i.raw.events, held));
        self.rejected = projection.up_edge && !held
            && (!projection.down_edge || projection.retired.is_some());
        self.held = !self.rejected && projection.retired.is_none() && projection.held_after;
        self.frame = Some(stamp);
        self.rejected
    }
}


// A retired game frame can still publish the current field geometry for
// egui's next hit-test. Its response itself has no input authority: the
// next independent Down must be observed by the current Editor.
fn game_draft_hit_response(ui: &Ui, rect: Rect, allowed: bool, registration_only: bool) -> Option<egui::Response> {
    if !allowed && !registration_only { return None; }
    let response = ui.interact(rect, ui.id().with("game-draft-ink"), egui::Sense::CLICK);
    (allowed && !registration_only).then_some(response)
}

// Read the rejected IME lifecycle before draining the remaining frame. A
// preedit first seen on Back can end after this Editor has been replaced.
fn retire_game_text_events(physical: &mut DraftTextInput, ctx: &egui::Context) {
    physical.take_frame(ctx, false);
    osk::drain_closed_draft_edges(ctx);
}


pub(super) struct Editor {
    osk: OskState,
    floating_dock: Option<(egui::ViewportId, bool)>,
    cancel_touch: Option<GameCancelTouch>,
    // Only an actual down on this editor's painted text can select a caret.
    // The viewport handoff fence below retains no request, text or position.
    draft_touch: Option<(Id, GameCancelTouch)>,
    draft_touch_frame: Option<u64>,
    // A coalesced down+up needs evidence this same editor owned the prior paint.
    draft_surface: Option<(u64, Id, GameCancelCap)>,
    cancel_touch_frame: Option<f64>,
    prefs_cache: OskPrefsCache,
    physical: DraftTextInput,
    physical_backspace: Option<GameBackspaceDomain>,
    game_release_owner: GameReleaseOwner,
    // egui may replay the same RawInput across layout passes.
    retired_game_frame: Option<u64>,
    // A game viewport can lose keyboard focus without a destination change.
    // Retire held input and the first refocus frame (including its repeat
    // passes) without transferring a modal, native or fallback draft.
    game_blurred: bool,
    game_refocus_frame: Option<u64>,
    // The host can deliver field loss and activation between paints. The
    // first editable frame is not proof that its queued edges belong to it.
    game_field_reentry_pending: bool,
    draft: String,
    status: Status,
    fallback: bool,
    // The waiting surface owns all input in its transition frame, even
    // if egui requests another pass of that same layer frame.
    fallback_opened_at: Option<f64>,
    wait_started: Instant,
    closed: bool,
    submit: bool,
    too_long: bool,
    delivery_rejected: bool,
    steamworks: Option<SteamworksSession>,
    // Only advanced by the fixed demo destination in a virtual session.
    exercise: Option<u8>,
    budget: u8,
}

/// The buffers retained between interactions are scrubbed, not just truncated.
pub(super) fn wipe_draft(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    bytes.fill(0);
    std::hint::black_box(bytes.as_mut_slice());
}

impl Drop for Editor {
    fn drop(&mut self) { wipe_draft(&mut self.draft); }
}

impl Editor {
    pub(super) fn new() -> Self {
        Self {
            osk: OskState::game_draft(),
            floating_dock: None,
            cancel_touch: None,
            draft_touch: None,
            draft_touch_frame: None,
            draft_surface: None,
            cancel_touch_frame: None,
            prefs_cache: OskPrefsCache::new(),
            physical: DraftTextInput::default(),
            physical_backspace: None,
            game_release_owner: GameReleaseOwner::default(),
            retired_game_frame: None,
            game_blurred: false,
            game_refocus_frame: None,
            game_field_reentry_pending: false,
            draft: String::new(),
            status: Status::Waiting,
            fallback: false,
            fallback_opened_at: None,
            wait_started: Instant::now(),
            closed: false,
            submit: false,
            too_long: false,
            delivery_rejected: false,
            steamworks: None,
            exercise: None,
            budget: 0,
        }
    }

    /// The real game drawer owns Back, even when no Steamworks API requested
    /// the keyboard. Leave the unbound editor's isolated preedit behavior alone.
    pub(super) fn for_game_layer() -> Self {
        let mut editor = Self::new();
        editor.osk = OskState::owned_game_layer_draft();
        editor
    }

    /// Only a fresh Guide+X can present a failed submission for manual review.
    pub(super) fn with_recovered_draft(draft: String) -> Self {
        let mut editor = Self::for_game_layer();
        editor.osk.caret = draft.chars().count();
        editor.draft = draft;
        editor.delivery_rejected = true;
        editor
    }

    pub(super) fn for_steamworks(req: SteamworksTextInputRequest) -> Self {
        let key = req.key();
        let max_chars = (req.char_max > 0).then_some(req.char_max as usize);
        let session = TextInputSession::begin(TextInputRequest {
            app_id: req.app_id,
            floating: req.floating,
            password: req.password,
            multiline: req.multiline,
            description: req.description,
            max_chars,
            original_text: req.existing_text,
        });
        let mut osk = OskState::owned_game_layer_draft();
        let draft = if !req.floating {
            let text = session.draft().to_string();
            osk.caret = text.chars().count();
            text
        } else {
            String::new()
        };
        Self {
            osk,
            floating_dock: None,
            cancel_touch: None,
            draft_touch: None,
            draft_touch_frame: None,
            draft_surface: None,
            cancel_touch_frame: None,
            prefs_cache: OskPrefsCache::new(),
            physical: DraftTextInput::default(),
            physical_backspace: None,
            game_release_owner: GameReleaseOwner::default(),
            retired_game_frame: None,
            game_blurred: false,
            game_refocus_frame: None,
            game_field_reentry_pending: false,
            draft,
            status: Status::Waiting,
            fallback: false,
            fallback_opened_at: None,
            wait_started: Instant::now(),
            closed: false,
            submit: false,
            too_long: false,
            delivery_rejected: false,
            steamworks: Some(SteamworksSession {
                key,
                rect: req.rect,
                placement: None,
                session,
            }),
            exercise: None,
            budget: 0,
        }
    }

    pub(super) fn set_floating_placement(
        &mut self,
        request: &TextRequestKey,
        placement: Option<FloatingPlacement>,
    ) -> bool {
        if self.closed { return false; }
        let Some(sw) = self.steamworks.as_mut().filter(|sw| {
            sw.session.is_floating() && &sw.key == request
        }) else {
            return false;
        };
        if sw.placement == placement {
            return false;
        }
        sw.placement = placement;
        // The first verified placement can arrive after the fallback dock has
        // painted. Its held keys are just as stale as those from a moved dock.
        // The request has not changed: keep the user's draft and preedit.
        self.retire_dock_input();
        // This avoid rect was painted for the predecessor geometry. Do not
        // advertise its replacement as "used" before a frame accepts it.
        self.osk.avoid_rect = None;
        true
    }

    pub(super) fn used_floating_placement(&self) -> Option<FloatingPlacement> {
        if self.closed || !(self.status == Status::Active || self.fallback) {
            return None;
        }
        self.osk.avoid_rect?;
        self.steamworks.as_ref()?.placement
    }

    pub(super) fn matches_steamworks_request(&self, key: &TextRequestKey) -> bool {
        // A locally closed editor may still hold a not-yet-dispatched submission.
        // Only taking/discarding that session retires its identity.
        self.steamworks.as_ref().is_some_and(|s| &s.key == key)
    }

    pub(super) fn dismiss_from_game(&mut self) {
        self.steamworks = None;
        self.cancel();
    }

    /// Force-cancel an active Steamworks text-input session and return its
    /// `submitted: false` (Modal) or `floating: true` (Floating) dismiss reply.
    ///
    /// Consumes `self.steamworks` idempotently so a second call (or a call
    /// after `take_submission()` / `dismiss_from_game()`) always returns `None`.
    pub(super) fn cancel_steamworks_reply(&mut self) -> Option<SteamworksTextReply> {
        self.cancel();
        let sw = self.steamworks.take()?;
        let floating = sw.session.is_floating();
        let res = sw.session.cancel();
        Some(SteamworksTextReply {
            key: sw.key,
            floating,
            submitted: false,
            text: if floating { String::new() } else { res.text },
        })
    }

    fn is_steamworks_modal(&self) -> bool {
        self.steamworks.as_ref().is_some_and(|s| !s.session.is_floating())
    }

    fn effective_max_chars(&self) -> usize {
        self.steamworks
            .as_ref()
            .and_then(|s| s.session.max_chars())
            .map(|n| n.min(MAX_CHARS))
            .unwrap_or(MAX_CHARS)
    }

    fn is_password(&self) -> bool {
        self.steamworks.as_ref().is_some_and(|s| s.session.is_password())
    }

    fn is_multiline(&self) -> bool {
        self.steamworks.as_ref().is_some_and(|s| s.session.is_multiline())
    }

    fn can_edit(&self) -> bool {
        self.is_steamworks_modal() || self.status == Status::Active || self.fallback
    }

    fn try_enable_fallback(&mut self, elapsed: f64, allowed: bool) -> bool {
        if self.closed || self.fallback || self.is_steamworks_modal() || self.is_password() || !allowed {
            return false;
        }
        let ready = match self.status {
            Status::Unsupported => true,
            Status::Waiting => elapsed >= FALLBACK_WAIT_SECS,
            Status::Active | Status::Busy | Status::Protected | Status::Lost => false,
        };
        if ready {
            self.release_input();
            self.fallback = true;
        }
        ready
    }

    // Inputs received while the field is not editable belong to the waiting
    // screen. In particular B at exactly 180 ms is Cancel, not Backspace;
    // a queued A/RT must not be replayed against the new keyboard either.
    fn poll_wait(&mut self, elapsed: f64, allowed: bool, keys: &mut Vec<Press>) -> bool {
        let dismiss = keys.iter().any(|k| matches!(
            k, Press::B | Press::ToggleOsk | Press::Guide | Press::QuickAccess
        ));
        keys.clear();
        if dismiss {
            self.cancel();
        } else if self.try_enable_fallback(elapsed, allowed) {
            return true;
        } else if elapsed >= 2.3 {
            self.cancel();
        }
        false
    }

    // A close can precede dispatch of a Steamworks reply. Freeze text but
    // retire all physical/pointer state immediately, not when it is consumed.
    fn release_input(&mut self) {
        self.physical_backspace=None;
        self.game_release_owner.retire();
        self.draft_touch = None;
        self.draft_touch_frame = None;
        self.draft_surface = None;
        self.cancel_touch = None;
        self.cancel_touch_frame = None;
        self.osk.clear_emoji_recent();
        self.osk.cancel_confirm();
        self.osk.discard_presses();
        self.osk.shift = false;
        self.osk.ctrl = false;
        self.osk.alt = false;
    }

    fn retire_dock_input(&mut self) {
        let captured_cancel = self.cancel_touch;
        self.release_input();
        self.cancel_touch = captured_cancel.map(|mut touch| {
            // Consume the rest of an owned touch (including concurrent RT)
            // without granting Cancel to the predecessor's geometry.
            touch.valid = false;
            touch
        });
    }

    // The compositor can retire and regain the seat before the next paint.
    // Record the handoff here while the exact current Editor is still known.
    pub(super) fn note_native_focus_lost(&mut self) {
        if self.closed || !self.osk.game_layer_back_cancels() { return; }
        self.game_blurred = true;
        self.floating_dock = None;
        let had_preedit = self.osk.composing();
        self.osk.retire_for_physical_text();
        if had_preedit { self.too_long = false; }
        self.release_input();
    }

    pub(super) fn native_edge_fenced(&self) -> bool {
        self.game_blurred || (self.game_field_reentry_pending && self.can_edit())
    }

    fn retire_game_frame(&mut self, ctx: &egui::Context) {
        self.retired_game_frame = Some(ctx.cumulative_frame_nr());
        self.release_input();
        retire_game_text_events(&mut self.physical, ctx);
    }

    fn discard_draft(&mut self) {
        self.game_release_owner.retire();
        self.floating_dock = None;
        self.physical_backspace=None;
        self.draft_touch = None;
        self.draft_touch_frame = None;
        self.draft_surface = None;
        self.cancel_touch = None;
        self.cancel_touch_frame = None;
        wipe_draft(&mut self.draft);
        // Reset the draft and physical state, not the layer's cancellation
        // contract. A manual or Steamworks field can reactivate without
        // becoming a standalone editor.
        self.osk = if self.osk.game_layer_back_cancels() {
            OskState::owned_game_layer_draft()
        } else {
            OskState::game_draft()
        };
        self.osk.discard_presses();
        self.physical = DraftTextInput::default();
        self.retired_game_frame = None;
        self.game_blurred = false;
        self.game_refocus_frame = None;
        self.prefs_cache.last_applied = None;
        self.fallback = false;
        self.fallback_opened_at = None;
        self.too_long = false;
        self.delivery_rejected = false;
        self.submit = false;
        self.exercise = None;
        self.budget = 0;
    }

    /// Match `osk::effective_steam_osk_scale` so the in-game draft band stays
    /// locked to the same calibrated single CSS scale as the Steam OSK panel
    /// (preventing double-inflation at 1080p@1.42x and 720p@1.5x).
    fn effective_draft_scale(&self, ctx: &egui::Context, screen: Rect, s: f32, steam_skin: bool) -> f32 {
        if !steam_skin {
            return s;
        }
        osk::steam_osk_base_scale(ctx, screen, s, &self.osk)
    }

    // Give the verified floating game field priority over an enlarged dock.
    // Measure the real Steam renderer (including candidates/emoji and the
    // key hit minimum) instead of shrinking its resulting hit rectangles.
    // The saved keyboard preference and all other OSK surfaces are unchanged.
    fn fitted_overlay_scale(&self, ctx: &egui::Context, screen: Rect, s: f32, steam_skin: bool) -> f32 {
        let Some(field) = self.osk.avoid_rect.filter(|_| steam_skin) else {
            return s;
        };
        let clearance = (field.top() - screen.top()).max(screen.bottom() - field.bottom());
        let fits = |host_scale| {
            let h = osk::overlay_height_for_ctx(ctx, screen, host_scale, &self.osk);
            let draft_scale = self.effective_draft_scale(ctx, screen, host_scale, steam_skin);
            // One readable draft line and the existing four-point field gap.
            h + 44.0 * draft_scale <= clearance
        };
        if fits(s) {
            return s;
        }
        // The renderer's calibrated lower scale still keeps its key hit floor.
        // If even this cannot make room, draft_band will omit the obscuring bar.
        let mut lo = s.min(0.5);
        if !fits(lo) {
            return lo;
        }
        let mut hi = s;
        for _ in 0..8 {
            let mid = (lo + hi) * 0.5;
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn sync_osk_preferences(&mut self, ctx: &egui::Context) -> bool {
        let prefs = self.prefs_cache.resolve(ctx);
        let input_geometry_changed = self.prefs_cache.last_applied.as_ref().is_some_and(|old|
            old.enabled_languages != prefs.enabled_languages
                || old.current_layout != prefs.current_layout
                || old.position_for(OskPositionSurface::GameOverlay) != prefs.position_for(OskPositionSurface::GameOverlay));
        let allow_pinyin = !self.is_password() && self.status != Status::Protected
            && prefs.enabled_languages.contains(&OskInputLanguage::ZhCnPinyin);
        // Close the protected admission gate first. Enabling composition
        // happens only after installing the new verified language set.
        if !allow_pinyin { self.osk.allow_pinyin(false); }
        if self.prefs_cache.last_applied.as_ref() != Some(&prefs) {
            // Layout/pref transitions retire the predecessor's captured cap.
            self.draft_touch = None;
            self.draft_touch_frame = None;
            self.draft_surface = None;
            self.cancel_touch = None;
            self.cancel_touch_frame = None;
            self.prefs_cache.last_applied = Some(prefs.clone());
            self.osk.retire_globe_write_for_frame(ctx);
            self.osk.apply_preferences(prefs);
        }
        if allow_pinyin { self.osk.allow_pinyin(true); }
        input_geometry_changed
    }

    fn cancel(&mut self) {
        self.discard_draft();
        self.closed = true;
    }

    /// True when previously queued game-layer input must be retired too.
    pub(super) fn change(&mut self, status: Status) -> bool {
        if self.status == status || self.closed && !self.submit {
            return false;
        }
        let retire_input = self.osk.game_layer_back_cancels() && !self.is_steamworks_modal();
        // A prefilled draft is waiting for its first field. A protected/busy
        // field cannot inherit it even if no Active notification preceded it.
        if self.delivery_rejected && matches!(status, Status::Protected | Status::Busy) {
            self.discard_draft();
        }
        let field_closed = self.status == Status::Active && status != Status::Active;
        if status == Status::Lost || (field_closed && (self.submit || self.is_steamworks_modal())) {
            // A closed field can send Waiting/Protected/Busy before the worker
            // marks it Lost. A pending submit, even a modal reply, belongs to
            // the previous field; cancel it before a late activation arrives.
            // A terminal owner/worker loss may race a pending RT submit.
            // Keep the original callback identity for one cancellation, never
            // redirect the draft to a replacement field or virtual keyboard.
            self.cancel();
            self.status = status;
            return true;
        }
        // Waiting can time out into fallback before the worker reports the
        // missing input-method global. Unsupported confirms that SAME route;
        // it is not a field change. Keep even a just-confirmed draft intact.
        if self.fallback && self.status == Status::Waiting && status == Status::Unsupported {
            self.status = status;
            return false;
        }
        self.wait_started = Instant::now();
        // An established native/fallback destination was replaced. Keep
        // this witness through waiting frames and draft scrubbing, but do
        // not fence a first activation or the same fallback confirmation.
        self.game_field_reentry_pending |= retire_input
            && (field_closed || self.fallback);
        if !self.is_steamworks_modal() {
            if self.can_edit() && status != Status::Active {
                // The new field must not see the previous field's draft, even
                // momentarily, and must not inherit a pending button release.
                self.discard_draft();
            } else if self.fallback && status == Status::Active {
                self.discard_draft();
            }
            self.closed |= status == Status::Lost;
        }
        if retire_input {
            // A Waiting/Busy/Protected frame may not have painted since the
            // previous field. Fence even first activation, before queued raw
            // pointer releases are presented to the new keyboard.
            self.release_input();
        }
        self.status = status;
        retire_input
    }

    // Narrow QA boundary: the drawer cannot obtain a draft, candidate or preedit string.
    pub(super) fn qa_trigger(&self) -> &'static str {
        match &self.steamworks {
            Some(sw) if sw.session.is_floating() => "steamworks_floating",
            Some(_) => "steamworks_modal",
            None => "manual_toggle",
        }
    }

    pub(super) fn qa_language(&self) -> &'static str { self.osk.qa_language() }
    pub(super) fn qa_preedit_len(&self) -> usize { self.osk.qa_preedit_len() }
    pub(super) fn qa_visible(&self) -> bool { !self.closed && self.status != Status::Lost }
    // Fallback cannot prove the target field is ordinary. The host supplies
    // the account/game/route authority separately; never infer it here.
    pub(super) fn globe_write_ordinary(&self) -> bool {
        self.qa_public_keys() && !self.fallback && self.exercise.is_none()
            && self.osk.game_layer_back_cancels()
            && (self.status == Status::Active || self.is_steamworks_modal())
    }

    pub(super) fn take_globe_switch(&mut self, ctx: &egui::Context) -> Option<osk::GlobeLayoutSwitch> {
        let receipt = self.osk.take_globe_switch(ctx)?;
        (self.globe_write_ordinary() && receipt.target == Id::unique("odin-native-draft"))
            .then_some(receipt)
    }

    pub(super) fn accept_globe_confirmation(&mut self, prefs: OskPreferences) {
        self.prefs_cache.cached = Some(prefs.clone());
        self.prefs_cache.last_applied = Some(prefs.clone());
        self.osk.accept_globe_confirmation(prefs);
    }

    pub(super) fn qa_public_keys(&self) -> bool {
        !self.closed && self.can_edit() && !self.is_password() && self.status != Status::Protected
    }

    pub(super) fn label(&self) -> Option<&'static str> {
        if self.closed {
            return None;
        }
        if self.is_steamworks_modal() || (self.fallback && self.fallback_opened_at.is_none()) {
            return Some("text-ready");
        }
        Some(match self.status {
            Status::Waiting => "text-waiting",
            Status::Busy => "text-busy",
            Status::Protected => "text-protected",
            Status::Unsupported => "text-unsupported",
            Status::Lost => return None,
            Status::Active => match (self.exercise, self.draft.as_str()) {
                (Some(4), "你好游戏库") => "text-composed",
                (Some(_), _) => "text-typing",
                _ => "text-ready",
            },
        })
    }

    fn take_confirmed_draft(&mut self) -> Option<(String, bool)> {
        let max_chars = self.effective_max_chars();
        if !self.closed { return None; }
        let valid = self.submit && self.can_edit() && !self.too_long
            && !self.osk.composing() && !self.draft.is_empty() && self.draft.chars().count() <= max_chars;
        let confirmed = valid.then(|| (std::mem::take(&mut self.draft), self.fallback));
        self.discard_draft();
        confirmed
    }

    pub(super) fn take_submission(&mut self) -> Option<Submission> {
        if !self.closed {
            return None;
        }
        let is_password = self.is_password() || self.status == Status::Protected;
        if let Some(mut sw) = self.steamworks.take() {
            if !sw.session.is_floating() {
                let res = if self.submit && !self.too_long && !self.osk.composing() {
                    let entered = std::mem::take(&mut self.draft);
                    self.discard_draft();
                    *sw.session.draft_mut() = entered;
                    sw.session.submit()
                } else {
                    self.discard_draft();
                    sw.session.cancel()
                };
                return Some(Submission {
                    is_password,
                    wayland_commit: None,
                    virtual_keyboard_commit: None,
                    steamworks_reply: Some(SteamworksTextReply {
                        key: sw.key,
                        floating: false,
                        submitted: res.submitted,
                        text: res.text,
                    }),
                });
            }
            let (wayland_commit, virtual_keyboard_commit) = match self.take_confirmed_draft() {
                Some((text, true)) => (None, Some(text)),
                Some((text, false)) => (Some(text), None),
                None => (None, None),
            };
            return Some(Submission {
                is_password,
                wayland_commit,
                virtual_keyboard_commit,
                steamworks_reply: Some(SteamworksTextReply {
                    key: sw.key,
                    floating: true,
                    submitted: false,
                    text: String::new(),
                }),
            });
        }
        let (text, via_fallback) = self.take_confirmed_draft()?;
        let (wayland_commit, virtual_keyboard_commit) = if via_fallback {
            (None, Some(text))
        } else {
            (Some(text), None)
        };
        Some(Submission { is_password, wayland_commit, virtual_keyboard_commit, steamworks_reply: None })
    }

    fn apply_actions(&mut self, actions: &[osk::OverlayAction]) -> bool {
        use osk::OverlayAction::Char;
        if self.closed || !self.can_edit() {
            return false;
        }
        if actions.iter().any(|a| matches!(a, osk::OverlayAction::Hide | osk::OverlayAction::Escape)) {
            self.cancel();
            return true;
        }
        let max_chars = self.effective_max_chars();
        let multiline = self.is_multiline();
        let modal = self.is_steamworks_modal();
        let mut repaint = false;
        let mut checked_until = 0;
        for (i, &action) in actions.iter().enumerate() {
            // In single-line mode, ignore stray newline/carriage-return characters.
            if !multiline && matches!(action, Char('\n' | '\r')) {
                continue;
            }
            // In multiline mode, Shift + Enter (Submit while Shift is active) inserts a newline
            // instead of submitting, while plain Submit commits the full multiline draft.
            let effective_action = if multiline && action == osk::OverlayAction::Submit && self.osk.shift && !self.osk.composing() {
                let used = if self.osk.selected_all { 0 } else { self.draft.chars().count() };
                if used + 1 > max_chars {
                    self.too_long = true;
                    return true;
                }
                Char('\n')
            } else if multiline && action == Char('\r') {
                Char('\n')
            } else {
                action
            };
            // A word may be followed by Submit in the same frame. A Ctrl shortcut
            // consumes its Char and can change the selection before the next run.
            if i >= checked_until && matches!(effective_action, Char(_)) && !self.osk.ctrl {
                let count = actions[i..]
                    .iter()
                    .take_while(|a| matches!(a, Char(ch) if multiline || !matches!(ch, '\n' | '\r')))
                    .count()
                    .max(1);
                let used = if self.osk.selected_all { 0 } else { self.draft.chars().count() };
                if used + count > max_chars {
                    self.too_long = true;
                    return true;
                }
                checked_until = i + count;
            }
            if multiline && effective_action == Char('\n') && !self.osk.ctrl {
                let used = if self.osk.selected_all { 0 } else { self.draft.chars().count() };
                if used + 1 > max_chars {
                    self.too_long = true;
                    return true;
                }
                if !osk::insert_text_at_caret_with_linebreaks(
                    &mut self.osk, &mut self.draft, "\n", Some(max_chars), false, true,
                ) {
                    self.too_long = true;
                    return true;
                }
                self.delivery_rejected = false;
                self.osk.shift = false;
                self.osk.alt = false;
                self.too_long = false;
                repaint = true;
                continue;
            }
            let result = osk::apply_overlay_action(&mut self.osk, &mut self.draft, effective_action, Some(max_chars), false);
            if result.hide {
                self.cancel();
                break;
            }
            if result.changed {
                self.delivery_rejected = false;
                self.too_long = false;
                repaint = true;
            }
            if result.submitted && !self.too_long && !self.osk.composing() && (modal || !self.draft.is_empty()) {
                if !modal && !client::text_request::game_keyboard_wire_text(&self.draft, self.fallback) {
                    // No work item was sent: keep this editor, caret and draft
                    // for explicit correction. Never retry a paste implicitly.
                    self.delivery_rejected = true;
                    self.release_input();
                    return true;
                }
                self.release_input();
                self.submit = true;
                self.closed = true;
                return true;
            }
        }
        repaint
    }

    fn finish_frame(&mut self, spelling: Option<super::super::pinyin::Spelling>, actions: &[osk::OverlayAction]) -> bool {
        if self.apply_actions(actions) {
            if self.too_long {
                self.osk.retry_rejected_word(spelling, actions);
            }
            true
        } else if self.too_long && spelling.is_some() && !self.osk.composing() {
            // Cancelling or erasing the rejected Pinyin syllable restores a submittable draft.
            self.too_long = false;
            true
        } else {
            false
        }
    }

    pub(super) fn preview(&mut self, finish: bool) {
        if self.closed || self.status != Status::Active {
            return;
        }
        match (finish, self.exercise, self.draft.as_str()) {
            (false, None, "") => {
                self.exercise = Some(0);
                self.budget = 160;
            }
            (true, Some(4), "你好游戏库") => {
                self.exercise = Some(5);
                self.budget = 1;
            }
            _ => {}
        }
    }

    fn demo_key(&mut self) -> Option<Press> {
        if self.budget == 0 {
            return None;
        }
        self.budget -= 1;
        let (raw, _) = self.osk.demo_composition()?;
        match (self.exercise?, self.draft.as_str(), raw) {
            (0, "", "nihao") => {
                self.exercise = Some(1);
                Some(Press::Y)
            }
            (0, "", _) => pinyin_probe::letter(&self.osk, "nihao"),
            (1, "你好", _) => {
                self.exercise = Some(2);
                pinyin_probe::letter(&self.osk, "youxiku")
            }
            (2, "你好", "youxiku") => {
                self.exercise = Some(3);
                Some(Press::Rt)
            }
            (2, "你好", _) => pinyin_probe::letter(&self.osk, "youxiku"),
            (3, "你好游戏库", "") => {
                self.exercise = Some(4);
                None
            }
            (5, "你好游戏库", "") => Some(Press::Rt),
            _ => None,
        }
    }

    pub(super) fn frame(&mut self, ui: &Ui, screen: Rect, s: f32, t: &Theme, now: f64, keys: &mut Vec<Press>) {
        self.frame_with_wait(ui, screen, s, t, now, keys, |started| {
            (started.elapsed().as_secs_f64(), xwayland_fallback_allowed())
        });
    }

    // The actual paint path accepts a clock/availability probe so its
    // transition can be tested without an environment variable or live host.
    #[allow(clippy::too_many_arguments)]
    fn frame_with_wait(
        &mut self, ui: &Ui, screen: Rect, s: f32, t: &Theme, now: f64, keys: &mut Vec<Press>,
        wait: impl FnOnce(Instant) -> (f64, bool),
    ) {
        // A waiting, dismissed, invalid-surface or private editor must never
        // reuse the preceding painted keyboard's public focus witness.
        super::super::qa_state::clear_keyboard_focus(ui.ctx());
        // Input belongs to the game drawer, regardless of its delivery backend.
        // Unbound editors retain their independent draft/preedit behavior.
        let game_layer = self.osk.game_layer_back_cancels();
        if self.closed {
            keys.clear();
            if game_layer {
                self.retire_game_frame(ui.ctx());
            }
            return;
        }
        // The destination field and the game layer's keyboard focus
        // are independent witnesses. Retire blur before even Cancel can
        // consume an old queued edge. Consult raw events too: another pass
        // may have removed the WindowFocused(false) from processed events.
        let frame = ui.ctx().cumulative_frame_nr();
        if game_layer && (!super::super::handoff::focused(ui.ctx())
            || ui.input(|i| i.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))))
        {
            self.note_native_focus_lost();
            self.osk.accepts_input(ui.ctx());
            self.retire_game_frame(ui.ctx());
            keys.clear();
            return;
        }
        let refocus = game_layer && (std::mem::take(&mut self.game_blurred)
            || self.game_refocus_frame == Some(frame));
        if refocus {
            self.game_refocus_frame = Some(frame);
        }
        let field_reentry = game_layer && self.can_edit()
            && std::mem::take(&mut self.game_field_reentry_pending);
        // A delayed UP can outlast both the first refocus and any number
        // of neutral paints. It cannot lend a queued A/RT/B or IME batch
        // to a game editor that never accepted that contact's DOWN.
        let orphan_release = game_layer && !refocus && !field_reentry
            && self.retired_game_frame != Some(frame)
            && self.game_release_owner.reject_orphan(ui.ctx());
        if refocus || field_reentry || orphan_release {
            // This frame (including subsequent layout passes) belongs to
            // neither the old focus nor a fresh edit after the transition.
            self.retire_game_frame(ui.ctx());
            keys.clear();
            ui.ctx().request_repaint();
        }

        // Retired raw edges cannot cancel any more than they can submit,
        // even if another layout pass has usable geometry.
        let frame_retired = game_layer && self.retired_game_frame == Some(frame);

        // B dismisses the game-owned request, even during preedit, opening
        // animation or a transient empty layer configure. Do this before
        // candidate selection (RT may arrive in the same controller batch).
        // Manual Guide+X and recovered drafts use the same real game-layer
        // policy. Only an unbound editor keeps the local preedit behavior.
        if !frame_retired && game_layer
            && (keys.iter().any(|key| matches!(key, Press::B | Press::Guide | Press::QuickAccess | Press::ToggleOsk))
                || ui.input(|i| i.events.iter().any(osk::draft_escape_edge)))
        {
            // B can close the editor between overlap loss and the last native
            // Up. Carry only this held-frame bit (never text or coordinates)
            // through the closing frame for the replacement's release/RT gate.
            if self.draft_touch_frame.is_some_and(|f| frame.saturating_sub(f) <= 1)
                && ui.input(|i| i.pointer.primary_down() && !i.pointer.primary_pressed())
            {
                let fence = Id::new(("game-draft-tap-held", ui.ctx().viewport_id()));
                ui.ctx().data_mut(|d| d.insert_temp(fence, frame));
            }
            self.retire_game_frame(ui.ctx());
            keys.clear();
            self.cancel();
            return;
        }
        if !screen.is_finite() || !screen.is_positive() || !s.is_finite() || s <= 0.0 {
            if game_layer {
                self.retire_game_frame(ui.ctx());
            } else {
                self.physical.take_frame(ui.ctx(), false);
                self.release_input();
            }
            self.osk.avoid_rect = None;
            self.floating_dock = None;
            // A transient empty layer configure must not replay a held action.
            keys.clear();
            return;
        }
        let composing_before_refresh = game_layer && self.osk.composing();
        let input_geometry_changed = self.sync_osk_preferences(ui.ctx());
        let retired = frame_retired || (game_layer && input_geometry_changed);
        if retired {
            // Removing Pinyin can cancel "choose a word" before an old RT
            // or Enter is dispatched. It is NOT then permission to submit
            // the existing draft under the newly enabled keyboard layout.
            keys.clear();
            if composing_before_refresh && !self.osk.composing() {
                self.too_long = false;
            }
            self.retire_game_frame(ui.ctx());
            self.osk.reserve_physical_draft_frame(ui.ctx());
        }
        let steam_skin = is_steam_skin_ctx(ui.ctx());
        let skin = GameKeyboardSkin::resolve(steam_skin, self.osk.theme_preset, t);
        let p = ui.painter();
        let same_fallback_frame = self.fallback_opened_at == Some(now);
        if !self.can_edit() || same_fallback_frame {
            self.physical.take_frame(ui.ctx(), false);
            // Measure from opening/status transition, not the first painted
            // frame: a delayed layer configure must not add a second 180 ms.
            let (elapsed, fallback_allowed) = wait(self.wait_started);
            let activated = if same_fallback_frame {
                keys.clear();
                true
            } else {
                self.poll_wait(elapsed, fallback_allowed, keys)
            };
            if activated && self.osk.game_layer_back_cancels() {
                self.fallback_opened_at = Some(now);
            }
            // poll_wait retired the controller edges, but egui already read
            // raw Enter and pointer events while the waiting surface owned
            // them. Keep painting that surface for this frame, including
            // extra layout passes; only a fresh frame may edit or submit.
            if !activated || self.fallback_opened_at == Some(now) {
                if self.closed { return; }
                let msg = match self.status {
                    Status::Busy => t!("Another input method is already active."),
                    Status::Protected => t!("Use the game keyboard for this protected field."),
                    Status::Unsupported => t!("This window does not support Wayland text input."),
                    _ => t!("Select a text field in the game, then press Guide + X."),
                };
                let size = vec2((840.0 * s).min(screen.width() * 0.94), 78.0 * s);
                let box_ = Rect::from_center_size(pos2(screen.center().x, screen.bottom() - 94.0 * s), size);
                let toast_r = paint::radius(skin.toast_radius * s);
                p.rect_filled(box_, toast_r, skin.toast_bg);
                if let Some(border) = skin.toast_border {
                    p.rect_stroke(box_, toast_r, Stroke::new(1.0, border), StrokeKind::Inside);
                }
                paint::line(
                    p,
                    box_.center(),
                    Align2::CENTER_CENTER,
                    msg,
                    w::font_semibold(22.0 * s),
                    skin.toast_text,
                    box_.width() - 30.0 * s,
                );
                let next_wait = if self.status == Status::Waiting && fallback_allowed {
                    (FALLBACK_WAIT_SECS - elapsed).max(0.01)
                } else {
                    (2.3 - elapsed).max(0.01)
                };
                if activated {
                    ui.ctx().request_repaint();
                } else {
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(next_wait));
                }
                return;
            }
        }
        self.fallback_opened_at = None;
        // A virtual-keyboard fallback cannot classify the actual game field.
        // Only an active Wayland text owner or a known Steamworks modal may learn.
        let learn_emoji = !self.is_password() && self.status != Status::Protected
            && (self.status == Status::Active || self.is_steamworks_modal());
        self.osk.set_emoji_learning(learn_emoji);
        self.osk.sync_target(Id::unique("odin-native-draft"), &self.draft);
        if self.exercise.is_some()
            && keys.is_empty()
            && let Some(key) = self.demo_key()
        {
            keys.push(key);
        }
        if self.exercise.is_some_and(|step| step < 4) && self.budget > 0 {
            ui.ctx().request_repaint();
        }
        let mut input = OskInput::default();
        for press in keys.drain(..) {
            if matches!(press, Press::Guide | Press::QuickAccess | Press::ToggleOsk) {
                self.physical.take_frame(ui.ctx(), false);
                self.cancel();
                osk::drain_closed_draft_edges(ui.ctx());
                return;
            }
            input.handle_press(press, false);
        }
        let escape = ui.input(|i| i.events.iter().any(osk::draft_escape_edge));
        let accept_physical = !retired && !self.is_password() && !input.back && !escape
            && ui.is_enabled() && ui.is_visible() && self.osk.accepts_input(ui.ctx());
        // Distinct user streams cannot transfer a held Backspace. In
        // particular a layout/preedit change can emit no OverlayAction.
        let distinct_input=input.back || input.confirm || input.dir.is_some() || input.x || input.y
            || input.toggle || input.l3 || input.lt || input.lb || input.rb || ui.input(|i|i.raw.events.iter().any(|e|matches!(e,
                egui::Event::PointerButton{pressed:true,..} | egui::Event::Touch{phase:egui::TouchPhase::Start,..}
                | egui::Event::Ime(_) | egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut
                | egui::Event::WindowFocused(false))
                || matches!(e,egui::Event::Key{key,pressed:true,..} if *key!=egui::Key::Backspace && *key!=egui::Key::Enter)));
        if !accept_physical || distinct_input || self.physical_backspace.is_some_and(|old|
            old!=GameBackspaceDomain::current(&self.osk)) { self.physical_backspace=None; }
        let (physical_edits, physical_typing) = self.physical.take_edits(ui.ctx(), accept_physical);
        if physical_typing {
            self.osk.reserve_physical_draft_frame(ui.ctx());
        }
        // A real non-repeating Shift+Enter is a newline intent only for a
        // multiline owner. Consume both edges (including unsupported chords)
        // while the layer owns the keyboard; never synthesize a system key.
        let (shift_enter, explicit_newline) = ui.ctx().input_mut(|i| {
            let mut seen = false;
            let mut edge = false;
            i.events.retain(|event| match event {
                egui::Event::Key { key: egui::Key::Enter, modifiers, pressed, repeat, .. }
                    if modifiers.shift =>
                {
                    seen = true;
                    edge |= *pressed && !*repeat
                        && !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd && !modifiers.command;
                    false
                }
                _ => true,
            });
            (seen, edge)
        });
        let newline = explicit_newline && accept_physical && self.is_multiline() && !physical_typing;
        if shift_enter {
            // No simultaneous physical Shift+Enter and RT can submit a draft.
            input.rt = newline;
            ui.ctx().input_mut(|i| i.events.retain(|e|
                !matches!(e, egui::Event::Key { key: egui::Key::Enter, .. })));
        }
        self.osk.avoid_rect = self.steamworks.as_ref()
            .filter(|sw| sw.session.is_floating() && (self.status == Status::Active || self.fallback))
            .and_then(|sw| floating_field(sw.placement?, sw.rect?, screen, ui.ctx().pixels_per_point()));
        // This standalone editor must use the same fitted scale, layout and
        // dock for its draft, painted keyboard and pointer witnesses.
        let overlay_s = self.fitted_overlay_scale(ui.ctx(), screen, s, steam_skin);
        let osk_h = osk::overlay_height_for_ctx(ui.ctx(), screen, overlay_s, &self.osk);
        let draft_s = self.effective_draft_scale(ui.ctx(), screen, overlay_s, steam_skin);
        let multiline = self.is_multiline();
        let box_h = if multiline {
            (168.0 * draft_s).min((screen.height() - osk_h).max(40.0 * draft_s))
        } else {
            92.0 * draft_s
        };
        let preferred_dock = osk::overlay_dock_at_top_for_ctx(ui.ctx(), screen, overlay_s, &self.osk);
        // Only the active native text-input path uses this plan. XWayland
        // fallback, modal and protected paths keep their previous positioning.
        let native_floating = self.steamworks.as_ref().is_some_and(|sw| sw.session.is_floating());
        let panel_clip = screen.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        let keep_tail = |top, panels| if steam_skin && native_floating {
            floating_dock_with_visible_tail(panel_clip, panels, top)
        } else { top };
        let planned_dock = if game_layer && self.status == Status::Active && !self.fallback && !self.is_password() {
            let viewport = ui.ctx().viewport_id();
            let previous = self.floating_dock.filter(|(id, _)| *id == viewport).map(|(_, top)| top);
            if let Some(field) = self.osk.avoid_rect {
                let panels = osk::game_overlay_panels(ui.ctx(), screen, overlay_s, &self.osk);
                let top = keep_tail(stable_floating_dock(screen, field, panels, box_h, draft_s, preferred_dock, previous), panels);
                if previous.is_some_and(|old| old != top) {
                    // A reflow or candidate-height change can move the keys
                    // without a new compositor placement message.
                    self.retire_dock_input();
                }
                self.floating_dock = Some((viewport, top));
                Some(top)
            } else {
                // A transient loss of geometry is not a new field. Keep only
                // the same editor's visual side, never the old avoid rectangle.
                // A now-short viewport still needs its actual Cancel tail.
                let top = previous.unwrap_or(preferred_dock);
                if steam_skin && native_floating {
                    let panels = osk::game_overlay_panels(ui.ctx(), screen, overlay_s, &self.osk);
                    let safe = keep_tail(top, panels);
                    if safe != top {
                        self.retire_dock_input();
                        self.floating_dock = Some((viewport, safe));
                        Some(safe)
                    } else { previous }
                } else { previous }
            }
        } else {
            self.floating_dock = None;
            None
        };
        let dock_top = planned_dock.unwrap_or(preferred_dock);
        let mut draft_hit = None;
        let caret_surface_visible = game_layer && !self.is_password() && !self.fallback && self.exercise.is_none()
            && matches!(self.status, Status::Active | Status::Waiting)
            && (self.status == Status::Active || self.is_steamworks_modal())
            && ui.is_enabled() && ui.is_visible() && super::super::handoff::focused(ui.ctx())
            && !physical_typing && !shift_enter && !self.osk.composing()
            && !self.osk.has_extended_popup() && !ui.ctx().will_discard();
        let caret_allowed = caret_surface_visible && accept_physical;
        let (pressed, down, released, clicked, pointer_pos) = ui.input(|i| {
            let pointer = &i.pointer;
            (pointer.primary_pressed(), pointer.primary_down(), pointer.primary_released(),
                pointer.button_clicked(egui::PointerButton::Primary), pointer.interact_pos())
        });
        if let Some(box_) = draft_band(screen, osk_h, box_h, dock_top, self.osk.avoid_rect, draft_s) {
            let clipped = p.with_clip_rect(p.clip_rect().intersect(box_));
            let p = &clipped;
            p.rect_filled(box_, 0.0, skin.bar_bg);
            if let Some(seam) = skin.bar_seam {
                let stroke = Stroke::new(1.0, seam);
                p.hline(box_.x_range(), box_.top(), stroke);
                p.hline(box_.x_range(), box_.bottom(), stroke);
            }
            let custom_desc = self
                .steamworks
                .as_ref()
                .map(|sw| sw.session.description())
                .filter(|d| !d.is_empty());
            let header = if self.delivery_rejected {
                t!("No text was inserted. Check the active field and try again.")
            } else if self.too_long {
                t!("Text too long")
            } else if let Some(desc) = custom_desc {
                desc
            } else {
                t!("Game keyboard")
            };
            let metrics = draft_bar_metrics(box_.height(), draft_s, multiline);
            let show_multiline_hint = multiline && !metrics.compact;
            let caption_y = if show_multiline_hint { box_.top() + 34.0 * draft_s } else { box_.center().y };
            let caption = paint::line(
                p,
                pos2(box_.left() + 30.0 * draft_s, caption_y),
                Align2::LEFT_CENTER,
                header,
                w::font_semibold(metrics.header_font),
                skin.header_text,
                box_.width() * 0.30,
            );
            if show_multiline_hint {
                paint::line(
                    p,
                    pos2(box_.left() + 30.0 * draft_s, caption.bottom() + 18.0 * draft_s),
                    Align2::LEFT_CENTER,
                    t!("Shift + Enter: new line"),
                    w::font(16.0 * draft_s),
                    skin.hint_text,
                    box_.width() * 0.30,
                );
            }
            let field_right = (box_.right() - 28.0 * draft_s).max(box_.left() + 12.0 * draft_s);
            let field_left = if show_multiline_hint {
                (caption.right() + 25.0 * draft_s).max(box_.left() + box_.width() * 0.30 + 48.0 * draft_s)
            } else {
                caption.right() + 25.0 * draft_s
            }
            .min((field_right - 48.0 * draft_s).max(box_.left() + 12.0 * draft_s));
            let field = Rect::from_min_max(
                pos2(field_left, box_.top() + metrics.pad_y),
                pos2(field_right, box_.bottom() - metrics.pad_y),
            );
            let field_r = paint::radius(skin.field_radius * draft_s);
            p.rect_filled(field, field_r, skin.field_bg);
            if let Some(border) = skin.field_border {
                p.rect_stroke(field, field_r, Stroke::new(1.5, border), StrokeKind::Inside);
            }
            let field_theme = skin.field_theme(t);
            let masked_draft: String;
            let visible_draft = if self.is_password() {
                masked_draft = self
                    .draft
                    .chars()
                    .map(|c| if c == '\n' { '\n' } else { '•' })
                    .collect();
                masked_draft.as_str()
            } else {
                self.draft.as_str()
            };
            let inner = field.shrink2(vec2(18.0 * draft_s, metrics.inner_pad_y));
            let font = w::font(metrics.field_font);
            let multiline_ink = if multiline {
                paint_multiline_field(
                    p, inner, visible_draft, t!("Enter text to insert into the game"),
                    font.clone(), &field_theme, now, true, self.osk.caret, self.osk.selected_all,
                )
            } else {
                osk::paint_single_line_field(
                    p, inner, visible_draft, t!("Enter text to insert into the game"),
                    font.clone(), &field_theme, now, true, self.osk.caret, self.osk.selected_all,
                );
                None
            };
            let rect = inner.intersect(p.clip_rect()).intersect(screen);
            if !visible_draft.is_empty() && rect.is_finite() && rect.is_positive()
                && inner.width() >= 4.0 && inner.height() >= 4.0
                && let Some(response) = game_draft_hit_response(ui, rect, caret_allowed,
                    retired && caret_surface_visible)
            {
                let caret = pointer_pos.filter(|&at| rect.contains(at) && response.contains_pointer()
                    && ui.ctx().memory(|m| m.allows_interaction(ui.layer_id())
                        && m.layer_id_at(at).is_none_or(|top| top == ui.layer_id()))).and_then(|at| {
                    if multiline {
                        multiline_ink.as_ref().map(|(galley, origin)| {
                            super::super::steam_ui::chrome::launcher_caret::launcher_caret_from_paint(
                                visible_draft, galley, *origin, at,
                            )
                        })
                    } else {
                        Some(osk::library_launcher_caret_at(p, inner, visible_draft, font,
                            field_theme.text, self.osk.caret, at))
                    }
                });
                // Only compare geometry and draft revision within this edit owner.
                let revision = Id::new((visible_draft, self.osk.caret, self.osk.selected_all,
                    ui.layer_id(), [inner.min.x, inner.min.y, inner.max.x, inner.max.y].map(f32::to_bits)));
                let cap = GameCancelCap { rect, screen, scale: draft_s,
                    pixels_per_point: ui.ctx().pixels_per_point(), steam_skin };
                draft_hit = Some((revision, cap, response, caret));
            }
        }
        let spelling = self.osk.draft_spelling();
        // No text or target crosses a handoff. The one-frame ownership bit
        // only drains a held gesture's release/RT in a replacement editor.
        let fence = Id::new(("game-draft-tap-held", ui.ctx().viewport_id()));
        let last_held = ui.ctx().data(|d| d.get_temp::<u64>(fence));
        let inherited = game_layer && !pressed && (down || released)
            && last_held.is_some_and(|f| frame.saturating_sub(f) <= 1);
        let prior = self.draft_touch;
        let mut draft_owned = self.draft_touch_frame == Some(frame) || inherited || prior.is_some();
        let mut picked = None;
        if self.draft_touch_frame != Some(frame) {
            let interrupted = ui.input(|i| game_cancel_touch_interrupted(&i.raw.events)
                || (prior.is_some() && i.raw.events.iter().any(|e| matches!(e,
                    egui::Event::Touch { phase: egui::TouchPhase::Start, .. })))
                || i.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)
                    | egui::Event::MouseWheel { .. } | egui::Event::Zoom(_)))
                || i.multi_touch().is_some());
            self.draft_touch = None;
            // The seat can deliver the original Down and the overlap loss in
            // one drain, before any frame saw a capture. Consume competing RT
            // only for a Down on this same previously visible, unchanged band.
            if interrupted && pressed && let Some((revision, cap, _, _)) = draft_hit.as_ref()
                && self.draft_surface.is_some_and(|(prev, id, old)| {
                    prev.checked_add(1) == Some(frame) && id == *revision && old == *cap
                })
                && ui.input(|i| i.raw.events.iter().find_map(|e| match e {
                    egui::Event::PointerButton { button: egui::PointerButton::Primary,
                        pressed: true, pos, .. } => Some(*pos),
                    _ => None,
                }).is_some_and(|at| cap.rect.contains(at)))
            {
                draft_owned = true;
            }
            if !interrupted && let Some((revision, cap, response, caret)) = draft_hit.as_ref() {
                if let Some((old_revision, mut tap)) = prior {
                    tap.valid &= old_revision == *revision && caret.is_some()
                        && tap.still_on(Some(*cap), pointer_pos);
                    if released && response.clicked_by(egui::PointerButton::Primary)
                        && tap.clicked(Some(*cap), pointer_pos, pressed, released, clicked)
                    {
                        picked = *caret;
                    } else if down && !pressed && !released {
                        self.draft_touch = Some((old_revision, tap));
                    }
                } else if pressed && released && clicked && caret.is_some()
                    && response.clicked_by(egui::PointerButton::Primary)
                {
                    // A whole click can arrive within one frame. A single
                    // projected UP, or an old/new pair in a fresh editor,
                    // never proves that this editor owned its DOWN.
                    draft_owned = true;
                    let same = self.draft_surface.is_some_and(|(f, id, old)| {
                        f.checked_add(1) == Some(frame) && id == *revision && old == *cap
                    });
                    let complete = ui.input(|i| {
                        let mut edges = i.raw.events.iter().filter_map(|e| match e {
                            egui::Event::PointerButton { button: egui::PointerButton::Primary,
                                pressed, pos, .. } => Some((*pressed, *pos)),
                            _ => None,
                        });
                        matches!((edges.next(), edges.next(), edges.next()),
                            (Some((true, start)), Some((false, end)), None)
                            if cap.rect.contains(start) && cap.rect.contains(end))
                    });
                    if same && complete { picked = *caret; }
                } else if pressed && down && !released && caret.is_some()
                    && response.is_pointer_button_down_on()
                {
                    self.draft_touch = Some((*revision, GameCancelTouch { cap: *cap, valid: true }));
                    draft_owned = true;
                }
            }
        }
        if draft_owned {
            self.draft_touch_frame = Some(frame);
            if down && !released {
                ui.ctx().data_mut(|d| d.insert_temp(fence, frame));
            } else {
                ui.ctx().data_mut(|d| d.remove::<u64>(fence));
            }
            input = OskInput::default();
            self.osk.reserve_physical_draft_frame(ui.ctx());
        }
        let previous_touch = self.cancel_touch;
        let explicit_cancel = input.back || escape;
        let interrupted_touch = game_layer
            && (previous_touch.is_some() || self.cancel_touch_frame == Some(now))
            && ui.input(|i| game_cancel_touch_interrupted(&i.raw.events));
        let captured_frame = game_layer && (interrupted_touch || self.cancel_touch_frame == Some(now)
            || (previous_touch.is_some() && (down || released)));
        if captured_frame {
            input.rt = false;
        }
        let language = game_layer.then(|| self.osk.qa_language());
        let mut actions = osk::draw_game_overlay(
            &mut self.osk, ui, t, overlay_s, screen, now, t!("Insert text"), input, planned_dock,
        );
        if retired || language.is_some_and(|old| old != self.osk.qa_language()) {
            // The in-panel toggle already cancels the old spelling. Keep
            // later passes of this same frame from reusing its raw edges,
            // and never keep a touch armed by a paint-only pass.
            if spelling.is_some() && !self.osk.composing() {
                self.too_long = false;
            }
            self.retire_game_frame(ui.ctx());
            ui.ctx().request_repaint();
            return;
        }
        let cancel_id = Id::unique(("bp-osk-k", 4usize, 6usize));
        let cancel_response = (game_layer && ui.is_enabled() && ui.is_visible()
            && super::super::handoff::focused(ui.ctx()) && self.osk.focus.exists(cancel_id))
            .then(|| current_cancel_response(ui.ctx(), cancel_id)).flatten()
            .filter(|r| r.rect.is_positive() && r.rect.is_finite()
                && screen.intersect(ui.clip_rect()).expand(0.01).contains_rect(r.rect)
                && osk::painted_keyboard_rect(ui.ctx()).is_some_and(|panel| panel.contains_rect(r.rect)));
        let current_cap = cancel_response.as_ref().map(|r| GameCancelCap {
            rect: r.rect, screen, scale: overlay_s, pixels_per_point: ui.ctx().pixels_per_point(), steam_skin,
        });
        let mut cancel_owned_frame = captured_frame;
        if interrupted_touch {
            self.cancel_touch = None;
        } else if game_layer {
            if let Some(mut touch) = previous_touch {
                if released {
                    // During an egui multi-pass release the shared OSK may
                    // consume its boolean capture before a widget activation
                    // reaches this owner. Only an actual raw primary click
                    // on the exact still-live cap may close the draft.
                    if touch.clicked(current_cap, pointer_pos, pressed, released, clicked)
                        && !actions.iter().any(|a| matches!(a, osk::OverlayAction::Hide | osk::OverlayAction::Escape))
                    {
                        actions.clear();
                        actions.push(osk::OverlayAction::Hide);
                    }
                    self.cancel_touch = None;
                } else if down && !pressed {
                    touch.valid &= touch.still_on(current_cap, pointer_pos);
                    self.cancel_touch = Some(touch);
                } else if !down {
                    self.cancel_touch = None;
                }
            } else if pressed && down && !released
                && cancel_response.as_ref().is_some_and(|r| r.is_pointer_button_down_on())
                && let Some(cap) = current_cap
                && pointer_pos.is_some_and(|pos| cap.rect.contains(pos))
            {
                self.cancel_touch = Some(GameCancelTouch { cap, valid: true });
                cancel_owned_frame = true;
            }
        }
        if cancel_owned_frame {
            self.cancel_touch_frame = Some(now);
            // Prefer real Cancel. If the touch dragged off, expired, or
            // released on a different cap, consume competing edits/RT but
            // keep the original draft. A fresh later RT remains eligible.
            actions.retain(|a| {
                (!interrupted_touch || explicit_cancel)
                    && matches!(a, osk::OverlayAction::Hide | osk::OverlayAction::Escape)
            });
        }
        // Recheck the actual, armed keyboard and clip after this pass painted.
        // A partially clipped dock need not expose its Cancel cap. At least
        // one *current*, interactive keyboard target must still be registered.
        let live_panel = self.osk.focus.first_drawer_page_item()
            .is_some_and(|id| self.osk.focus.exists(id));
        let unobscured = live_panel && !self.osk.has_extended_popup() && !self.osk.composing()
            && draft_hit.as_ref().is_some_and(|(_, cap, _, _)| {
                osk::painted_keyboard_rect(ui.ctx())
                    .is_some_and(|dock| !dock.intersect(cap.rect).is_positive())
            });
        self.draft_surface = draft_hit.as_ref().filter(|_| unobscured)
            .map(|(id, cap, _, _)| (frame, *id, *cap));
        let mut rejected_literal_this_frame=false;
        if draft_owned || cancel_owned_frame || !actions.is_empty() { self.physical_backspace=None; }
        if draft_owned {
            // A caret tap is not an edit, confirm, focus change or callback.
            if !unobscured { self.draft_touch = None; }
            if unobscured && !cancel_owned_frame && let Some(caret) = picked {
                self.osk.apply_launcher_caret(ui.ctx(), caret);
            }
            actions.clear();
        } else if physical_typing && !cancel_owned_frame {
            if self.osk.physical_draft_frame(ui.ctx()) && actions.is_empty() {
                for edit in physical_edits {
                    match edit {
                        DraftEdit::Literal(text) => {
                            self.physical_backspace=None;
                            let max_chars = self.effective_max_chars();
                            let used = if self.osk.selected_all { 0 } else { self.draft.chars().count() };
                            if used + text.chars().count() > max_chars {
                                self.too_long = true;
                                rejected_literal_this_frame=true;
                                // Rejected literal did not commit any text:
                                // keep the spelling, page, caret and selection,
                                // but retire old touch/confirmation capabilities.
                                self.osk.cancel_confirm();
                                self.osk.discard_presses();
                            } else if osk::insert_text_at_caret(
                                &mut self.osk, &mut self.draft, &text, Some(max_chars), false,
                            ) {
                                self.osk.retire_for_physical_text();
                                self.delivery_rejected = false;
                                self.too_long = false;
                            }
                        }
                        DraftEdit::Backspace {repeat} => {
                            let domain=GameBackspaceDomain::current(&self.osk);
                            if repeat && self.physical_backspace!=Some(domain) {
                                self.physical_backspace=None;
                                continue;
                            }
                            let before = self.osk.draft_spelling();
                            let deletion = self.osk.physical_draft_backspace();
                            self.finish_frame(before, &deletion);
                            let after=GameBackspaceDomain::current(&self.osk);
                            self.physical_backspace=(!domain.selected_all && domain.local==after.local
                                && domain.language==after.language && !self.closed).then_some(after);
                        }
                    }
                    ui.ctx().request_repaint();
                }
            }
        } else if newline && !cancel_owned_frame {
            // RT and hardware Enter share the overlay arbitration: an open
            // popup or candidate consumes it before this conversion; only a
            // surviving owner Submit becomes an explicit line break.
            for action in &mut actions {
                if *action == osk::OverlayAction::Submit {
                    *action = osk::OverlayAction::Char('\n');
                }
            }
        }
        // Final owner fence: a simultaneous local edit may never implicitly
        // accept the changed field. Keep programmatic apply_actions callers
        // (isolated fixtures) separate from this actual frame route.
        if actions.iter().any(|a| *a != osk::OverlayAction::Submit) {
            actions.retain(|a| *a != osk::OverlayAction::Submit);
        }
        let osk_h_after = osk::overlay_height_for_ctx(ui.ctx(), screen, overlay_s, &self.osk);
        if rejected_literal_this_frame || self.finish_frame(spelling, &actions) || (osk_h_after - osk_h).abs() > 0.5 {
            ui.ctx().request_repaint();
        }
        if self.closed {
            osk::drain_closed_draft_edges(ui.ctx());
        }
        if self.osk.game_layer_back_cancels() && self.qa_visible() && self.qa_public_keys()
            && ui.is_enabled() && ui.is_visible() && super::super::handoff::focused(ui.ctx())
        {
            super::super::qa_state::record_keyboard_focus(ui.ctx(), &self.osk, screen.intersect(ui.clip_rect()));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::bigpicture::test_ui::TestUi;
    use super::*;

    #[test]
    fn w52_globe_game_ordinary_requires_native_or_known_nonpassword_owner() {
        let mut editor=Editor::for_game_layer();
        editor.status = Status::Waiting;
        assert!(!editor.globe_write_ordinary());
        editor.status = Status::Active;
        assert!(editor.globe_write_ordinary());
        editor.fallback = true;
        assert!(!editor.globe_write_ordinary());
        editor.fallback = false;
        editor.status = Status::Protected;
        assert!(!editor.globe_write_ordinary());
        let password=Editor::for_steamworks(SteamworksTextInputRequest {
            app_id:10, token:"synthetic-only".into(), pid:20, request_id:30,
            floating:false, password:true, multiline:false, description:String::new(),
            char_max:12, existing_text:String::new(), rect:None,
        });
        assert!(!password.globe_write_ordinary());
        editor.status=Status::Active;
        editor.closed=true;
        assert!(!editor.globe_write_ordinary());
    }

    #[test]
    fn w120_g11_editor_focus_privacy_and_cancel() {
        use crate::bigpicture::{BigPicture, qa_state};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let bp = BigPicture::game_drawer();
        let mut state = client::State::default();
        state.playing = Some(27);
        let mut editor = Editor::for_game_layer();
        editor.change(Status::Active);
        editor.osk.instant_menus = true;
        editor.osk.nav_sounds = false;
        let q = Id::unique(("bp-osk-k", 1usize, 1usize));
        let render = |editor: &mut Editor, now, mut keys: Vec<Press>| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
            let mut focus = (None, None);
            ctx.run_unrendered(raw, |ui| {
                editor.frame(ui, screen, 1.0, &Theme::default(), now, &mut keys);
                let fields = editor.qa_public_keys().then(|| (editor.qa_language(), editor.qa_preedit_len()));
                let view = qa_state::DrawerView::Keyboard(editor.qa_trigger(), fields);
                focus = qa_state::drawer_frame(view, &bp, &state, ui.ctx()).unwrap().keyboard_focus_for_test();
            });
            focus
        };
        let _ = render(&mut editor, 1.0, vec![]);
        editor.osk.focus.current = Some(q);
        let focus = render(&mut editor, 1.3, vec![]);
        assert_eq!(focus, (Some(format!("0x{:016x}", q.value())), Some("key_q".into())));
        let w = Id::unique(("bp-osk-k", 1usize, 2usize));
        let focus = render(&mut editor, 1.6, vec![Press::Move(crate::bigpicture::focus::Dir::Right)]);
        assert_eq!(focus, (Some(format!("0x{:016x}", w.value())), Some("key_w".into())));
        editor.change(Status::Protected);
        assert_eq!(render(&mut editor, 1.9, vec![]), (None, None));
        editor.change(Status::Active);
        let _ = render(&mut editor, 2.2, vec![]);
        assert_eq!(render(&mut editor, 2.5, vec![Press::B]), (None, None));

        let mut password = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 27, token: "synthetic".into(), pid: 5, request_id: 1,
            floating: false, password: true, multiline: false, description: "synthetic".into(),
            char_max: 32, existing_text: String::new(), rect: None,
        });
        password.osk.instant_menus = true;
        password.osk.nav_sounds = false;
        assert_eq!(render(&mut password, 2.8, vec![]), (None, None));
        password.osk.focus.current = Some(q);
        assert_eq!(render(&mut password, 3.1, vec![]), (None, None));
    }

    // The standby bar and the raised keyboard are separate painters. Assert on
    // their actual fills, not a second call to the production height helper.
    fn w07_g11_draw(
        ctx: &egui::Context, editor: &mut Editor, screen: Rect, now: f64, keys: Vec<Press>,
    ) -> egui::FullOutput {
        g11_frame_with_events(ctx, editor, screen, now, keys, Vec::new())
    }

    fn g11_frame_with_events(
        ctx: &egui::Context, editor: &mut Editor, screen: Rect, now: f64,
        keys: Vec<Press>, events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        g11_frame_observe_pointer(ctx, editor, screen, now, keys, events).0
    }

    fn g11_frame_observe_pointer(
        ctx: &egui::Context, editor: &mut Editor, screen: Rect, now: f64,
        mut keys: Vec<Press>, events: Vec<egui::Event>,
    ) -> (egui::FullOutput, bool) {
        let mut raw = egui::RawInput {
            screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
        };
        let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        viewport.native_pixels_per_point = Some(1.5);
        viewport.focused = Some(true);
        let mut mixed = false;
        let out = ctx.run_unrendered(raw, |ui| {
            // Observe the same InputState the actual editor consumes, even
            // if egui performs more than one pass of layout.
            mixed |= ui.input(|i| i.pointer.primary_pressed() && i.pointer.primary_released() && i.pointer.primary_down());
            editor.frame(ui, screen, 1.0, &Theme::default(), now, &mut keys);
        });
        (out, mixed)
    }

    fn w07_g11_draft_and_panel(
        editor: &Editor, out: &egui::FullOutput, screen: Rect, field: Rect, dock_top: bool,
        keyboard_h: f32, draft_h: f32, require_keyboard_paint: bool,
    ) {
        assert_eq!(out.pixels_per_point, 1.5);
        assert_eq!(editor.osk.avoid_rect, Some(field));
        assert_eq!(osk::dock_at_top(&editor.osk, screen), dock_top);
        assert!(editor.used_floating_placement().is_some());

        let (panel_y, draft_y) = if dock_top {
            (screen.top(), screen.top() + keyboard_h)
        } else {
            (screen.bottom() - keyboard_h, screen.bottom() - keyboard_h - draft_h)
        };
        let panel = Rect::from_min_size(pos2(screen.left(), panel_y), vec2(screen.width(), keyboard_h));
        let bar = Rect::from_min_size(pos2(screen.left(), draft_y), vec2(screen.width(), draft_h));
        assert!(!panel.intersect(bar).is_positive());
        assert!(!panel.intersect(field).is_positive() && !bar.intersect(field).is_positive());
        let colors = OskSkinColors::for_preset(editor.osk.theme_preset);
        let background_at = |target: Rect| out.shapes.iter().any(|shape| {
            let egui::Shape::Rect(r) = &shape.shape else { return false };
            r.fill == colors.shell_bg && r.rect.min.distance(target.min) < 0.01
                && r.rect.max.distance(target.max) < 0.01
        });
        assert!(background_at(bar), "draft does not meet the measured keyboard inset: {bar:?}");
        // Area may size itself invisibly on its first egui pass. No such
        // exception for its settled backdrop, or the draft on the first frame.
        if require_keyboard_paint {
            assert!(background_at(panel), "painted keyboard does not match its reported inset: {panel:?}");
        }
        assert!(out.shapes.iter().any(|shape| {
            let egui::Shape::Rect(r) = &shape.shape else { return false };
            r.fill == colors.key_idle && r.rect.width() > bar.width() / 2.0
                && r.rect.top() > bar.top() && r.rect.bottom() < bar.bottom()
                && !r.rect.intersect(field).is_positive()
        }), "the visible draft field escaped its non-overlapping bar");
    }

    #[test]
    fn w07_g11_cold_steam_frame_keeps_draft_clear_on_both_docks_with_or_without_preedit() {
        use crate::bigpicture::{osk_prefs::OskPositionMode, steam_skin_switch::ActiveSkin};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for multiline in [false, true] {
            for dock_top in [false, true] {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                    d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        // Opposite fallback: the position is correct only if
                        // G11 counts the available space with *Steam* geometry.
                        position: if dock_top { OskPositionMode::DockBottom } else { OskPositionMode::DockTop },
                        scale_pct: 100, opacity_pct: 100, key_hover_haptics: false,
                        ..Default::default()
                    });
                });
                let (field_y, h) = (if dock_top { 440.0 } else { 256.0 }, 24.0);
                let field = Rect::from_min_size(pos2(240.0, field_y), vec2(380.0, h));
                let request = SteamworksTextInputRequest {
                    app_id: 42, token: "fixture".into(), pid: 123, request_id: 91,
                    floating: true, password: false, multiline, description: String::new(),
                    char_max: 0, existing_text: String::new(),
                    rect: Some((360, (field_y * 1.5) as i32, 570, 36)),
                };
                let key = request.key();
                let mut editor = Editor::for_steamworks(request);
                assert!(editor.set_floating_placement(&key, Some(FloatingPlacement {
                    output_size_px: [1920, 1080], window_origin_px: [0, 0],
                    window_size_px: [1920, 1080], max_game_pixel_scale: 1,
                })));
                editor.change(Status::Active);
                let draft = if multiline { "First line\nSecond line" } else { "Draft text" };
                editor.draft = draft.to_owned();
                editor.osk.instant_menus = true;
                editor.osk.nav_sounds = false;
                let draft_h = if multiline { 168.0 } else { 92.0 };
                let active_draft_h = if multiline { 153.0 } else { 92.0 };

                let cold = w07_g11_draw(&ctx, &mut editor, screen, 1.0, vec![]);
                assert_eq!(editor.osk.demo_composition().map(|(s, _)| s), Some(""));
                w07_g11_draft_and_panel(&editor, &cold, screen, field, dock_top, 239.0, draft_h, false);
                let empty = w07_g11_draw(&ctx, &mut editor, screen, 1.2, vec![]);
                w07_g11_draft_and_panel(&editor, &empty, screen, field, dock_top, 239.0, draft_h, true);

                editor.osk.focus.current = Some(Id::unique(("bp-osk-k", 3usize, 6usize))); // n
                let _ = w07_g11_draw(&ctx, &mut editor, screen, 1.4, vec![Press::A]);
                assert_eq!(editor.osk.demo_composition().map(|(s, _)| s), Some("n"));
                let active = w07_g11_draw(&ctx, &mut editor, screen, 1.6, vec![]);
                w07_g11_draft_and_panel(&editor, &active, screen, field, dock_top, 283.0, active_draft_h, true);
                let _ = w07_g11_draw(&ctx, &mut editor, screen, 1.8, vec![Press::X]);
                assert_eq!(editor.osk.demo_composition().map(|(s, _)| s), Some(""));
                let empty_again = w07_g11_draw(&ctx, &mut editor, screen, 2.0, vec![]);
                w07_g11_draft_and_panel(&editor, &empty_again, screen, field, dock_top, 239.0, draft_h, true);
                assert_eq!(editor.draft, draft);
                assert!(editor.matches_steamworks_request(&key) && !editor.closed);
                assert!(editor.take_submission().is_none());
            }
        }
    }

    #[test]
    fn w07_g11_live_skin_switch_changes_inset_without_using_previous_frames_skin() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let field = Rect::from_min_size(pos2(120.0, 640.0), vec2(240.0, 24.0));
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty],
            scale_pct: 100, opacity_pct: 100, key_hover_haptics: false, ..Default::default()
        }));
        let request = SteamworksTextInputRequest {
            app_id: 42, token: "fixture".into(), pid: 123, request_id: 92,
            floating: true, password: false, multiline: false, description: String::new(),
            char_max: 0, existing_text: String::new(), rect: Some((180, 960, 360, 36)),
        };
        let key = request.key();
        let mut editor = Editor::for_steamworks(request);
        assert!(editor.set_floating_placement(&key, Some(FloatingPlacement {
            output_size_px: [1920, 1080], window_origin_px: [0, 0], window_size_px: [1920, 1080], max_game_pixel_scale: 1,
        })));
        editor.change(Status::Active);
        editor.osk.instant_menus = true;
        editor.osk.nav_sounds = false;

        let key_id = Id::unique("aurora_active_skin");
        ctx.data_mut(|d| d.insert_temp(key_id, ActiveSkin::AuroraDefault));
        let _ = w07_g11_draw(&ctx, &mut editor, screen, 1.0, vec![]);
        let old = osk::overlay_height(screen, 1.0, &editor.osk);
        assert!(old > 239.0);
        assert_eq!(osk::overlay_height_for_ctx(&ctx, screen, 1.0, &editor.osk), old);
        ctx.data_mut(|d| d.insert_temp(key_id, ActiveSkin::SteamGameMode));
        let steam = w07_g11_draw(&ctx, &mut editor, screen, 1.2, vec![]);
        w07_g11_draft_and_panel(&editor, &steam, screen, field, true, 239.0, 92.0, true);
        ctx.data_mut(|d| d.insert_temp(key_id, ActiveSkin::AuroraDefault));
        let restored = w07_g11_draw(&ctx, &mut editor, screen, 1.4, vec![]);
        assert_eq!(osk::overlay_height_for_ctx(&ctx, screen, 1.0, &editor.osk), old);
        assert_eq!(editor.osk.avoid_rect, Some(field));
        let bg = Theme::default().bg;
        assert!(restored.shapes.iter().any(|shape| {
            let egui::Shape::Rect(r) = &shape.shape else { return false };
            r.fill == bg && (r.rect.top() - old).abs() < 0.01
                && (r.rect.height() - 92.0).abs() < 0.01
                && !r.rect.intersect(field).is_positive()
        }));
        assert!(editor.matches_steamworks_request(&key));
    }

    #[test]
    fn w2c_floating_uses_entered_external_output_and_limits_dpi_uncertainty_to_window() {
        let screen = Rect::from_min_size(pos2(5.0, 10.0), vec2(960.0, 540.0));
        let placement = FloatingPlacement {
            output_size_px: [1920, 1080], window_origin_px: [160, 90],
            window_size_px: [1600, 900], max_game_pixel_scale: 2,
        };
        let field = floating_field(placement, (100, 800, 200, 80), screen, 2.0).unwrap();
        // Lower bound is 2x client pixels; upper bound is a 1x X11 game.
        assert_eq!(field, Rect::from_min_max(pos2(110.0, 255.0), pos2(235.0, 495.0)));
        assert!(floating_field(placement, (0, 2400, 1, 1), screen, 2.0).is_none());
        assert!(floating_field(placement, (0, 1, 2, 3), screen, 1.5).is_none());
        let clipped = FloatingPlacement { window_origin_px: [-80, -40], max_game_pixel_scale: 1, ..placement };
        assert_eq!(floating_field(clipped, (0, 0, 100, 80), screen, 2.0).unwrap(),
                   Rect::from_min_max(screen.min, pos2(15.0, 30.0)));
        assert!(floating_field(clipped, (0, 0, 10, 10), screen, 2.0).is_none());
    }

    #[test]
    fn w2c_standalone_layer_candidates_page_without_submission_and_cancel_returns_original_once() {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
            ..Default::default()
        }));
        let original = "saved-原稿";
        let req = SteamworksTextInputRequest {
            app_id: 25, token: "private-token".into(), pid: 67, request_id: 125,
            floating: false, password: false, multiline: false, description: "private-label".into(),
            char_max: 32, existing_text: original.into(), rect: None,
        };
        for secret in [original, "private-token", "private-label"] {
            assert!(!format!("{req:?}").contains(secret));
        }
        let key = req.key();
        let mut editor = Editor::for_steamworks(req);
        editor.osk.instant_menus = true;
        editor.osk.nav_sounds = false;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let _ = w07_g11_draw(&ctx, &mut editor, screen, 1.0, vec![]);
        for (i, (row, col)) in [(2usize, 2usize), (2, 6), (1, 8)].into_iter().enumerate() {
            editor.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col))); // s, h, i
            let _ = w07_g11_draw(&ctx, &mut editor, screen, 1.4 + 0.2 * i as f64, vec![Press::A]);
        }
        assert_eq!(editor.osk.demo_composition(), Some(("shi", 1)));
        assert!(editor.qa_visible() && editor.qa_public_keys());
        assert_eq!(editor.qa_language(), "ZhCnPinyin");
        assert_eq!(editor.qa_preedit_len(), 3);
        let _ = w07_g11_draw(&ctx, &mut editor, screen, 2.0, vec![Press::Rb]);
        assert_eq!(editor.osk.demo_composition(), Some(("shi", 2)));
        assert_eq!(editor.draft, original);
        let _ = w07_g11_draw(&ctx, &mut editor, screen, 2.2, vec![Press::Rt]);
        assert!(editor.draft.len() > original.len() && !editor.osk.composing());
        assert!(editor.take_submission().is_none());
        // Cancel after a committed candidate and a fresh, uncommitted preedit.
        editor.osk.focus.current = Some(Id::unique(("bp-osk-k", 3usize, 6usize)));
        let _ = w07_g11_draw(&ctx, &mut editor, screen, 2.4, vec![Press::A]);
        assert!(editor.osk.composing());
        let reply = editor.cancel_steamworks_reply().unwrap();
        assert!(reply.key == key && !reply.submitted && !reply.floating);
        assert_eq!(reply.text, original);
        assert!(!format!("{reply:?}").contains(original));
        assert!(editor.draft.is_empty() && !editor.osk.composing());
        assert!(editor.take_submission().is_none() && editor.cancel_steamworks_reply().is_none());
    }

    #[test]
    fn w36b_recovery_is_review_only_edit_or_cancel() {
        use osk::OverlayAction::{Backspace, Escape, Hide, Submit};
        for cancel in [Escape, Hide] {
            let mut e = Editor::with_recovered_draft("A\u{754c}".into());
            assert_eq!(e.osk.caret, 2);
            e.change(Status::Active);
            assert!(e.delivery_rejected && e.take_submission().is_none());
            e.apply_actions(&[Backspace]);
            assert_eq!(e.draft, "A");
            assert!(!e.delivery_rejected);
            e.apply_actions(&[cancel]);
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
        let mut e = Editor::with_recovered_draft("reviewed".into());
        e.change(Status::Active);
        e.apply_actions(&[Submit]);
        let s = e.take_submission().unwrap();
        assert!(!s.is_password && !format!("{s:?}").contains("reviewed"));
        assert_eq!(s.wayland_commit.as_deref(), Some("reviewed"));
        assert!(e.take_submission().is_none());
        let mut e = Editor::with_recovered_draft("private".into());
        e.change(Status::Protected);
        assert!(e.draft.is_empty() && e.take_submission().is_none());
    }

    #[test]
    fn w36b_b_discards_recovered_text_and_secret_submission_is_redacted() {
        let mut e = Editor::with_recovered_draft("changed".into());
        e.change(Status::Active);
        e.apply_actions(&[osk::OverlayAction::Backspace]);
        let _ = w07_g11_draw(&egui::Context::default(), &mut e,
            Rect::from_min_size(pos2(0., 0.), vec2(1280., 720.)), 1., vec![Press::B, Press::Rt]);
        assert!(e.closed && e.draft.is_empty() && e.take_submission().is_none());
        let mut e = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 1, token: "fake".into(), pid: 1, request_id: 42, floating: false,
            password: true, multiline: false, description: String::new(), char_max: 32,
            existing_text: "sensitive placeholder".into(), rect: None,
        });
        e.apply_actions(&[osk::OverlayAction::Submit]);
        let s = e.take_submission().unwrap();
        assert!(s.is_password && s.wayland_commit.is_none() && s.virtual_keyboard_commit.is_none());
        assert!(!format!("{s:?}").contains("sensitive placeholder"));
    }

    #[test]
    fn w36a_refused_native_payload_keeps_local_draft_and_cancel_never_inserts() {
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "first\nsecond".into();
        assert!(e.apply_actions(&[osk::OverlayAction::Submit]));
        assert!(e.delivery_rejected && !e.closed && e.take_submission().is_none());
        assert_eq!(e.draft, "first\nsecond");
        assert!(e.apply_actions(&[osk::OverlayAction::Escape]));
        assert!(e.draft.is_empty() && e.take_submission().is_none());
    }

    #[test]
    fn w36a_outer_fractional_field_pixel_is_reserved_at_150_percent() {
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1280., 720.));
        let p = FloatingPlacement { output_size_px: [1920, 1080], window_origin_px: [0, 0],
            window_size_px: [900, 600], max_game_pixel_scale: 2 };
        let r = floating_field(p, (33, 15, 7, 3), screen, 1.5).unwrap();
        assert_eq!(r.min, pos2(16.0 / 1.5, 7.0 / 1.5));
        assert_eq!(r.max, pos2(40.0 / 1.5, 18.0 / 1.5));
    }

    #[test]
    fn w28b_partial_field_clips_to_game_client_at_150_percent() {
        let screen = Rect::from_min_size(pos2(10.0, 20.0), vec2(1280.0, 720.0));
        let p = FloatingPlacement { output_size_px: [1920, 1080], window_origin_px: [150, 90],
            window_size_px: [900, 600], max_game_pixel_scale: 2 };
        let expected = |l: f32, t: f32, r: f32, b: f32| Rect::from_min_max(
            screen.min + vec2(l, t) / 1.5, screen.min + vec2(r, b) / 1.5);
        assert_eq!(floating_field(p, (-24, -12, 72, 42), screen, 1.5),
            Some(expected(150.0, 90.0, 198.0, 120.0)));
        assert_eq!(floating_field(p, (870, 570, 120, 120), screen, 1.5),
            Some(expected(585.0, 375.0, 1050.0, 690.0)));
        for field in [(-100, 0, 100, 1), (1800, 0, 1, 1), (0, 1200, 1, 1),
                      (i32::MAX, i32::MAX, i32::MAX, i32::MAX)] {
            assert_eq!(floating_field(p, field, screen, 1.5), None);
        }
    }

    // These are the production editor frames with a private egui context.
    // The fixture never constructs the layer host or sends the returned payload.
    #[test]
    fn g11_name_and_chat_confirm_english_or_pinyin_once() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use client::ipc::protocol::GameEvent;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (skin, floating, cancel) in ActiveSkin::ALL.into_iter().flat_map(|skin| {
            [false, true].into_iter().flat_map(move |floating| [false, true].map(|cancel| (skin, floating, cancel)))
        }) {
            // Empty existing_text belongs to a trusted game-supplied text
            // request. It is not an observed save slot or a naming hook.
            for (language, original) in [OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin]
                .into_iter().flat_map(|language| ["", "Player-"].map(|original| (language, original)))
            {
                let ctx = egui::Context::default();
                ctx.data_mut(|data| {
                    data.insert_temp(Id::unique("aurora_active_skin"), skin);
                    data.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        enabled_languages: vec![language],
                        theme: OskThemePreset::SteamDeckDefault,
                        key_hover_haptics: false,
                        ..Default::default()
                    });
                });
                let req = SteamworksTextInputRequest {
                    app_id: 25, token: "g11-synthetic-launch".into(), pid: 67,
                    request_id: 614, floating, password: false, multiline: false,
                    description: "Synthetic game field".into(), char_max: 32,
                    existing_text: original.into(), rect: None,
                };
                let key = req.key();
                let mut editor = Editor::for_steamworks(req);
                editor.osk.instant_menus = true;
                editor.osk.nav_sounds = false;
                if floating {
                    editor.change(Status::Active); // target activation supplied by the fixture
                }
                w07_g11_draw(&ctx, &mut editor, screen, 1.0, vec![]);
                assert!(editor.matches_steamworks_request(&key));
                assert_eq!(editor.label(), Some("text-ready"));
                let prefix = if floating { "" } else { original };
                assert_eq!(editor.draft, prefix);
                let keys: &[(usize, usize)] = if language == OskInputLanguage::ZhCnPinyin {
                    &[(2, 2), (2, 6), (1, 8)] // s, h, i
                } else {
                    &[(2, 6)] // h
                };
                for (i, &(row, col)) in keys.iter().enumerate() {
                    editor.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                    w07_g11_draw(&ctx, &mut editor, screen, 1.2 + i as f64 * 0.2, vec![Press::A]);
                }
                if language == OskInputLanguage::ZhCnPinyin {
                    assert_eq!(editor.osk.demo_composition(), Some(("shi", 1)));
                    assert_eq!(editor.draft, prefix);
                    w07_g11_draw(&ctx, &mut editor, screen, 2.0, vec![Press::Rt]);
                    let suffix = editor.draft.strip_prefix(prefix).unwrap();
                    assert!(!suffix.is_empty());
                    assert!(suffix.chars().all(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch)));
                } else {
                    assert_eq!(editor.draft, format!("{prefix}h"));
                }
                // Editing/candidate selection is not a confirmation.
                assert!(!editor.closed && !editor.osk.composing());
                assert!(editor.take_submission().is_none());
                let expected = editor.draft.clone();
                // Exercise the actual Editor on each skin. Back wins over RT
                // even after a complete word has been put in the private draft.
                let presses = if cancel { vec![Press::Rt, Press::B] } else { vec![Press::Rt] };
                w07_g11_draw(&ctx, &mut editor, screen, 2.4, presses);
                let result = editor.take_submission().expect("one terminal request");
                assert!(result.virtual_keyboard_commit.is_none(), "no fallback is used");
                assert_eq!(result.wayland_commit.as_deref(), (floating && !cancel).then_some(expected.as_str()));
                let reply = result.steamworks_reply.unwrap();
                assert_eq!(reply.key, key);
                assert_eq!((reply.floating, reply.submitted), (floating, !floating && !cancel));
                assert_eq!(reply.text, if floating { "" } else if cancel { original } else { expected.as_str() });
                let event = client::ingame::TextInputResult {
                    app_id: reply.key.app_id, floating, submitted: reply.submitted, text: reply.text,
                }.into_ipc_event(reply.key.request_id);
                match (floating, event) {
                    (true, GameEvent::FloatingGamepadTextInputDismissed { request_id }) => {
                        assert_eq!(request_id, key.request_id);
                    }
                    (false, GameEvent::GamepadTextInputDismissed { request_id, app_id, submitted, text }) => {
                        assert_eq!((request_id, app_id), (key.request_id, key.app_id));
                        assert_eq!(submitted, !cancel);
                        assert_eq!(text, if cancel { "" } else { expected.as_str() });
                    }
                    _ => panic!("incorrect terminal IPC event"),
                }
                assert!(editor.draft.is_empty() && editor.label().is_none());
                w07_g11_draw(&ctx, &mut editor, screen, 2.8, vec![Press::Rt, Press::B]);
                assert!(editor.take_submission().is_none() && editor.cancel_steamworks_reply().is_none());
            }
        }
    }

    #[test]
    fn g11_empty_modal_callback_distinguishes_back_from_explicit_empty_submit() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use client::ipc::protocol::GameEvent;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for skin in ActiveSkin::ALL {
            for (paint_first, cancel) in [(false, true), (true, true), (true, false)] {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), skin);
                    d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                        theme: OskThemePreset::SteamDeckDefault,
                        key_hover_haptics: false,
                        ..Default::default()
                    });
                });
                // An explicit synthetic Steamworks naming request, not
                // a detected empty game save. There is no game/IPC host.
                let req = SteamworksTextInputRequest {
                    app_id: 25, token: "g11-fixture-only".into(), pid: 67, request_id: 905,
                    floating: false, password: false, multiline: false,
                    description: "Name".into(), char_max: 32, existing_text: String::new(), rect: None,
                };
                let key = req.key();
                let mut ed = Editor::for_steamworks(req);
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                assert!(ed.draft.is_empty() && ed.matches_steamworks_request(&key));
                assert!(ed.take_submission().is_none());
                if paint_first {
                    w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
                    w07_g11_draw(&ctx, &mut ed, screen, 1.2, vec![]);
                    assert_eq!(ed.label(), Some("text-ready"));
                    assert!(ed.take_submission().is_none());
                }
                let keys = if cancel { vec![Press::Rt, Press::B] } else { vec![Press::Rt] };
                w07_g11_draw(&ctx, &mut ed, screen, 1.4, keys);
                let sub = ed.take_submission().expect("one exact modal reply");
                assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
                let reply = sub.steamworks_reply.unwrap();
                assert_eq!(reply.key, key);
                assert!(!reply.floating && reply.text.is_empty());
                // Cancel is a rejected transaction, not a submitted empty name.
                assert_eq!(reply.submitted, !cancel);
                let event = client::ingame::TextInputResult {
                    app_id: reply.key.app_id, floating: false, submitted: reply.submitted, text: reply.text,
                }.into_ipc_event(reply.key.request_id);
                let GameEvent::GamepadTextInputDismissed { request_id, app_id, submitted, text } = event else {
                    panic!("wrong modal completion event");
                };
                assert_eq!((request_id, app_id), (key.request_id, key.app_id));
                assert_eq!(submitted, !cancel);
                assert!(text.is_empty());
                w07_g11_draw(&ctx, &mut ed, screen, 1.6, vec![Press::Rt, Press::B]);
                assert!(ed.take_submission().is_none() && ed.cancel_steamworks_reply().is_none());
            }
        }
    }

    #[test]
    fn w28b_steamworks_b_during_preedit_retracts_modal_and_floating_once() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (skin, floating) in ActiveSkin::ALL.into_iter().flat_map(|skin| [false, true].map(|floating| (skin, floating))) {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"), skin);
                d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                    enabled_languages: vec![OskInputLanguage::ZhCnPinyin],
                    theme: OskThemePreset::SteamDeckDefault,
                    key_hover_haptics: false,
                    ..Default::default()
                });
            });
            let original = "original-\u{539f}\u{6587}";
            let req = SteamworksTextInputRequest { app_id: 25, token: "fixture".into(), pid: 67,
                request_id: 128, floating, password: false, multiline: false, description: String::new(),
                char_max: 64, existing_text: original.into(), rect: None };
            let key = req.key();
            let mut e = Editor::for_steamworks(req);
            e.osk.instant_menus = true;
            e.osk.nav_sounds = false;
            e.change(Status::Active);
            w07_g11_draw(&ctx, &mut e, screen, 1.0, vec![]);
            for (i, (row, col)) in [(2usize, 2usize), (2, 6), (1, 8)].into_iter().enumerate() {
                e.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                w07_g11_draw(&ctx, &mut e, screen, 1.2 + i as f64 * 0.2, vec![Press::A]);
            }
            assert_eq!(e.osk.demo_composition(), Some(("shi", 1)));
            w07_g11_draw(&ctx, &mut e, screen, 2.0, vec![Press::Rt]);
            let word = e.draft.strip_prefix(if floating { "" } else { original }).unwrap();
            assert!(!e.osk.composing() && !word.is_empty());
            assert!(word.chars().all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
            assert!(e.take_submission().is_none());
            e.osk.focus.current = Some(Id::unique(("bp-osk-k", 3usize, 6usize)));
            w07_g11_draw(&ctx, &mut e, screen, 2.2, vec![Press::A]);
            assert!(e.osk.composing());
            w07_g11_draw(&ctx, &mut e, screen, 2.4, vec![Press::Rt, Press::B]);
            assert!(e.closed && e.label().is_none() && !e.osk.composing());
            let s = e.take_submission().unwrap();
            assert!(s.wayland_commit.is_none() && s.virtual_keyboard_commit.is_none());
            let reply = s.steamworks_reply.unwrap();
            assert_eq!(reply.key, key);
            assert_eq!((reply.floating, reply.submitted), (floating, false));
            assert_eq!(reply.text, if floating { "" } else { original });
            assert!(e.take_submission().is_none());
        }
    }

    #[test]
    fn g11_floating_field_reactivation_preserves_extra_page_cancel() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        enum Origin { Callback, Hotkey, Recovered }
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (symbols_page, transient) in [true, false].into_iter().flat_map(|symbols_page| {
            [Status::Waiting, Status::Busy, Status::Protected].map(|status| (symbols_page, status))
        }) {
            for (hardware_back, origin) in [
                (false, Origin::Callback), (true, Origin::Callback),
                (false, Origin::Hotkey), (false, Origin::Recovered),
            ] {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                    d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                        theme: OskThemePreset::SteamDeckDefault,
                        key_hover_haptics: false,
                        ..Default::default()
                    });
                });
                let req = SteamworksTextInputRequest {
                    app_id: 25, token: "g11-fixture-only".into(), pid: 67,
                    request_id: 901, floating: true, password: false, multiline: false,
                    description: String::new(), char_max: 32,
                    existing_text: String::new(), rect: None,
                };
                let (mut ed, key) = match origin {
                    Origin::Callback => {
                        let key = req.key();
                        (Editor::for_steamworks(req), Some(key))
                    }
                    Origin::Hotkey => (Editor::for_game_layer(), None),
                    Origin::Recovered => (Editor::with_recovered_draft("reviewed".into()), None),
                };
                ed.change(Status::Active);
                let prefix = ed.draft.clone();
                assert!(ed.apply_actions(&[osk::OverlayAction::Char('x')]));
                assert_eq!(ed.draft, format!("{prefix}x"));
                ed.change(transient);
                assert!(ed.draft.is_empty());
                if let Some(key) = &key {
                    assert!(ed.matches_steamworks_request(key));
                }
                assert!(ed.take_submission().is_none());
                ed.change(Status::Active);
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
                ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 6usize)));
                w07_g11_draw(&ctx, &mut ed, screen, 1.2, vec![Press::A]);
                assert_eq!(ed.draft, "h");
                let emoji_entry = Id::unique("bp-osk-emoji-tab");
                assert!(ed.osk.focus.exists(emoji_entry));
                ed.osk.focus.current = Some(emoji_entry);
                w07_g11_draw(&ctx, &mut ed, screen, 1.4, vec![Press::A]);
                w07_g11_draw(&ctx, &mut ed, screen, 1.6, vec![]);
                if symbols_page {
                    let sym_tab = osk::steam_symbols_tab_id();
                    assert!(ed.osk.focus.exists(sym_tab));
                    ed.osk.focus.current = Some(sym_tab);
                    w07_g11_draw(&ctx, &mut ed, screen, 1.65, vec![Press::A]);
                    w07_g11_draw(&ctx, &mut ed, screen, 1.7, vec![]);
                }
                // ABC must only navigate, never submit or discard this draft.
                let abc = Id::unique("bp-osk-emoji-tab");
                assert!(ed.osk.focus.exists(abc));
                ed.osk.focus.current = Some(abc);
                w07_g11_draw(&ctx, &mut ed, screen, 1.8, vec![Press::A, Press::Rt]);
                assert_eq!(ed.draft, "h");
                assert!(ed.take_submission().is_none() && ed.label().is_some());
                w07_g11_draw(&ctx, &mut ed, screen, 2.0, vec![]);
                ed.osk.focus.current = Some(emoji_entry);
                w07_g11_draw(&ctx, &mut ed, screen, 2.2, vec![Press::A]);
                w07_g11_draw(&ctx, &mut ed, screen, 2.4, vec![]);
                if symbols_page {
                    let sym_tab = osk::steam_symbols_tab_id();
                    assert!(ed.osk.focus.exists(sym_tab));
                    ed.osk.focus.current = Some(sym_tab);
                    w07_g11_draw(&ctx, &mut ed, screen, 2.45, vec![Press::A]);
                    w07_g11_draw(&ctx, &mut ed, screen, 2.5, vec![]);
                }
                let cancel = Id::unique(("bp-osk-k", 4usize, 6usize));
                assert!(ed.osk.focus.exists(cancel));
                ed.osk.focus.current = Some(cancel);
                let presses = if hardware_back { vec![Press::Rt, Press::B] } else { vec![Press::Rt, Press::A] };
                w07_g11_draw(&ctx, &mut ed, screen, 2.6, presses);
                let result = ed.take_submission();
                if let Some(key) = key {
                    let res = result.expect("extra-page Cancel retires the callback");
                    assert!(res.wayland_commit.is_none() && res.virtual_keyboard_commit.is_none());
                    let reply = res.steamworks_reply.unwrap();
                    assert_eq!(reply.key, key);
                    assert!(reply.floating && !reply.submitted && reply.text.is_empty());
                } else {
                    assert!(result.is_none(), "manual Cancel cannot queue a Wayland or fallback commit");
                }
                assert!(ed.draft.is_empty() && ed.label().is_none());
                assert!(ed.take_submission().is_none() && ed.cancel_steamworks_reply().is_none());
            }
        }
    }

    #[test]
    fn g11_manual_and_recovered_game_layer_back_cancels_on_both_skins() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (skin, recovered, (opening, fallback)) in ActiveSkin::ALL.into_iter().flat_map(|skin| {
            [false, true].into_iter().flat_map(move |recovered| {
                [(true, false), (false, false), (false, true)].map(|stage| (skin, recovered, stage))
            })
        }) {
            for language in [OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin] {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), skin);
                    d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        enabled_languages: vec![language],
                        theme: OskThemePreset::SteamDeckDefault,
                        key_hover_haptics: false,
                        ..Default::default()
                    });
                });
                let mut ed = if recovered {
                    Editor::with_recovered_draft("reviewed".into())
                } else {
                    Editor::for_game_layer()
                };
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                if !opening {
                    // Inert local fallback state: no real compositor, host
                    // or virtual keyboard is constructed by this fixture.
                    if fallback {
                        assert!(ed.try_enable_fallback(FALLBACK_WAIT_SECS, true));
                    } else {
                        ed.change(Status::Active);
                    }
                    let prefix = ed.draft.clone();
                    w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 6usize)));
                    w07_g11_draw(&ctx, &mut ed, screen, 1.2, vec![Press::A]);
                    if language == OskInputLanguage::ZhCnPinyin {
                        assert!(ed.osk.composing() && ed.draft == prefix);
                    } else {
                        assert_eq!(ed.draft, format!("{prefix}h"));
                    }
                    assert!(ed.take_submission().is_none());
                }
                // The same controller batch cannot confirm a draft before
                // Back cancels it, including the very first waiting frame.
                w07_g11_draw(&ctx, &mut ed, screen, 1.4, vec![Press::Rt, Press::B]);
                assert!(ed.draft.is_empty() && ed.label().is_none());
                assert!(ed.take_submission().is_none() && ed.cancel_steamworks_reply().is_none());
                w07_g11_draw(&ctx, &mut ed, screen, 1.6, vec![Press::Rt]);
                assert!(ed.take_submission().is_none());
            }
        }
    }

    fn g11_touch(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }]
    }

    #[test]
    fn g11_game_layer_touch_cancel_beats_rt_until_release() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use OskInputLanguage::{EnUsQwerty, ZhCnPinyin};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (skin, language, extra_page) in [
            (ActiveSkin::AuroraDefault, EnUsQwerty, None),
            (ActiveSkin::AuroraDefault, ZhCnPinyin, None),
            (ActiveSkin::SteamGameMode, EnUsQwerty, None),
            (ActiveSkin::SteamGameMode, ZhCnPinyin, None),
            (ActiveSkin::SteamGameMode, EnUsQwerty, Some(true)),
            (ActiveSkin::SteamGameMode, EnUsQwerty, Some(false)),
        ] {
            for kind in [None, Some(false), Some(true)] {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), skin);
                    d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        enabled_languages: vec![language],
                        theme: OskThemePreset::SteamDeckDefault,
                        key_hover_haptics: false,
                        ..Default::default()
                    });
                });
                let original = "original-name";
                let (mut ed, key) = if let Some(floating) = kind {
                    let req = SteamworksTextInputRequest {
                        app_id: 25, token: "g11-fixture-only".into(), pid: 67,
                        request_id: 902, floating, password: false, multiline: false,
                        description: String::new(), char_max: 32, existing_text: original.into(), rect: None,
                    };
                    let key = req.key();
                    (Editor::for_steamworks(req), Some((key, floating)))
                } else {
                    (Editor::for_game_layer(), None)
                };
                ed.change(Status::Active);
                if kind != Some(false) {
                    assert!(ed.apply_actions(&[osk::OverlayAction::Char('x')]));
                    ed.change(Status::Waiting);
                    assert!(ed.draft.is_empty());
                    ed.change(Status::Active);
                    assert!(ed.apply_actions(&[osk::OverlayAction::Char('h')]));
                }
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
                w07_g11_draw(&ctx, &mut ed, screen, 1.2, vec![]);
                if language == ZhCnPinyin {
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 6usize)));
                    w07_g11_draw(&ctx, &mut ed, screen, 1.4, vec![Press::A]);
                    assert!(ed.osk.composing());
                }
                if let Some(symbols_page) = extra_page {
                    let emoji_entry = Id::unique("bp-osk-emoji-tab");
                    assert!(ed.osk.focus.exists(emoji_entry));
                    ed.osk.focus.current = Some(emoji_entry);
                    w07_g11_draw(&ctx, &mut ed, screen, 1.4, vec![Press::A]);
                    if symbols_page {
                        w07_g11_draw(&ctx, &mut ed, screen, 1.45, vec![]);
                        let sym_tab = osk::steam_symbols_tab_id();
                        assert!(ed.osk.focus.exists(sym_tab));
                        ed.osk.focus.current = Some(sym_tab);
                        w07_g11_draw(&ctx, &mut ed, screen, 1.5, vec![Press::A]);
                    }
                }
                w07_g11_draw(&ctx, &mut ed, screen, 1.6, vec![]);
                let cancel_id = Id::unique(("bp-osk-k", 4usize, 6usize));
                let cancel = ctx.read_response(cancel_id).expect("drawn Cancel cap").rect.center();
                let before = ed.draft.clone();
                assert!(!before.is_empty());
                g11_frame_with_events(&ctx, &mut ed, screen, 1.8, vec![Press::Rt], g11_touch(cancel, true));
                assert!(ctx.read_response(cancel_id).unwrap().is_pointer_button_down_on());
                assert_eq!(ed.draft, before);
                assert_eq!(ed.osk.composing(), language == ZhCnPinyin);
                assert!(!ed.closed && ed.take_submission().is_none());
                // RT during the held touch also must not submit or accept a candidate.
                w07_g11_draw(&ctx, &mut ed, screen, 2.0, vec![Press::Rt]);
                assert_eq!(ed.draft, before);
                assert!(!ed.closed && ed.take_submission().is_none());
                g11_frame_with_events(&ctx, &mut ed, screen, 2.2, vec![Press::Rt], g11_touch(cancel, false));
                let res = ed.take_submission();
                if let Some((key, floating)) = key {
                    let res = res.expect("one callback cancellation");
                    assert!(res.wayland_commit.is_none() && res.virtual_keyboard_commit.is_none());
                    let reply = res.steamworks_reply.unwrap();
                    assert_eq!(reply.key, key);
                    assert_eq!((reply.floating, reply.submitted), (floating, false));
                    assert_eq!(reply.text, if floating { "" } else { original });
                } else {
                    assert!(res.is_none(), "manual touch Cancel must not queue a commit");
                }
                assert!(ed.draft.is_empty() && ed.label().is_none(),
                    "touch Cancel did not close skin={skin:?} language={language:?} extra={extra_page:?} kind={kind:?}");
                w07_g11_draw(&ctx, &mut ed, screen, 2.4, vec![Press::Rt, Press::B]);
                assert!(ed.take_submission().is_none() && ed.cancel_steamworks_reply().is_none());
            }
        }
    }

    fn w36_floating_steam_context(
        scale_pct: u8,
        position: crate::bigpicture::osk_prefs::OskPositionMode,
    ) -> egui::Context {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                enabled_languages: vec![OskInputLanguage::ZhCnPinyin],
                theme: OskThemePreset::SteamDeckDefault,
                scale_pct, position, opacity_pct: 100, key_hover_haptics: false,
                ..Default::default()
            });
        });
        ctx
    }

    fn w36_begin_floating_preedit(ctx: &egui::Context, ed: &mut Editor, screen: Rect) {
        ed.osk.instant_menus = true;
        ed.osk.nav_sounds = false;
        w07_g11_draw(ctx, ed, screen, 1.0, vec![]);
        w07_g11_draw(ctx, ed, screen, 1.2, vec![]);
        ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 6usize)));
        w07_g11_draw(ctx, ed, screen, 1.4, vec![Press::A]);
        assert!(ed.osk.composing());
    }

    #[test]
    fn w36_first_floating_placement_fences_old_touch_and_preserves_same_owner_preedit() {
        use crate::bigpicture::osk_prefs::OskPositionMode;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        enum Retreat { FreshTouch, Controller, Lost }
        for retreat in [Retreat::FreshTouch, Retreat::Controller, Retreat::Lost] {
            let ctx = w36_floating_steam_context(100, OskPositionMode::DockBottom);
            let req = SteamworksTextInputRequest {
                app_id: 42, token: "w36-floating-fixture".into(), pid: 123, request_id: 70,
                floating: true, password: false, multiline: false, description: String::new(),
                char_max: 32, existing_text: String::new(), rect: Some((350, 900, 530, 40)),
            };
            let key = req.key();
            let mut ed = Editor::for_steamworks(req);
            assert!(ed.change(Status::Active));
            assert!(ed.apply_actions(&[osk::OverlayAction::Char('稿')]));
            w36_begin_floating_preedit(&ctx, &mut ed, screen);
            w07_g11_draw(&ctx, &mut ed, screen, 1.6, vec![]);
            let preedit = ed.osk.demo_composition().unwrap().0.to_owned();
            let cancel_id = Id::unique(("bp-osk-k", 4usize, 6usize));
            let old_cancel = ctx.read_response(cancel_id).unwrap().rect.center();
            assert!(old_cancel.y > screen.center().y);
            g11_frame_with_events(&ctx, &mut ed, screen, 1.8, vec![], g11_touch(old_cancel, true));
            assert!(ed.cancel_touch.is_some_and(|touch| touch.valid));

            let placement = FloatingPlacement {
                output_size_px: [1920, 1080], window_origin_px: [0, 0],
                window_size_px: [1920, 1080], max_game_pixel_scale: 1,
            };
            let wrong_key = TextRequestKey { request_id: 71, ..key.clone() };
            assert!(!ed.set_floating_placement(&wrong_key, Some(placement)));
            assert!(ed.cancel_touch.is_some_and(|touch| touch.valid));
            assert!(ed.set_floating_placement(&key, Some(placement)));
            assert!(ed.cancel_touch.is_some_and(|touch| !touch.valid));
            assert!(ed.used_floating_placement().is_none(), "not yet painted");

            let shown = g11_frame_with_events(&ctx, &mut ed, screen, 2.0, vec![Press::Rt], g11_touch(old_cancel, false));
            assert_eq!(shown.pixels_per_point, 1.5);
            let field = Rect::from_min_max(pos2(350.0 / 1.5, 900.0 / 1.5), pos2(880.0 / 1.5, 940.0 / 1.5));
            assert_eq!(ed.osk.avoid_rect, Some(field));
            assert_eq!(ed.used_floating_placement(), Some(placement));

            // Prove first-frame placement from the real clipped paint, not a
            // response by the old Cancel ID (egui hit-tests the previous pass).
            // A divider at half the screen is not the field or keyboard edge.
            let fill = OskSkinColors::for_preset(OskThemePreset::SteamDeckDefault).shell_bg;
            let shell_fills = || shown.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.fill == fill => Some(r.rect.intersect(shape.clip_rect)),
                _ => None,
            });
            let close = |a: f32, b: f32| (a - b).abs() < 0.05;
            let panel = shell_fills().find(|r| close(r.top(), screen.top()) && r.height() >= 5.0 * paint::MIN_HIT_TARGET_PX)
                .expect("the first verified placement paints the keyboard at the top");
            let bar = shell_fills().find(|r| close(r.top(), panel.bottom()) && close(r.width(), screen.width()) && r.height() >= 20.0)
                .expect("the actual draft band remains usable and adjacent");
            assert!(!panel.intersect(field).is_positive() && !bar.intersect(field).is_positive());
            assert!(!bar.intersect(panel).is_positive() && !panel.contains(old_cancel));

            assert_eq!(ed.draft, "稿");
            assert_eq!(ed.osk.demo_composition().unwrap().0, preedit);
            assert!(!ed.closed && ed.cancel_touch.is_none() && ed.take_submission().is_none());

            match retreat {
                Retreat::FreshTouch => {
                    // Let egui's hit pass see the relocated paint before
                    // pressing. No synthetic cancel action may bypass it.
                    w07_g11_draw(&ctx, &mut ed, screen, 2.2, vec![]);
                    assert_eq!(ed.osk.demo_composition().unwrap().0, preedit);
                    let cap = ctx.read_response(cancel_id).expect("new Cancel cap").rect;
                    assert!(panel.expand(0.05).contains_rect(cap) && !cap.contains(old_cancel));
                    assert!(cap.height() >= paint::MIN_HIT_TARGET_PX - 0.05);
                    let at = cap.center();
                    g11_frame_with_events(&ctx, &mut ed, screen, 2.4, vec![], g11_touch(at, true));
                    assert!(ed.cancel_touch.is_some_and(|touch| touch.valid && touch.cap.rect == cap));
                    assert!(!ed.closed && ed.take_submission().is_none());
                    g11_frame_with_events(&ctx, &mut ed, screen, 2.6, vec![Press::Rt], g11_touch(at, false));
                }
                Retreat::Controller => {
                    w07_g11_draw(&ctx, &mut ed, screen, 2.2, vec![Press::B, Press::Rt]);
                }
                Retreat::Lost => {
                    // The worker's actual Deactivate -> Lost transition
                    // retires the old spelling and stale local confirmation.
                    assert!(ed.change(Status::Lost));
                    w07_g11_draw(&ctx, &mut ed, screen, 2.2, vec![Press::A, Press::Rt]);
                }
            }
            assert!(!ed.osk.composing() && ed.draft.is_empty());
            let result = ed.take_submission().expect("one cancellation for the original request");
            assert!(result.wayland_commit.is_none() && result.virtual_keyboard_commit.is_none());
            let reply = result.steamworks_reply.unwrap();
            assert_eq!(reply.key, key);
            assert!(reply.floating && !reply.submitted && reply.text.is_empty());
            assert!(ed.take_submission().is_none());
        }
    }

    #[test]
    fn w36_enlarged_steam_dock_and_draft_fit_above_and_below_verified_game_field() {
        use crate::bigpicture::osk_prefs::OskPositionMode;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0 / 1.5, 720.0 / 1.5));
        for top in [false, true] {
            let preferred = if top { OskPositionMode::DockBottom } else { OskPositionMode::DockTop };
            let ctx = w36_floating_steam_context(125, preferred);
            let req = SteamworksTextInputRequest {
                app_id: 42, token: "w36-fit-fixture".into(), pid: 123, request_id: 72,
                floating: true, password: false, multiline: false, description: String::new(),
                char_max: 32, existing_text: String::new(),
                rect: Some((300, if top { 450 } else { 210 }, 680, 60)),
            };
            let key = req.key();
            let mut ed = Editor::for_steamworks(req);
            let placement = FloatingPlacement {
                output_size_px: [1280, 720], window_origin_px: [0, 0],
                window_size_px: [1280, 720], max_game_pixel_scale: 1,
            };
            assert!(ed.set_floating_placement(&key, Some(placement)));
            assert!(ed.change(Status::Active));
            w36_begin_floating_preedit(&ctx, &mut ed, screen);
            let shown = w07_g11_draw(&ctx, &mut ed, screen, 1.6, vec![]);
            let field = ed.osk.avoid_rect.unwrap();
            let clearance = if top { field.top() - screen.top() } else { screen.bottom() - field.bottom() };
            // Unfitted production renderer would cover the game field at
            // this supported scale; assert against actual draws below.
            assert!(osk::overlay_height_for_ctx(&ctx, screen, 1.0, &ed.osk) > clearance);
            assert_eq!(ed.prefs_cache.last_applied.as_ref().unwrap().scale_pct, 125);

            let fill = OskSkinColors::for_preset(ed.osk.theme_preset).shell_bg;
            let close = |a: f32, b: f32| (a - b).abs() < 0.05;
            let shell_fills = || shown.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
                _ => None,
            });
            let panel = shell_fills().find(|r| r.height() >= 5.0 * paint::MIN_HIT_TARGET_PX
                && if top { close(r.top(), screen.top()) } else { close(r.bottom(), screen.bottom()) })
                .expect("a settled keyboard shell on the opposite edge");
            assert!(!panel.intersect(field).is_positive());
            let bar = shell_fills().find(|r| close(r.width(), screen.width()) && r.height() >= 20.0
                && if top { close(r.top(), panel.bottom()) } else { close(r.bottom(), panel.top()) })
                .expect("readable, separately painted draft band adjacent to the real shell");
            assert!(!bar.intersect(panel).is_positive() && !bar.intersect(field).is_positive());
            let cancel = ctx.read_response(Id::unique(("bp-osk-k", 4usize, 6usize))).unwrap().rect;
            assert!(panel.expand(0.05).contains_rect(cancel) && !cancel.intersect(field).is_positive());
            assert!(cancel.height() >= paint::MIN_HIT_TARGET_PX - 0.05);
            assert!(ed.take_submission().is_none());
        }
    }

    #[test]
    fn w24_cancel_capture_requires_same_live_geometry_and_real_pointer_click() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let cap = GameCancelCap {
            rect: Rect::from_min_size(pos2(100.0, 100.0), vec2(70.0, 40.0)),
            screen, scale: 1.0, pixels_per_point: 1.5, steam_skin: true,
        };
        let mut touch = GameCancelTouch { cap, valid: true };
        let inside = Some(cap.rect.center());
        assert!(touch.clicked(Some(cap), inside, false, true, true));
        assert!(!touch.clicked(Some(cap), inside, true, true, true), "mixed press/release is stale");
        assert!(!touch.clicked(Some(cap), inside, false, false, true), "not a release");
        assert!(!touch.clicked(Some(cap), inside, false, true, false), "no actual pointer click");
        assert!(!touch.clicked(None, inside, false, true, true), "hidden or retired cap");
        assert!(!touch.clicked(Some(GameCancelCap { pixels_per_point: 2.0, ..cap }), inside, false, true, true));
        assert!(!touch.clicked(Some(GameCancelCap { steam_skin: false, ..cap }), inside, false, true, true));
        assert!(!touch.clicked(Some(GameCancelCap { rect: cap.rect.translate(vec2(0.0, 1.0)), ..cap }), inside, false, true, true));
        let outside = Some(pos2(2.0, 2.0));
        assert!(!touch.clicked(Some(cap), outside, false, true, true));
        touch.valid &= touch.still_on(Some(cap), outside);
        assert!(!touch.clicked(Some(cap), inside, false, true, true), "drag back never revives capture");
    }

    #[test]
    fn w52_game_cancel_pointer_loss_precedes_projected_release() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                theme: OskThemePreset::SteamDeckDefault,
                key_hover_haptics: false,
                ..Default::default()
            });
        });
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut ed = Editor::for_game_layer();
        ed.change(Status::Active);
        assert!(ed.apply_actions(&[osk::OverlayAction::Char('界')]));
        ed.osk.instant_menus = true;
        ed.osk.nav_sounds = false;
        w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
        w07_g11_draw(&ctx, &mut ed, screen, 1.2, vec![]);
        let cancel = ctx.read_response(Id::unique(("bp-osk-k", 4usize, 6usize))).unwrap().rect.center();
        g11_frame_with_events(&ctx, &mut ed, screen, 1.4, vec![], g11_touch(cancel, true));
        assert!(ed.cancel_touch.is_some());

        let mut abort = vec![egui::Event::PointerGone];
        abort.extend(g11_touch(cancel, false));
        assert!(game_cancel_touch_interrupted(&abort));
        g11_frame_with_events(&ctx, &mut ed, screen, 1.6, vec![Press::Rt], abort);
        assert!(ed.cancel_touch.is_none());
        assert!(!ed.closed && ed.take_submission().is_none());
        assert_eq!(ed.draft, "界");

        // A real release before normal pointer disappearance may still cancel.
        g11_frame_with_events(&ctx, &mut ed, screen, 1.8, vec![], g11_touch(cancel, true));
        let mut release = g11_touch(cancel, false);
        release.push(egui::Event::PointerGone);
        assert!(!game_cancel_touch_interrupted(&release));
        g11_frame_with_events(&ctx, &mut ed, screen, 2.0, vec![Press::Rt], release);
        assert!(ed.closed && ed.take_submission().is_none());
    }

    #[test]
    fn g11_reactivated_field_rejects_old_cancel_touch_release() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (skin, floating, re_press) in ActiveSkin::ALL.into_iter().flat_map(|skin| {
            [false, true].into_iter().flat_map(move |floating| [false, true].map(|re_press| (skin, floating, re_press)))
        }) {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"), skin);
                d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                    enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                    theme: OskThemePreset::SteamDeckDefault,
                    key_hover_haptics: false,
                    ..Default::default()
                });
            });
            let (mut ed, key) = if floating {
                let req = SteamworksTextInputRequest {
                    app_id: 25, token: "g11-fixture-only".into(), pid: 67, request_id: 903,
                    floating: true, password: false, multiline: false,
                    description: String::new(), char_max: 32, existing_text: String::new(), rect: None,
                };
                let key = req.key();
                (Editor::for_steamworks(req), Some(key))
            } else {
                (Editor::for_game_layer(), None)
            };
            ed.change(Status::Active);
            assert!(ed.apply_actions(&[osk::OverlayAction::Char('x')]));
            ed.osk.instant_menus = true;
            ed.osk.nav_sounds = false;
            w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
            w07_g11_draw(&ctx, &mut ed, screen, 1.2, vec![]);
            let id = Id::unique(("bp-osk-k", 4usize, 6usize));
            let cancel = ctx.read_response(id).unwrap().rect.center();
            g11_frame_with_events(&ctx, &mut ed, screen, 1.4, vec![], g11_touch(cancel, true));
            assert!(ctx.read_response(id).unwrap().is_pointer_button_down_on());
            ed.change(Status::Waiting);
            assert!(ed.draft.is_empty());
            ed.change(Status::Active);
            // Put a nonempty synthetic draft at risk, so an escaped RT
            // would actually generate a commit. No target is ever contacted.
            assert!(ed.apply_actions(&[osk::OverlayAction::Char('n')]));
            ed.osk.instant_menus = true;
            ed.osk.nav_sounds = false;
            w07_g11_draw(&ctx, &mut ed, screen, 1.6, vec![Press::Rt]);
            assert_eq!(ed.draft, "n");
            assert!(ed.take_submission().is_none());
            let outside = pos2(2.0, 2.0);
            let mut events = g11_touch(cancel, false);
            if re_press {
                events.extend(g11_touch(outside, true));
            }
            let (_, mixed) = g11_frame_observe_pointer(&ctx, &mut ed, screen, 1.8, vec![Press::Rt], events);
            if re_press {
                assert!(mixed);
            }
            assert_eq!(ed.draft, "n");
            assert_eq!(ed.label(), Some("text-ready"));
            if let Some(key) = &key {
                assert!(ed.matches_steamworks_request(key));
            }
            assert!(ed.take_submission().is_none());
            if re_press {
                // The ambiguous fresh press remained retired, including
                // its later release. Only the explicit Back below closes.
                g11_frame_with_events(&ctx, &mut ed, screen, 2.0, vec![Press::Rt], g11_touch(outside, false));
                assert_eq!(ed.draft, "n");
                assert_eq!(ed.label(), Some("text-ready"));
                assert!(ed.take_submission().is_none());
            }
            w07_g11_draw(&ctx, &mut ed, screen, 2.2, vec![Press::B, Press::Rt]);
            let result = ed.take_submission();
            if let Some(key) = key {
                let res = result.expect("one explicit Back after reactivation");
                assert!(res.wayland_commit.is_none() && res.virtual_keyboard_commit.is_none());
                let reply = res.steamworks_reply.unwrap();
                assert_eq!(reply.key, key);
                assert!(reply.floating && !reply.submitted && reply.text.is_empty());
            } else {
                assert!(result.is_none());
            }
            assert!(ed.label().is_none() && ed.take_submission().is_none());
        }
    }

    #[test]
    fn g11_game_layer_cancel_drag_release_blocks_only_competing_submit() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for skin in ActiveSkin::ALL {
            for (kind, re_press) in [None, Some(false), Some(true)].into_iter().flat_map(|kind| [false, true].map(|again| (kind, again))) {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), skin);
                    d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                        theme: OskThemePreset::SteamDeckDefault,
                        key_hover_haptics: false,
                        ..Default::default()
                    });
                });
                let (mut ed, key) = if let Some(floating) = kind {
                    let req = SteamworksTextInputRequest {
                        app_id: 25, token: "g11-fixture-only".into(), pid: 67,
                        request_id: 904, floating, password: false, multiline: false,
                        description: String::new(), char_max: 32, existing_text: "name".into(), rect: None,
                    };
                    let key = req.key();
                    (Editor::for_steamworks(req), Some((key, floating)))
                } else {
                    (Editor::for_game_layer(), None)
                };
                ed.change(Status::Active);
                assert!(ed.apply_actions(&[osk::OverlayAction::Char('h')]));
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
                w07_g11_draw(&ctx, &mut ed, screen, 1.2, vec![]);
                let id = Id::unique(("bp-osk-k", 4usize, 6usize));
                let rect = ctx.read_response(id).unwrap().rect;
                let cancel = rect.center();
                let outside = pos2(2.0, 2.0);
                assert!(!rect.contains(outside));
                let draft = ed.draft.clone();
                g11_frame_with_events(&ctx, &mut ed, screen, 1.4, vec![Press::Rt], g11_touch(cancel, true));
                assert!(ctx.read_response(id).unwrap().is_pointer_button_down_on());
                assert!(!ed.closed && ed.take_submission().is_none());
                g11_frame_with_events(&ctx, &mut ed, screen, 1.6, vec![Press::Rt], vec![egui::Event::PointerMoved(outside)]);
                assert!(!ed.closed && ed.take_submission().is_none());
                assert_eq!(ed.draft, draft);
                let mut events = g11_touch(outside, false);
                if re_press {
                    events.extend(g11_touch(outside, true));
                }
                let (_, mixed) = g11_frame_observe_pointer(&ctx, &mut ed, screen, 1.8, vec![Press::Rt], events);
                if re_press {
                    assert!(mixed);
                }
                assert!(!ed.closed && ed.take_submission().is_none());
                assert_eq!(ed.draft, draft);
                // The drag exited the cap; there was no Cancel click.
                // A new turn of RT can still make an explicit confirmation.
                if re_press {
                    g11_frame_with_events(&ctx, &mut ed, screen, 2.0, vec![], g11_touch(outside, false));
                } else {
                    w07_g11_draw(&ctx, &mut ed, screen, 2.0, vec![]);
                }
                assert!(!ed.closed && ed.take_submission().is_none());
                assert_eq!(ed.draft, draft);
                w07_g11_draw(&ctx, &mut ed, screen, 2.2, vec![Press::Rt]);
                let res = ed.take_submission().expect("fresh RT can confirm the unchanged draft");
                assert!(res.virtual_keyboard_commit.is_none());
                assert_eq!(res.wayland_commit.as_deref(), (kind != Some(false)).then_some(draft.as_str()));
                if let Some((key, floating)) = key {
                    let reply = res.steamworks_reply.unwrap();
                    assert_eq!(reply.key, key);
                    assert_eq!((reply.floating, reply.submitted), (floating, !floating));
                    assert_eq!(reply.text, if floating { "" } else { draft.as_str() });
                } else {
                    assert!(res.steamworks_reply.is_none());
                }
                assert!(ed.take_submission().is_none());
            }
        }
    }

    fn w47_native_active_pinyin() -> (egui::Context, Editor, Rect) {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use OskInputLanguage::{EnUsQwerty, ZhCnPinyin};
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                enabled_languages: vec![ZhCnPinyin, EnUsQwerty],
                ..Default::default()
            });
        });
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut editor = Editor::for_game_layer();
        assert!(editor.change(Status::Active));
        editor.draft = "seed".into();
        editor.osk.caret = 4;
        editor.osk.instant_menus = true;
        editor.osk.nav_sounds = false;
        w07_g11_draw(&ctx, &mut editor, screen, 1.0, vec![]);
        editor.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 3usize)));
        w07_g11_draw(&ctx, &mut editor, screen, 1.2, vec![Press::A]);
        assert!(editor.osk.demo_composition().is_some_and(|(spelling, _)| spelling == "d"));
        (ctx, editor, screen)
    }

    fn w47_enter(pressed: bool) -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w47_native_language_refresh_retires_rt_enter_and_same_frame_replay() {
        for (old_pad, old_raw) in [
            (vec![Press::Rt], vec![]),
            (vec![], vec![w47_enter(true)]),
            (vec![Press::Rt], vec![egui::Event::Text("stale".into()), w47_enter(true)]),
        ] {
            let (ctx, mut editor, screen) = w47_native_active_pinyin();
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                ..Default::default()
            }));
            let mut input = egui::RawInput {
                screen_rect: Some(screen), time: Some(1.4), focused: true,
                events: old_raw, ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
            ctx.run_unrendered(input, |ui| {
                let mut old_pad = old_pad.clone();
                editor.frame(ui, screen, 1.0, &Theme::default(), 1.4, &mut old_pad);
                assert!(old_pad.is_empty());
                assert_eq!(editor.draft, "seed");
                assert!(!editor.closed);

                // Simulate a second pass seeing events from this same RawInput
                // after last_applied already contains the new preferences.
                ui.ctx().input_mut(|i| i.events.extend([
                    egui::Event::Ime(egui::ImeEvent::Commit("late".into())),
                    w47_enter(false), w47_enter(true),
                ]));
                let mut replay = vec![Press::Rt];
                editor.frame(ui, screen, 1.0, &Theme::default(), 1.4, &mut replay);
                assert!(replay.is_empty());
                assert_eq!(editor.draft, "seed");
                assert!(!editor.closed && editor.take_submission().is_none());
            });
            assert_eq!(editor.osk.qa_language(), "EnUsQwerty");
            assert!(!editor.osk.composing());

            g11_frame_with_events(&ctx, &mut editor, screen, 1.6, vec![], vec![w47_enter(false)]);
            assert!(editor.take_submission().is_none());
            w07_g11_draw(&ctx, &mut editor, screen, 1.8, vec![Press::Rt]);
            assert_eq!(editor.take_submission().and_then(|s| s.wayland_commit).as_deref(), Some("seed"));
            assert!(editor.take_submission().is_none());
        }
    }

    // Each case reuses its Context and texture consumer, including warm-up and
    // replay frames. The fixture supplies preferences; it never opens a backend.
    struct W53GameFrames {
        ctx: egui::Context,
        textures: crate::test_textures::FrameTextures,
        scale: f32,
        focused: bool,
        now: f64,
    }

    impl W53GameFrames {
        fn new(scale: f32, lang: OskInputLanguage) -> Self {
            use crate::bigpicture::steam_skin_switch::ActiveSkin;
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                    current_layout: Some(lang),
                    enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                    ..Default::default()
                });
            });
            Self { ctx, textures: Default::default(), scale, focused: true, now: 0.75 }
        }

        fn draw(&mut self, events: Vec<egui::Event>, mut draw: impl FnMut(&Ui, Rect, f64)) {
            self.now += 0.25;
            let now = self.now;
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: self.focused, events, ..Default::default()
            };
            let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(self.scale);
            vp.focused = Some(self.focused);
            let mut out = self.ctx.run_ui(raw, |ui| draw(ui, screen, now));
            self.textures.finish(&mut out);
            assert_eq!(out.pixels_per_point, self.scale);
        }

        fn press(&mut self, ed: &mut Editor, mut keys: Vec<Press>, events: Vec<egui::Event>) {
            self.draw(events, |ui, screen, now| ed.frame(ui, screen, 1.0, &Theme::default(), now, &mut keys));
        }
    }

    // A keyboard Back can be the first frame in which the native preeditor is
    // observed. Its end packet may arrive only after a fresh editor opens.
    #[test]
    fn m55y_cancel_frame_retires_projected_up_and_native_ime_before_replacement() {
        use egui::{Event, ImeEvent, TouchDeviceId, TouchId, TouchPhase};

        let ctx = egui::Context::default();
        let mut old = DraftTextInput::default();
        let mut next = DraftTextInput::default();
        let pos = egui::pos2(84.0, 90.0);
        let edge = |down| {
            let mut events = vec![Event::Touch {
                device_id: TouchDeviceId(1), id: TouchId(1),
                phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None,
            }];
            events.extend(g11_touch(pos, down));
            events
        };
        fn frame(ctx: &egui::Context, events: Vec<Event>, mut check: impl FnMut(&egui::Context)) {
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                if ui.ctx().current_pass_index() == 0 { check(ui.ctx()); }
            });
            crate::test_textures::finish_frame(ctx, &mut out);
        }
        frame(&ctx, edge(true), |ctx| {
            assert!(ctx.input(|i| i.pointer.primary_pressed()));
            assert!(old.take_frame(ctx, true).0.is_empty());
        });
        let mut up = edge(false);
        up.push(Event::Ime(ImeEvent::Preedit { text: "old".into(), active_range_chars: None }));
        frame(&ctx, up, |ctx| {
            assert!(ctx.input(|i| i.pointer.primary_released()));
            retire_game_text_events(&mut old, ctx);
            assert!(!old.composing());
            assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e,
                Event::Touch { .. } | Event::PointerButton { .. } | Event::Ime(_)))));
        });
        frame(&ctx, vec![Event::Ime(ImeEvent::Commit("old".into())), Event::Text("old".into())],
            |ctx| {
                let (text, blocks_confirm) = next.take_frame(ctx, true);
                assert!(text.is_empty() && blocks_confirm, "late old commit cannot become the fresh draft");
            });
        frame(&ctx, vec![Event::Text("new".into())], |ctx| {
            assert_eq!(next.take_frame(ctx, true).0, "new", "fresh independent input still works");
        });
    }


    // Drive the actual editor paint route and preserve its resident texture
    // consumer across both owners. The no-Back branch proves this specific
    // painted candidate and touch sequence would otherwise commit a word.
    #[test]
    fn m55y_game_b_beats_candidate_touch_up_and_ime_then_reopens_clean() {
        use egui::{Event, ImeEvent, TouchDeviceId, TouchId, TouchPhase};

        for scale in [1.0, 1.5] {
            for cancel in [false, true] {
                let mut frames = W53GameFrames::new(scale, OskInputLanguage::ZhCnPinyin);
                let mut old = w53_native_fixture("seed");
                frames.press(&mut old, vec![], vec![]);
                frames.press(&mut old, vec![], vec![]);
                for (row, col) in [(3usize, 6usize), (1, 8)] {
                    old.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                    frames.press(&mut old, vec![Press::A], vec![]);
                }
                assert!(old.osk.demo_composition().is_some_and(|(text, _)| text == "ni"));
                frames.press(&mut old, vec![], vec![]);
                let rect = old.osk.painted_bounded_candidate_fixture(0).expect("first painted candidate");
                assert!(rect.is_positive());
                let finger = |down| {
                    let pos = rect.center();
                    let mut events = vec![Event::Touch {
                        device_id: TouchDeviceId(1), id: TouchId(1),
                        phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None,
                    }];
                    events.extend(g11_touch(pos, down));
                    events
                };
                frames.press(&mut old, vec![], finger(true));
                assert!(old.osk.composing() && old.draft == "seed");
                let mut up = finger(false);
                if !cancel {
                    frames.press(&mut old, vec![], up);
                    assert!(!old.osk.composing() && old.draft.starts_with("seed") && old.draft != "seed");
                    assert!(!old.closed && old.take_submission().is_none());
                    continue;
                }
                up.extend([Event::Ime(ImeEvent::Commit("stale".into())), Event::Text("stale".into())]);
                let mut racing = vec![Press::Rt, Press::B];
                frames.draw(up, |ui, screen, now| {
                    old.frame(ui, screen, 1.0, &Theme::default(), now, &mut racing);
                    assert!(racing.is_empty(), "no controller edge can fall through to the game");
                    assert!(!ui.input(|i| i.events.iter().any(|e| matches!(e,
                        Event::Touch { .. } | Event::PointerButton { .. } | Event::Ime(_) | Event::Text(_)))));
                });
                assert!(old.closed && old.draft.is_empty() && !old.osk.composing() && !old.physical.composing());
                assert!(old.take_submission().is_none(), "Back must not emit any game delivery");

                let mut next = w53_native_fixture("");
                frames.press(&mut next, vec![], vec![]);
                assert!(!next.closed && next.draft.is_empty() && !next.osk.composing() && !next.physical.composing());
                assert!(next.take_submission().is_none());
                frames.press(&mut next, vec![], vec![Event::Text("fresh".into())]);
                assert_eq!(next.draft, "fresh");
                frames.press(&mut next, vec![Press::Rt], vec![]);
                let fresh = next.take_submission().expect("independent new confirmation");
                assert_eq!(fresh.wayland_commit.as_deref(), Some("fresh"));
                assert!(fresh.virtual_keyboard_commit.is_none() && fresh.steamworks_reply.is_none());
                assert!(old.take_submission().is_none() && next.take_submission().is_none());
            }
        }
    }


    #[test]
    fn w53_steamworks_modal_blur_and_close_retire_held_releases() {
        use OskInputLanguage::{EnUsQwerty, ZhCnPinyin};
        for scale in [1.0, 1.5] {
            for by_escape in [false, true] {
                let mut frames = W53GameFrames::new(scale, if by_escape { ZhCnPinyin } else { EnUsQwerty });
                let req = SteamworksTextInputRequest {
                    app_id: 17, token: "synthetic".into(), pid: 4, request_id: 11,
                    floating: false, password: false, multiline: false, description: String::new(),
                    char_max: 64, existing_text: "seed".into(), rect: None,
                };
                let key = req.key();
                let mut ed = Editor::for_steamworks(req);
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                frames.press(&mut ed, vec![], vec![]);
                frames.press(&mut ed, vec![], vec![]);
                let cap = frames.ctx.read_response(Id::unique(("bp-osk-k", 4usize, 6usize)))
                    .expect("painted game Cancel cap").rect.center();
                frames.press(&mut ed, vec![], g11_touch(cap, true));
                assert!(ed.cancel_touch.is_some());

                // A raw lose/regain in one batch is a blur even though the
                // viewport's final focused bit is true.
                frames.focused = by_escape;
                let blur = if by_escape {
                    vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true), w47_enter(true)]
                } else { vec![w47_enter(true)] }; // viewport blur with no processed focus event
                frames.press(&mut ed, vec![Press::Rt, Press::B], blur);
                frames.focused = true;
                assert!(ed.cancel_touch.is_none() && !ed.closed && ed.take_submission().is_none());
                let mut release = g11_touch(cap, false);
                release.push(egui::Event::Text("stale".into()));
                frames.draw(release, |ui, screen, now| {
                    for _ in 0..2 {
                        ui.ctx().input_mut(|i| i.events.push(w47_enter(true)));
                        let mut stale = vec![Press::B, Press::Rt];
                        ed.frame(ui, screen, 1.0, &Theme::default(), now, &mut stale);
                        assert!(stale.is_empty() && !ed.closed && ed.take_submission().is_none());
                        assert_eq!(ed.draft, "seed");
                    }
                });

                let touch = |phase| egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1), id: egui::TouchId(7), phase, pos: cap, force: None,
                };
                let mut held = g11_touch(cap, true);
                held.push(touch(egui::TouchPhase::Start));
                frames.press(&mut ed, vec![], held);
                let mut close = g11_touch(cap, false);
                close.extend([w47_enter(false), touch(egui::TouchPhase::End)]);
                if by_escape {
                    close.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                        pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
                }
                let mut keys = if by_escape { vec![Press::Rt] } else { vec![Press::B, Press::Rt] };
                frames.draw(close, |ui, screen, now| {
                    ed.frame(ui, screen, 1.0, &Theme::default(), now, &mut keys);
                    assert!(ed.closed && keys.is_empty());
                    assert!(!ui.input(|i| i.events.iter().any(|e| matches!(e,
                        egui::Event::PointerButton { .. } | egui::Event::Touch { .. } | egui::Event::Key { .. }))));
                });
                let reply = if by_escape {
                    let s = ed.take_submission().expect("one modal dismissal");
                    assert!(s.wayland_commit.is_none() && s.virtual_keyboard_commit.is_none());
                    s.steamworks_reply.unwrap()
                } else {
                    ed.cancel_steamworks_reply().expect("one cancel callback")
                };
                assert_eq!(reply.key, key);
                assert!(!reply.submitted && !reply.floating);
                assert_eq!(reply.text, "seed");
                assert!(ed.take_submission().is_none() && ed.cancel_steamworks_reply().is_none());
            }
        }
    }

    #[test]
    fn w53_fallback_geometry_change_and_globe_retire_stale_rt() {
        use crate::bigpicture::osk_prefs::OskPositionMode::DockTop;
        use OskInputLanguage::{EnUsQwerty, ZhCnPinyin};
        // 0: remove active Pinyin, 1: move the English dock, 2: select the real Globe cap.
        for scale in [1.0, 1.5] {
            for change in 0..3 {
                let mut frames = W53GameFrames::new(scale, if change == 1 { EnUsQwerty } else { ZhCnPinyin });
                let mut ed = Editor::for_game_layer();
                ed.change(Status::Unsupported);
                assert!(ed.try_enable_fallback(FALLBACK_WAIT_SECS, true));
                assert!(ed.apply_actions(&[osk::OverlayAction::Char('x')]));
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                frames.press(&mut ed, vec![], vec![]);
                if change != 1 {
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 3usize)));
                    frames.press(&mut ed, vec![Press::A], vec![]);
                    assert!(ed.osk.composing());
                    ed.too_long = true; // belongs to the outgoing spelling
                }
                if change == 2 {
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 4usize, 1usize)));
                } else {
                    frames.ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                        current_layout: Some(EnUsQwerty),
                        enabled_languages: if change == 0 { vec![EnUsQwerty] } else { vec![ZhCnPinyin, EnUsQwerty] },
                        overlay_position: (change == 1).then_some(DockTop),
                        ..Default::default()
                    }));
                }
                // Globe A+RT is a genuine cap activation; do not insert a
                // physical Enter before it, which would choose another owner.
                let edges = if change == 2 { vec![] } else { vec![w47_enter(true)] };
                let mut keys = if change == 2 { vec![Press::A, Press::Rt] } else { vec![Press::Rt] };
                frames.draw(edges, |ui, screen, now| {
                    ed.frame(ui, screen, 1.0, &Theme::default(), now, &mut keys);
                    assert_eq!(ed.qa_language(), "EnUsQwerty");
                    assert!(!ed.osk.composing() && !ed.too_long && !ed.closed);
                    // A later pass can see processed input again, even though
                    // the preference cache and the language are already current.
                    ui.ctx().input_mut(|i| i.events.extend([w47_enter(false), w47_enter(true)]));
                    let mut replay = vec![Press::Rt];
                    ed.frame(ui, screen, 1.0, &Theme::default(), now, &mut replay);
                    assert!(replay.is_empty() && !ed.closed && ed.take_submission().is_none());
                    assert_eq!(ed.draft, "x");
                });
                frames.press(&mut ed, vec![], vec![w47_enter(false)]);
                frames.press(&mut ed, vec![Press::Rt], vec![]);
                let s = ed.take_submission().expect("fresh fallback RT");
                assert_eq!(s.virtual_keyboard_commit.as_deref(), Some("x"));
                assert!(s.wayland_commit.is_none() && s.steamworks_reply.is_none() && ed.take_submission().is_none());
            }
        }
    }

    #[test]
    fn w51_native_blur_retires_held_cancel_and_refocus_frame() {
        for final_cancel in [false, true] {
            let (ctx, mut editor, screen) = w47_native_active_pinyin();
            let cancel = ctx.read_response(Id::unique(("bp-osk-k", 4usize, 6usize)))
                .expect("visible cancel cap").rect.center();
            g11_frame_with_events(&ctx, &mut editor, screen, 1.3, vec![], g11_touch(cancel, true));
            assert!(editor.cancel_touch.is_some());
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(1.4), focused: true,
                events: vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true),
                    egui::Event::Text("stale".into()), w47_enter(true)],
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
            ctx.run_unrendered(raw, |ui| {
                let mut stale = vec![Press::B, Press::Rt];
                editor.frame(ui, screen, 1.0, &Theme::default(), 1.4, &mut stale);
                assert!(stale.is_empty() && editor.game_blurred);
                assert!(editor.cancel_touch.is_none() && !editor.osk.composing());
                assert_eq!(editor.draft, "seed");
                assert!(!editor.closed && editor.take_submission().is_none());

                // Another pass may have consumed the processed blur event.
                // Its original raw witness and lifecycle fence still win.
                ui.ctx().input_mut(|i| {
                    i.events.retain(|e| !matches!(e, egui::Event::WindowFocused(_)));
                    i.events.push(w47_enter(true));
                });
                let mut replay = vec![Press::B, Press::Rt];
                editor.frame(ui, screen, 1.0, &Theme::default(), 1.4, &mut replay);
                assert!(replay.is_empty() && !editor.closed);
                assert_eq!(editor.draft, "seed");
            });

            // The held predecessor releases after focus returns. Neither
            // that edge, its racing RT/B, nor a terminal IME Commit may
            // submit, edit or dismiss the replacement focused frame.
            let mut events = g11_touch(cancel, false);
            events.extend([egui::Event::Ime(egui::ImeEvent::Commit("late".into())), w47_enter(true)]);
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(1.6), focused: true, events,
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
            ctx.run_unrendered(raw, |ui| {
                let mut stale = vec![Press::Rt, Press::B];
                editor.frame(ui, screen, 1.0, &Theme::default(), 1.6, &mut stale);
                assert!(stale.is_empty() && !editor.game_blurred);
                assert_eq!(editor.draft, "seed");
                assert!(!editor.closed && editor.take_submission().is_none());
                ui.ctx().input_mut(|i| i.events.push(w47_enter(true)));
                let mut replay = vec![Press::B, Press::Rt];
                editor.frame(ui, screen, 1.0, &Theme::default(), 1.6, &mut replay);
                assert!(replay.is_empty() && !editor.closed && editor.take_submission().is_none());
            });
            // Fresh later action retains the exact authorized owner. No
            // physical or synthetic input ever leaves this test context.
            if final_cancel {
                w07_g11_draw(&ctx, &mut editor, screen, 1.8, vec![Press::B]);
                assert!(editor.closed && editor.draft.is_empty());
                assert!(editor.take_submission().is_none());
            } else {
                w07_g11_draw(&ctx, &mut editor, screen, 1.8, vec![Press::Rt]);
                assert_eq!(editor.take_submission().and_then(|s| s.wayland_commit).as_deref(), Some("seed"));
                assert!(editor.take_submission().is_none());
            }
        }
    }


    #[test]
    fn m51d_game_release_owner_survives_neutral_after_retirement_without_blocking_fresh_taps() {
        use egui::{Event, Modifiers, PointerButton, RawInput};
        let ctx = egui::Context::default();
        let mut owner = GameReleaseOwner::default();
        let at = pos2(30.0, 40.0);
        let edge = |pressed| Event::PointerButton {
            pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut frame = |owner: &mut GameReleaseOwner, events, expected| {
            let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                assert_eq!(owner.reject_orphan(ui.ctx()), expected);
                assert_eq!(owner.reject_orphan(ui.ctx()), expected, "same-frame replay");
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        };
        frame(&mut owner, vec![edge(true)], false);
        owner.retire();
        frame(&mut owner, vec![], false);
        frame(&mut owner, vec![], false);
        frame(&mut owner, vec![edge(false)], true);
        frame(&mut owner, vec![edge(true)], false);
        frame(&mut owner, vec![edge(false)], false);
        frame(&mut owner, vec![edge(true), edge(false)], false);
        frame(&mut owner, vec![], false);
        // A new Editor has no predecessor's Down, even with same geometry.
        let mut replacement = GameReleaseOwner::default();
        frame(&mut replacement, vec![], false);
        frame(&mut replacement, vec![edge(false)], true);
        frame(&mut replacement, vec![], false);
        frame(&mut replacement, vec![edge(true), edge(false)], false);
    }


    #[test]
    fn m53n_retired_draft_registration_admits_only_a_fresh_down() {
        use egui::{Event, Modifiers, PointerButton, RawInput};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut owner = GameReleaseOwner::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0));
        let rect = Rect::from_min_size(pos2(80.0, 80.0), vec2(260.0, 80.0));
        let at = rect.center();
        let edge = |pressed| Event::PointerButton {
            pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut now = 1.0;
        let mut frame = |owner: &mut GameReleaseOwner, events, registration_only: bool| {
            now += 0.1;
            let mut observation = None;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(now),
                focused: true, events, ..Default::default() }, |ui| {
                let retired = owner.reject_orphan(ui.ctx());
                let response = game_draft_hit_response(ui, rect, !retired && !registration_only,
                    retired || registration_only);
                if ui.ctx().current_pass_index() == 0 {
                    observation = Some((retired, response.as_ref().is_some_and(|r| r.is_pointer_button_down_on()),
                        response.as_ref().is_some_and(|r| r.clicked_by(PointerButton::Primary)),
                        response.is_some()));
                }
            });
            textures.finish(&mut out);
            observation.expect("real first pass")
        };
        frame(&mut owner, vec![], false);
        // The orphan Up frame is never an authoritative response, but its
        // actually visible field will be present in the next egui hit map.
        assert_eq!(frame(&mut owner, vec![edge(false)], false), (true, false, false, false));
        let fresh = frame(&mut owner, vec![Event::PointerMoved(at), edge(true)], false);
        assert!(!fresh.0 && fresh.1 && fresh.3, "fresh Down needs prior visible registration");
        let up = frame(&mut owner, vec![edge(false), Event::PointerGone], false);
        assert!(!up.0 && up.2, "normal Up followed by Gone is the same fresh tap");
        owner.retire();
        assert_eq!(frame(&mut owner, vec![], true), (false, false, false, false));
        assert_eq!(frame(&mut owner, vec![edge(false)], false), (true, false, false, false));
    }

    #[test]
    fn m51d_late_game_up_after_neutral_cannot_submit_old_or_current_draft() {
        use egui::{Event, ImeEvent};
        use OskInputLanguage::EnUsQwerty;
        for replaced in [false, true] {
            let mut frames = W53GameFrames::new(1.0, EnUsQwerty);
            let mut editor = w53_native_fixture("retained");
            frames.press(&mut editor, vec![], vec![]);
            frames.press(&mut editor, vec![], vec![]);
            let cancel = frames.ctx.read_response(Id::unique(("bp-osk-k", 4usize, 6usize)))
                .expect("visible Cancel cap").rect.center();
            frames.press(&mut editor, vec![], g11_touch(cancel, true));
            frames.press(&mut editor, vec![], vec![Event::Ime(ImeEvent::Preedit {
                text: "preedit".repeat(32), active_range_chars: None,
            })]);
            editor.note_native_focus_lost();
            if replaced {
                assert!(editor.change(Status::Lost));
                assert!(editor.take_submission().is_none());
                editor = w53_native_fixture("replacement");
            }
            let expected = if replaced { "replacement" } else { "retained" };
            // The host's neutral/refocus frames can precede the actual old Up.
            frames.press(&mut editor, vec![], vec![]);
            frames.press(&mut editor, vec![], vec![]);
            frames.press(&mut editor, vec![], vec![Event::Ime(ImeEvent::Commit("preedit".repeat(32))),
                Event::Text("preedit".repeat(32))]);
            frames.press(&mut editor, vec![], vec![]);
            frames.press(&mut editor, vec![Press::Rt], g11_touch(cancel, false));
            assert!(!editor.closed && editor.take_submission().is_none());
            assert_eq!(editor.draft, expected);
            frames.press(&mut editor, vec![], vec![Event::Text("\u{754c}\u{1f469}\u{200d}\u{1f4bb}".into())]);
            let expected = format!("{expected}\u{754c}\u{1f469}\u{200d}\u{1f4bb}");
            assert_eq!(editor.draft, expected);
            frames.press(&mut editor, vec![Press::Rt], vec![]);
            assert_eq!(editor.take_submission().unwrap().wayland_commit.as_deref(), Some(expected.as_str()));
            assert!(editor.take_submission().is_none());
        }
    }

    #[test]
    fn m46f_retired_game_preedit_and_held_enter_do_not_follow_replacement_or_return() {
        use OskInputLanguage::EnUsQwerty;
        use egui::{Event, ImeEvent, Key};

        let mut frames = W53GameFrames::new(1.0, EnUsQwerty);
        let mut old = w53_native_fixture("old draft");
        frames.press(&mut old, vec![], vec![]);
        frames.press(&mut old, vec![], vec![
            Event::Ime(ImeEvent::Preedit { text: "old preedit".into(), active_range_chars: None }),
            w47_enter(true),
        ]);
        assert!(old.physical.composing(), "old editor must have received preedit");
        assert!(!old.closed && old.take_submission().is_none());
        old.note_native_focus_lost();
        assert!(old.change(Status::Lost));
        assert!(old.draft.is_empty() && old.take_submission().is_none());
        assert!(!old.change(Status::Active));

        let repeat = || Event::Key {
            key: Key::Enter, physical_key: None, pressed: true, repeat: true,
            modifiers: egui::Modifiers::NONE,
        };
        let mut replacement = w53_native_fixture("");
        frames.press(&mut replacement, vec![], vec![]);
        // This terminal event arrives after the replacement has already painted.
        // Neither the IME echo nor the held Enter tail may become its draft.
        frames.press(&mut replacement, vec![], vec![
            Event::Ime(ImeEvent::Commit("old preedit".into())),
            Event::Text("old preedit".into()), repeat(), w47_enter(false),
        ]);
        assert!(replacement.draft.is_empty() && !replacement.closed);
        assert!(replacement.take_submission().is_none());
        frames.press(&mut replacement, vec![], vec![Event::Text("new target".into())]);
        frames.press(&mut replacement, vec![Press::Rt], vec![]);
        let new = replacement.take_submission().expect("fresh replacement submit");
        assert_eq!(new.wayland_commit.as_deref(), Some("new target"));
        assert!(new.virtual_keyboard_commit.is_none() && new.steamworks_reply.is_none());
        assert!(replacement.take_submission().is_none());

        let mut returned = w53_native_fixture("");
        returned.note_native_focus_lost();
        frames.press(&mut returned, vec![Press::Rt, Press::B], vec![
            Event::Text("retired refocus batch".into()), repeat(), w47_enter(false),
        ]);
        assert!(returned.draft.is_empty() && !returned.closed);
        assert!(returned.take_submission().is_none());
        frames.press(&mut returned, vec![], vec![Event::Text("original returned".into())]);
        frames.press(&mut returned, vec![Press::Rt], vec![]);
        let back = returned.take_submission().expect("fresh return submit");
        assert_eq!(back.wayland_commit.as_deref(), Some("original returned"));
        assert!(back.virtual_keyboard_commit.is_none() && back.steamworks_reply.is_none());
        assert!(returned.take_submission().is_none() && old.take_submission().is_none());
    }

    #[test]
    fn m43a_game_field_reentry_fences_old_close_and_ime_for_first_editable_frame() {
        use OskInputLanguage::EnUsQwerty;
        use egui::{Event, ImeEvent};

        for (old_exit, paint_waiting, fresh_close) in [
            (Press::B, false, true),
            (Press::Guide, true, false),
            (Press::QuickAccess, false, false),
            (Press::ToggleOsk, true, true),
        ] {
            let mut frames = W53GameFrames::new(1.5, EnUsQwerty);
            let mut editor = w53_native_fixture("old field");
            frames.press(&mut editor, vec![], vec![]);
            frames.press(&mut editor, vec![], vec![]);
            let cancel = frames.ctx.read_response(Id::unique(("bp-osk-k", 4usize, 6usize)))
                .expect("painted old Cancel cap").rect.center();
            frames.press(&mut editor, vec![], g11_touch(cancel, true));
            assert!(editor.cancel_touch.is_some());

            // Field notices can coalesce before draw. The same foreground
            // window does not establish the replacement field as input owner.
            assert!(editor.change(Status::Waiting));
            assert!(editor.draft.is_empty() && editor.cancel_touch.is_none());
            if paint_waiting {
                frames.draw(vec![], |ui, screen, now| {
                    editor.frame_with_wait(ui, screen, 1.0, &Theme::default(), now,
                        &mut vec![], |_| (0.0, false));
                });
                assert_eq!(editor.label(), Some("text-waiting"));
            }
            assert!(editor.change(Status::Active));
            let mut events = g11_touch(cancel, false);
            events.extend([Event::Ime(ImeEvent::Commit("old ime".into())),
                Event::Text("old ime".into()), w47_enter(true)]);
            frames.draw(events, |ui, screen, now| {
                let mut stale = vec![old_exit, Press::Rt];
                editor.frame(ui, screen, 1.0, &Theme::default(), now, &mut stale);
                assert!(stale.is_empty() && !editor.closed);
                // A second pass still cannot close or submit on the old batch.
                let mut replay = vec![Press::B, Press::Rt];
                editor.frame(ui, screen, 1.0, &Theme::default(), now, &mut replay);
                assert!(replay.is_empty() && !editor.closed);
                assert!(editor.draft.is_empty() && editor.take_submission().is_none());
            });

            frames.press(&mut editor, vec![], vec![w47_enter(false), Event::Text("current".into())]);
            assert_eq!(editor.draft, "current");
            frames.press(&mut editor, vec![if fresh_close { Press::B } else { Press::Rt }], vec![]);
            assert!(editor.closed && editor.label().is_none());
            if fresh_close {
                assert!(editor.take_submission().is_none());
            } else {
                let submitted = editor.take_submission().expect("fresh confirmation");
                assert_eq!(submitted.wayland_commit.as_deref(), Some("current"));
                assert!(submitted.virtual_keyboard_commit.is_none() && submitted.steamworks_reply.is_none());
            }
            assert!(editor.take_submission().is_none());
        }
    }

    #[test]
    fn w47_native_layout_change_retires_held_cancel_and_preserves_fresh_cancel() {
        let (ctx, mut editor, screen) = w47_native_active_pinyin();
        let cancel_id = Id::unique(("bp-osk-k", 4usize, 6usize));
        let cancel = ctx.read_response(cancel_id).expect("visible cancel cap").rect.center();
        g11_frame_with_events(&ctx, &mut editor, screen, 1.3, vec![], g11_touch(cancel, true));
        assert!(editor.cancel_touch.is_some());
        editor.too_long = true; // warning belonged to the now-retired preedit
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty],
            ..Default::default()
        }));
        w07_g11_draw(&ctx, &mut editor, screen, 1.4, vec![Press::Rt]);
        assert!(editor.cancel_touch.is_none() && !editor.closed && !editor.too_long);
        // The old up edge must not close the replacement layout, and its
        // competing RT must not submit the unchanged draft.
        g11_frame_with_events(&ctx, &mut editor, screen, 1.5, vec![Press::Rt], g11_touch(cancel, false));
        assert_eq!(editor.draft, "seed");
        assert!(!editor.closed && editor.take_submission().is_none());

        let cancel = ctx.read_response(cancel_id).expect("replacement cancel cap").rect.center();
        g11_frame_with_events(&ctx, &mut editor, screen, 1.6, vec![], g11_touch(cancel, true));
        g11_frame_with_events(&ctx, &mut editor, screen, 1.7, vec![Press::Rt], g11_touch(cancel, false));
        assert!(editor.closed && editor.draft.is_empty() && editor.take_submission().is_none());
    }

    #[test]
    fn w47_native_empty_configure_does_not_replay_when_geometry_recovers_same_frame() {
        let (ctx, mut editor, screen) = w47_native_active_pinyin();
        let mut input = egui::RawInput {
            screen_rect: Some(screen), time: Some(1.4), focused: true,
            events: vec![w47_enter(true)], ..Default::default()
        };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
        ctx.run_unrendered(input, |ui| {
            let mut old = vec![Press::Rt];
            editor.frame(ui, Rect::NOTHING, 1.0, &Theme::default(), 1.4, &mut old);
            assert!(old.is_empty());
            // Replay the retired shortcut/dismiss and confirmation edges
            // separately: neither source may close a paint-only pass.
            for (mut replay, key) in [
                (vec![Press::B, Press::Rt], egui::Key::Enter),
                (vec![Press::Rt], egui::Key::Escape),
            ] {
                ui.ctx().input_mut(|i| i.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }));
                editor.frame(ui, screen, 1.0, &Theme::default(), 1.4, &mut replay);
                assert!(replay.is_empty());
                assert!(editor.osk.composing());
                assert_eq!(editor.draft, "seed");
                assert!(!editor.closed && editor.take_submission().is_none());
            }
        });
        w07_g11_draw(&ctx, &mut editor, screen, 1.6, vec![Press::B]);
        assert!(editor.closed && editor.draft.is_empty() && editor.take_submission().is_none());
    }

    #[test]
    fn m26g_native_pending_confirmation_dies_with_old_field_then_reopens() {
        use osk::OverlayAction::Char;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let open = || {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                ..Default::default()
            }));
            let mut editor = Editor::for_game_layer();
            editor.osk.instant_menus = true;
            editor.osk.nav_sounds = false;
            assert!(editor.change(Status::Active));
            w07_g11_draw(&ctx, &mut editor, screen, 1.0, vec![]);
            (ctx, editor)
        };

        let (old_ctx, mut old) = open();
        assert!(old.apply_actions(&[Char('o')]));
        g11_frame_with_events(&old_ctx, &mut old, screen, 1.2, vec![], vec![w47_enter(true)]);
        assert!(old.closed && old.submit);
        // The native field is revoked after the UI confirms but before the
        // submission is taken. The old confirmation cannot leave this owner.
        assert!(old.change(Status::Lost));
        assert!(old.draft.is_empty() && old.take_submission().is_none());
        assert!(!old.change(Status::Active));

        let (new_ctx, mut new) = open();
        assert!(new.apply_actions(&[Char('n')]));
        g11_frame_with_events(&new_ctx, &mut new, screen, 1.2, vec![], vec![w47_enter(false)]);
        assert_eq!(new.draft, "n");
        assert!(!new.closed && new.take_submission().is_none());
        // Only a fresh edge in the reopened editor may send its own draft.
        w07_g11_draw(&new_ctx, &mut new, screen, 1.4, vec![Press::Rt]);
        let submission = new.take_submission().expect("fresh confirmation on new field");
        assert_eq!(submission.wayland_commit.as_deref(), Some("n"));
        assert!(submission.virtual_keyboard_commit.is_none() && submission.steamworks_reply.is_none());
        assert!(new.take_submission().is_none() && old.take_submission().is_none());
    }

    #[test]
    fn w47_native_destroyed_field_cannot_dispatch_local_draft() {
        let (ctx, mut editor, screen) = w47_native_active_pinyin();
        let lang = Id::unique(("bp-osk-k", 4usize, 1usize));
        editor.osk.focus.current = Some(lang);
        w07_g11_draw(&ctx, &mut editor, screen, 1.3, vec![Press::A, Press::Rt]);
        assert_eq!(editor.osk.qa_language(), "EnUsQwerty");
        assert_eq!(editor.draft, "seed");
        assert!(!editor.closed);
        assert!(editor.change(Status::Lost));
        g11_frame_with_events(&ctx, &mut editor, screen, 1.4, vec![Press::Rt],
            vec![egui::Event::Text("late".into()), w47_enter(true)]);
        assert!(editor.draft.is_empty() && editor.take_submission().is_none());
    }

    #[test]
    fn w2c_live_languages_cannot_restore_preedit_on_a_protected_field() {
        let ctx = egui::Context::default();
        let mut ed = Editor::new();
        let mut prefs = OskPreferences { enabled_languages: vec![OskInputLanguage::EnUsQwerty], ..Default::default() };
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));
        ed.change(Status::Active);
        ed.sync_osk_preferences(&ctx);
        assert!(ed.osk.demo_composition().is_none());
        prefs.enabled_languages.push(OskInputLanguage::ZhCnPinyin);
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));
        ed.sync_osk_preferences(&ctx);
        assert_eq!(ed.osk.demo_composition(), Some(("", 0)));
        ed.change(Status::Protected);
        ed.sync_osk_preferences(&ctx);
        assert!(ed.osk.demo_composition().is_none() && !ed.can_edit());
    }

    #[test]
    fn g11_03_floating_placement_avoids_field_and_draft_bar_at_150_percent() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let theme = Theme::default();
        let request = TextRequestKey { app_id: 42, token: "fixture".into(), pid: 123, request_id: 9 };
        let cases = [
            ([240, 570], [1440, 480], (120, 408, 240, 42), [360, 978, 600, 1020], true),
            // The game rendered into a 1600x900 viewport and already included
            // its 30-pixel top letterbox margin in the window-relative rectangle.
            ([160, 60], [1600, 960], (100, 910, 200, 20), [260, 970, 460, 990], true),
            ([160, 60], [1600, 960], (100, 30, 200, 20), [260, 90, 460, 110], false),
        ];
        for (origin, size, field, [left, top, right, bottom], dock_top) in cases {
            let ctx = egui::Context::default();
            // This fixture uses stock opacity and must not inherit a user's
            // stored preferences from the machine running the tests.
            let prefs = OskPreferences::default();
            assert_eq!(prefs.opacity_pct, 92);
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));
            let expected_field = Rect::from_min_max(
                pos2(left as f32 / 1.5, top as f32 / 1.5),
                pos2(right as f32 / 1.5, bottom as f32 / 1.5),
            );
            let mut editor = Editor::for_steamworks(SteamworksTextInputRequest {
                app_id: 42,
                token: "fixture".into(),
                pid: request.pid,
                request_id: request.request_id,
                floating: true,
                password: false,
                multiline: false,
                description: String::new(),
                char_max: 0,
                existing_text: String::new(),
                rect: Some(field),
            });
            let placement = FloatingPlacement {
                output_size_px: [1920, 1080],
                window_origin_px: origin,
                window_size_px: size, max_game_pixel_scale: 1,
            };
            assert!(!editor.set_floating_placement(&TextRequestKey { request_id: 10, ..request.clone() }, Some(placement)));
            assert_eq!(editor.used_floating_placement(), None);
            assert!(editor.set_floating_placement(&request, Some(placement)));
            editor.change(Status::Active);

            let mut draw = |now| {
                let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() };
                let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
                viewport.native_pixels_per_point = Some(1.5);
                viewport.focused = Some(true);
                ctx.run_unrendered(raw, |ui| editor.frame(ui, screen, 0.72, &theme, now, &mut vec![]))
            };
            let _ = draw(1.0);
            let shown = draw(2.0);
            assert_eq!(shown.pixels_per_point, 1.5);
            assert_eq!(editor.used_floating_placement(), Some(placement));
            assert_eq!(editor.osk.avoid_rect, Some(expected_field));
            assert_eq!(osk::dock_at_top(&editor.osk, screen), dock_top);
            // The Steam panel is centered and CSS-width limited. The draft
            // still occupies the whole viewport width. Verify both paints.
            let scale = editor.effective_draft_scale(&ctx, screen, 0.72, true);
            let h = osk::overlay_height_for_ctx(&ctx, screen, 0.72, &editor.osk);
            let width = screen.width().min(crate::bigpicture::steam_ui::osk::OSK_PANEL_WIDTH_CSS * scale);
            let panel = Rect::from_min_size(
                pos2(screen.center().x - width * 0.5, if dock_top { screen.top() } else { screen.bottom() - h }),
                vec2(width, h),
            );
            let bar = draft_band(screen, h, 92.0 * scale, dock_top, Some(expected_field), scale)
                .expect("full-width draft must fit next to the keyboard");
            assert!(!bar.intersect(panel).is_positive());
            let colors = OskSkinColors::for_preset(editor.osk.theme_preset);
            // Only the key panel receives the user's opacity setting. The
            // independent draft bar is always painted at its palette opacity.
            let panel_fill = colors.shell_bg.gamma_multiply(prefs.opacity_alpha());
            assert_ne!(panel_fill, colors.shell_bg);
            for (band, fill) in [(panel, panel_fill), (bar, colors.shell_bg)] {
                assert!(band.height() > 30.0 && !band.intersect(expected_field).is_positive());
                assert!(shown.shapes.iter().any(|shape| {
                    let egui::Shape::Rect(r) = &shape.shape else { return false };
                    r.fill == fill && r.rect.min.distance(band.min) < 0.05
                        && r.rect.max.distance(band.max) < 0.05
                        && !r.rect.intersect(expected_field).is_positive()
                }), "missing painted keyboard or draft at {band:?} with fill {fill:?}");
            }
            let moved = FloatingPlacement { window_origin_px: [origin[0] + 1, origin[1]], ..placement };
            editor.draft = "unsent".into();
            editor.osk.shift = true;
            editor.osk.set_confirm_down(true);
            assert!(editor.set_floating_placement(&request, Some(moved)));
            assert!(!editor.osk.shift);
            assert_eq!(editor.draft, "unsent");
            assert!(editor.take_submission().is_none());
            assert!(editor.osk.avoid_rect.is_none());
            assert_eq!(editor.used_floating_placement(), None);
            assert!(editor.set_floating_placement(&request, None));
        }
    }

    #[test]
    fn m44r_floating_dock_holds_near_ties_and_moves_for_visible_gain() {
        let screen = Rect::from_min_size(pos2(12.0, 40.0), vec2(960.0, 640.0));
        let panels = [
            Rect::from_min_size(pos2(212.0, 488.0), vec2(560.0, 192.0)),
            Rect::from_min_size(pos2(212.0, 40.0), vec2(560.0, 192.0)),
        ];
        let placement = FloatingPlacement {
            output_size_px: [1440, 960], window_origin_px: [96, 48],
            window_size_px: [1152, 864], max_game_pixel_scale: 1,
        };
        let field = |y, h| floating_field(placement, (300, y, 480, h), screen, 1.5).unwrap();
        let choose = |r: Rect, previous| stable_floating_dock(
            screen, r, panels, 168.0, 1.0, r.center().y >= screen.center().y, previous,
        );
        let one_line = field(417, 24);
        let wrapped = field(421, 36);
        assert!(one_line.center().y < screen.center().y && wrapped.center().y > screen.center().y);
        let bottom = choose(one_line, None);
        assert!(!bottom);
        let mut dock = bottom;
        for rect in [wrapped, one_line, wrapped] {
            dock = choose(rect, Some(dock));
            assert_eq!(dock, bottom, "safe dock must not move just because the field crossed center");
            assert!(!rect.intersects(panels[usize::from(dock)]));
            let draft = draft_band(screen, 192.0, 168.0, dock, Some(rect), 1.0).unwrap();
            assert!(!draft.intersects(rect));
        }
        let near_bottom = field(783, 36);
        assert!(near_bottom.intersects(panels[0]));
        let top = choose(near_bottom, Some(dock));
        assert!(top && !near_bottom.intersects(panels[1]));
        assert!(choose(one_line, Some(top)), "a later tie keeps the new safe side");
        assert!(!choose(one_line, None), "a fresh request does not inherit the old side");
        assert!(floating_field(placement, (300, 421, 480, 36), screen, 1.0).is_none());

        // On a short viewport neither side can fully avoid the field.
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(280.0, 400.0));
        let tight = [
            Rect::from_min_size(pos2(0.0, 190.0), vec2(280.0, 210.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(280.0, 210.0)),
        ];
        let nearly_even = Rect::from_min_size(pos2(32.0, 174.0), vec2(220.0, 51.0));
        assert!(stable_floating_dock(narrow, nearly_even, tight, 168.0, 1.0, false, Some(true)));
        let moved = Rect::from_min_size(pos2(32.0, 165.0), vec2(220.0, 45.0));
        assert!(!stable_floating_dock(narrow, moved, tight, 168.0, 1.0, false, Some(true)));
    }

    #[test]
    fn m44r_native_floating_reflow_shares_one_dock_for_draft_paint_and_cancel_cap() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let mut textures = crate::test_textures::FrameTextures::default();
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(12.0, 40.0), vec2(960.0, 640.0));
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences::default());
        });
        let request = |request_id| SteamworksTextInputRequest {
            app_id: 42, token: "fixture".into(), pid: 123, request_id,
            floating: true, password: false, multiline: true, description: String::new(),
            char_max: 0, existing_text: String::new(), rect: Some((300, 445, 480, 24)),
        };
        let req = request(1);
        let key = req.key();
        let mut editor = Editor::for_steamworks(req);
        let placement = |y| FloatingPlacement {
            output_size_px: [1440, 960], window_origin_px: [96, y],
            window_size_px: [1152, 840], max_game_pixel_scale: 1,
        };
        assert!(editor.set_floating_placement(&key, Some(placement(16))));
        editor.change(Status::Active);
        let mut draw = |ed: &mut Editor, now, keys: &mut Vec<Press>| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() };
            let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            viewport.native_pixels_per_point = Some(1.5);
            viewport.focused = Some(true);
            let mut hit = None;
            let mut out = ctx.run_ui(raw, |ui| {
                ed.frame(ui, screen, 0.72, &theme, now, keys);
                hit = osk::painted_keyboard_rect(ui.ctx());
            });
            textures.finish(&mut out);
            (out, hit)
        };
        let _ = draw(&mut editor, 1.0, &mut vec![]);
        for (now, origin_y, expected_top) in [
            (1.3, 16, false), (1.6, 35, false), (1.9, 16, false),
            (2.2, 350, true), (2.5, 35, true), (2.8, 16, true),
        ] {
            editor.set_floating_placement(&key, Some(placement(origin_y)));
            let (out, hit) = draw(&mut editor, now, &mut vec![]);
            let field = editor.osk.avoid_rect.expect("current verified field");
            let panel = hit.expect("current painted keyboard panel");
            // end_pass swaps the widget buffers. read_response can return the
            // old bottom dock when the current painted top dock just reflowed.
            // Inspect the actual final pass rather than weakening containment.
            let cancel = crate::test_textures::last_pass_widget(&ctx, Id::unique(("bp-osk-k", 4usize, 6usize))).unwrap();
            assert_eq!(out.pixels_per_point, 1.5);
            assert_eq!(panel.center().y < screen.center().y, expected_top);
            assert!(panel.contains_rect(cancel.rect));
            assert!(cancel.enabled && cancel.visible && cancel.interact_rect == cancel.rect);
            assert!(!panel.intersect(field).is_positive());
            let scale = editor.effective_draft_scale(&ctx, screen, 0.72, true);
            let band = draft_band(screen, panel.height(), 168.0 * scale, expected_top, Some(field), scale).unwrap();
            assert!(!band.intersects(field));
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                if r.rect.min.distance(band.min) < 0.05 && r.rect.max.distance(band.max) < 0.05)));
        }
        assert!(editor.set_floating_placement(&key, None));
        let (_, hit) = draw(&mut editor, 2.9, &mut vec![]);
        assert!(hit.unwrap().center().y < screen.center().y, "one missing geometry sample is not a new owner");
        assert_eq!(editor.used_floating_placement(), None, "do not present retired geometry as current");
        let _ = draw(&mut editor, 3.0, &mut vec![Press::B]);
        assert!(editor.closed);
        assert!(!editor.set_floating_placement(&key, Some(placement(350))));
        let mut reopened = Editor::for_steamworks(request(2));
        assert!(!reopened.set_floating_placement(&key, Some(placement(350))));
        let current = request(2).key();
        assert!(reopened.set_floating_placement(&current, Some(placement(16))));
        reopened.change(Status::Active);
        let _ = draw(&mut reopened, 3.2, &mut vec![]);
        let (_, hit) = draw(&mut reopened, 3.5, &mut vec![]);
        assert!(hit.unwrap().center().y > screen.center().y);
    }

    #[test]
    fn m47g_native_floating_short_viewport_keeps_real_cancel_tail_and_click() {
        use crate::bigpicture::{osk_prefs::OskPositionMode, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton};
        for pct in [100, 125, 150] {
            let ctx = egui::Context::default();
            let theme = Theme::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(12.0, 40.0), vec2(360.0, 100.0));
            let prefs = OskPreferences {
                scale_pct: pct, position: OskPositionMode::AutoAvoidFocus,
                overlay_position: Some(OskPositionMode::AutoAvoidFocus),
                key_hover_haptics: false, ..Default::default()
            };
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs);
            });
            let req = SteamworksTextInputRequest {
                app_id: 42, token: "m47g-short-fixture".into(), pid: 123, request_id: 7,
                floating: true, password: false, multiline: true,
                description: String::new(), char_max: 0, existing_text: String::new(),
                rect: Some((100, 100, 120, 24)),
            };
            let key = req.key();
            let mut editor = Editor::for_steamworks(req);
            assert!(editor.set_floating_placement(&key, Some(FloatingPlacement {
                output_size_px: [540, 150], window_origin_px: [0, 0],
                window_size_px: [540, 150], max_game_pixel_scale: 1,
            })));
            editor.change(Status::Active);
            editor.draft = "fixture".into();
            editor.osk.nav_sounds = false;
            let mut draw = |ed: &mut Editor, now: f64, events: Vec<Event>| {
                let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now),
                    focused: true, events, ..Default::default() };
                let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
                vp.native_pixels_per_point = Some(1.5);
                vp.focused = Some(true);
                let mut panel = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    ed.frame(ui, screen, 0.72, &theme, now, &mut vec![]);
                    panel = osk::painted_keyboard_rect(ui.ctx());
                });
                textures.finish(&mut out);
                panel
            };
            let _ = draw(&mut editor, 1.0, vec![]);
            let _ = draw(&mut editor, 1.4, vec![]);
            let panel = draw(&mut editor, 1.8, vec![]).expect("painted short dock");
            assert_eq!(panel.bottom(), screen.bottom());
            let id = Id::unique(("bp-osk-k", 4usize, 6usize));
            let cancel = crate::test_textures::last_pass_widget(&ctx, id).expect("real current Cancel cap");
            assert!(panel.contains_rect(cancel.rect), "{pct}% {panel:?} {cancel:?}");
            assert!(cancel.enabled && cancel.visible && cancel.interact_rect == cancel.rect);
            assert!(editor.osk.focus.exists(id));
            assert_eq!(editor.draft, "fixture");
            let pos = cancel.rect.center();
            let edge = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE };
            let _ = draw(&mut editor, 2.0, vec![Event::PointerMoved(pos), edge(true)]);
            assert!(!editor.closed && editor.draft == "fixture");
            let _ = draw(&mut editor, 2.2, vec![edge(false)]);
            assert!(editor.closed && editor.draft.is_empty());
            let result = editor.take_submission().expect("one native cancellation reply");
            assert!(result.wayland_commit.is_none() && result.virtual_keyboard_commit.is_none());
            let reply = result.steamworks_reply.unwrap();
            assert_eq!(reply.key, key);
            assert!(reply.floating && !reply.submitted && reply.text.is_empty());
            assert!(editor.take_submission().is_none());
        }
    }

    #[test]
    fn g11_editor_retains_exact_owner_until_submission_is_consumed_or_dismissed() {
        let request = SteamworksTextInputRequest {
            app_id: 1, token: "sample-a".into(), pid: 10, request_id: 2,
            floating: true, password: false, multiline: false, description: String::new(),
            char_max: 0, existing_text: String::new(), rect: None,
        };
        let current = request.key();
        let mut editor = Editor::for_steamworks(request);
        for other in [
            TextRequestKey { app_id: 2, ..current.clone() },
            TextRequestKey { token: "sample-b".into(), ..current.clone() },
            TextRequestKey { pid: 11, ..current.clone() },
            TextRequestKey { request_id: 1, ..current.clone() },
        ] {
            assert!(!editor.matches_steamworks_request(&other));
        }
        editor.closed = true; // local close, with a submission still pending
        assert!(editor.matches_steamworks_request(&current));
        editor.dismiss_from_game();
        assert!(!editor.matches_steamworks_request(&current));
        assert!(editor.cancel_steamworks_reply().is_none());
    }

    #[test]
    fn w98_g11_registered_shortcut_hotkey_commits_once_and_idle_is_not_a_target() {
        use crate::bigpicture::{Playback, odin::{overlay_trigger, resolve_game_keyboard_owner}};
        use crate::odin_sway::text_target::Owner;
        use osk::OverlayAction::{Char, Submit};
        let id = 0x8100_0042;
        assert!(matches!(overlay_trigger(Press::ToggleOsk), Some(super::super::ChordTrigger::Keyboard)));
        assert_eq!(resolve_game_keyboard_owner(false, Playback::Idle, true), None);
        assert_eq!(resolve_game_keyboard_owner(false, Playback::Multiple, true), None);
        let child = crate::builtin::library::RunningShortcut { launch_id: 3, pid: 101, app_id: Some(id) };
        let tracked = Playback::resolve(None, &[child]);
        assert_eq!(tracked, Playback::Shortcut { serial: 3, profile: Some(id) });
        assert_eq!(resolve_game_keyboard_owner(false, tracked, false), None);
        assert_eq!(resolve_game_keyboard_owner(false, tracked, true), Some(Owner::Game(id)));

        // The hotkey drawer uses this editor rather than a Steamworks request.
        // Simulate an active text target; no compositor, virtual input or device
        // is used. A second frame must not deliver the same commit again.
        let mut editor = Editor::for_game_layer();
        editor.change(Status::Active);
        editor.apply_actions(&[Char('\u{6253}'), Submit]);
        let submission = editor.take_submission().expect("hotkey text submitted");
        assert_eq!(submission.wayland_commit.as_deref(), Some("\u{6253}"));
        assert!(submission.virtual_keyboard_commit.is_none() && submission.steamworks_reply.is_none());
        assert!(editor.take_submission().is_none());
    }

    #[test]
    fn game_word_limit_rejects_partial_name_and_allows_correction() {
        use osk::OverlayAction::{Backspace, Char, Submit};
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "甲".repeat(999);
        e.osk.caret = 999;
        let word = [Char('你'), Char('好')];
        assert!(e.apply_actions(&word));
        assert!(e.too_long && e.draft.chars().count() == 999);
        e.apply_actions(&[Submit]);
        assert!(!e.closed && e.take_submission().is_none());
        e.apply_actions(&[Backspace]);
        e.apply_actions(&word);
        e.apply_actions(&[Submit]);
        assert!(e.take_submission().unwrap().wayland_commit.unwrap().ends_with("你好"));
    }

    #[test]
    fn cancelling_game_name_drops_draft_before_the_layer_retires() {
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "玩家".into();
        e.osk.caret = 2;
        e.apply_actions(&[osk::OverlayAction::Hide]);
        assert!(e.closed && e.draft.is_empty() && e.take_submission().is_none());
        assert_eq!(e.osk.caret, 0);
    }

    #[test]
    fn draft_is_never_replayed_on_field_change_or_after_delivery() {
        for state in [Status::Protected, Status::Busy, Status::Lost, Status::Unsupported] {
            let mut e = Editor::new();
            e.change(Status::Active);
            e.draft = "test".into();
            e.submit = true;
            e.change(state);
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "你好".into();
        e.submit = true;
        assert!(e.take_submission().is_none());
        e.closed = true;
        assert_eq!(e.take_submission().and_then(|s| s.wayland_commit).as_deref(), Some("你好"));
        assert_eq!(e.take_submission(), None);
    }

    #[test]
    fn focus_loss_while_composing_discards_draft_and_blocks_stale_actions() {
        use osk::OverlayAction::{Char, Submit};
        let mut e = Editor::new();
        assert!(!e.apply_actions(&[Char('a'), Submit]));
        assert!(e.draft.is_empty() && !e.closed);

        e.change(Status::Active);
        assert!(e.apply_actions(&[Char('玩'), Char('家')]));
        assert_eq!(e.draft, "玩家");

        e.change(Status::Waiting);
        assert!(e.draft.is_empty() && e.osk.caret == 0 && !e.closed);
        assert!(!e.apply_actions(&[Submit]));

        e.change(Status::Active);
        assert!(e.draft.is_empty());
        assert!(e.apply_actions(&[Char('新'), Submit]));
        assert!(e.closed && e.submit);
        e.change(Status::Lost);
        assert!(e.draft.is_empty() && e.closed && e.take_submission().is_none());
        e.change(Status::Active);
        assert!(!e.apply_actions(&[Char('a')]));
        assert!(e.closed && e.draft.is_empty());
    }

    #[test]
    fn mixed_word_and_submit_respect_the_entire_wayland_budget() {
        use osk::OverlayAction::{Char, Hide, Submit};
        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "😀".repeat(999);
        e.osk.caret = 999;
        assert!(e.apply_actions(&[Char('你'), Char('好'), Submit]));
        assert!(e.too_long && !e.closed && e.draft == "😀".repeat(999));
        assert!(e.take_submission().is_none());
        assert!(e.apply_actions(&[Char('😀'), Submit]));
        assert_eq!(e.take_submission().unwrap().wayland_commit.unwrap().len(), 4000);
        assert!(e.take_submission().is_none());

        let mut e = Editor::new();
        e.change(Status::Active);
        e.draft = "旧".repeat(MAX_CHARS);
        e.osk.ctrl = true;
        assert!(e.apply_actions(&[Char('a'), Char('你'), Char('好'), Submit]));
        assert_eq!(e.take_submission().and_then(|s| s.wayland_commit).as_deref(), Some("你好"));

        let mut e = Editor::new();
        e.change(Status::Active);
        assert!(e.apply_actions(&[Char('名'), Submit, Hide]));
        assert!(e.closed && e.draft.is_empty() && e.take_submission().is_none());
    }

    fn composing_nihao(draft: String) -> (Editor, impl Fn(&mut Editor, OskInput, f64) -> bool) {
        let ctx = egui::Context::default();
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
        );
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut e = Editor::new();
        e.change(Status::Active);
        e.osk.allow_pinyin(true);
        e.osk.instant_menus = false;
        e.osk.nav_sounds = false;
        e.osk.caret = draft.chars().count();
        e.draft = draft;

        let step = move |e: &mut Editor, input, now| {
            let mut changed = false;
            let mut pending = Some(input);
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
            ctx.run_unrendered(raw, |ui| {
                if let Some(input) = pending.take() {
                    let spelling = e.osk.draft_spelling();
                    let actions = osk::draw_overlay(&mut e.osk, ui, &theme, 0.72, screen, now, "Insert text", input);
                    changed = e.finish_frame(spelling, &actions);
                }
            });
            changed
        };

        // Real Steam skin: opening/slide frames cannot edit or submit.
        // Focus::begin_frame also quarantines the first resumed visible
        // frame after that unarmed paint. Old fixtures sent the 'n' press
        // on exactly this reveal-only frame, not a fresh actionable edge.
        let original = e.draft.clone();
        let key_n = Id::unique(("bp-osk-k", 3usize, 6usize));
        e.osk.focus.current = Some(key_n);
        assert!(!step(&mut e, OskInput { confirm: true, rt: true, ..Default::default() }, 1.0));
        assert!(!e.osk.composing() && !e.closed && e.take_submission().is_none());
        assert_eq!(e.draft, original);

        // The first settled paint is reveal-only; its controller confirm
        // must not enter 'n'. Follow with a neutral registration/release
        // frame, then the new press below, without bypassing any guard.
        e.osk.focus.current = Some(key_n);
        assert!(!step(&mut e, OskInput { confirm: true, ..Default::default() }, 1.20));
        assert!(!e.osk.composing() && !e.closed && e.take_submission().is_none());
        assert_eq!(e.draft, original);
        assert!(!step(&mut e, OskInput::default(), 1.25));
        assert!(e.osk.focus.exists(key_n), "settled keyboard registered the actual n cap");
        assert!(!e.osk.composing() && !e.closed && e.take_submission().is_none());

        let keys = [
            Id::unique(("bp-osk-k", 3usize, 6usize)), // n
            Id::unique(("bp-osk-k", 1usize, 8usize)), // i
            Id::unique(("bp-osk-k", 2usize, 6usize)), // h
            Id::unique(("bp-osk-k", 2usize, 1usize)), // a
            Id::unique(("bp-osk-k", 1usize, 9usize)), // o
        ];
        for (i, id) in keys.into_iter().enumerate() {
            e.osk.focus.current = Some(id);
            assert!(!step(&mut e, OskInput { confirm: true, ..Default::default() }, 1.3 + i as f64 * 0.1));
            assert_eq!(e.osk.demo_composition().map(|(spelling, _)| spelling),
                Some(["n", "ni", "nih", "niha", "nihao"][i]));
        }
        assert_eq!(e.osk.demo_composition(), Some(("nihao", 1)));
        (e, step)
    }

    #[test]
    fn one_rt_squeeze_selects_pinyin_without_submitting_across_frames() {
        use super::super::{bridge, gate::{Gate, Key, Step}};
        use std::time::Instant;

        for cancel in [false, true] {
            let t = Instant::now();
            let mut gate = Gate::default();
            assert_eq!(gate.event("ui_guide", 1.0, t), Step::Acquire);
            assert_eq!(gate.event("ui_action", 1.0, t), Step::Key(Key::Keyboard));
            gate.mapped();
            assert_eq!(gate.event("ui_action", 0.0, t), Step::Ignore);
            assert_eq!(gate.event("ui_guide", 0.0, t), Step::Ignore);

            let (mut e, step) = composing_nihao(String::new());
            let mut frame = |e: &mut Editor, action, value, now| {
                let mut input = OskInput::default();
                if let Step::Key(key) = gate.event(action, value, t) {
                    input.handle_press(bridge::decode(key as u8, false).unwrap(), false);
                    gate.ack();
                }
                step(e, input, now);
            };
            // A slightly uneven squeeze crosses 0.5 twice, on separate frames.
            for (i, value) in [0.50, 0.49, 0.52, 0.21, 1.0].into_iter().enumerate() {
                frame(&mut e, "ui_r2", value, 1.8 + i as f64 * 0.02);
                assert_eq!(e.draft, "你好");
                assert!(!e.osk.composing() && !e.closed && e.take_submission().is_none());
            }
            let finish = if cancel { "ui_back" } else { "ui_r2" };
            if !cancel {
                frame(&mut e, "ui_r2", 0.20, 1.9);
            }
            frame(&mut e, finish, 1.0, 2.0);
            assert!(e.closed);
            assert_eq!(
                e.take_submission().and_then(|s| s.wayland_commit).as_deref(),
                (!cancel).then_some("你好")
            );
            assert!(e.draft.is_empty() && e.take_submission().is_none());

            // A held trigger must not leak into the game after dismissal.
            assert_eq!(gate.closed(t), Step::Ignore);
            if cancel {
                assert_eq!(gate.event("ui_back", 0.0, t), Step::Ignore);
            }
            assert_eq!(gate.event("ui_r2", 0.49, t), Step::Ignore);
            assert_eq!(gate.event("ui_r2", 0.0, t), Step::Release);
            assert!(gate.deadline().is_none());
        }
    }

    #[test]
    fn cancelling_rejected_pinyin_syllable_clears_limit_and_preserves_draft() {
        let expected = format!("{}！", "甲".repeat(MAX_CHARS - 2));
        let (mut e, step) = composing_nihao(expected.clone());

        // Committing "你好" exceeds MAX_CHARS: rejected and restored to preedit.
        assert!(step(&mut e, OskInput { rt: true, ..Default::default() }, 1.8));
        assert!(e.too_long && !e.closed && e.draft == expected);
        assert_eq!(e.osk.demo_composition(), Some(("nihao", 1)));

        // Cancelling the unfinished syllable with B clears the limit warning and keeps the draft.
        assert!(step(&mut e, OskInput { back: true, ..Default::default() }, 1.9));
        assert!(!e.too_long && !e.closed && !e.osk.composing());
        assert_eq!(e.draft, expected);

        // Confirming now submits the preserved draft cleanly and retires the layer.
        assert!(step(&mut e, OskInput { rt: true, ..Default::default() }, 2.0));
        assert!(e.closed && e.label().is_none());
        assert_eq!(e.take_submission().and_then(|s| s.wayland_commit).as_deref(), Some(expected.as_str()));
        assert_eq!(e.take_submission(), None);
    }

    #[test]
    fn dismiss_and_protected_status_retire_without_submitting() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));

        let mut e = Editor::new();
        e.change(Status::Protected);
        let mut keys = vec![Press::B];
        ctx.run_unrendered(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            e.frame(ui, screen, 0.72, &theme, 1.0, &mut keys);
        });
        assert!(keys.is_empty() && e.closed && e.label().is_none() && e.take_submission().is_none());

        for dismiss in [Press::ToggleOsk, Press::Guide, Press::QuickAccess] {
            let mut e = Editor::new();
            e.change(Status::Active);
            e.draft = "原稿，".into();
            e.osk.caret = 3;
            let mut keys = vec![dismiss];
            ctx.run_unrendered(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                e.frame(ui, screen, 0.72, &theme, 1.0, &mut keys);
            });
            assert!(keys.is_empty() && e.closed && e.label().is_none());
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
    }

    #[test]
    fn steamworks_modal_submit_cancel_and_floating_rect_avoidance() {
        use osk::OverlayAction::{Backspace, Char, Hide, Submit};

        // 1. Modal submit: prefill existing_text, enforce char_max, password masking, emit SteamworksTextReply.
        let mut modal = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-modal".into(),
            pid: 99,
            request_id: 42,
            floating: false,
            password: true,
            multiline: false,
            description: "输入密码".into(),
            char_max: 6,
            existing_text: "ab".into(),
            rect: None,
        });
        assert!(modal.can_edit());
        assert!(modal.is_password());
        assert_eq!(modal.draft, "ab");
        assert!(modal.apply_actions(&[Char('c'), Char('d'), Submit]));
        let sub = modal.take_submission().expect("modal submit reply");
        assert!(sub.wayland_commit.is_none());
        assert!(sub.virtual_keyboard_commit.is_none());
        let reply = sub.steamworks_reply.expect("steamworks reply");
        assert_eq!(reply.key.token, "tok-modal");
        assert_eq!(reply.key.request_id, 42);
        assert_eq!(reply.key.app_id, 553420);
        assert!(!reply.floating);
        assert!(reply.submitted);
        assert_eq!(reply.text, "abcd");

        // 2. Modal cancel preserves original_text and emits submitted=false.
        let mut cancel_modal = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-cancel".into(),
            pid: 99,
            request_id: 43,
            floating: false,
            password: false,
            multiline: false,
            description: "角色名".into(),
            char_max: 10,
            existing_text: "原名".into(),
            rect: None,
        });
        assert!(cancel_modal.apply_actions(&[Backspace, Char('新'), Hide]));
        let cancel_sub = cancel_modal.take_submission().expect("modal cancel reply");
        let cancel_reply = cancel_sub.steamworks_reply.expect("steamworks cancel reply");
        assert!(!cancel_reply.submitted);
        assert_eq!(cancel_reply.text, "原名");

        // 3. Floating mode avoids lower-half game rect (docks at top) and emits FloatingGamepadTextInputDismissed.
        let mut floating = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-float".into(),
            pid: 99,
            request_id: 44,
            floating: true,
            password: false,
            multiline: false,
            description: String::new(),
            char_max: 0,
            existing_text: String::new(),
            rect: Some((100, 820, 400, 60)),
        });
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        floating.osk.avoid_rect = Some(Rect::from_min_size(pos2(100.0, 540.0), vec2(400.0, 40.0)));
        assert!(osk::dock_at_top(&floating.osk, screen));
        assert!(floating.try_enable_fallback(FALLBACK_WAIT_SECS, true));
        assert!(floating.apply_actions(&[Char('H'), Char('i'), Submit]));
        let float_sub = floating.take_submission().expect("floating submission");
        assert_eq!(float_sub.virtual_keyboard_commit.as_deref(), Some("Hi"));
        let float_reply = float_sub.steamworks_reply.expect("floating dismiss reply");
        assert!(float_reply.floating);
        assert_eq!(float_reply.key.request_id, 44);
    }

    #[test]
    fn w12_candidate_expansion_reserves_game_field_on_both_docks() {
        let screen = Rect::from_min_size(pos2(40.0, 20.0), vec2(1920.0, 1080.0));
        for top in [false, true] {
            let field = if top {
                Rect::from_min_size(pos2(100.0, 628.0), vec2(150.0, 60.0))
            } else {
                Rect::from_min_size(pos2(100.0, 428.0), vec2(150.0, 60.0))
            };
            for panel in [500.0, 544.0] {
                let bar = draft_band(screen, panel, 168.0, top, Some(field), 1.0).unwrap();
                assert!(screen.contains_rect(bar));
                assert!(if top { bar.bottom() <= field.top() - 4.0 } else { bar.top() >= field.bottom() + 4.0 });
            }
            assert!(draft_band(screen, 600.0, 168.0, top, Some(field), 1.0).is_none());
        }
    }

    #[test]
    fn w12_late_target_loss_cancels_exact_pending_reply_without_retrying_input() {
        use osk::OverlayAction::{Char, Submit};
        for floating in [false, true] {
            let req = SteamworksTextInputRequest {
                app_id: 7, pid: 11, request_id: 37, token: "fixture".into(),
                floating, password: false, multiline: false, description: String::new(),
                char_max: 64, existing_text: "Original".into(), rect: None,
            };
            let key = req.key();
            let mut e = Editor::for_steamworks(req);
            e.change(Status::Active);
            assert!(e.apply_actions(&[Char('!'), Submit]));
            e.change(Status::Lost);
            e.change(Status::Active); // late worker notification must not reopen a retired request
            let sub = e.take_submission().unwrap();
            assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
            let reply = sub.steamworks_reply.unwrap();
            assert_eq!(reply.key, key);
            assert_eq!(reply.floating, floating);
            assert!(!reply.submitted);
            assert_eq!(reply.text, if floating { "" } else { "Original" });
            assert!(e.take_submission().is_none() && e.cancel_steamworks_reply().is_none());
        }
    }

    #[test]
    fn w33_pending_modal_submit_cannot_land_after_field_closes() {
        use osk::OverlayAction::{Char, Submit};
        for next in [Status::Waiting, Status::Busy, Status::Protected, Status::Unsupported] {
            let mut editor = Editor::for_steamworks(SteamworksTextInputRequest {
                app_id: 7, pid: 11, request_id: 52, token: "fixture".into(),
                floating: false, password: false, multiline: false, description: String::new(),
                char_max: 64, existing_text: "original".into(), rect: None,
            });
            editor.change(Status::Active);
            assert!(editor.apply_actions(&[Char('!')]));
            if next != Status::Waiting {
                assert!(editor.apply_actions(&[Submit]));
            }
            editor.change(next);
            editor.change(Status::Active);
            let result = editor.take_submission().unwrap();
            assert!(result.wayland_commit.is_none() && result.virtual_keyboard_commit.is_none());
            let reply = result.steamworks_reply.unwrap();
            assert!(!reply.submitted);
            assert_eq!(reply.text, "original");
            assert!(editor.take_submission().is_none());
        }
    }

    #[test]
    fn w20a_fallback_confirmation_preserves_only_same_route_drafts() {
        use osk::OverlayAction::{Char, Submit};
        for blocked in [Status::Active, Status::Protected, Status::Busy, Status::Lost] {
            let mut e = Editor::new();
            assert!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true));
            assert!(e.apply_actions(&[Char('字'), Submit]));
            e.change(blocked);
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
        for already_submitted in [false, true] {
            let mut e = Editor::for_game_layer();
            assert!(!e.try_enable_fallback(FALLBACK_WAIT_SECS, false));
            assert!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true));
            assert!(e.apply_actions(&[Char('A'), Char('字')]));
            if already_submitted { assert!(e.apply_actions(&[Submit])); }
            assert!(!e.change(Status::Unsupported)); // same fallback route, no queue retirement
            assert_eq!(e.draft, "A字");
            if !already_submitted { assert!(e.apply_actions(&[Submit])); }
            let s = e.take_submission().unwrap();
            assert_eq!(s.virtual_keyboard_commit.as_deref(), Some("A字"));
            assert!(s.wayland_commit.is_none() && s.steamworks_reply.is_none());
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
    }

    #[test]
    fn w20a_modal_and_floating_close_retire_input_before_dispatch() {
        use osk::OverlayAction::{Char, Escape, Submit};
        for floating in [false, true] {
            for confirmed in [false, true] {
                let req = SteamworksTextInputRequest {
                    app_id: 9, token: "fixture".into(), pid: 7, request_id: 31,
                    floating, password: false, multiline: false, description: String::new(),
                    char_max: 12, existing_text: "Old".into(), rect: None,
                };
                let key = req.key();
                let mut e = Editor::for_steamworks(req);
                assert_eq!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true), floating);
                assert!(e.apply_actions(&[Char('字')]));
                e.osk.set_confirm_down(true);
                e.osk.shift = true;
                e.osk.alt = true;
                assert!(e.apply_actions(&[if confirmed { Submit } else { Escape }]));
                assert!(!e.osk.shift && !e.osk.ctrl && !e.osk.alt);
                assert!(!e.apply_actions(&[Char('x'), Submit]));
                assert!(e.matches_steamworks_request(&key));
                let expected = if floating { "字" } else { "Old字" };
                assert_eq!(e.draft, if confirmed { expected } else { "" });
                e.change(Status::Unsupported);
                let s = e.take_submission().unwrap();
                let r = s.steamworks_reply.unwrap();
                assert_eq!(r.key, key);
                assert_eq!((r.floating, r.submitted), (floating, confirmed && !floating));
                assert_eq!(r.text, if floating { "" } else if confirmed { expected } else { "Old" });
                assert_eq!(s.virtual_keyboard_commit.as_deref(), (floating && confirmed).then_some(expected));
                assert!(s.wayland_commit.is_none() && e.draft.is_empty());
                assert!(e.take_submission().is_none() && e.cancel_steamworks_reply().is_none());
            }
        }
    }

    #[test]
    fn w19b_keyboard_fallback_routes_ascii_and_mixed_utf8_once() {
        use crate::odin_layer::text::{FallbackInjectionPlan, plan_fallback_injection};
        use osk::OverlayAction::{Char, Submit};

        // Test the actual Editor -> protocol planner boundary. Never create a
        // Wayland object, read the clipboard, or deliver a keystroke.
        for (text, mixed) in [("Ab!", false), ("Level 2 玩家!", true), ("你好 Steam", true)] {
            let mut e = Editor::new();
            e.change(Status::Unsupported);
            assert!(e.try_enable_fallback(0.0, true));
            let actions: Vec<_> = text.chars().map(Char).collect();
            assert!(e.apply_actions(&actions));
            assert!(e.take_submission().is_none());
            assert!(e.apply_actions(&[Submit]));
            let result = e.take_submission().expect("single fallback payload");
            assert!(result.wayland_commit.is_none() && result.steamworks_reply.is_none());
            let payload = result.virtual_keyboard_commit.as_deref().unwrap();
            assert_eq!(payload.as_bytes(), text.as_bytes());
            let plan = plan_fallback_injection(payload);
            if mixed {
                // zwlr_data_control_v1: one whole UTF-8 paste, not an ASCII prefix first.
                assert_eq!(plan, Some(FallbackInjectionPlan::ClipboardPaste));
            } else {
                // zwp_virtual_keyboard_v1: one planned stroke per printable character.
                assert_eq!(plan, Some(FallbackInjectionPlan::VirtualKeys(vec![
                    (30, true), (48, false), (2, true),
                ])));
            }
            assert!(e.label().is_none() && e.take_submission().is_none());
        }
    }

    #[test]
    fn w19b_keyboard_empty_fallback_has_no_commit_or_protocol_plan() {
        use crate::odin_layer::text::plan_fallback_injection;
        use osk::OverlayAction::{Backspace, Char, Hide, Submit};

        let mut e = Editor::new();
        assert!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true));
        // Cover both an untouched field and one cleared after editing.
        for edited in [false, true] {
            if edited { assert!(e.apply_actions(&[Char('字'), Backspace])); }
            e.apply_actions(&[Submit]);
            assert!(e.draft.is_empty() && !e.closed && !e.submit);
            assert_eq!(e.label(), Some("text-ready"));
            assert!(e.take_submission().is_none());
        }
        assert!(plan_fallback_injection("").is_none());
        assert!(e.apply_actions(&[Hide]));
        assert!(e.closed && e.label().is_none() && e.take_submission().is_none());
    }

    #[test]
    fn w19b_keyboard_menu_exit_retracts_same_frame_and_discards_held_keys() {
        use osk::OverlayAction::{Char, Submit};

        for menu in [Press::Guide, Press::QuickAccess, Press::ToggleOsk] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences::default()));
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let mut e = Editor::new();
            e.change(Status::Unsupported);
            assert!(e.try_enable_fallback(0.0, true));
            assert!(e.apply_actions(&[Char('旧'), Char('A')]));
            // First paint an actual frame; then latch modifiers and simulate the
            // confirmation being held when the overlay/menu hotkey arrives.
            w07_g11_draw(&ctx, &mut e, screen, 1.0, vec![]);
            e.osk.shift = true;
            e.osk.ctrl = true;
            e.osk.alt = true;
            e.osk.set_confirm_down(true);
            let frame = |editor: &mut Editor, keys: &mut Vec<Press>, time: f64| {
                let raw = egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), focused: true, ..Default::default()
                };
                ctx.run_unrendered(raw, |ui| {
                    editor.frame(ui, screen, 1.0, &Theme::default(), time, keys);
                });
            };
            let mut keys = vec![Press::A, menu, Press::Rt];
            frame(&mut e, &mut keys, 1.1);
            assert!(keys.is_empty() && e.closed && e.label().is_none());
            assert!(e.draft.is_empty() && !e.fallback && !e.submit);
            assert!(!e.osk.shift && !e.osk.ctrl && !e.osk.alt);
            assert!(e.osk.rendered_key_bounds().is_none() && e.take_submission().is_none());

            // Releasing the old confirm and receiving a late focus notification
            // must never type into a replacement field or reopen the retired OSK.
            e.osk.set_confirm_down(false);
            e.change(Status::Active);
            let mut late = vec![Press::A, Press::Rt];
            frame(&mut e, &mut late, 1.2);
            assert!(late.is_empty() && e.closed && e.label().is_none());
            assert!(!e.apply_actions(&[Char('x'), Submit]));
            assert!(e.draft.is_empty() && e.take_submission().is_none());
        }
    }

    #[test]
    fn w9a_timeout_discards_old_presses_then_submits_exact_text_once() {
        use osk::OverlayAction::{Char, Submit};
        let mut e = Editor::new();
        let mut keys = vec![Press::A];
        assert!(!e.poll_wait(0.179, true, &mut keys));
        assert!(keys.is_empty() && !e.can_edit());
        keys.push(Press::A);
        assert!(e.poll_wait(FALLBACK_WAIT_SECS, true, &mut keys));
        assert!(keys.is_empty() && e.draft.is_empty());
        let text = "  Ni\u{597d} e\u{301}  ";
        let mut actions: Vec<_> = text.chars().map(Char).collect();
        actions.push(Submit);
        assert!(e.apply_actions(&actions));
        let result = e.take_submission().unwrap();
        assert!(result.wayland_commit.is_none());
        assert_eq!(result.virtual_keyboard_commit.as_deref(), Some(text));
        assert!(e.take_submission().is_none());
    }

    #[test]
    fn w9a_cancel_wins_on_fallback_boundary_without_touching_original() {
        for dt in [0.179, FALLBACK_WAIT_SECS, 0.181] {
            let mut e = Editor::for_steamworks(SteamworksTextInputRequest {
                app_id: 7, pid: 13, request_id: 9, token: "fixture".into(),
                floating: true, password: false, multiline: false, description: String::new(),
                char_max: 0, existing_text: "field untouched".into(), rect: None,
            });
            let mut keys = vec![Press::A, Press::B];
            assert!(!e.poll_wait(dt, true, &mut keys));
            assert!(keys.is_empty() && e.closed);
            let sub = e.take_submission().unwrap();
            assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
            let reply = sub.steamworks_reply.unwrap();
            assert!(reply.floating && !reply.submitted && reply.text.is_empty());
            assert!(e.take_submission().is_none());
        }
    }

    #[test]
    fn g11_fallback_activation_frame_never_replays_waiting_raw_enter() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let key = |key| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        for skin in ActiveSkin::ALL {
            for status in [Status::Waiting, Status::Unsupported] {
                for (floating, finish) in [(false, 0), (false, 1), (false, 2), (true, 0), (true, 1)] {
                    // finish 0: Escape in the activation frame; 1: Back on a
                    // fresh frame; 2: fresh explicit RT confirms review draft.
                    let ctx = egui::Context::default();
                    ctx.data_mut(|data| {
                        data.insert_temp(Id::unique("aurora_active_skin"), skin);
                        data.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
                            theme: OskThemePreset::SteamDeckDefault, key_hover_haptics: false,
                            ..Default::default()
                        });
                    });
                    let mut e = if floating {
                        Editor::for_steamworks(SteamworksTextInputRequest {
                            app_id: 77, token: "g11-waiting-fixture".into(), pid: 67, request_id: 919,
                            floating: true, password: false, multiline: false, description: String::new(),
                            char_max: 32, existing_text: String::new(), rect: None,
                        })
                    } else {
                        Editor::with_recovered_draft("Review draft".into())
                    };
                    e.change(status);
                    e.osk.instant_menus = true;
                    e.osk.nav_sounds = false;
                    let original = e.draft.clone();
                    let mut keys = vec![Press::A, Press::Rt];
                    let mut events = vec![key(egui::Key::Enter)];
                    if finish == 0 { events.push(key(egui::Key::Escape)); }
                    let paint = |e: &mut Editor, keys: &mut Vec<Press>, events, input_time| {
                        let mut raw = egui::RawInput {
                            screen_rect: Some(screen), time: Some(input_time), focused: true, events,
                            ..Default::default()
                        };
                        let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
                        vp.focused = Some(true);
                        vp.native_pixels_per_point = Some(1.5);
                        ctx.run_unrendered(raw, |ui| {
                            // This is the real paint path. No live host,
                            // environment change, system input or IPC.
                            e.frame_with_wait(ui, screen, 1.0, &Theme::default(), 1.0, keys,
                                |_| (FALLBACK_WAIT_SECS, true));
                        });
                    };
                    paint(&mut e, &mut keys, events, 1.0);
                    assert!(keys.is_empty());
                    if finish != 0 {
                        assert!(e.fallback && !e.closed && !e.submit);
                        assert_eq!(e.draft, original);
                        assert!(e.osk.rendered_key_bounds().is_none());
                        assert_eq!(e.label(), Some(if status == Status::Waiting { "text-waiting" } else { "text-unsupported" }));
                        assert!(e.take_submission().is_none());
                        // A second paint of the same layer time still cannot
                        // interpret the raw Enter as the new keyboard's Send.
                        paint(&mut e, &mut vec![Press::Rt], vec![key(egui::Key::Enter)], 1.01);
                        assert!(!e.closed && e.draft == original);
                        w07_g11_draw(&ctx, &mut e, screen, 1.2, vec![]);
                        assert!(e.osk.rendered_key_bounds().is_some());
                        assert_eq!(e.label(), Some("text-ready"));
                        assert!(!e.closed && e.draft == original);
                        w07_g11_draw(&ctx, &mut e, screen, 1.4,
                            if finish == 2 { vec![Press::Rt] } else { vec![Press::Rt, Press::B] });
                    }
                    assert!(e.closed);
                    let sub = e.take_submission();
                    if finish == 2 {
                        let sub = sub.expect("fresh explicit RT");
                        assert_eq!(sub.virtual_keyboard_commit.as_deref(), Some("Review draft"));
                        assert!(sub.wayland_commit.is_none() && sub.steamworks_reply.is_none());
                    } else if floating {
                        let sub = sub.expect("floating dismissal");
                        assert!(sub.virtual_keyboard_commit.is_none() && sub.wayland_commit.is_none());
                        let reply = sub.steamworks_reply.unwrap();
                        assert_eq!(reply.key.request_id, 919);
                        assert!(reply.floating && !reply.submitted && reply.text.is_empty());
                    } else {
                        assert!(sub.is_none());
                    }
                    assert!(e.take_submission().is_none());
                }
            }
        }
    }

    #[test]
    fn xwayland_fallback_composes_and_respects_protected_or_lost_fields() {
        use osk::OverlayAction::{Char, Submit};

        // Protected, Busy, and Lost fields never enter fallback mode.
        for blocked in [Status::Protected, Status::Busy, Status::Lost] {
            let mut e = Editor::new();
            e.change(blocked);
            assert!(!e.try_enable_fallback(1.0, true));
            assert!(!e.can_edit());
        }

        // Waiting stays in native wait during the initial settle window, then enters fallback.
        let mut e = Editor::new();
        assert!(!e.try_enable_fallback(0.05, true));
        assert!(!e.can_edit());
        assert!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true));
        assert!(e.can_edit());
        assert_eq!(e.label(), Some("text-ready"));

        assert!(e.apply_actions(&[Char('G'), Char('G'), Submit]));
        assert!(e.closed);
        let sub = e.take_submission().expect("fallback submission");
        assert!(sub.wayland_commit.is_none());
        assert_eq!(sub.virtual_keyboard_commit.as_deref(), Some("GG"));
        assert!(sub.steamworks_reply.is_none());
        assert_eq!(e.take_submission(), None);

        // Unsupported XWayland window enters fallback immediately when allowed.
        let mut u = Editor::new();
        u.change(Status::Unsupported);
        assert!(u.try_enable_fallback(0.0, true));
        assert!(u.can_edit());
    }

    #[test]
    fn cancel_steamworks_reply_emits_once_for_modal_and_floating_and_is_idempotent() {
        use osk::OverlayAction::Char;

        assert_eq!(Editor::for_game_layer().qa_trigger(), "manual_toggle");
        assert_eq!(Editor::with_recovered_draft("private".into()).qa_trigger(), "manual_toggle");

        // 1. Modal forced cancel returns submitted=false with original existing_text once.
        let mut modal = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-forced-modal".into(),
            pid: 101,
            request_id: 77,
            floating: false,
            password: false,
            multiline: false,
            description: "Save name".into(),
            char_max: 32,
            existing_text: "Original".into(),
            rect: None,
        });
        assert_eq!(modal.qa_trigger(), "steamworks_modal");
        assert!(modal.apply_actions(&[Char('!')]));
        assert!(!modal.closed);
        assert!(modal.take_submission().is_none());

        let reply = modal.cancel_steamworks_reply().expect("modal cancel reply");
        assert_eq!(reply.key.token, "tok-forced-modal");
        assert_eq!(reply.key.request_id, 77);
        assert_eq!(reply.key.app_id, 553420);
        assert!(!reply.floating);
        assert!(!reply.submitted);
        assert_eq!(reply.text, "Original");
        assert!(modal.closed);
        assert!(modal.draft.is_empty());
        // Idempotent: second cancel or take_submission never double-emits.
        assert_eq!(modal.cancel_steamworks_reply(), None);
        assert_eq!(modal.take_submission(), None);

        // 2. Floating forced cancel returns floating=true, submitted=false once.
        let mut floating = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-forced-float".into(),
            pid: 101,
            request_id: 78,
            floating: true,
            password: false,
            multiline: false,
            description: String::new(),
            char_max: 0,
            existing_text: "ignored".into(),
            rect: Some((0, 0, 200, 40)),
        });
        assert_eq!(floating.qa_trigger(), "steamworks_floating");
        let float_reply = floating.cancel_steamworks_reply().expect("floating cancel reply");
        assert_eq!(float_reply.key.token, "tok-forced-float");
        assert_eq!(float_reply.key.request_id, 78);
        assert_eq!(float_reply.key.app_id, 553420);
        assert!(float_reply.floating);
        assert!(!float_reply.submitted);
        assert!(float_reply.text.is_empty());
        assert_eq!(floating.cancel_steamworks_reply(), None);

        // 3. Explicit game-initiated dismiss consumes steamworks without emitting a reply.
        let mut dismissed = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-dismissed".into(),
            pid: 101,
            request_id: 79,
            floating: true,
            password: false,
            multiline: false,
            description: String::new(),
            char_max: 0,
            existing_text: String::new(),
            rect: None,
        });
        dismissed.dismiss_from_game();
        assert_eq!(dismissed.cancel_steamworks_reply(), None);
        assert_eq!(dismissed.take_submission(), None);

        // 4. Non-Steamworks editor returns None and closes cleanly.
        let mut plain = Editor::new();
        assert_eq!(plain.cancel_steamworks_reply(), None);
        assert!(plain.closed);
    }

    #[test]
    fn multiline_preserves_case_inserts_newlines_and_renders_wrapped_preview() {
        use osk::OverlayAction::{Char, Submit};

        let mut e = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-multi".into(),
            pid: 102,
            request_id: 88,
            floating: false,
            password: false,
            multiline: true,
            description: "Note".into(),
            char_max: 32,
            existing_text: String::new(),
            rect: None,
        });
        assert!(e.is_multiline());

        // Multiline must NOT force uppercase (regression test for apply_overlay_action arg order).
        assert!(e.apply_actions(&[Char('h'), Char('i')]));
        assert_eq!(e.draft, "hi");

        // Shift + Submit inserts a newline instead of submitting the dialog.
        e.osk.shift = true;
        assert!(e.apply_actions(&[Submit]));
        assert!(!e.closed);
        assert!(!e.osk.shift);
        assert_eq!(e.draft, "hi\n");

        // Direct newline char also works; CR normalizes to LF.
        assert!(e.apply_actions(&[Char('l'), Char('2'), Char('\r'), Char('l'), Char('3')]));
        assert_eq!(e.draft, "hi\nl2\nl3");

        // Rendering multiline frame succeeds without panicking.
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut keys = Vec::new();
        ctx.run_unrendered(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            e.frame(ui, screen, 0.72, &theme, 1.0, &mut keys);
        });

        // Plain Submit commits the full multiline text.
        assert!(e.apply_actions(&[Submit]));
        assert!(e.closed);
        let reply = e.take_submission().unwrap().steamworks_reply.unwrap();
        assert!(reply.submitted);
        assert_eq!(reply.text, "hi\nl2\nl3");

        // Single-line editor ignores stray newline characters.
        let mut single = Editor::new();
        single.change(Status::Active);
        assert!(single.apply_actions(&[Char('a'), Char('\n'), Char('b')]));
        assert_eq!(single.draft, "ab");
    }

    #[test]
    fn isolated_game_keyboard_preferences_keep_live_context_priority() {
        let mut cache = OskPrefsCache::new();
        assert!(cache.path.is_none());
        assert_eq!(cache.cached, Some(OskPreferences::default()));
        let ctx = egui::Context::default();
        let live = OskPreferences { opacity_pct: 75, ..Default::default() };
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), live.clone()));
        assert_eq!(cache.resolve(&ctx), live.sanitized());
        assert_eq!(cache.resolve(&egui::Context::default()), OskPreferences::default());
    }

    #[test]
    fn non_zh_locale_pinyin_uses_ctx_prefs_and_mtime_cached_disk_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let prefs_path = tmp.path().join("osk_prefs.json");

        // Write preferences enabling Chinese Pinyin alongside English QWERTY.
        let mut with_pinyin = OskPreferences::default();
        with_pinyin.enabled_languages = vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin];
        with_pinyin.save_to_path(&prefs_path).unwrap();

        // Isolated layer-shell egui::Context without OSK_PREFS_CTX_KEY falls back to disk cache.
        let isolated_ctx = egui::Context::default();
        let mut editor = Editor::new();
        editor.prefs_cache = OskPrefsCache::for_path(prefs_path.clone());
        editor.change(Status::Active);
        editor.sync_osk_preferences(&isolated_ctx);
        // Pinyin is available regardless of UI locale when enabled in OskPreferences.
        assert!(editor.osk.demo_composition().is_some());

        // Password fields strictly disable Pinyin even when enabled in OskPreferences.
        let mut pwd_editor = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "tok-pwd".into(),
            pid: 103,
            request_id: 89,
            floating: false,
            password: true,
            multiline: false,
            description: "Password".into(),
            char_max: 32,
            existing_text: String::new(),
            rect: None,
        });
        pwd_editor.prefs_cache = OskPrefsCache::for_path(prefs_path.clone());
        pwd_editor.sync_osk_preferences(&isolated_ctx);
        assert!(pwd_editor.osk.demo_composition().is_none());

        // Live OSK_PREFS_CTX_KEY takes precedence over disk preferences (e.g. disabling Pinyin).
        let mut en_only = OskPreferences::default();
        en_only.enabled_languages = vec![OskInputLanguage::EnUsQwerty];
        isolated_ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), en_only));
        editor.sync_osk_preferences(&isolated_ctx);
        assert!(editor.osk.demo_composition().is_none());
    }

    #[test]
    fn w52_native_catalog_game_editor_reads_saved_layout_and_emits_exact_unicode() {
        use OskInputLanguage::*;
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (lang, tag, row, col, expected) in [
            (DeDeQwertz, "DeDeQwertz", 2usize, 10usize, "ö"),
            (FrFrAzerty, "FrFrAzerty", 0, 2, "é"),
            (EsEsQwerty, "EsEsQwerty", 2, 10, "ñ"),
        ] {
            let ctx = egui::Context::default();
            let prefs = OskPreferences { enabled_languages: vec![lang], current_layout: Some(lang),
                key_hover_haptics: false, ..Default::default() };
            ctx.data_mut(|data| {
                data.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                data.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs);
            });
            let req = SteamworksTextInputRequest {
                app_id: 25, token: "native-layout-synthetic".into(), pid: 67, request_id: 615,
                floating: false, password: false, multiline: false,
                description: "Synthetic field".into(), char_max: 32, existing_text: String::new(), rect: None,
            };
            let mut editor = Editor::for_steamworks(req);
            editor.osk.instant_menus = true;
            editor.osk.nav_sounds = false;
            w07_g11_draw(&ctx, &mut editor, screen, 1.0, vec![]);
            assert_eq!(editor.qa_language(), tag);
            let key = Id::unique(("bp-osk-k", row, col));
            assert!(editor.osk.focus.exists(key));
            editor.osk.focus.current = Some(key);
            w07_g11_draw(&ctx, &mut editor, screen, 1.2, vec![Press::A]);
            assert_eq!(editor.draft, expected);
            assert!(!editor.osk.composing() && !editor.closed && editor.take_submission().is_none());
        }
    }

    #[test]
    fn w52_new_game_visit_uses_its_overlay_preference_and_retires_old_position_input() {
        use crate::bigpicture::osk_prefs::OskPositionMode::{DockBottom, DockTop};
        let isolated = egui::Context::default();
        let mut prefs = OskPreferences {
            position: DockTop, overlay_position: Some(DockBottom),
            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::RuRu],
            current_layout: Some(OskInputLanguage::RuRu), ..Default::default()
        };
        let mut editor = Editor::for_game_layer();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
        let key = Id::unique(OSK_PREFS_CTX_KEY);
        isolated.data_mut(|data| data.insert_temp(key, prefs.clone()));
        assert!(!editor.sync_osk_preferences(&isolated));
        assert_eq!(editor.qa_language(), "RuRu");
        assert!(!osk::dock_at_top(&editor.osk, screen));

        prefs.position = DockBottom;
        isolated.data_mut(|data| data.insert_temp(key, prefs.clone()));
        assert!(!editor.sync_osk_preferences(&isolated), "desktop position does not move this game");
        prefs.overlay_position = Some(DockTop);
        isolated.data_mut(|data| data.insert_temp(key, prefs.clone()));
        assert!(editor.sync_osk_preferences(&isolated), "retire old game cap coordinates before input dispatch");
        assert!(osk::dock_at_top(&editor.osk, screen));
        let mut reopened = Editor::for_game_layer();
        let next_ctx = egui::Context::default();
        next_ctx.data_mut(|data| data.insert_temp(key, prefs));
        assert!(!reopened.sync_osk_preferences(&next_ctx));
        assert!(osk::dock_at_top(&reopened.osk, screen));
        assert_eq!(reopened.qa_language(), "RuRu");
    }

    #[test]
    fn steam_skin_tokens_match_osk_presets_and_preserve_aurora_default() {
        let theme = Theme::default();

        for preset in [
            OskThemePreset::SteamDeckDefault,
            OskThemePreset::NightShift,
            OskThemePreset::HighContrast,
            OskThemePreset::OdinDark,
        ] {
            let expected = OskSkinColors::for_preset(preset);
            let skin = GameKeyboardSkin::resolve(true, preset, &theme);
            assert!(skin.steam_skin);
            assert_eq!(skin.toast_bg, expected.shell_bg);
            assert_eq!(skin.toast_border, Some(expected.border_subtle));
            assert_eq!(skin.toast_radius, 4.0);
            assert_eq!(skin.toast_text, expected.key_text);
            assert_eq!(skin.bar_bg, expected.shell_bg);
            assert_eq!(skin.bar_seam, Some(expected.border_subtle));
            assert_eq!(skin.header_text, expected.key_text);
            assert_eq!(skin.hint_text, expected.key_secondary_text);
            assert_eq!(skin.field_bg, expected.key_idle);
            assert_eq!(skin.field_radius, 4.0);
            assert_eq!(skin.field_border, Some(expected.key_accent));

            let field_theme = skin.field_theme(&theme);
            assert_eq!(field_theme.text, expected.key_text);
            assert_eq!(field_theme.text_faint, expected.key_secondary_text);
            assert_eq!(field_theme.accent, expected.key_accent);
        }

        let aurora = GameKeyboardSkin::resolve(false, OskThemePreset::HighContrast, &theme);
        assert!(!aurora.steam_skin);
        assert_eq!(aurora.toast_bg, theme.surface);
        assert_eq!(aurora.toast_border, None);
        assert_eq!(aurora.toast_radius, 16.0);
        assert_eq!(aurora.toast_text, theme.text);
        assert_eq!(aurora.bar_bg, theme.bg);
        assert_eq!(aurora.bar_seam, None);
        assert_eq!(aurora.header_text, theme.text);
        assert_eq!(aurora.hint_text, theme.text_dim);
        assert_eq!(aurora.field_bg, theme.surface);
        assert_eq!(aurora.field_radius, 12.0);
        assert_eq!(aurora.field_border, None);

        let aurora_field_theme = aurora.field_theme(&theme);
        assert_eq!(aurora_field_theme.text, theme.text);
        assert_eq!(aurora_field_theme.text_faint, theme.text_faint);
        assert_eq!(aurora_field_theme.accent, theme.accent);
    }

    #[test]
    fn waiting_toast_syncs_osk_theme_preset_under_steam_game_mode() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            let mut prefs = OskPreferences::default();
            prefs.theme = OskThemePreset::HighContrast;
            d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs);
        });
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));

        let mut e = Editor::new();
        e.change(Status::Protected);
        let mut keys = Vec::new();
        ctx.run_unrendered(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            e.frame(ui, screen, 0.72, &theme, 1.0, &mut keys);
        });

        assert!(!e.closed);
        assert_eq!(e.osk.theme_preset, OskThemePreset::HighContrast);
    }

    /// Synthetic game requests only. Drive the production painter and input
    /// gates; no game, Wayland endpoint, external focus or RPC is constructed.
    fn m29d_modal(text: &str, multiline: bool, password: bool, request_id: u64) -> Editor {
        let mut ed = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 1, token: "fixture".into(), pid: 1, request_id,
            floating: false, password, multiline, description: String::new(),
            char_max: 512, existing_text: text.into(), rect: None,
        });
        ed.osk.instant_menus = true;
        ed.osk.nav_sounds = false;
        ed
    }

    #[allow(clippy::too_many_arguments)]
    fn m29d_frame(ctx: &egui::Context, ed: &mut Editor, scale: f32, now: f64,
        mut keys: Vec<Press>, events: Vec<egui::Event>, clip: Option<Rect>) -> egui::FullOutput {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            // A supported nondefault scale uses the supplied host scale; the
            // production Steam skin and its actual dock remain active.
            d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY),
                OskPreferences { scale_pct: 110, ..OskPreferences::default() });
        });
        ctx.run_unrendered(egui::RawInput { screen_rect: Some(screen), time: Some(now),
            focused: true, events, ..Default::default() }, |ui| {
            if let Some(clip) = clip { ui.set_clip_rect(clip); }
            ed.frame(ui, screen, scale, &Theme::default(), now, &mut keys);
        })
    }

    // Ask the primitive actually painted, not a reconstruction using scale,
    // panel size, assumed glyph width, or an independent wrap algorithm.
    fn m29d_previous_stop(out: &egui::FullOutput, text: &str, previous_row: bool)
        -> (usize, egui::Pos2, usize)
    {
        let (shape, clip) = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == text => Some((t, s.clip_rect.shrink(5.0))),
            _ => None,
        }).expect("painted ordinary draft");
        let total = text.chars().count();
        let pos = |index| shape.pos + shape.galley.pos_from_cursor(
            egui::text::CCursor::new(index)).center().to_vec2();
        // Avoid selecting a point shared by two stops at a wrap, or an
        // interior scalar of a combined grapheme. The expected scalar comes
        // independently from pos_from_cursor, not from the hit-testing code.
        let (i, at) = (1..total).filter_map(|i| {
            let at = pos(i);
            let next = pos(i + 1);
            let prev = pos(i - 1);
            let distinct = (next.y - at.y).abs() < 0.01 && next.x > at.x + 0.1;
            let before = (prev.y - at.y).abs() < 0.01 && at.x > prev.x + 0.1;
            (distinct && before && clip.contains(at) && (!previous_row || at.y < pos(total).y - 1.0))
                .then_some((i, at))
        }).next().expect("visible earlier shaped stop");
        (i, at, shape.galley.rows.len())
    }

    #[test]
    fn m29d_real_paint_taps_select_earlier_visible_rows_and_scrolled_single_line_without_submit() {
        // The same long source row is wrapped at two different effective scales.
        let long = "mix abc ".repeat(25);
        let mut row_counts = Vec::new();
        for (text, multi, scale) in [
            ("Cafe\u{301}\nsecond", true, 1.0), (long.as_str(), true, 0.76),
            (long.as_str(), true, 1.30), (long.as_str(), false, 1.0),
        ] {
            let ctx = egui::Context::default();
            let mut ed = m29d_modal(text, multi, false, 1);
            m29d_frame(&ctx, &mut ed, scale, 1.0, vec![], vec![], None);
            let out = m29d_frame(&ctx, &mut ed, scale, 1.3, vec![], vec![], None);
            let (i, at, rows) = m29d_previous_stop(&out, text, multi);
            if multi && text == long { row_counts.push(rows); }
            if !multi { assert!(i > 1, "long single line must actually scroll"); }
            let end = ed.osk.caret;
            m29d_frame(&ctx, &mut ed, scale, 1.4, vec![Press::Rt], g11_touch(at, true), None);
            assert_eq!(ed.osk.caret, end);
            assert!(!ed.closed && ed.take_submission().is_none());
            m29d_frame(&ctx, &mut ed, scale, 1.5, vec![Press::Rt], g11_touch(at, false), None);
            assert_eq!((ed.draft.as_str(), ed.osk.caret), (text, i));
            assert!(!ed.closed && ed.take_submission().is_none());
            // Subsequent physical text uses that exact caret; tap itself didn't edit.
            m29d_frame(&ctx, &mut ed, scale, 1.6, vec![], vec![egui::Event::Text("!".into())], None);
            let mut expected = text.to_owned();
            let byte = text.char_indices().nth(i).map_or(text.len(), |(at, _)| at);
            expected.insert(byte, '!');
            assert_eq!(ed.draft, expected);
        }
        assert_eq!(row_counts.len(), 2);
        assert!(row_counts[0] < row_counts[1], "the scales must exercise different wrapping");
    }

    #[test]
    fn m29d_occlusion_replacement_and_b_cancel_retire_caret_and_rt() {
        for mode in 0..3 {
            let ctx = egui::Context::default();
            let text = "fixture only";
            let mut ed = m29d_modal(text, false, false, 1);
            m29d_frame(&ctx, &mut ed, 1.0, 1.0, vec![], vec![], None);
            let out = m29d_frame(&ctx, &mut ed, 1.0, 1.3, vec![], vec![], None);
            let (_, at, _) = m29d_previous_stop(&out, text, false);
            m29d_frame(&ctx, &mut ed, 1.0, 1.4, vec![], g11_touch(at, true), None);
            assert!(ed.draft_touch.is_some());
            if mode == 1 {
                ed.dismiss_from_game();
                ed = m29d_modal(text, false, false, 2);
            }
            // Clip out the old field for one release, or replace the request
            // with identical text/geometry. Neither can transfer input.
            let clip = (mode == 0).then(|| Rect::from_min_size(pos2(0.0, 0.0), vec2(30.0, 30.0)));
            let keys = if mode == 2 { vec![Press::Rt, Press::B] } else { vec![Press::Rt] };
            m29d_frame(&ctx, &mut ed, 1.0, 1.5, keys, g11_touch(at, false), clip);
            if mode == 2 {
                assert!(ed.closed);
                let reply = ed.take_submission().unwrap().steamworks_reply.unwrap();
                assert!(!reply.submitted && reply.text == text);
            } else {
                assert!(!ed.closed && ed.take_submission().is_none());
                assert_eq!(ed.draft, text);
                assert_eq!(ed.osk.caret, text.chars().count());
            }
        }
    }

    fn w53_game_frame(ctx:&egui::Context,ed:&mut Editor,scale:f32,now:f64,mut keys:Vec<Press>,
        events:Vec<egui::Event>,language:OskInputLanguage) -> egui::FullOutput {
        use OskInputLanguage::{EnUsQwerty,ZhCnPinyin};
        ctx.data_mut(|d|{
            d.insert_temp(Id::unique("aurora_active_skin"),crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
            d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY),OskPreferences{
                enabled_languages:vec![ZhCnPinyin,EnUsQwerty],current_layout:Some(language),..Default::default()
            });
        });
        let screen=Rect::from_min_size(pos2(0.,0.),vec2(1280.,720.));
        let mut raw=egui::RawInput{screen_rect:Some(screen),time:Some(now),focused:true,events,..Default::default()};
        let viewport=raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        viewport.native_pixels_per_point=Some(scale);viewport.focused=Some(true);
        // TestUi uses the Context's real resident texture consumer for every
        // prewarm/visible/return frame. Actual Editor::frame→frame_with_wait.
        ctx.run_unrendered(raw,|ui| ed.frame(ui,screen,scale,&Theme::default(),now,&mut keys))
    }

    fn w53_native_fixture(text:&str)->Editor {
        let mut ed=Editor::for_game_layer();assert!(ed.change(Status::Active));
        ed.draft=text.into();ed.osk.caret=text.chars().count();
        ed.osk.instant_menus=true;ed.osk.nav_sounds=false;ed
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m31g_native_second_touch_retires_game_draft_caret() {
        use crate::odin_layer::GameSeatFixture;
        use OskInputLanguage::{EnUsQwerty, ZhCnPinyin};
        let text = "local \u{754c} sample";
        let end = text.chars().count();
        let unchanged = |ed: &mut Editor, caret| {
            assert_eq!((ed.draft.as_str(), ed.osk.caret, ed.osk.selected_all), (text, caret, false));
            assert!(!ed.closed && ed.take_submission().is_none(), "tap or stale RT submitted");
        };
        for (language, expected_lang) in [(ZhCnPinyin, "ZhCnPinyin"), (EnUsQwerty, "EnUsQwerty")] {
            for scale in [1.0, 1.5] {
                let ctx = egui::Context::default();
                let mut ed = w53_native_fixture(text);
                let mut seat = GameSeatFixture::default();
                let mut now = 1.0;
                let mut frame = |ed: &mut Editor, keys, native: Vec<egui::Event>| {
                    now += 0.1;
                    let events = native.into_iter()
                        .map(|e| super::super::scale_input_event(e, scale)).collect();
                    w53_game_frame(&ctx, ed, scale, now, keys, events, language)
                };
                for _ in 0..3 { frame(&mut ed, vec![], vec![]); }
                let out = frame(&mut ed, vec![], vec![]);
                assert_eq!(ed.qa_language(), expected_lang);
                let (earlier, at, _) = m29d_previous_stop(&out, text, false);
                let px = pos2(at.x * scale, at.y * scale);
                let other = px + vec2(10.0, 5.0);

                frame(&mut ed, vec![], seat.down(10, px));
                assert!(ed.draft_touch.is_some(), "the actual ink captured the first press");
                frame(&mut ed, vec![Press::Rt], seat.down(11, other));
                assert!(ed.draft_touch.is_none());
                unchanged(&mut ed, end);
                frame(&mut ed, vec![Press::Rt], seat.up(10));
                unchanged(&mut ed, end);
                frame(&mut ed, vec![Press::Rt], seat.up(11));
                unchanged(&mut ed, end);

                // Entire overlap may arrive between renders, with no prior capture.
                let mut burst = seat.down(12, px);
                burst.extend(seat.down(13, other));
                burst.extend(seat.up(12));
                burst.extend(seat.up(13));
                frame(&mut ed, vec![Press::Rt], burst);
                unchanged(&mut ed, end);

                // In contrast, a subsequent real single-finger Up followed by
                // normal Gone moves the caret without committing the draft.
                frame(&mut ed, vec![], seat.down(10, px));
                frame(&mut ed, vec![Press::Rt], seat.up(10));
                unchanged(&mut ed, earlier);

                // Cancel/reopen with identical text and geometry cannot adopt
                // the held caret. Deliver the old Ups (and controller RT) to
                // the new editor; the shared per-context hold fence drains it.
                frame(&mut ed, vec![], vec![]);
                frame(&mut ed, vec![], seat.down(20, px));
                assert!(ed.draft_touch.is_some());
                frame(&mut ed, vec![], seat.down(21, other));
                frame(&mut ed, vec![Press::B], vec![]);
                assert!(ed.closed && ed.take_submission().is_none());
                ed = w53_native_fixture(text);
                let mut late = seat.up(20);
                late.extend(seat.up(21));
                frame(&mut ed, vec![Press::Rt], late);
                unchanged(&mut ed, end);

                // A real wl_touch Cancel balances immediately; subsequent Ups
                // are not releases in the replacement's next touch sequence.
                for _ in 0..2 { frame(&mut ed, vec![], vec![]); }
                frame(&mut ed, vec![], seat.down(30, px));
                frame(&mut ed, vec![], seat.down(31, other));
                frame(&mut ed, vec![Press::Rt], seat.cancel());
                unchanged(&mut ed, end);
                assert!(seat.up(30).is_empty() && seat.up(31).is_empty());
                frame(&mut ed, vec![], seat.down(32, px));
                frame(&mut ed, vec![], seat.up(32));
                unchanged(&mut ed, earlier);
            }
        }
    }

    #[test]
    fn w53_game_draft_backspace_repeat_stays_in_local_preedit_domain() {
        use super::super::super::osk_draft_text::tests::backspace;
        use OskInputLanguage::{EnUsQwerty,ZhCnPinyin};
        use egui::{Event,Key,Modifiers};
        for scale in [1.0,1.5] {
            let ctx=egui::Context::default();
            let original="前👩‍💻尾";
            let mut ed=w53_native_fixture(original);
            let mut now=1.0;
            let mut frame=|ed:&mut Editor,keys,events,language| { now+=0.2;w53_game_frame(&ctx,ed,scale,now,keys,events,language); };
            for _ in 0..4 {frame(&mut ed,vec![],vec![],ZhCnPinyin);}
            ed.osk.focus.current=Some(Id::unique(("bp-osk-k",3usize,6usize)));
            frame(&mut ed,vec![Press::A],vec![],ZhCnPinyin);
            assert_eq!(ed.osk.demo_composition().map(|(s,_)|s),Some("n"));
            let cursor=ed.osk.caret;
            frame(&mut ed,vec![],vec![backspace(true,false)],ZhCnPinyin);
            assert!(!ed.osk.composing());
            for _ in 0..2 {
                frame(&mut ed,vec![Press::Rt],vec![backspace(true,true)],ZhCnPinyin);
                assert_eq!((ed.draft.as_str(),ed.osk.caret,ed.osk.selected_all),(original,cursor,false));
                assert!(!ed.closed && ed.take_submission().is_none());
            }
            frame(&mut ed,vec![],vec![],EnUsQwerty);
            frame(&mut ed,vec![],vec![],ZhCnPinyin);
            frame(&mut ed,vec![Press::Rt],vec![backspace(true,true)],ZhCnPinyin);
            assert_eq!(ed.draft,original);assert!(ed.take_submission().is_none());
            frame(&mut ed,vec![],vec![backspace(false,false)],ZhCnPinyin);
            frame(&mut ed,vec![],vec![Event::Key{key:Key::Backspace,physical_key:None,pressed:true,
                repeat:false,modifiers:Modifiers{shift:true,..Modifiers::NONE}}],ZhCnPinyin);
            frame(&mut ed,vec![Press::Rt],vec![backspace(true,true)],ZhCnPinyin);
            assert_eq!(ed.draft,original);
            frame(&mut ed,vec![],vec![backspace(false,false)],ZhCnPinyin);
            frame(&mut ed,vec![],vec![backspace(true,false)],ZhCnPinyin);
            assert_eq!(ed.draft,"前👩‍💻");
            frame(&mut ed,vec![],vec![backspace(true,true)],ZhCnPinyin);
            assert_eq!(ed.draft,"前","entire ZWJ cluster deleted by fresh committed-text hold");
            frame(&mut ed,vec![],vec![backspace(false,false)],ZhCnPinyin);
            ed.draft=original.into();ed.osk.caret=original.chars().count();
            frame(&mut ed,vec![],vec![],ZhCnPinyin);
            ed.osk.focus.current=Some(Id::unique(("bp-osk-k",3usize,6usize)));
            frame(&mut ed,vec![Press::A],vec![],ZhCnPinyin);
            frame(&mut ed,vec![],vec![],ZhCnPinyin);
            ed.osk.focus.current=Some(Id::unique(("bp-osk-k",1usize,8usize)));
            frame(&mut ed,vec![Press::A],vec![],ZhCnPinyin);
            assert_eq!(ed.osk.demo_composition().map(|(s,_)|s),Some("ni"));
            frame(&mut ed,vec![],vec![backspace(true,false)],ZhCnPinyin);
            assert_eq!(ed.osk.demo_composition().map(|(s,_)|s),Some("n"));
            frame(&mut ed,vec![Press::Rt],vec![backspace(true,true)],ZhCnPinyin);
            assert!(!ed.osk.composing());
            frame(&mut ed,vec![Press::Rt],vec![backspace(true,true)],ZhCnPinyin);
            assert_eq!(ed.draft,original);assert!(ed.take_submission().is_none());
            ed.cancel(); let mut replacement=w53_native_fixture(original);
            frame(&mut replacement,vec![Press::Rt],vec![backspace(true,true)],ZhCnPinyin);
            frame(&mut replacement,vec![Press::Rt],vec![backspace(true,true)],ZhCnPinyin);
            assert_eq!(replacement.draft,original);assert!(replacement.take_submission().is_none());
        }
    }

    #[test]
    fn w53_rejected_physical_literal_preserves_game_preedit_and_limit_receipt() {
        use OskInputLanguage::ZhCnPinyin;
        use egui::{Event,ImeEvent};
        for scale in [1.0,1.5] {
            for platform in [false,true] {
                let ctx=egui::Context::default();
                let original=format!("{}e\u{301}","a".repeat(MAX_CHARS-3));
                let mut ed=w53_native_fixture(&original);
                let mut now=1.0;
                let mut frame=|ed:&mut Editor,keys,events| {now+=0.2;
                    w53_game_frame(&ctx,ed,scale,now,keys,events,ZhCnPinyin);};
                for _ in 0..4 {frame(&mut ed,vec![],vec![]);}
                ed.osk.focus.current=Some(Id::unique(("bp-osk-k",3usize,6usize)));
                frame(&mut ed,vec![Press::A],vec![]);
                frame(&mut ed,vec![],vec![]);
                ed.osk.focus.current=Some(Id::unique(("bp-osk-k",1usize,8usize)));
                frame(&mut ed,vec![Press::A],vec![]);
                assert_eq!(ed.osk.demo_composition().map(|(s,_)|s),Some("ni"));
                let page=ed.osk.demo_composition().unwrap().1;
                let cursor=ed.osk.caret;
                if platform {frame(&mut ed,vec![],vec![super::super::super::osk_draft_text::tests::preedit("candidate")]);}
                let mut events=vec![Event::Text("🧪Z".into())];
                if platform {events.insert(0,Event::Ime(ImeEvent::Commit("🧪Z".into())));}
                frame(&mut ed,vec![Press::Rt],events);
                assert_eq!(ed.draft,original);
                assert_eq!(ed.osk.demo_composition(),Some(("ni",page)));
                assert_eq!((ed.osk.caret,ed.osk.selected_all),(cursor,false));
                assert!(ed.too_long && !ed.closed && ed.take_submission().is_none());
                frame(&mut ed,vec![],vec![]);
                assert!(ed.too_long,"empty action batch must preserve the actual limit warning");
                frame(&mut ed,vec![],vec![Event::Text("Z".into())]);
                assert_eq!(ed.draft,format!("{original}Z"));
                assert!(!ed.osk.composing() && !ed.too_long && ed.take_submission().is_none());
            }
        }
    }

    #[test]
    fn m29d_physical_order_in_editor_frames_and_private_ime_fences() {
        use super::super::super::osk_draft_text::tests::{backspace, enter, preedit};
        use egui::{Event, ImeEvent};
        for reverse in [false, true] {
            let ctx = egui::Context::default();
            let mut ed = m29d_modal("ab", false, false, 1);
            m29d_frame(&ctx, &mut ed, 1.0, 1.0, vec![], vec![], None);
            m29d_frame(&ctx, &mut ed, 1.0, 1.3, vec![], vec![], None);
            let mut edits = vec![backspace(true, false), Event::Text("c".into())];
            if reverse { edits.reverse(); }
            edits.extend([enter(), backspace(false, false)]);
            m29d_frame(&ctx, &mut ed, 1.0, 1.4, vec![Press::Rt], edits, None);
            let expected = if reverse { "ab" } else { "ac" };
            assert_eq!(ed.draft, expected);
            assert!(!ed.closed && ed.take_submission().is_none());
            m29d_frame(&ctx, &mut ed, 1.0, 1.5, vec![], vec![preedit("x")], None);
            m29d_frame(&ctx, &mut ed, 1.0, 1.6, vec![Press::Rt], vec![backspace(true, false),
                Event::Ime(ImeEvent::Commit("z".into())), Event::Text("z".into()), enter()], None);
            assert_eq!(ed.draft, format!("{expected}z"));
            assert!(!ed.closed && ed.take_submission().is_none());
        }
        let ctx = egui::Context::default();
        let mut ed = m29d_modal("private fixture", false, true, 1);
        m29d_frame(&ctx, &mut ed, 1.0, 1.0, vec![], vec![], None);
        let before = ed.draft.clone();
        m29d_frame(&ctx, &mut ed, 1.0, 1.3, vec![], vec![
            backspace(true, false), Event::Text("c".into()), enter()], None);
        assert_eq!(ed.draft, before);
        assert!(!ed.closed && ed.take_submission().is_none());
    }

    #[test]
    fn w11_osk_real_game_multiline_shift_enter_and_competing_rt_do_not_submit() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use egui::{Event, Key, Modifiers};
        for multiline in [false, true] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let mut ed = Editor::for_steamworks(SteamworksTextInputRequest {
                app_id: 1, token: "synthetic".into(), pid: 1, request_id: 1,
                floating: false, password: false, multiline, description: String::new(),
                char_max: 32, existing_text: "a\u{301}".into(), rect: None,
            });
            ed.osk.instant_menus = true;
            ed.osk.nav_sounds = false;
            let edge = |pressed, repeat| Event::Key {
                key: Key::Enter, physical_key: None, pressed, repeat,
                modifiers: Modifiers { shift: true, ..Modifiers::NONE },
            };
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 1.0, vec![], vec![]);
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 1.2, vec![Press::Rt], vec![edge(true, false)]);
            assert_eq!(ed.draft, if multiline { "a\u{301}\n" } else { "a\u{301}" });
            assert!(!ed.closed && ed.take_submission().is_none());
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 1.3, vec![Press::Rt], vec![edge(true, true)]);
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 1.4, vec![Press::Rt], vec![edge(false, false)]);
            assert!(!ed.closed && ed.take_submission().is_none());
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 1.5, vec![Press::X, Press::Rt], vec![]);
            assert_eq!(ed.draft, if multiline { "a\u{301}" } else { "" });
            assert!(!ed.closed && ed.take_submission().is_none());
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 1.6, vec![Press::B], vec![]);
            assert!(ed.closed);
            let reply = ed.take_submission().unwrap().steamworks_reply.unwrap();
            assert!(!reply.submitted && reply.text == "a\u{301}");
        }
    }

    #[test]
    fn g11_01_ceshi_pinyin_english_switch_and_physical_ime_across_all_routes() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use egui::{Event, ImeEvent, Key, Modifiers};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let enter_down = || Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let enter_up = || Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let bs_down = || Event::Key {
            key: Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let bs_up = || Event::Key {
            key: Key::Backspace,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        };

        // 1. All three routes: Modal, Floating, and Manual Guide+X (fallback).
        for route in [0u8, 1, 2] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                d.insert_temp(
                    Id::unique(OSK_PREFS_CTX_KEY),
                    OskPreferences {
                        enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                        theme: OskThemePreset::SteamDeckDefault,
                        key_hover_haptics: false,
                        ..Default::default()
                    },
                );
            });
            let mut ed = match route {
                0 => Editor::for_steamworks(SteamworksTextInputRequest {
                    app_id: 553420,
                    token: "g11-modal".into(),
                    pid: 42,
                    request_id: 701,
                    floating: false,
                    password: false,
                    multiline: false,
                    description: "Name".into(),
                    char_max: 16,
                    existing_text: String::new(),
                    rect: None,
                }),
                1 => {
                    let mut e = Editor::for_steamworks(SteamworksTextInputRequest {
                        app_id: 553420,
                        token: "g11-float".into(),
                        pid: 42,
                        request_id: 702,
                        floating: true,
                        password: false,
                        multiline: false,
                        description: String::new(),
                        char_max: 16,
                        existing_text: String::new(),
                        rect: None,
                    });
                    e.change(Status::Active);
                    e
                }
                _ => {
                    let mut e = Editor::for_game_layer();
                    assert!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true));
                    e
                }
            };
            ed.osk.instant_menus = true;
            ed.osk.nav_sounds = false;

            let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
            // Compose "ceshi" -> "测试" via OSK keys.
            for (i, &(row, col)) in [(3usize, 3usize), (1, 3), (2, 2), (2, 6), (1, 8)].iter().enumerate() {
                ed.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.2 + i as f64 * 0.2, vec![Press::A]);
            }
            assert_eq!(ed.osk.demo_composition(), Some(("ceshi", 1)));
            assert!(ed.draft.is_empty());
            // Candidate pick commits "测试", clears preedit, and does NOT submit.
            let _ = w07_g11_draw(&ctx, &mut ed, screen, 2.4, vec![Press::Rt]);
            assert_eq!(ed.draft, "测试");
            assert!(!ed.osk.composing() && !ed.closed && ed.take_submission().is_none());

            // Switch ZH -> EN, latch Shift + Caps, type "Q", switch back EN -> ZH, verify Pinyin works immediately.
            ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 4usize, 1usize)));
            let _ = w07_g11_draw(&ctx, &mut ed, screen, 2.6, vec![Press::A]);
            assert!(ed.osk.demo_composition().is_none());
            ed.osk.shift = true;
            ed.osk.caps = true;
            ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 4usize, 1usize)));
            let _ = w07_g11_draw(&ctx, &mut ed, screen, 2.8, vec![Press::A]);
            assert!(ed.osk.demo_composition().is_some());
            assert!(!ed.osk.shift && !ed.osk.caps);

            // Platform IME preedit blocks Enter; atomic commit appends "qa" and blocks same-frame Enter;
            // oversized IME commit sets too_long atomically without mutating draft.
            let _ = g11_frame_with_events(
                &ctx,
                &mut ed,
                screen,
                3.0,
                vec![Press::Rt],
                vec![
                    Event::Ime(ImeEvent::Preedit { text: "qa".into(), active_range_chars: None }),
                    enter_down(),
                    enter_up(),
                ],
            );
            assert_eq!(ed.draft, "测试");
            assert!(!ed.closed);
            let _ = g11_frame_with_events(
                &ctx,
                &mut ed,
                screen,
                3.2,
                vec![Press::Rt],
                vec![Event::Ime(ImeEvent::Commit("qax".into())), enter_down(), enter_up()],
            );
            assert_eq!(ed.draft, "测试qax");
            assert!(!ed.closed);
            // Physical Backspace fixes typo without submitting on same frame.
            let _ = g11_frame_with_events(
                &ctx,
                &mut ed,
                screen,
                3.4,
                vec![Press::Rt],
                vec![bs_down(), bs_up(), enter_down(), enter_up()],
            );
            assert_eq!(ed.draft, "测试qa");
            assert!(!ed.closed);
            // Oversized commit leaves draft intact across both Steamworks char_max and manual MAX_CHARS.
            let oversized = "x".repeat(ed.effective_max_chars() + 1);
            let _ = g11_frame_with_events(
                &ctx,
                &mut ed,
                screen,
                3.6,
                vec![],
                vec![Event::Ime(ImeEvent::Commit(oversized))],
            );
            assert!(ed.too_long && ed.draft == "测试qa");
            // Clear too_long via valid edit, then confirm cleanly on next frame.
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 3.8, vec![], vec![Event::Text("1".into())]);
            assert!(!ed.too_long && ed.draft == "测试qa1");
            let _ = g11_frame_with_events(&ctx, &mut ed, screen, 4.0, vec![], vec![enter_down(), enter_up()]);
            assert!(ed.closed);
            let sub = ed.take_submission().expect("single terminal submission");
            match route {
                0 => {
                    let reply = sub.steamworks_reply.unwrap();
                    assert!(!reply.floating && reply.submitted && reply.text == "测试qa1");
                    assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
                }
                1 => {
                    assert_eq!(sub.wayland_commit.as_deref(), Some("测试qa1"));
                    let reply = sub.steamworks_reply.unwrap();
                    assert!(reply.floating && !reply.submitted && reply.text.is_empty());
                }
                _ => {
                    assert_eq!(sub.virtual_keyboard_commit.as_deref(), Some("测试qa1"));
                    assert!(sub.wayland_commit.is_none() && sub.steamworks_reply.is_none());
                }
            }
            assert!(ed.take_submission().is_none());
        }

        // 2. Password fields strictly discard physical text/IME.
        let ctx = egui::Context::default();
        let mut pwd = Editor::for_steamworks(SteamworksTextInputRequest {
            app_id: 553420,
            token: "g11-pwd".into(),
            pid: 42,
            request_id: 703,
            floating: false,
            password: true,
            multiline: false,
            description: "PIN".into(),
            char_max: 8,
            existing_text: String::new(),
            rect: None,
        });
        pwd.osk.instant_menus = true;
        pwd.osk.nav_sounds = false;
        let _ = g11_frame_with_events(&ctx, &mut pwd, screen, 1.0, vec![], vec![Event::Text("secret".into())]);
        assert!(pwd.draft.is_empty() && !pwd.closed);
    }

    #[test]
    fn g11_02_chat_b_cancel_during_preedit_and_post_candidate_zero_injection() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use client::ipc::protocol::GameEvent;
        use egui::{Event, ImeEvent, Key, Modifiers};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let enter_down = || Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let enter_up = || Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for skin in ActiveSkin::ALL {
            for route in [0u8, 1, 2] {
                for mid_preedit in [true, false] {
                    let ctx = egui::Context::default();
                    ctx.data_mut(|d| {
                        d.insert_temp(Id::unique("aurora_active_skin"), skin);
                        d.insert_temp(
                            Id::unique(OSK_PREFS_CTX_KEY),
                            OskPreferences {
                                enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                                theme: OskThemePreset::SteamDeckDefault,
                                key_hover_haptics: false,
                                ..Default::default()
                            },
                        );
                    });
                    let original = "qa_chat_orig";
                    let mut ed = match route {
                        0 => Editor::for_steamworks(SteamworksTextInputRequest {
                            app_id: 553420,
                            token: "g11-chat-modal".into(),
                            pid: 88,
                            request_id: 801,
                            floating: false,
                            password: false,
                            multiline: false,
                            description: "Chat".into(),
                            char_max: 64,
                            existing_text: original.into(),
                            rect: None,
                        }),
                        1 => {
                            let mut e = Editor::for_steamworks(SteamworksTextInputRequest {
                                app_id: 553420,
                                token: "g11-chat-float".into(),
                                pid: 88,
                                request_id: 802,
                                floating: true,
                                password: false,
                                multiline: false,
                                description: String::new(),
                                char_max: 64,
                                existing_text: String::new(),
                                rect: None,
                            });
                            e.change(Status::Active);
                            e
                        }
                        _ => {
                            let mut e = Editor::for_game_layer();
                            e.change(Status::Active);
                            e
                        }
                    };
                    ed.osk.instant_menus = true;
                    ed.osk.nav_sounds = false;

                    let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
                    for (i, &(row, col)) in [(3usize, 3usize), (1, 3), (2, 2), (2, 6), (1, 8)].iter().enumerate() {
                        ed.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                        let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.2 + i as f64 * 0.2, vec![Press::A]);
                    }
                    assert_eq!(ed.osk.demo_composition(), Some(("ceshi", 1)));
                    if !mid_preedit {
                        let _ = w07_g11_draw(&ctx, &mut ed, screen, 2.4, vec![Press::Rt]);
                        assert!(ed.draft.ends_with("测试") && !ed.osk.composing());
                    }

                    // Single B cancels the entire keyboard immediately even when racing RT, Enter, and IME preedit.
                    let _ = g11_frame_with_events(
                        &ctx,
                        &mut ed,
                        screen,
                        2.6,
                        vec![Press::Rt, Press::B],
                        vec![
                            Event::Ime(ImeEvent::Preedit { text: "z".into(), active_range_chars: None }),
                            enter_down(),
                            enter_up(),
                        ],
                    );
                    assert!(ed.closed && ed.label().is_none() && ed.draft.is_empty() && !ed.osk.composing());
                    let sub = ed.take_submission();
                    match route {
                        0 => {
                            let sub = sub.expect("modal cancel reply");
                            assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
                            let reply = sub.steamworks_reply.unwrap();
                            assert!(!reply.floating && !reply.submitted && reply.text == original);
                            let ipc = client::ingame::TextInputResult {
                                app_id: reply.key.app_id,
                                floating: false,
                                submitted: reply.submitted,
                                text: reply.text,
                            }
                            .into_ipc_event(reply.key.request_id);
                            assert!(matches!(
                                ipc,
                                GameEvent::GamepadTextInputDismissed { request_id: 801, submitted: false, ref text, .. } if text.is_empty()
                            ));
                        }
                        1 => {
                            let sub = sub.expect("floating dismiss reply");
                            assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
                            let reply = sub.steamworks_reply.unwrap();
                            assert!(reply.floating && !reply.submitted && reply.text.is_empty());
                        }
                        _ => {
                            assert!(sub.is_none(), "manual B cancel must emit zero injection and zero callback");
                        }
                    }
                    // No late replay after dismissal.
                    let _ = g11_frame_with_events(
                        &ctx,
                        &mut ed,
                        screen,
                        2.8,
                        vec![Press::Rt, Press::B],
                        vec![enter_down(), enter_up()],
                    );
                    assert!(ed.take_submission().is_none() && ed.cancel_steamworks_reply().is_none());
                }
            }
        }
    }

    #[test]
    fn m44z_game_draft_percent_restores_exact_painted_keyboard_seam() {
        use crate::bigpicture::{osk_prefs::OskPositionMode, steam_skin_switch::ActiveSkin};
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920., 1080.));
        for dock in [OskPositionMode::DockBottom, OskPositionMode::DockTop] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let mut ed = Editor::for_game_layer();
            assert!(ed.change(Status::Active));
            ed.osk.instant_menus = true;
            ed.osk.nav_sounds = false;
            let mut heights = Vec::new();
            for (i, pct) in [95, 100, 105, 100].into_iter().enumerate() {
                let prefs = OskPreferences { scale_pct: pct, position: dock, overlay_position: Some(dock),
                    opacity_pct: 100, key_hover_haptics: false, current_layout: Some(OskInputLanguage::EnUsQwerty),
                    enabled_languages: vec![OskInputLanguage::EnUsQwerty], ..Default::default() };
                ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs));
                let host = 1.7665;
                for step in 0..2 {
                    let now = 1.0 + i as f64 + step as f64 * 0.2;
                    let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default() };
                    let vp = raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
                    vp.native_pixels_per_point = Some(1.0);
                    vp.focused = Some(true);
                    let mut out = ctx.run_ui(raw, |ui| ed.frame(ui, screen, host, &Theme::default(), now, &mut vec![]));
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    if step == 0 { continue; }
                    let top = dock == OskPositionMode::DockTop;
                    let h = osk::overlay_height_for_ctx(&ctx, screen, host, &ed.osk);
                    let unit = 1.42 * (f32::from(pct) / 100.0);
                    assert!((h - 239.0 * unit).abs() < 0.002);
                    let band = draft_band(screen, h, 92.0 * 1.42, top, None, 1.42).unwrap();
                    let shell = Rect::from_min_size(pos2(screen.center().x - (1280.0 * unit).min(screen.width()) / 2.0,
                        if top { screen.top() } else { screen.bottom() - h }), vec2((1280.0 * unit).min(screen.width()), h));
                    let color = OskSkinColors::for_preset(OskThemePreset::SteamDeckDefault).shell_bg;
                    for want in [band, shell] {
                        assert!(out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Rect(r)
                            if r.fill == color && r.rect.min.distance(want.min) < 0.004 && r.rect.max.distance(want.max) < 0.004)),
                            "missing painted draft or shell: {pct}% {dock:?} {want:?}");
                    }
                    assert!((if top { band.top() - shell.bottom() } else { shell.top() - band.bottom() }).abs() < 0.002);
                    heights.push(h);
                }
            }
            assert!(heights[0] < heights[1] && heights[1] < heights[2]);
            assert_eq!(heights[1], heights[3]);
        }
    }

    #[test]
    fn w95_g11_draft_roi_1080p_142x_and_720p_150x_stays_clear_without_crushing() {
        use crate::bigpicture::{osk_prefs::OskPositionMode, steam_skin_switch::ActiveSkin};

        let run_frame = |ctx: &egui::Context, editor: &mut Editor, screen: Rect, ppp: f32, s: f32, now: f64, mut keys: Vec<Press>| {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                ..Default::default()
            };
            let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(ppp);
            vp.focused = Some(true);
            ctx.run_unrendered(raw, |ui| {
                editor.frame(ui, screen, s, &Theme::default(), now, &mut keys);
            })
        };

        // 1. Verify compact shrunk-bar metrics never collapse the text field or multiline inner rect.
        for multiline in [false, true] {
            for s in [1.0_f32, 1.42, 1.5] {
                let full = draft_bar_metrics(if multiline { 168.0 * s } else { 92.0 * s }, s, multiline);
                assert!(!full.compact);
                assert!((full.pad_y - 14.0 * s).abs() < 1e-4);

                let min_bar = 40.0 * s;
                let shrunk = draft_bar_metrics(min_bar, s, multiline);
                assert!(shrunk.compact);
                let field_h = min_bar - 2.0 * shrunk.pad_y;
                let inner_h = field_h - 2.0 * shrunk.inner_pad_y;
                assert!(field_h >= 27.9 * s, "shrunk field crushed at s={s}: {field_h}");
                assert!(inner_h >= 19.9 * s && inner_h >= 4.0, "shrunk inner rect collapsed at s={s}: {inner_h}");
            }
        }

        // 2. Real tModLoader (1281930) floating name box (upper) & `/` chat bar (lower)
        // at 1080p@1.42x (both logical 1352x760@1.42 and 1920x1080@1.42/1.65) and
        // 720p@1.5x (both 1280x720@1.5 with user scale 1.5 and 853x480@1.5).
        let configs: &[([u32; 2], f32, f32, f32)] = &[
            ([1920, 1080], 1.42, 1.0, 1.0),
            ([1920, 1080], 1.0, 1.42, 1.42),
            ([1920, 1080], 1.0, 1.65, 1.42),
            ([1920, 1080], 1.5, 1.5, 1.0),
            ([1280, 720], 1.5, 1.0, 1.0),
            ([1280, 720], 1.5, 1.5, 1.0),
        ];

        for &([out_w, out_h], ppp, host_s, expected_draft_s) in configs {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(out_w as f32 / ppp, out_h as f32 / ppp));
            for (field_rect_px, expected_dock_top) in [
                // Upper-center character/world name box -> bottom dock.
                (((out_w as i32) / 4, (out_h as i32) / 5, (out_w as i32) / 2, 42), false),
                // Bottom `/` chat input bar -> top dock.
                ((24, (out_h as i32) - 72, (out_w as i32) / 2, 42), true),
            ] {
                for multiline in [false, true] {
                    let ctx = egui::Context::default();
                    ctx.data_mut(|d| {
                        d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                        d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                            position: if expected_dock_top { OskPositionMode::DockBottom } else { OskPositionMode::DockTop },
                            scale_pct: 100,
                            opacity_pct: 100,
                            key_hover_haptics: false,
                            ..Default::default()
                        });
                    });
                    let req = SteamworksTextInputRequest {
                        app_id: 1281930,
                        token: "w95-tmodloader".into(),
                        pid: 1281,
                        request_id: 9501,
                        floating: true,
                        password: false,
                        multiline,
                        description: String::new(),
                        char_max: 64,
                        existing_text: String::new(),
                        rect: Some(field_rect_px),
                    };
                    let key = req.key();
                    let mut ed = Editor::for_steamworks(req);
                    let placement = FloatingPlacement {
                        output_size_px: [out_w, out_h],
                        window_origin_px: [0, 0],
                        window_size_px: [out_w, out_h],
                        max_game_pixel_scale: 1,
                    };
                    assert!(ed.set_floating_placement(&key, Some(placement)));
                    ed.change(Status::Active);
                    ed.draft = "打/test".into();
                    ed.osk.instant_menus = true;
                    ed.osk.nav_sounds = false;

                    let _ = run_frame(&ctx, &mut ed, screen, ppp, host_s, 1.0, vec![]);
                    let settled = run_frame(&ctx, &mut ed, screen, ppp, host_s, 1.2, vec![]);
                    assert!((ed.effective_draft_scale(&ctx, screen, host_s, true) - expected_draft_s).abs() < 0.01);
                    let avoid = ed.osk.avoid_rect.expect("floating field resolved");
                    assert_eq!(osk::dock_at_top(&ed.osk, screen), expected_dock_top);

                    // Enter Pinyin preedit ("d", "a") to trigger candidate-bar expansion.
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 3usize))); // d
                    let _ = run_frame(&ctx, &mut ed, screen, ppp, host_s, 1.4, vec![Press::A]);
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 1usize))); // a
                    let _ = run_frame(&ctx, &mut ed, screen, ppp, host_s, 1.6, vec![Press::A]);
                    assert_eq!(ed.osk.demo_composition(), Some(("da", 1)));
                    let composing = run_frame(&ctx, &mut ed, screen, ppp, host_s, 1.8, vec![]);

                    let colors = OskSkinColors::for_preset(ed.osk.theme_preset);
                    for out in [&settled, &composing] {
                        let osk_h = if std::ptr::eq(out, &composing) {
                            osk::overlay_height_for_ctx(&ctx, screen, host_s, &ed.osk)
                        } else {
                            crate::bigpicture::steam_ui::osk::OSK_STANDARD_HEIGHT_CSS * expected_draft_s
                        };
                        let expected_panel_y = if expected_dock_top { screen.top() } else { screen.bottom() - osk_h };
                        let expected_panel_w = screen.width().min(crate::bigpicture::steam_ui::osk::OSK_PANEL_WIDTH_CSS * expected_draft_s);
                        let expected_panel = Rect::from_min_size(
                            pos2(screen.center().x - expected_panel_w * 0.5, expected_panel_y),
                            vec2(expected_panel_w, osk_h),
                        );
                        assert!(
                            !expected_panel.intersect(avoid).is_positive(),
                            "OSK panel overlapped game field at {out_w}x{out_h}@{ppp} s={host_s}",
                        );
                        let panel_painted = out.shapes.iter().any(|shape| {
                            let egui::Shape::Rect(r) = &shape.shape else { return false };
                            r.fill == colors.shell_bg
                                && r.rect.min.distance(expected_panel.min) < 0.05
                                && r.rect.max.distance(expected_panel.max) < 0.05
                        });
                        assert!(panel_painted, "OSK panel did not align with calibrated scale at {out_w}x{out_h}@{ppp}");

                        let desired = if multiline {
                            (168.0 * expected_draft_s).min((screen.height() - osk_h).max(40.0 * expected_draft_s))
                        } else {
                            92.0 * expected_draft_s
                        };
                        let bar = draft_band(screen, osk_h, desired, expected_dock_top, Some(avoid), expected_draft_s)
                            .expect("draft band must fit on calibrated 1080p@1.42x and 720p@1.5x");
                        assert!(!bar.intersect(avoid).is_positive(), "draft bar overlapped game field");
                        assert!(!bar.intersect(expected_panel).is_positive(), "draft bar overlapped OSK panel");
                        let bar_painted = out.shapes.iter().any(|shape| {
                            let egui::Shape::Rect(r) = &shape.shape else { return false };
                            r.fill == colors.shell_bg
                                && r.rect.min.distance(bar.min) < 0.05
                                && r.rect.max.distance(bar.max) < 0.05
                        });
                        assert!(bar_painted, "draft bar did not match calibrated inset {bar:?}");
                        let field_painted = out.shapes.iter().any(|shape| {
                            let egui::Shape::Rect(r) = &shape.shape else { return false };
                            r.fill == colors.key_idle
                                && r.rect.is_positive()
                                && r.rect.height() >= 27.5 * expected_draft_s
                                && r.rect.top() > bar.top()
                                && r.rect.bottom() < bar.bottom()
                                && !r.rect.intersect(avoid).is_positive()
                        });
                        assert!(field_painted, "draft text field crushed or escaped bar {bar:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn w95_g11_pinyin_da_commit_rapid_en_pinyin_switch_and_b_dismiss_focus() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use crate::odin_layer::text::{FallbackInjectionPlan, plan_fallback_injection};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let key_d = Id::unique(("bp-osk-k", 2usize, 3usize));
        let key_a = Id::unique(("bp-osk-k", 2usize, 1usize));
        let key_b = Id::unique(("bp-osk-k", 3usize, 5usize));
        let key_lang = Id::unique(("bp-osk-k", 4usize, 1usize));
        let key_cancel = Id::unique(("bp-osk-k", 4usize, 6usize));

        let make_ctx = || {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                    enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                    theme: OskThemePreset::SteamDeckDefault,
                    key_hover_haptics: false,
                    ..Default::default()
                });
            });
            ctx
        };

        let make_editor = |route: u8, req_id: u64, instant: bool| {
            let mut ed = match route {
                0 => Editor::for_steamworks(SteamworksTextInputRequest {
                    app_id: 1281930,
                    token: "w95-tmod-modal".into(),
                    pid: 1281,
                    request_id: req_id,
                    floating: false,
                    password: false,
                    multiline: false,
                    description: "World Name".into(),
                    char_max: 64,
                    existing_text: String::new(),
                    rect: None,
                }),
                1 => {
                    let mut e = Editor::for_steamworks(SteamworksTextInputRequest {
                        app_id: 1281930,
                        token: "w95-tmod-float".into(),
                        pid: 1281,
                        request_id: req_id,
                        floating: true,
                        password: false,
                        multiline: false,
                        description: String::new(),
                        char_max: 64,
                        existing_text: String::new(),
                        rect: None,
                    });
                    e.change(Status::Active);
                    e
                }
                _ => {
                    let mut e = Editor::for_game_layer();
                    assert!(e.try_enable_fallback(FALLBACK_WAIT_SECS, true));
                    e
                }
            };
            ed.osk.instant_menus = instant;
            ed.osk.nav_sounds = false;
            ed
        };

        // Part A: `da -> 打` + rapid ZH <-> EN switching + mid-preedit switch without dropping UTF-8 chars.
        for route in [0u8, 1, 2] {
            let ctx = make_ctx();
            let mut ed = make_editor(route, 9600 + u64::from(route), true);
            let mut t = 1.0;
            let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![]);

            // 1. Pinyin `da` -> candidate #1 `打` via RT (must commit without submitting).
            for cap in [key_d, key_a] {
                t += 0.05;
                ed.osk.focus.current = Some(cap);
                let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::A]);
            }
            assert_eq!(ed.osk.demo_composition(), Some(("da", 1)));
            t += 0.05;
            let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::Rt]);
            assert_eq!(ed.draft, "打");
            assert!(!ed.osk.composing() && !ed.closed && ed.take_submission().is_none());

            // 2. Rapid ZH -> EN switch (even racing RT), type `ab`, latch Shift, switch EN -> ZH.
            t += 0.03;
            ed.osk.focus.current = Some(key_lang);
            let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::A, Press::Rt]);
            assert!(ed.osk.demo_composition().is_none() && !ed.closed);
            for cap in [key_a, key_b] {
                t += 0.03;
                ed.osk.focus.current = Some(cap);
                let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::A]);
            }
            assert_eq!(ed.draft, "打ab");

            ed.osk.shift = true;
            t += 0.03;
            ed.osk.focus.current = Some(key_lang);
            let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::A]);
            assert!(ed.osk.demo_composition().is_some() && !ed.osk.shift);

            // 3. Rapid mid-preedit ZH -> EN -> ZH toggle clears only uncommitted `d`, keeping `打ab`.
            t += 0.03;
            ed.osk.focus.current = Some(key_d);
            let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::A]);
            assert_eq!(ed.osk.demo_composition(), Some(("d", 1)));
            for _ in 0..2 {
                t += 0.03;
                ed.osk.focus.current = Some(key_lang);
                let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::A]);
            }
            assert_eq!(ed.draft, "打ab");
            assert!(!ed.osk.composing());

            // 4. Immediately compose `da -> 打` again and confirm final UTF-8 payload `打ab打`.
            for cap in [key_d, key_a] {
                t += 0.03;
                ed.osk.focus.current = Some(cap);
                let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::A]);
            }
            assert_eq!(ed.osk.demo_composition(), Some(("da", 1)));
            t += 0.03;
            let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::Rt]);
            assert_eq!(ed.draft, "打ab打");
            assert!(!ed.closed && !ed.osk.composing());

            t += 0.05;
            let _ = w07_g11_draw(&ctx, &mut ed, screen, t, vec![Press::Rt]);
            assert!(ed.closed && ed.label().is_none());
            let sub = ed.take_submission().expect("single UTF-8 submission");
            match route {
                0 => {
                    let reply = sub.steamworks_reply.unwrap();
                    assert!(!reply.floating && reply.submitted && reply.text == "打ab打");
                    assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
                }
                1 => {
                    assert_eq!(sub.wayland_commit.as_deref(), Some("打ab打"));
                    let reply = sub.steamworks_reply.unwrap();
                    assert!(reply.floating && !reply.submitted && reply.text.is_empty());
                }
                _ => {
                    assert_eq!(sub.virtual_keyboard_commit.as_deref(), Some("打ab打"));
                    assert_eq!(plan_fallback_injection("打ab打"), Some(FallbackInjectionPlan::ClipboardPaste));
                    assert!(sub.wayland_commit.is_none() && sub.steamworks_reply.is_none());
                }
            }
            assert!(ed.take_submission().is_none());
        }

        // Part B: `B` and `Dismiss` cap cleanly tear down the overlay (label() == None -> game
        // regains keyboard focus) during slide-in, mid-`da` preedit, and post-switch with zero leak.
        for route in [0u8, 1, 2] {
            for dismiss_mode in [0u8, 1, 2] {
                let ctx = make_ctx();
                let instant = dismiss_mode != 0;
                let mut ed = make_editor(route, 9700 + u64::from(route) * 10 + u64::from(dismiss_mode), instant);
                let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.0, vec![]);
                if dismiss_mode == 0 {
                    // During 160ms slide-in animation: B wins over RT immediately.
                    let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.04, vec![Press::Rt, Press::B]);
                } else {
                    for (i, cap) in [key_d, key_a].into_iter().enumerate() {
                        ed.osk.focus.current = Some(cap);
                        let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.1 + i as f64 * 0.05, vec![Press::A]);
                    }
                    assert_eq!(ed.osk.demo_composition(), Some(("da", 1)));
                    if dismiss_mode == 1 {
                        // Hardware B racing RT during `da` preedit.
                        let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.25, vec![Press::Rt, Press::B]);
                    } else {
                        // On-screen Dismiss/Cancel cap via A racing RT during `da` preedit.
                        let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.25, vec![]);
                        assert!(ed.osk.focus.exists(key_cancel));
                        ed.osk.focus.current = Some(key_cancel);
                        let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.30, vec![Press::Rt, Press::A]);
                    }
                }
                assert!(ed.closed && ed.label().is_none(), "overlay must retire immediately so game keeps focus");
                assert!(ed.draft.is_empty() && !ed.osk.composing() && ed.osk.focus.current.is_none());
                let sub = ed.take_submission();
                match route {
                    0 => {
                        let sub = sub.expect("modal cancel reply");
                        assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
                        let reply = sub.steamworks_reply.unwrap();
                        assert!(!reply.floating && !reply.submitted && reply.text.is_empty());
                    }
                    1 => {
                        let sub = sub.expect("floating dismiss reply");
                        assert!(sub.wayland_commit.is_none() && sub.virtual_keyboard_commit.is_none());
                        let reply = sub.steamworks_reply.unwrap();
                        assert!(reply.floating && !reply.submitted && reply.text.is_empty());
                    }
                    _ => assert!(sub.is_none(), "manual dismiss must not inject text"),
                }
                let _ = w07_g11_draw(&ctx, &mut ed, screen, 1.40, vec![Press::Rt, Press::A]);
                assert!(ed.take_submission().is_none() && ed.cancel_steamworks_reply().is_none());
            }
        }
    }

    #[test]
    fn m28j_en_startup_to_pinyin_b_back_layer_long_last_page_pick_and_return_en() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let key_globe = Id::unique(("bp-osk-k", 4usize, 1usize));
        let key_a = Id::unique(("bp-osk-k", 2usize, 1usize));
        let prev_cap = Id::unique(("bp-osk-pinyin", 1usize));
        let next_cap = Id::unique(("bp-osk-pinyin", 7usize));
        let zhongguorenmin: [(usize, usize); 14] = [
            (3, 1), (2, 6), (1, 9), (3, 6), (2, 5), // zhong
            (2, 5), (1, 7), (1, 9),                 // guo
            (1, 4), (1, 3), (3, 6),                 // ren
            (3, 7), (1, 8), (3, 6),                 // min
        ];

        let draw_scaled = |ctx: &egui::Context, ed: &mut Editor, scale: f32, now: f64, mut keys: Vec<Press>| {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                ..Default::default()
            };
            let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(scale);
            vp.focused = Some(true);
            let _ = ctx.run_unrendered(raw, |ui| {
                ed.frame(ui, screen, scale, &Theme::default(), now, &mut keys);
            });
        };

        for scale in [1.0_f32, 1.5_f32] {
            let make_en_ctx = || {
                let ctx = egui::Context::default();
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                    d.insert_temp(
                        Id::unique(OSK_PREFS_CTX_KEY),
                        OskPreferences {
                            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
                            current_layout: Some(OskInputLanguage::EnUsQwerty),
                            theme: OskThemePreset::SteamDeckDefault,
                            key_hover_haptics: false,
                            ..Default::default()
                        },
                    );
                });
                ctx
            };

            // 1. Unbound editor: EN startup -> Globe to ZH -> preedit -> B backs out one layer
            //    (clears preedit without closing/committing) -> second B closes.
            {
                let ctx = make_en_ctx();
                let mut ed = Editor::new();
                ed.change(Status::Active);
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                let mut t = 1.0;
                draw_scaled(&ctx, &mut ed, scale, t, vec![]);
                assert_eq!(ed.qa_language(), "EnUsQwerty");

                t += 0.1;
                ed.osk.focus.current = Some(key_globe);
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::A]);
                assert_eq!(ed.qa_language(), "ZhCnPinyin");
                assert!(ed.draft.is_empty() && !ed.closed);

                for &(row, col) in &zhongguorenmin[..5] {
                    t += 0.05;
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                    draw_scaled(&ctx, &mut ed, scale, t, vec![Press::A]);
                }
                assert_eq!(ed.osk.demo_composition(), Some(("zhong", 1)));

                // First B cancels only preedit; OSK stays open in ZH with empty draft.
                t += 0.05;
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::B]);
                assert!(!ed.closed && !ed.osk.composing() && ed.draft.is_empty());
                assert_eq!(ed.qa_language(), "ZhCnPinyin");

                // Second B hides the idle OSK without submitting.
                t += 0.05;
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::B]);
                assert!(ed.closed && ed.take_submission().is_none());
            }

            // 2. Game-layer editor: EN startup -> Globe to ZH -> long pinyin -> page to last page ->
            //    select last candidate on last page -> switch back to EN mid-preedit -> type EN.
            {
                let ctx = make_en_ctx();
                let mut ed = Editor::for_game_layer();
                ed.change(Status::Active);
                ed.osk.instant_menus = true;
                ed.osk.nav_sounds = false;
                let mut t = 1.0;
                draw_scaled(&ctx, &mut ed, scale, t, vec![]);
                assert_eq!(ed.qa_language(), "EnUsQwerty");

                // Switch EN -> ZH via Globe.
                t += 0.1;
                ed.osk.focus.current = Some(key_globe);
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::A]);
                assert_eq!(ed.qa_language(), "ZhCnPinyin");
                assert!(!ed.closed && ed.draft.is_empty());

                // Type long multi-syllable pinyin "zhongguorenmin".
                for &(row, col) in &zhongguorenmin {
                    t += 0.05;
                    ed.osk.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                    draw_scaled(&ctx, &mut ed, scale, t, vec![Press::A]);
                }
                t += 0.05;
                draw_scaled(&ctx, &mut ed, scale, t, vec![]);
                assert_eq!(ed.osk.demo_composition(), Some(("zhongguorenmin", 1)));
                assert!(ed.osk.focus.exists(next_cap), "long pinyin must expose next-page button");

                // Page all the way to the last page via RB without committing or closing.
                // Each RB is followed by a settle frame so focus caps reflect the new page.
                let mut page = 1usize;
                while ed.osk.focus.exists(next_cap) {
                    t += 0.05;
                    draw_scaled(&ctx, &mut ed, scale, t, vec![Press::Rb]);
                    page += 1;
                    assert_eq!(ed.osk.demo_composition(), Some(("zhongguorenmin", page)));
                    assert!(ed.draft.is_empty() && !ed.closed);
                    assert!(page <= 64, "paging must terminate at last page");
                    t += 0.05;
                    draw_scaled(&ctx, &mut ed, scale, t, vec![]);
                }
                assert!(page >= 2 && ed.osk.focus.exists(prev_cap) && !ed.osk.focus.exists(next_cap));

                // Extra RB on last page clamps safely without wrapping or committing.
                t += 0.05;
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::Rb]);
                assert_eq!(ed.osk.demo_composition(), Some(("zhongguorenmin", page)));
                assert!(ed.draft.is_empty() && !ed.closed);

                // Select the last visible candidate on the last page.
                let last_slot = (0usize..5)
                    .rev()
                    .find(|&slot| ed.osk.focus.exists(Id::unique(("bp-osk-pinyin", slot + 2))))
                    .expect("last page must have at least one visible candidate");
                t += 0.05;
                ed.osk.focus.current = Some(Id::unique(("bp-osk-pinyin", last_slot + 2)));
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::A]);
                assert!(!ed.draft.is_empty(), "last-page candidate must commit into draft");
                assert!(!ed.closed && ed.take_submission().is_none(), "candidate pick must not submit");
                let committed = ed.draft.clone();
                if ed.osk.composing() {
                    let (tail, tail_page) = ed.osk.demo_composition().unwrap();
                    assert_eq!(tail_page, 1, "remaining tail must reset to page 1");
                    assert!(tail.len() < "zhongguorenmin".len());
                }
                t += 0.05;
                draw_scaled(&ctx, &mut ed, scale, t, vec![]);

                // Switch back ZH -> EN via Globe (even while tail is composing); uncommitted tail
                // is discarded without accidental commit, and English typing appends cleanly.
                t += 0.05;
                ed.osk.focus.current = Some(key_globe);
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::A]);
                assert_eq!(ed.qa_language(), "EnUsQwerty");
                assert!(!ed.osk.composing() && ed.qa_preedit_len() == 0);
                assert_eq!(ed.draft, committed);
                assert!(!ed.closed && ed.take_submission().is_none());

                t += 0.05;
                ed.osk.focus.current = Some(key_a);
                draw_scaled(&ctx, &mut ed, scale, t, vec![Press::A]);
                assert_eq!(ed.draft, format!("{committed}a"));
                assert!(!ed.osk.composing() && !ed.closed);
            }
        }
    }
}
