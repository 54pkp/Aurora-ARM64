//! Shared on-screen keyboard for Aurora:
//! - Compact inline desktop OSK (`draw_desktop`) for touchscreen sign-in.
//! - Translucent SteamOS-style bottom glass overlay (`draw_overlay`) for Big Picture
//!   & Steam Deck Game Mode, with physical EN/RU dual-legend layouts, toggleable
//!   Master-Keyboard utility & F1–F12 rows, controller shortcuts, isolated `Focus`,
//!   caret/clipboard editing, and dual-trackpad reticle projection.

use super::focus::{Dir, Focus, Place};
use super::osk_prefs::{OskInputLanguage, OskPositionMode, OskPositionSurface, OskPreferences, OskThemePreset};
use super::paint;
use super::steam_skin::SpOskPalette;
use super::steam_skin_osk::{self, OskSkinColors};
use super::steam_ui::{glyphs::SteamGlyph, osk as steam_osk};
pub(crate) use super::steam_ui::chrome::launcher_caret::ActivityCursor;
use super::steam_ui::chrome::launcher_caret::{
    launcher_caret_from_paint, launcher_selection_bounds, osk_cluster, osk_cluster_spans,
    osk_snap_caret, visible_single_line_origin,
};
// Production hookups into calibrated 1:1 `osk_wash_paint` (`steam_osk::wash`)
// and `osk_extra_paint` (`steam_osk`) painters.
use steam_osk::wash::{
    OSK_KEY_HEIGHT_CSS, OSK_PANEL_WIDTH_CSS, OSK_ROW_GAP_CSS, OSK_FIRST_FACE_TOP_CSS,
    OSK_LAST_FACE_BOTTOM_CSS, SteamOskPanelMode, layout_steam_osk_panel,
    paint_steam_osk_shell, steam_osk_single_css_scale,
};
use steam_osk::{
    CANDIDATE_BAR_HEIGHT_CSS, CandidateBarFocus, CandidateBarStatus,
    EMOJI_CATEGORY_BAR_HEIGHT_CSS, EMOJI_CATEGORY_COUNT,
    EmojiPanelLayout, EMOJI_PANEL_HEIGHT_CSS, STEAM_OSK_SHIFT_LABEL_ALPHA, STEAM_SYMBOL_KEYS,
    SteamOskShiftVisual, layout_candidate_bar_measured, layout_emoji_panel, paint_candidate_bar,
    paint_emoji_panel_chrome, steam_osk_shift_style,
};
#[cfg(test)]
use steam_osk::layout_candidate_bar;
use egui::{Align2, Color32, FontId, Id, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, pos2, vec2};

mod trigger_click;
mod direct_layouts;
#[cfg(test)]
mod draft_integration_tests;
#[cfg(test)]
mod layout_switch_ime_tests;

const OSK_PREFS_CTX_KEY: &str = "aurora_osk_prefs";

#[cfg(test)]
pub(super) fn publish_overlay_preferences_for_test(ctx: &egui::Context, prefs: OskPreferences) {
    ctx.data_mut(|data| data.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs));
}

fn startup_osk_prefs() -> OskPreferences {
    #[cfg(test)]
    {
        OskPreferences::default()
    }
    #[cfg(not(test))]
    {
        // Only a new unbound context reaches this path. Do not pin the first
        // process-wide snapshot across subsequently reopened keyboard surfaces.
        OskPreferences::load_or_default()
    }
}

#[inline]
fn is_steam_skin(ctx: &egui::Context) -> bool {
    crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx)
}

#[inline]
fn active_osk_theme(ctx: &egui::Context, state: &OskState) -> OskThemePreset {
    if state.preview_only { return state.theme_preset; }
    ctx.data(|d| {
        d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))
            .map(|prefs| prefs.theme)
    })
    .unwrap_or(state.theme_preset)
}

#[inline]
fn active_osk_colors(ctx: &egui::Context, state: &OskState) -> OskSkinColors {
    OskSkinColors::for_preset(active_osk_theme(ctx, state))
}

#[inline]
fn is_reduced_motion(ctx: &egui::Context, state: &OskState) -> bool {
    state.instant_menus
        || ctx.data(|d| {
            d.get_temp::<bool>(Id::unique("aurora_instant_menus")).unwrap_or(false)
                || d.get_temp::<bool>(Id::unique("aurora_reduced_motion")).unwrap_or(false)
        })
}
use i18n::t;
use ui::{Theme, widgets as w};

const KEYS_EN: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl'", "zxcvbnm-:."];
const KEYS_EN_SHIFT: [&str; 4] = ["!@#$%^&*()", "QWERTYUIOP", "ASDFGHJKL\"", "ZXCVBNM_?!"];
const KEYS_RU: [&str; 4] = ["1234567890-", "йцукенгшщзх", "фывапролджэ", "ячсмитьбюъё"];
const KEYS_RU_SHIFT: [&str; 4] = ["!\"№;%:?*()_", "ЙЦУКЕНГШЩЗХ", "ФЫВАПРОЛДЖЭ", "ЯЧСМИТЬБЮЪЁ"];
const KEYS_SYM: [&str; 4] = ["!@#$%^&*()", "-_=+[]{};:", "/?,.<>'\"~`", "|\\€£¥°•·+*"];

/// Curated 4x8 tofu-safe emoticon & BMP symbol grid for the OSK Emoji tab.
/// Every entry uses strictly ASCII or standard BMP symbols (codepoint <= U+FFFF)
/// so standard handheld fonts render zero tofu boxes.
const EMOJI_GRID: [[&str; 8]; 4] = [
    [":)", ":D", ";)", ":P", ":(", ":O", "<3", "XD"],
    ["^_^", ">_<", "T_T", "-_-", "o_O", "GG", "GL", "WP"],
    ["★", "☆", "♥", "♦", "♣", "♠", "♪", "♫"],
    ["✓", "✗", "→", "←", "↑", "↓", "•", "…"],
];

const EMOJI_COLS: usize = 8;
const EMOJI_PAGE_CAPACITY: usize = 24; // viewport capacity, not inventory size
const EMOJI_RECENT_CAPACITY: usize = 48;
const EMOJI_SYMBOL_CATEGORY: usize = 11;
const EMOJI_OWNED_EMOTICONS: usize = 1;
const EMOJI_OWNED_STICKERS: usize = 2;

/// Borrowed from the signed-in chat owner for this draw only.
#[derive(Clone, Copy)]
pub(super) struct ChatOskAssets<'a> {
    pub scope: Id,
    pub inventory: Option<(&'a [String], &'a [String])>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatAssetKind {
    Emoticon,
    Sticker,
}

impl ChatAssetKind {
    fn category(index: usize) -> Option<Self> {
        match index {
            EMOJI_OWNED_EMOTICONS => Some(Self::Emoticon),
            EMOJI_OWNED_STICKERS => Some(Self::Sticker),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatAssetView<'a> {
    Unavailable,
    Unknown,
    Empty,
    Invalid,
    Items(&'a [String]),
}

impl<'a> ChatAssetView<'a> {
    fn from_frame(frame: Option<ChatOskAssets<'a>>, kind: ChatAssetKind) -> Self {
        let Some(frame) = frame else { return Self::Unavailable; };
        let Some((emoticons, stickers)) = frame.inventory else { return Self::Unknown; };
        let names = match kind {
            ChatAssetKind::Emoticon => emoticons,
            ChatAssetKind::Sticker => stickers,
        };
        if names.is_empty() {
            Self::Empty
        } else if names.iter().any(|name| !valid_chat_asset_name(name)) {
            // Never construct a cache URL or draft token from invalid paths.
            Self::Invalid
        } else {
            Self::Items(names)
        }
    }

    fn items(self) -> &'a [String] {
        match self {
            Self::Items(names) => names,
            _ => &[],
        }
    }
}

fn valid_chat_asset_name(name: &str) -> bool {
    (2..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && name.bytes().any(|b| b.is_ascii_alphabetic())
}

fn own_inventory_page_direction(delta: egui::Vec2, minimum: f32) -> Option<bool> {
    // Upward content motion advances the paged grid. Ignore horizontal
    // gestures, small movements and non-finite input.
    (delta.x.is_finite() && delta.y.is_finite()
        && delta.y.abs() >= minimum && delta.y.abs() > delta.x.abs())
        .then_some(delta.y < 0.0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EmojiItem(&'static str, &'static str);

impl EmojiItem {
    fn id(self) -> Id {
        Id::unique(("bp-steam-osk-emoji-item", self.0))
    }

    fn tint_variants(self) -> Option<&'static [EmojiItem;6]> {
        // Unicode Emoji_Modifier_Base subset already in our public catalog:
        // waving/thumbs/clap/folded hands and woman in woman-ZWJ-computer.
        // Accept only exact catalog/generated cluster members, never guess a
        // modifier rule for faces, flags, symbols or owned Steam assets.
        [ &TINT_WAVE, &TINT_LIKE, &TINT_DISLIKE, &TINT_CLAP, &TINT_THANKS, &TINT_DEVELOPER ]
            .into_iter().find(|variants|variants.iter().any(|item|item.0==self.0))
    }
}

// Locally authored Unicode subset, no account items or downloaded assets.
// Keep joined items together for both atomic insertion and native caret edits.
const EMOJI_HEART: EmojiItem = EmojiItem("❤️", "Heart");
const EMOJI_WAVE: EmojiItem = EmojiItem("\u{1f44b}\u{1f3fd}", "Mid wave");
const EMOJI_DEV: EmojiItem = EmojiItem("👩‍💻", "Developer");
const EMOJI_CN: EmojiItem = EmojiItem("🇨🇳", "China");
const EMOJI_RAINBOW: EmojiItem = EmojiItem("🏳️‍🌈", "Rainbow flag");
const TINT_WAVE: [EmojiItem;6] = [
    EmojiItem("\u{1f44b}", "Wave"),
    EmojiItem("\u{1f44b}\u{1f3fb}", "Light wave"),
    EmojiItem("\u{1f44b}\u{1f3fc}", "Light-mid"),
    EMOJI_WAVE,
    EmojiItem("\u{1f44b}\u{1f3fe}", "Mid-dark"),
    EmojiItem("\u{1f44b}\u{1f3ff}", "Dark wave"),
];
const TINT_LIKE: [EmojiItem;6] = [
    EmojiItem("\u{1f44d}", "Like"),
    EmojiItem("\u{1f44d}\u{1f3fb}", "Like 1"),
    EmojiItem("\u{1f44d}\u{1f3fc}", "Like 2"),
    EmojiItem("\u{1f44d}\u{1f3fd}", "Like 3"),
    EmojiItem("\u{1f44d}\u{1f3fe}", "Like 4"),
    EmojiItem("\u{1f44d}\u{1f3ff}", "Like 5"),
];
const TINT_DISLIKE: [EmojiItem;6] = [
    EmojiItem("\u{1f44e}", "Dislike"),
    EmojiItem("\u{1f44e}\u{1f3fb}", "Dislike 1"),
    EmojiItem("\u{1f44e}\u{1f3fc}", "Dislike 2"),
    EmojiItem("\u{1f44e}\u{1f3fd}", "Dislike 3"),
    EmojiItem("\u{1f44e}\u{1f3fe}", "Dislike 4"),
    EmojiItem("\u{1f44e}\u{1f3ff}", "Dislike 5"),
];
const TINT_CLAP: [EmojiItem;6] = [
    EmojiItem("\u{1f44f}", "Clap"),
    EmojiItem("\u{1f44f}\u{1f3fb}", "Clap 1"),
    EmojiItem("\u{1f44f}\u{1f3fc}", "Clap 2"),
    EmojiItem("\u{1f44f}\u{1f3fd}", "Clap 3"),
    EmojiItem("\u{1f44f}\u{1f3fe}", "Clap 4"),
    EmojiItem("\u{1f44f}\u{1f3ff}", "Clap 5"),
];
const TINT_THANKS: [EmojiItem;6] = [
    EmojiItem("\u{1f64f}", "Thanks"),
    EmojiItem("\u{1f64f}\u{1f3fb}", "Thanks 1"),
    EmojiItem("\u{1f64f}\u{1f3fc}", "Thanks 2"),
    EmojiItem("\u{1f64f}\u{1f3fd}", "Thanks 3"),
    EmojiItem("\u{1f64f}\u{1f3fe}", "Thanks 4"),
    EmojiItem("\u{1f64f}\u{1f3ff}", "Thanks 5"),
];
const TINT_DEVELOPER: [EmojiItem;6] = [
    EmojiItem("\u{1f469}\u{200d}\u{1f4bb}", "Developer"),
    EmojiItem("\u{1f469}\u{1f3fb}\u{200d}\u{1f4bb}", "Developer 1"),
    EmojiItem("\u{1f469}\u{1f3fc}\u{200d}\u{1f4bb}", "Developer 2"),
    EmojiItem("\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}", "Developer 3"),
    EmojiItem("\u{1f469}\u{1f3fe}\u{200d}\u{1f4bb}", "Developer 4"),
    EmojiItem("\u{1f469}\u{1f3ff}\u{200d}\u{1f4bb}", "Developer 5"),
];

const EMOJI_FACES: &[EmojiItem] = &[
    EmojiItem("😀", "Grin"), EmojiItem("🙂", "Smile"), EmojiItem("😂", "Laugh"),
    EmojiItem("😉", "Wink"), EmojiItem("😎", "Cool"), EmojiItem("🤔", "Think"),
    EmojiItem("🙁", "Sad"), EmojiItem("😢", "Tear"), EmojiItem("👍", "Like"),
    EmojiItem("👎", "Dislike"), EmojiItem("👏", "Clap"), EmojiItem("👋", "Wave"),
    EmojiItem("😁", "Beam"), EmojiItem("😅", "Relief"), EmojiItem("😇", "Halo"),
    EmojiItem("😍", "Heart eyes"), EmojiItem("😘", "Kiss"), EmojiItem("😴", "Sleep"),
    EmojiItem("🙃", "Upside down"), EmojiItem("🙄", "Eye roll"), EmojiItem("😮", "Surprise"),
    EmojiItem("🤗", "Hug"), EmojiItem("🤫", "Quiet"), EmojiItem("🙏", "Thanks"),
    EMOJI_WAVE, EMOJI_DEV,
    // Same Unicode wave, distinct skin-tone modifiers. Keep the existing
    // page-one order and recent identity; every variant is a complete item.
    EmojiItem("\u{1f44b}\u{1f3fb}", "Light wave"),
    EmojiItem("\u{1f44b}\u{1f3fc}", "Light-mid"),
    EmojiItem("\u{1f44b}\u{1f3fe}", "Mid-dark"),
    EmojiItem("\u{1f44b}\u{1f3ff}", "Dark wave"),
];

fn emoji_catalog(category: usize) -> &'static [EmojiItem] {
    match category {
        // Plain Unicode text, not an account effect or an action that sends anything.
        EmojiPanelLayout::TEXT_SYMBOL_CATEGORY => &[EmojiItem("✨", "Sparkles"), EmojiItem("⭐", "Star"), EmojiItem("🔥", "Fire"),
            EmojiItem("💡", "Idea"), EMOJI_HEART],
        5 => EMOJI_FACES,
        6 => &[EmojiItem("⚽", "Ball"), EmojiItem("🎾", "Tennis"), EmojiItem("🏀", "Basketball"),
            EmojiItem("🛼", "Skate"), EmojiItem("🏆", "Trophy")],
        7 => &[EmojiItem("🐱", "Cat"), EmojiItem("🐶", "Dog"), EmojiItem("🐻", "Bear"),
            EmojiItem("🦊", "Fox"), EmojiItem("🌻", "Flower"), EmojiItem("🌈", "Rainbow")],
        8 => &[EmojiItem("🍎", "Apple"), EmojiItem("🍕", "Pizza"), EmojiItem("🍉", "Melon"),
            EmojiItem("🍜", "Noodles"), EmojiItem("🍵", "Tea")],
        9 => &[EmojiItem("🚀", "Rocket"), EmojiItem("🚲", "Bicycle"), EmojiItem("🚆", "Train"),
            EmojiItem("✈", "Plane"), EmojiItem("🏕", "Camping")],
        10 => &[EmojiItem("🎉", "Party"), EmojiItem("🎮", "Game"), EmojiItem("🎈", "Balloon"),
            EmojiItem("🎵", "Music"), EmojiItem("🎨", "Art"), EmojiItem("🎲", "Dice")],
        12 => &[EmojiItem("🏁", "Finish"), EMOJI_CN, EMOJI_RAINBOW],
        _ => &[],
    }
}

fn emoji_category_id(category: usize) -> Id {
    match category {
        0 => SteamExtraPage::Emoji.tab_id(),
        EMOJI_SYMBOL_CATEGORY => SteamExtraPage::Symbols.tab_id(),
        _ => Id::unique(("bp-steam-osk-emoji-cat", category)),
    }
}

fn emoji_layout_key_id() -> Id {
    Id::unique("bp-osk-emoji-layout")
}

fn emoji_page_id(next: bool) -> Id {
    Id::unique(("bp-steam-osk-emoji-page", next))
}

// A one-paint semantic anchor, never registered as a hit target.
fn emoji_page_focus_intent(next: bool) -> Id {
    Id::unique(("bp-steam-osk-emoji-page-focus-intent", next))
}

#[derive(Clone, Copy)]
struct PendingEmojiEdit {
    item: EmojiItem,
    offset: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
enum SteamExtraPage {
    #[default]
    Keyboard,
    Symbols,
    Emoji,
}

impl SteamExtraPage {
    fn entry_id(self) -> Id {
        if self == Self::Symbols {
            Id::unique("bp-steam-osk-symbols-entry")
        } else {
            Id::unique("bp-osk-emoji-tab")
        }
    }

    fn done_id(self) -> Id {
        Id::unique(("bp-steam-osk-extra-done", self))
    }

    fn tab_id(self) -> Id {
        Id::unique(("bp-steam-osk-tab", self))
    }

    fn key_id(self, row: usize, col: usize) -> Id {
        Id::unique(("bp-steam-osk-extra", self, row, col))
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
pub(super) fn steam_symbols_tab_id() -> Id {
    SteamExtraPage::Symbols.tab_id()
}

/// Extended accented character strip (`s_rgExtendedKeys` parity from SteamOS `virtualkeyboard.js`)
/// for long-pressing accented Latin base keys (`a`, `e`, `i`, `o`, `u`, `c`, `n`, `s`, `y`, `z`).
const fn extended_keys_for(base: char) -> Option<&'static [char]> {
    match base {
        'a' => Some(&['à', 'á', 'â', 'ã', 'ä', 'å', 'æ', 'ā']),
        'A' => Some(&['À', 'Á', 'Â', 'Ã', 'Ä', 'Å', 'Æ', 'Ā']),
        'e' => Some(&['è', 'é', 'ê', 'ë', 'ē', 'ę']),
        'E' => Some(&['È', 'É', 'Ê', 'Ë', 'Ē', 'Ę']),
        'i' => Some(&['ì', 'í', 'î', 'ï', 'ī', 'į']),
        'I' => Some(&['Ì', 'Í', 'Î', 'Ï', 'Ī', 'Į']),
        'o' => Some(&['ò', 'ó', 'ô', 'õ', 'ö', 'ø', 'œ', 'ō']),
        'O' => Some(&['Ò', 'Ó', 'Ô', 'Õ', 'Ö', 'Ø', 'Œ', 'Ō']),
        'u' => Some(&['ù', 'ú', 'û', 'ü', 'ū']),
        'U' => Some(&['Ù', 'Ú', 'Û', 'Ü', 'Ū']),
        'c' => Some(&['ç', 'ć', 'č']),
        'C' => Some(&['Ç', 'Ć', 'Č']),
        'n' => Some(&['ñ', 'ń']),
        'N' => Some(&['Ñ', 'Ń']),
        's' => Some(&['ß', 'ś', 'š']),
        'S' => Some(&['Ś', 'Š']),
        'y' => Some(&['ý', 'ÿ']),
        'Y' => Some(&['Ý', 'Ÿ']),
        'z' => Some(&['ź', 'ż', 'ž']),
        'Z' => Some(&['Ź', 'Ż', 'Ž']),
        _ => None,
    }
}

const LONG_PRESS_SECS: f64 = 0.38;
const EXTENDED_KEY_LONG_PRESS_SECS: f64 = 0.42;
const BACKSPACE_FIRST_REPEAT_SECS: f64 = 0.45;
const BACKSPACE_REPEAT_SECS: f64 = 0.20;

#[derive(Clone, Copy, PartialEq)]
enum BackspaceOrigin {
    Confirm,
    Pointer,
    Pad(usize),
    LauncherX(Option<Id>),
}

/// One held, visible deletion cap. A repeat cannot transfer to a new
/// geometry, owner, layout, preedit state or physical input stream.
#[derive(Clone, Copy)]
struct BackspaceRepeat {
    origin: BackspaceOrigin,
    id: Id,
    rect: Rect,
    composing: bool,
    next_at: f64,
    last_at: f64,
}

impl BackspaceRepeat {
    fn new(origin: BackspaceOrigin, cap: &RenderedCap, composing: bool, now: f64) -> Self {
        Self { origin, id: cap.id, rect: cap.rect, composing,
            next_at: now + BACKSPACE_FIRST_REPEAT_SECS, last_at: now }
    }

    // One due deletion per sampled frame. Never burst/catch up after a stall.
    fn tick(&mut self, now: f64) -> Option<bool> {
        if !now.is_finite() || now < self.last_at {
            return None;
        }
        self.last_at = now;
        let due = now + 1e-9 >= self.next_at;
        if due {
            self.next_at = now + BACKSPACE_REPEAT_SECS;
        }
        Some(due)
    }
}

#[derive(Clone, Copy)]
struct HoldState {
    id: Id,
    primary: KeyOp,
    secondary: KeyOp,
    extended_base: Option<char>,
    started_at: f64,
    long_fired: bool,
    symbol_pointer: Option<SymbolPointerWitness>,
}

// The normal Steam number/symbol face has no accent popup. A late
// release must be authorized by the original still-live contact, not by
// egui's short-click classification (which can expire during a dropped frame).
#[derive(Clone, Copy)]
struct SymbolPointerWitness {
    view: NativeExtendedView,
    rect: Rect,
    layer: egui::LayerId,
    frame: u64,
    touch: Option<(egui::TouchDeviceId, egui::TouchId)>,
}

impl SymbolPointerWitness {
    fn begin(view: NativeExtendedView, ui: &Ui, rect: Rect, frame: u64) -> Option<Self> {
        use egui::{Event, TouchPhase};
        if !emoji_contact_within(ui, rect, true) { return None; }
        let touch = ui.input(|i| {
            let mut touch = None;
            for event in &i.raw.events {
                if let Event::Touch { device_id, id, phase, pos, .. } = *event {
                    if phase != TouchPhase::Start || touch.is_some() || !rect.contains(pos) {
                        return None;
                    }
                    touch = Some((device_id, id));
                }
            }
            Some(touch)
        })?;
        let pos = ui.input(|i| i.pointer.press_origin())?;
        if !rect.contains(pos) || !view.surface_clip.contains(pos)
            || ui.ctx().layer_id_at(pos).is_some_and(|layer| layer != ui.layer_id()) {
            return None;
        }
        Some(Self { view, rect, layer: ui.layer_id(), frame, touch })
    }

    // A genuinely unpainted interval does not advance the egui frame counter.
    // A skipped overlay (occlusion/visit) does, and cannot lend a release.
    fn advance(&mut self, view: NativeExtendedView, ui: &Ui, rect: Rect,
        frame: u64, pressed: bool, down: bool, released: bool) -> bool {
        use egui::{Event, PointerButton, TouchPhase};
        if self.view != view || self.rect != rect || self.layer != ui.layer_id() {
            return false;
        }
        if self.frame == frame { return down && !released; }
        if self.frame.checked_add(1) != Some(frame) || pressed || down == released
            || !emoji_contact_within(ui, rect, false) {
            return false;
        }
        let pos = ui.input(|i| {
            let mut end = None;
            let mut native_end = false;
            for event in &i.raw.events {
                match *event {
                    Event::PointerButton { button: PointerButton::Primary, pressed: false, pos, .. } => {
                        if end.replace(pos).is_some() || !rect.contains(pos) { return None; }
                    }
                    Event::Touch { device_id, id, phase, pos, .. } => {
                        if self.touch != Some((device_id, id)) || native_end || !rect.contains(pos) {
                            return None;
                        }
                        match phase {
                            TouchPhase::Move if !released || end.is_none() => {}
                            TouchPhase::End if released => native_end = true,
                            _ => return None,
                        }
                    }
                    _ => {}
                }
            }
            if released {
                if self.touch.is_some() && !native_end { return None; }
                end
            } else if end.is_none() {
                i.pointer.interact_pos()
            } else { None }
        });
        let Some(pos) = pos else { return false; };
        if !rect.contains(pos) || !view.surface_clip.contains(pos)
            || ui.ctx().layer_id_at(pos).is_some_and(|layer| layer != self.layer) {
            return false;
        }
        self.frame = frame;
        true
    }
}

// A sampled release can arrive before the UI draws, even if another sample
// (including the next press) arrives in the same input batch.
#[derive(Clone, Copy)]
struct PadPress<T> {
    value: T,
    released: bool,
    // Normalized sample envelope. A slide out and back between two paint
    // passes must not look like a stationary press on its original cap.
    trail: Option<Rect>,
}

impl<T> PadPress<T> {
    fn held(value: T) -> Self {
        Self { value, released: false, trail: None }
    }
    fn observe(&mut self, finger: client::TouchpadFinger) {
        if self.released || !trigger_click::valid_contact(finger) { return; }
        let point = pos2(finger.x, finger.y);
        self.trail = Some(self.trail.map_or(Rect::from_min_max(point, point),
            |area| area.union(Rect::from_min_max(point, point))));
    }
}

/// Active inline `s_rgExtendedKeys` accented-character strip opened by holding `A` (`>= 420ms`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtendedKeysPopup {
    pub(crate) anchor_id: Id,
    pub(crate) anchor_rect: Rect,
    pub(crate) base_char: char,
    pub(crate) variants: &'static [char],
    pub(crate) selected: usize,
    pointer_capture: Option<ExtendedPointerCapture>,
}

#[derive(Clone, Debug, PartialEq)]
struct EmojiTintPopup {
    anchor_id: Id,
    anchor_rect: Rect,
    target: Option<Id>,
    viewport: egui::ViewportId,
    category: usize,
    page: usize,
    base: EmojiItem,
    variants: &'static [EmojiItem;6],
    selected: usize,
    pointer_capture: Option<ExtendedPointerCapture>,
}

impl EmojiTintPopup {
    fn current(&self,state:&OskState,viewport:egui::ViewportId,caps:&[RenderedCap],clip:Rect)->bool {
        self.target==state.active_target && self.viewport==viewport
            && state.steam_extra_page==SteamExtraPage::Emoji
            && self.category==state.steam_emoji_category && self.page==state.steam_emoji_page
            && !state.cancel_owner && !state.game_layer_back
            && caps.iter().any(|cap|cap.id==self.anchor_id && cap.rect==self.anchor_rect
                && complete_cap(cap.rect,clip)
                && matches!(cap.op,KeyOp::EmojiItem(item) if item==self.base))
    }
    fn step(&mut self,dir:Dir,columns:usize) {
        let n=self.variants.len();
        let columns=columns.clamp(1,n);
        self.selected=match dir {
            Dir::Left=>(self.selected+n-1)%n,
            Dir::Right=>(self.selected+1)%n,
            Dir::Up=>(self.selected+n-columns)%n,
            Dir::Down=>(self.selected+columns)%n,
        };
        self.pointer_capture=None;
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ExtendedPointerCapture {
    origin: Pos2,
    popup: Rect,
    clip: Rect,
    pills: Vec<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtendedPointerRelease {
    Variant(usize),
    Dismiss,
}

impl ExtendedPointerCapture {
    fn begin(origin: Pos2, popup: Rect, clip: Rect, pills: &[Rect]) -> Option<Self> {
        (clip.contains(origin) && popup.is_positive() && !pills.is_empty()).then(|| Self {
            origin, popup, clip, pills: pills.to_vec(),
        })
    }

    fn same_geometry(&self, popup: Rect, clip: Rect, pills: &[Rect]) -> bool {
        self.popup == popup && self.clip == clip && self.pills.as_slice() == pills
    }

    fn finish(self, to: Pos2, popup: Rect, clip: Rect, pills: &[Rect]) -> Option<ExtendedPointerRelease> {
        if !self.same_geometry(popup, clip, pills) || !clip.contains(to) {
            return None;
        }
        let region = |pos| {
            let mut hits = pills.iter().enumerate().filter(|(_, r)| complete_cap(**r, clip) && r.contains(pos));
            let (index, _) = hits.next()?;
            hits.next().is_none().then_some(index)
        };
        if let Some(index) = region(self.origin).filter(|&index| region(to) == Some(index)) {
            Some(ExtendedPointerRelease::Variant(index))
        } else if !popup.contains(self.origin) && !popup.contains(to) {
            Some(ExtendedPointerRelease::Dismiss)
        } else {
            None
        }
    }
}

/// Native-only contact for a long press that may cross from its original
/// letter to a visible extended strip. Mouse's independent tap path below
/// remains unchanged. No text buffer or private input is retained.
#[derive(Clone, Copy, Debug, PartialEq)]
struct NativeExtendedView {
    owner: Id,
    viewport: egui::ViewportId,
    layout: Id,
    cap_clip: Rect,
    surface_clip: Rect,
}

#[derive(Clone, Debug)]
struct NativeExtendedStrip {
    popup: Rect,
    clip: Rect,
    pills: Vec<Rect>,
}

impl NativeExtendedStrip {
    fn new(popup: Rect, clip: Rect, pills: &[Rect]) -> Option<Self> {
        (popup.is_finite() && popup.is_positive() && clip.is_finite() && clip.is_positive()
            && pills.iter().any(|&r| complete_cap(r, clip))).then(||
            Self { popup, clip, pills: pills.to_vec() })
    }
    fn same_geometry(&self, popup: Rect, clip: Rect, pills: &[Rect]) -> bool {
        self.popup == popup && self.clip == clip && self.pills.as_slice() == pills
    }
    fn variant(&self, pos: Pos2) -> Option<usize> {
        if !self.clip.contains(pos) || !self.popup.contains(pos) { return None; }
        let mut hits = self.pills.iter().enumerate().filter(|(_, rect)| complete_cap(**rect, self.clip) && rect.contains(pos));
        let (index, _) = hits.next()?;
        hits.next().is_none().then_some(index)
    }
}

#[derive(Clone, Debug)]
struct NativeExtendedTouch {
    view: NativeExtendedView,
    device: egui::TouchDeviceId,
    finger: egui::TouchId,
    anchor: Id,
    anchor_rect: Rect,
    base: char,
    pos: Pos2,
    frame: u64,
    strip: Option<NativeExtendedStrip>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NativeExtendedEdge {
    Held,
    End(Pos2),
    Retired,
}

impl NativeExtendedTouch {
    fn begin(view: NativeExtendedView, cap: &RenderedCap, events: &[egui::Event],
        frame: u64, pressed: bool, down: bool, released: bool) -> Option<Self> {
        use egui::{Event, TouchPhase};
        if !pressed || !down || released || !complete_cap(cap.rect, view.cap_clip) {
            return None;
        }
        let mut contacts = events.iter().filter_map(|event| match *event {
            Event::Touch { device_id, id, phase, pos, .. } => Some((device_id, id, phase, pos)),
            _ => None,
        });
        let (device, finger, phase, pos) = contacts.next()?;
        if phase != TouchPhase::Start || contacts.next().is_some()
            || !cap.rect.contains(pos) || !view.surface_clip.contains(pos)
            || events.iter().any(|e| matches!(e, Event::WindowFocused(false) | Event::PointerGone)) {
            return None;
        }
        Some(Self { view, device, finger, anchor: cap.id, anchor_rect: cap.rect,
            base: cap.extended_base?, pos, frame, strip: None })
    }

    // Preserve an already-projected legitimate quick tap; do not invent
    // a click when the original Focus gate did not accept it.
    fn same_batch_short_tap(cap: &RenderedCap, events: &[egui::Event]) -> bool {
        use egui::{Event, TouchPhase};
        let mut contact = None;
        let mut ended = false;
        for e in events {
            match *e {
                Event::WindowFocused(false) => return false,
                Event::PointerGone if !ended => return false,
                Event::Touch { device_id, id, phase, pos, .. } => {
                    if !cap.rect.contains(pos) || ended { return false; }
                    match phase {
                        TouchPhase::Start if contact.is_none() => contact = Some((device_id, id)),
                        TouchPhase::Move if contact == Some((device_id, id)) => {},
                        TouchPhase::End if contact == Some((device_id, id)) => ended = true,
                        _ => return false,
                    }
                }
                _ => {}
            }
        }
        ended
    }

    fn current_anchor(&self, view: NativeExtendedView, caps: &[RenderedCap]) -> bool {
        self.view == view && caps.iter().any(|cap| cap.id == self.anchor
            && cap.rect == self.anchor_rect && cap.extended_base == Some(self.base)
            && complete_cap(cap.rect, view.cap_clip))
    }

    fn advance(&mut self, frame: u64, events: &[egui::Event],
        pressed: bool, down: bool, released: bool) -> NativeExtendedEdge {
        use egui::{Event, TouchPhase};
        // A repeated egui pass must not consume the same native edge twice.
        if frame == self.frame { return NativeExtendedEdge::Held; }
        if self.frame.checked_add(1) != Some(frame) || pressed {
            return NativeExtendedEdge::Retired;
        }
        let region = self.strip.as_ref().map_or(self.anchor_rect, |strip|
            self.anchor_rect.union(strip.popup).intersect(strip.clip));
        let mut end = None;
        let mut gone = false;
        for event in events {
            match *event {
                Event::WindowFocused(false) => return NativeExtendedEdge::Retired,
                Event::PointerGone => gone = true,
                Event::Touch { device_id, id, phase, pos, .. } => {
                    if self.device != device_id || self.finger != id || end.is_some()
                        || !pos.x.is_finite() || !pos.y.is_finite()
                        || !region.contains(pos) || !self.view.surface_clip.contains(pos) {
                        return NativeExtendedEdge::Retired;
                    }
                    match phase {
                        TouchPhase::Move => self.pos = pos,
                        TouchPhase::End => { self.pos = pos; end = Some(pos); }
                        _ => return NativeExtendedEdge::Retired,
                    }
                }
                _ => {}
            }
        }
        self.frame = frame;
        if let Some(pos) = end {
            // A native end may have a matching projected PointerGone. A
            // second held mouse/finger or a standalone lost pointer is not it.
            if down { NativeExtendedEdge::Retired } else { NativeExtendedEdge::End(pos) }
        } else if gone || released || !down {
            NativeExtendedEdge::Retired
        } else { NativeExtendedEdge::Held }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LauncherCaretField {
    Search,
    Library,
}

impl LauncherCaretField {
    fn target(self) -> Id {
        Id::unique(match self {
            Self::Search => "bp-osk-search",
            Self::Library => "bp-osk-lib",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LauncherCaretScope {
    pub(super) field: LauncherCaretField,
    pub(super) owner: u64,
    pub(super) login_epoch: u64,
    pub(super) visit: u64,
}

/// Root may allow just one already-open ordinary field while its parent Ui
/// stays disabled. This token expires at the end of the current egui pass.
pub(super) fn set_launcher_caret_scope(
    ctx: &egui::Context,
    scope: Option<LauncherCaretScope>,
    screen: Rect,
    host_scale: f32,
) {
    let pass = ctx.cumulative_pass_nr();
    let key = launcher_caret_key(ctx);
    ctx.data_mut(|data| data.insert_temp(key, (pass, scope, screen, host_scale)));
}

fn launcher_caret_key(ctx: &egui::Context) -> Id {
    Id::new(("launcher-osk-caret-scope", ctx.viewport_id()))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum LauncherCaretContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LauncherCaretWitness {
    scope: LauncherCaretScope,
    opened_at: u64,
    clip: Rect,
    dock: Rect,
    // The live regular field can be edited before paint. This transient
    // identity retains no draft text and never crosses an owner/visit.
    draft: Id,
    paint_scale: f32,
    pixels_per_point: f32,
}

#[derive(Default)]
struct LauncherCaretTap {
    presented: Option<(u64, LauncherCaretWitness)>,
    down: Option<(LauncherCaretContact, Pos2)>,
}

impl LauncherCaretTap {
    fn release(
        &mut self,
        frame: u64,
        witness: LauncherCaretWitness,
        events: &[egui::Event],
    ) -> Option<Pos2> {
        use egui::{Event, PointerButton, TouchPhase};

        let previous = self.presented.replace((frame, witness));
        if let Some((f, old)) = previous
            && f == frame
        {
            if old != witness {
                // An additional layout pass changed what had been presented.
                *self = Self::default();
            }
            return None;
        }
        if !previous.is_some_and(|(f, old)| f.checked_add(1) == Some(frame) && old == witness) {
            self.down = None;
            return None;
        }
        let rect = witness.clip;
        let has_touch = self.down.is_some_and(|(kind, _)| matches!(kind, LauncherCaretContact::Touch(..)))
            || events.iter().any(|event| matches!(event, Event::Touch { .. }));
        let valid = |(pressed, origin): (LauncherCaretContact, Pos2), kind, at: Pos2| {
            pressed == kind && rect.contains(at) && origin.distance(at) < 8.0
        };
        let mut released = None;
        for event in events {
            let edge = match *event {
                Event::WindowFocused(false) | Event::MouseWheel { .. } | Event::Zoom(_)
                | Event::Key { pressed: true, .. } | Event::Text(_) | Event::Paste(_) | Event::Ime(_) => {
                    self.down = None;
                    return None;
                }
                // Consume the native contact identity, not its projected
                // duplicate mouse events. A second contact cancels the tap.
                Event::Touch { device_id, id, phase, pos, .. } => {
                    Some((LauncherCaretContact::Touch(device_id, id), phase, pos))
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } if !has_touch => {
                    Some((LauncherCaretContact::Mouse,
                        if pressed { TouchPhase::Start } else { TouchPhase::End }, pos))
                }
                Event::PointerMoved(pos) if !has_touch && self.down.is_some() => {
                    Some((LauncherCaretContact::Mouse, TouchPhase::Move, pos))
                }
                Event::PointerGone if !has_touch && self.down.is_some() => {
                    self.down = None;
                    return None;
                }
                _ => None,
            };
            let Some((kind, phase, at)) = edge else { continue };
            match phase {
                TouchPhase::Start if self.down.is_none() && released.is_none() && rect.contains(at) => {
                    self.down = Some((kind, at));
                }
                TouchPhase::Move if self.down.is_some_and(|d| valid(d, kind, at)) => {}
                TouchPhase::End if released.is_none() && self.down.is_some_and(|d| valid(d, kind, at)) => {
                    released = Some(at);
                    self.down = None;
                }
                _ => {
                    self.down = None;
                    return None;
                }
            }
        }
        released
    }
}

#[cfg(test)]
mod w33_launcher_caret_tests {
    use super::*;
    use egui::{Event, PointerButton, TouchPhase};

    fn witness() -> LauncherCaretWitness {
        LauncherCaretWitness {
            scope: LauncherCaretScope {
                field: LauncherCaretField::Search,
                owner: 7, login_epoch: 9, visit: 11,
            },
            opened_at: 2.0_f64.to_bits(),
            clip: Rect::from_min_max(pos2(20.0, 20.0), pos2(100.0, 50.0)),
            dock: Rect::from_min_size(pos2(0.0, 200.0), vec2(400.0, 180.0)),
            draft: Id::new("synthetic-draft"),
            paint_scale: 1.0,
            pixels_per_point: 1.0,
        }
    }

    fn touch(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn w33_launcher_caret_one_real_contact_is_not_projected_twice() {
        let w = witness();
        let at = w.clip.center();
        let mut gate = LauncherCaretTap::default();
        assert_eq!(gate.release(1, w, &[]), None);
        assert_eq!(gate.release(2, w, &[button(at, true), touch(7, TouchPhase::Start, at)]), None);
        assert_eq!(gate.release(3, w, &[
            button(at, false), Event::PointerGone, touch(7, TouchPhase::End, at),
        ]), Some(at));
        assert_eq!(gate.release(3, w, &[touch(7, TouchPhase::End, at)]), None);
        assert_eq!(gate.release(4, w, &[button(at, false)]), None);
        assert_eq!(gate.release(5, w, &[button(at, true)]), None);
        assert_eq!(gate.release(6, w, &[button(at, false), Event::PointerGone]), Some(at));
    }

    #[test]
    fn w33_launcher_caret_invalidates_drag_hide_reflow_owner_or_old_release() {
        let w = witness();
        let at = w.clip.center();
        for changed in [
            LauncherCaretWitness { scope: LauncherCaretScope { owner: 8, ..w.scope }, ..w },
            LauncherCaretWitness { scope: LauncherCaretScope { visit: 12, ..w.scope }, ..w },
            LauncherCaretWitness { scope: LauncherCaretScope { login_epoch: 10, ..w.scope }, ..w },
            LauncherCaretWitness { scope: LauncherCaretScope { field: LauncherCaretField::Library, ..w.scope }, ..w },
            LauncherCaretWitness { opened_at: 3.0_f64.to_bits(), ..w },
            LauncherCaretWitness { clip: w.clip.translate(vec2(1.0, 0.0)), ..w },
            LauncherCaretWitness { dock: w.dock.translate(vec2(0.0, -200.0)), ..w },
            LauncherCaretWitness { paint_scale: 1.25, ..w },
            LauncherCaretWitness { draft: Id::new("changed"), ..w },
        ] {
            let mut gate = LauncherCaretTap::default();
            assert_eq!(gate.release(1, w, &[]), None);
            assert_eq!(gate.release(2, w, &[button(at, true)]), None);
            assert_eq!(gate.release(3, changed, &[button(at, false)]), None);
        }
        for events in [
            vec![Event::PointerMoved(at + vec2(30.0, 0.0)), button(at, false)],
            vec![Event::WindowFocused(false), button(at, false)],
            vec![Event::PointerGone, button(at, false)],
            vec![touch(7, TouchPhase::End, at), button(at, false)],
            vec![button(w.clip.right_bottom() + vec2(1.0, 1.0), false)],
        ] {
            let mut gate = LauncherCaretTap::default();
            gate.release(1, w, &[]);
            gate.release(2, w, &[button(at, true)]);
            assert_eq!(gate.release(3, w, &events), None);
        }
        let mut gate = LauncherCaretTap::default();
        gate.release(1, w, &[]);
        gate.release(2, w, &[touch(7, TouchPhase::Start, at)]);
        assert_eq!(gate.release(3, w, &[
            touch(7, TouchPhase::Cancel, at), touch(7, TouchPhase::End, at),
        ]), None);
        gate.release(4, w, &[button(at, true)]);
        assert_eq!(gate.release(6, w, &[button(at, false)]), None);
    }

    #[test]
    fn w33_launcher_caret_needs_a_fresh_root_permit_without_enabling_the_ui() {
        let ctx = egui::Context::default();
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
        );
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let field = Rect::from_min_size(pos2(60.0, 65.0), vec2(240.0, 36.0));
        let pos = field.center();
        let scope = LauncherCaretScope { field: LauncherCaretField::Library, ..witness().scope };
        let mut state = OskState::default();
        state.sync_target(scope.field.target(), "abc");
        state.field_rect = Some(field);
        state.nav_sounds = false;
        // A new target retires old presses. Render the actual keyboard through
        // its opening/settled neutral frames so that its owner, not a private
        // test assignment, retires the old-release fence. The launcher field
        // remains disabled throughout every interaction below.
        assert!(state.ignore_pointer_release);
        for now in [1.0, 1.5, 2.0] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
                },
                |ui| {
                    assert!(draw_overlay(&mut state, ui, &Theme::default(), 1.0, screen, now,
                        "Done", OskInput::default()).is_empty());
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
        assert!(!state.ignore_pointer_release, "neutral keyboard must retire the old-release fence");
        assert!(!state.last_caps.is_empty(), "keyboard must have reached its real live layout");

        let mut now = 2.0;
        let mut tick = |grant, events| {
            now += 0.016;
            let mut result = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), events, focused: true, time: Some(now), ..Default::default() },
                |ui| {
                    ui.disable();
                    if grant {
                        set_launcher_caret_scope(ui.ctx(), Some(scope), screen, 1.0);
                    }
                    assert!(!ui.is_enabled());
                    assert!(ui.is_visible());
                    result = state.launcher_caret_release(ui, scope, "abc", field, 1.0, now);
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            result
        };
        assert_eq!(tick(true, vec![]), None);
        assert_eq!(tick(true, vec![button(pos, true)]), None);
        assert_eq!(tick(false, vec![button(pos, false)]), None);
        assert_eq!(tick(true, vec![]), None);
        assert_eq!(tick(true, vec![button(pos, true)]), None);
        assert_eq!(tick(true, vec![button(pos, false)]), Some(pos));
    }

    #[test]
    fn w50_long_draft_caret_stroke_respects_clipped_field_at_common_scales() {
        let ctx = egui::Context::default();
        let text = "synthetic long draft repeated synthetic long draft repeated";
        let theme = Theme::default();
        for scale in [1.0_f32, 1.42, 1.5] {
            let inner = Rect::from_min_size(pos2(36.0, 44.0), vec2(108.0, 9.0) * scale);
            // The real shared painter can receive a short clipped row,
            // and an enclosing parent permits ink beyond that row.
            let (x, span, width) = single_line_caret_stroke(inner, inner.right()).unwrap();
            assert!(x + width * 0.5 <= inner.right() + 0.001);
            assert!(*span.start() - width * 0.5 >= inner.top() - 0.001);
            assert!(*span.end() + width * 0.5 <= inner.bottom() + 0.001);
            let outer = inner.expand(20.0);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter().with_clip_rect(outer);
                let font = FontId::proportional(18.0 * scale);
                let (_, origin, _) = single_line_ink(&p, inner, text, font.clone(), theme.text, text.chars().count());
                assert!(origin.x < inner.left(), "fixture must scroll the long draft");
                paint_single_line_selection(&p, inner, text, "", font, &theme,
                    0.0, true, text.chars().count(), None);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let line = out.shapes.iter().find(|shape| matches!(&shape.shape,
                egui::Shape::LineSegment { stroke, .. } if stroke.width == 2.5 && stroke.color == theme.accent))
                .expect("real active caret line");
            assert_eq!(line.clip_rect, inner, "actual line clip must be the field, not the parent");
            if let egui::Shape::LineSegment { points, stroke } = &line.shape {
                assert!(points.iter().all(|point| inner.shrink(stroke.width * 0.5).expand(0.001).contains(*point)));
            }
        }
    }

    #[test]
    fn m28w_clipped_preedit_ink_tap_and_ime_share_the_shaped_column() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let before = "synthetic preedit ".repeat(18);
        let text = format!("{before}W\u{4f60}\u{597d}\u{1f469}\u{200d}\u{1f680}X");
        let caret = before.chars().count() + 1;
        let inside_emoji = caret + 3;
        let selected = inside_emoji..caret; // backward selection into the ZWJ sequence
        let ink = theme.accent.gamma_multiply(0.35);
        for (scale, dpr) in [(1.0, 1.0), (1.25, 1.42), (1.5, 1.5), (2.0, 2.0)] {
            ctx.set_pixels_per_point(dpr);
            let inner = Rect::from_min_size(pos2(40.0, 56.0), vec2(200.0, 38.0) * scale);
            let narrow = Rect::from_min_max(pos2(inner.right() - 26.0 * scale, inner.top()),
                inner.max);
            for visible in [inner, narrow, inner] {
                let mut expected_x = None;
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let painter = ui.painter().with_clip_rect(visible);
                    let font = FontId::proportional(18.0 * scale);
                    let (galley, origin, local) =
                        single_line_ink(&painter, inner, &text, font.clone(), theme.text, caret);
                    assert_eq!(galley.rows.len(), 1);
                    let x = origin.x + local;
                    assert!(visible.shrink(1.25).expand(0.01).contains(pos2(x, inner.center().y)));
                    let at = pos2(x, inner.center().y);
                    assert_eq!(library_launcher_caret_at(
                        &painter, inner, &text, font.clone(), theme.text, caret, at,
                    ), caret);
                    let ime = single_line_ime_cursor_rect(
                        &painter, inner, &text, font.clone(), theme.text, caret,
                    );
                    assert!((ime.center().x - x).abs() < 0.01);
                    assert!(visible.contains_rect(ime));
                    paint_single_line_selection(&painter, inner, &text, "", font, &theme, 0.0,
                        true, caret, Some(selected.clone()));
                    expected_x = Some(x);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let x = expected_x.unwrap();
                assert!(out.shapes.iter().any(|shape| shape.clip_rect == visible
                    && matches!(&shape.shape, egui::Shape::LineSegment { points, stroke }
                        if stroke.width == SINGLE_LINE_CARET_WIDTH
                        && points.iter().all(|point| (point.x - x).abs() < 0.01))));
                assert!(out.shapes.iter().any(|shape| shape.clip_rect == visible
                    && matches!(&shape.shape, egui::Shape::Rect(rect)
                        if rect.fill == ink && rect.rect.is_positive())));
            }
        }
    }

    #[test]
    fn w52_shared_field_caret_is_steady_only_with_effective_reduced_motion() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 300.0));
        for text in ["synthetic draft repeated long field", "\u{4f60}\u{597d}abc\u{4e16}\u{754c}"] {
            for scale in [1.0_f32, 1.25, 1.5] {
                let inner = Rect::from_min_size(pos2(36.0, 44.0), vec2(108.0, 26.0) * scale);
                let mut geometry = None;
                for (reduced, now, active, expected_alpha) in [
                    (false, 1.0, true, Some(1.0)),
                    (false, 1.5, true, Some(0.25)),
                    (true, 1.5, true, Some(1.0)),
                    (true, 2.0, true, Some(1.0)),
                    (true, 2.5, true, Some(1.0)),
                    (true, 2.5, false, None),
                    (false, 2.5, true, Some(0.25)),
                    (false, 3.0, false, None),
                ] {
                    paint::set_reduced_motion_ctx(&ctx, reduced);
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        let p = ui.painter().with_clip_rect(inner.expand(12.0));
                        paint_single_line_selection(&p, inner, text, "", FontId::proportional(18.0 * scale),
                            &theme, now, active, text.chars().count(), Some(0..1));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    let caret = out.shapes.iter().find_map(|shape| {
                        let egui::Shape::LineSegment { points, stroke } = &shape.shape else { return None };
                        (stroke.width == 2.5).then_some((*points, *stroke, shape.clip_rect))
                    });
                    match expected_alpha {
                        Some(alpha) => {
                            let (points, stroke, clip) = caret.expect("active shared field paints its caret");
                            assert_eq!(stroke.color, theme.accent.gamma_multiply(alpha));
                            assert_eq!(clip, inner);
                            assert!(points.iter().all(|p| inner.shrink(stroke.width * 0.5).expand(0.001).contains(*p)));
                            assert_eq!(*geometry.get_or_insert(points), points, "paint preference does not move the caret");
                        }
                        None => assert!(caret.is_none(), "inactive field never paints a caret"),
                    }
                }
            }
        }
    }

    #[test]
    fn w33_launcher_caret_uses_shaped_scrolled_text_and_keeps_preedit() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        state.allow_pinyin(true);
        let mut actions = Vec::new();
        for ch in "ni".chars() {
            compose(&mut state, OverlayAction::Char(ch), &mut actions);
        }
        assert!(actions.is_empty());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let text = "long synthetic launcher field repeated twice long synthetic launcher field e\u{301}XY";
            let end = text.chars().count();
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let inner = Rect::from_min_size(pos2(80.0, 80.0), vec2(180.0, 32.0) * scale);
                let font = FontId::proportional(18.0 * scale);
                let (galley, origin, _) = single_line_ink(
                    ui.painter(), inner, text, font.clone(), Color32::WHITE, end,
                );
                assert!(origin.x < inner.left(), "fixture must exercise horizontal scroll");
                let column = |index| origin.x + galley.pos_from_cursor(egui::text::CCursor::new(index)).min.x;
                let x = column(end - 2);
                assert!(inner.contains(pos2(x, inner.center().y)));
                assert_eq!(library_launcher_caret_at(ui.painter(), inner, text, font, Color32::WHITE,
                    end, pos2(x + 0.1, inner.center().y)), end - 2);
                let inside_combining = end - 3;
                let snapped = launcher_caret_from_paint(
                    text, &galley, origin, pos2(column(inside_combining), inner.center().y),
                );
                assert!(snapped == inside_combining - 1 || snapped == inside_combining + 1);
            }
            state.selected_all = true;
            state.apply_launcher_caret(ui.ctx(), 2);
            assert_eq!(state.caret, 2);
            assert!(!state.selected_all);
            assert_eq!(state.pinyin.preedit(), "ni");
            assert!(state.composing());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }
}

// A partial range is real only while the chat composer has published its
// normal selection affordance. Offsets alone are never reused on new text.
#[derive(Clone, Copy)]
struct ChatSelection {
    anchor: usize,
    active: usize,
    revision: Id,
}

#[derive(Clone, Copy)]
struct ChatSelectionSurface {
    activity: bool,
    target: Id,
    viewport: egui::ViewportId,
    frame: u64,
}

// One locally accepted physical candidate in a positively painted text owner.
// Hold only the displaced range, never a full-field history, and retire it when
// the owner, layout, revision or edit intent changes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CandidateUndoScope {
    target: Id,
    viewport: egui::ViewportId,
    activity: bool,
    layout: u64,
}

struct CandidateUndo {
    scope: CandidateUndoScope,
    bytes: std::ops::Range<usize>,
    displaced: String,
    word: &'static str,
    before_caret: usize,
    before_selected_all: bool,
    before_selection: Option<ChatSelection>,
    after_caret: usize,
    after_revision: Id,
}

impl CandidateUndo {
    fn still_matches(&self, state: &OskState, text: &str, scope: Option<CandidateUndoScope>) -> bool {
        scope == Some(self.scope)
            && state.caret == self.after_caret
            && !state.selected_all
            && state.chat_selection.is_none()
            && Id::new(text) == self.after_revision
            && text.get(self.bytes.clone()) == Some(self.word)
    }
}

// Per-paint metadata for fields that require whole-word admission. The
// renderer still emits the ordinary OverlayAction protocol for other owners.
struct AliasOverlayEdit {
    room: usize,
    chunks: Vec<BoundedOverlayChunk>,
    rejected_word: bool,
}

impl AliasOverlayEdit {
    fn new(room: usize) -> Self {
        Self { room, chunks: Vec::new(), rejected_word: false }
    }
}

struct BoundedOverlayChunk {
    span: std::ops::Range<usize>,
    before_candidate: Option<super::pinyin::Spelling>,
}

/// Actual launcher field identity; the ticket itself is owned only by this
/// keyboard visit and removed on reset, target change, blur or next input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LauncherPasteScope {
    pub owner: u64,
    pub login: u64,
    pub connection: (Option<u64>, u64),
    pub logged_in: bool,
    pub online: bool,
    pub visit: u64,
    pub target: Id,
    pub viewport: egui::ViewportId,
}

struct LauncherPaste {
    scope: LauncherPasteScope,
    ticket: eframe::scoped_text_paste::Ticket,
}

/// One accepted visible layout switch; never durable by itself.
pub(super) struct GlobeLayoutSwitch {
    pub(super) before: OskPreferences,
    pub(super) from: OskInputLanguage,
    pub(super) to: OskInputLanguage,
    pass: (egui::ViewportId, u64, u64),
    pub(super) target: Id,
    revision: u64,
}

#[cfg(test)]
impl GlobeLayoutSwitch {
    pub(super) fn fixture(before: OskPreferences, from: OskInputLanguage, to: OskInputLanguage) -> Self {
        Self { before, from, to, pass: (egui::ViewportId::ROOT, 1, 1),
            target: Id::unique("synthetic-globe-only"), revision: 1 }
    }
}

/// Keyboard mode, caret, focus, and touchpad state shared across Big Picture screens.
pub struct OskState {
    // Fresh, display-only settings preview never owns real keyboard input or shell geometry.
    preview_only: bool,
    pub cyrillic: bool,
    // None preserves the established EN/Pinyin/RU flags and fixtures.
    direct_layout: Option<OskInputLanguage>,
    native_layout_revision: u64,
    // Process-local public layout only: no field ID, text or composition.
    last_settings_layout: Option<(i18n::Lang, OskInputLanguage)>,
    launcher_layout_admitted: bool,
    chinese_layout: bool,
    pinyin_enabled: bool,
    local_draft: bool,
    // OS-owned game/Web fields are transactions: Back cancels the entire draft.
    cancel_owner: bool,
    // The native game layer routes B to the whole draft/request, including
    // on extra pages. Standalone launcher/Web keyboards keep their own policy.
    game_layer_back: bool,
    pinyin: super::pinyin::Pinyin,
    // Live extra-page visit only: bounded spelling/page, never committed text.
    // The exact field owns it; owner/policy/close changes discard it.
    extra_spelling: Option<(Id, super::pinyin::Spelling)>,
    // Physical edits precede pad dispatch. Keep only the affected frame,
    // never the spelling or the contents of the edited field.
    preedit_edit_frame: Option<u64>,
    // Physical chat edits run before pad dispatch. If they retire a
    // composition, Back still belongs to that frame's inner layer.
    chat_preedit_retired_on: Option<(egui::ViewportId, u64)>,
    chat_keyboard_epoch: u64,
    // A discarded/replayed pass must not reuse a sublayer's transition
    // or accepted emoji edit against newly restored candidate slots.
    layer_transition_on: Option<(egui::ViewportId, u64)>,
    physical_draft_frame: Option<u64>,
    /// Effective modifier retained for existing callers and key legend code.
    pub shift: bool,
    // Only the ordinary Steam screen Shift cap may enter the sticky state.
    // Caps/L3 and the legacy LT boolean are independent.
    shift_locked: bool,
    pub caps: bool,
    pub symbols: bool,
    pub emoji_mode: bool,
    steam_extra_page: SteamExtraPage,
    steam_extra_entry: Option<Id>,
    steam_emoji_category: usize,
    steam_emoji_page: usize,
    owned_asset_view: Option<Id>,
    owned_asset_drag: Option<(Id, Rect, Pos2)>,
    steam_emoji_recent: Vec<EmojiItem>,
    steam_emoji_recent_owner: Option<Id>,
    emoji_learning: bool,
    pending_emoji_edit: Option<PendingEmojiEdit>,
    alias_overlay_edit: Option<AliasOverlayEdit>,
    pub theme_preset: OskThemePreset,
    prefs: OskPreferences,
    position_surface: OskPositionSurface,
    prefs_initialized: bool,
    last_ctx_prefs: Option<OskPreferences>,
    globe_switch: Option<GlobeLayoutSwitch>,
    globe_last_frame: Option<(egui::ViewportId, u64)>,
    pub ctrl: bool,
    pub alt: bool,
    pub master_bar: bool,
    pub fn_keys_page: bool,
    /// Extra legacy Controller preference for touchpad crossings only.
    pub hover_haptics: bool,
    /// When true, collapses OSK slide-in and key-pop animations (`bigpicture_instant_menus`).
    pub instant_menus: bool,
    /// When true, emits subtle navigation sounds on OSK key moves/presses.
    pub nav_sounds: bool,
    pub caret: usize,
    pub selected_all: bool,
    chat_selection: Option<ChatSelection>,
    chat_selection_surface: Option<ChatSelectionSurface>,
    candidate_undo: Option<CandidateUndo>,
    activity_ime_armed: bool,
    activity_ime_composing: bool,
    // A layout/page/owner boundary may be followed by an old system terminal
    // event. Keep only a fence, not the preedit or the draft.
    activity_ime_retired: bool,
    activity_ime_frame: Option<(egui::ViewportId,u64)>,
    active_target: Option<Id>,
    launcher_paste: Option<LauncherPaste>,
    retired_steam_layer: RetiredSteamLayer,
    launcher_caret: LauncherCaretTap,
    pub focus: Focus,
    touchpads: [client::TouchpadFinger; 2],
    trigger_click: trigger_click::TriggerClick,
    pad_clicks: Vec<(usize, PadPress<client::TouchpadFinger>)>,
    last_hovered_key: [Option<Id>; 2],
    pad_holds: [Option<PadPress<HoldState>>; 2],
    pointer_hold: Option<HoldState>,
    native_extended_touch: Option<NativeExtendedTouch>,
    native_candidate_press: Option<NativeCandidatePress>,
    emoji_pointer_nav: Option<(Id, Rect)>,
    // A valid game Cancel capture remains exclusive through its release
    // frame, even if the finger drifts away from the cap without clicking.
    game_cancel_pointer_pending: bool,
    ignore_pointer_release: bool,
    confirm_hold: Option<HoldState>,
    confirm_down: bool,
    launcher_x_down: bool,
    launcher_x_fresh: bool,
    backspace_repeat: Option<BackspaceRepeat>,
    // Physical Backspace is independent of the painted X/cap hold. Its
    // repeat tail may only edit the domain and modifier mode of a fresh edge.
    physical_delete: Option<bool>, // original physical Delete domain (preedit or body)
    physical_backspace: Option<(bool, bool)>, // (preedit, word)
    // A deletion pointer press already edited once: its eventual click must
    // never delete again, even after the repeat itself was retired.
    backspace_pointer_release: bool,
    extended_popup: Option<ExtendedKeysPopup>,
    emoji_tint_popup: Option<EmojiTintPopup>,
    extended_release_fence: bool,
    opened_at: Option<f64>,
    // Launcher-only MT-28 visual tail can finish on the first armed input.
    // Keep the 160 ms ownership clock independent from that paint decision.
    launcher_motion_settled: bool,
    reveal_pending: bool,
    pub field_rect: Option<Rect>,
    search_dock_frame: Option<SearchDockFrame>,
    /// Explicit game text-box rect to avoid (e.g. `ShowFloatingGamepadTextInput`);
    /// overrides `OskPositionMode` so the floating keyboard always docks opposite.
    pub avoid_rect: Option<Rect>,
    function_key: Option<egui::Key>,
    key_pop: Option<(Id, f64)>,
    // MT-29 is a press-edge effect, independent of release-time text editing.
    launcher_key_shine: Option<(Id, f64)>,
    last_caps: Vec<(Id, Rect)>,
    pass_scratch: OskPassScratch,
}

#[derive(Clone, Copy, Default)]
enum RetiredSteamLayer {
    #[default]
    None,
    AwaitVisibleFrame,
    Draining(u64),
}

#[cfg(test)]
impl OskState {
    /// Last real key rectangles registered by draw_overlay, not a geometry substitute.
    pub(super) fn rendered_key_bounds(&self) -> Option<Rect> {
        self.last_caps.iter().map(|(_, rect)| *rect).reduce(|a, b| a.union(b))
    }
}

impl Default for OskState {
    fn default() -> Self {
        Self {
            preview_only: false,
            cyrillic: false,
            direct_layout: None,
            native_layout_revision: 0,
            last_settings_layout: None,
            launcher_layout_admitted: false,
            chinese_layout: false,
            pinyin_enabled: false,
            local_draft: false,
            cancel_owner: false,
            game_layer_back: false,
            pinyin: Default::default(),
            extra_spelling: None,
            preedit_edit_frame: None,
            chat_preedit_retired_on: None,
            chat_keyboard_epoch: 0,
            layer_transition_on: None,
            physical_draft_frame: None,
            shift: false,
            shift_locked: false,
            caps: false,
            symbols: false,
            emoji_mode: false,
            steam_extra_page: SteamExtraPage::Keyboard,
            steam_extra_entry: None,
            steam_emoji_category: 0,
            steam_emoji_page: 0,
            owned_asset_view: None,
            owned_asset_drag: None,
            steam_emoji_recent: Vec::new(),
            steam_emoji_recent_owner: None,
            emoji_learning: false,
            pending_emoji_edit: None,
            alias_overlay_edit: None,
            theme_preset: OskThemePreset::default(),
            prefs: OskPreferences::default(),
            position_surface: OskPositionSurface::Desktop,
            prefs_initialized: false,
            last_ctx_prefs: None,
            globe_switch: None,
            globe_last_frame: None,
            ctrl: false,
            alt: false,
            master_bar: false,
            fn_keys_page: false,
            hover_haptics: true,
            instant_menus: false,
            nav_sounds: true,
            caret: 0,
            selected_all: false,
            chat_selection: None,
            chat_selection_surface: None,
            candidate_undo: None,
            activity_ime_armed: false,
            activity_ime_composing: false,
            activity_ime_retired: false,
            activity_ime_frame: None,
            active_target: None,
            launcher_paste: None,
            retired_steam_layer: RetiredSteamLayer::default(),
            launcher_caret: LauncherCaretTap::default(),
            focus: Focus::default(),
            touchpads: [client::TouchpadFinger::default(); 2],
            trigger_click: trigger_click::TriggerClick::default(),
            pad_clicks: Vec::new(),
            last_hovered_key: [None; 2],
            pad_holds: [None; 2],
            pointer_hold: None,
            native_extended_touch: None,
            native_candidate_press: None,
            emoji_pointer_nav: None,
            game_cancel_pointer_pending: false,
            ignore_pointer_release: false,
            confirm_hold: None,
            confirm_down: false,
            launcher_x_down: false,
            launcher_x_fresh: false,
            backspace_repeat: None,
            physical_delete: None,
            physical_backspace: None,
            backspace_pointer_release: false,
            extended_popup: None,
            emoji_tint_popup: None,
            extended_release_fence: false,
            opened_at: None,
            launcher_motion_settled: false,
            reveal_pending: false,
            field_rect: None,
            search_dock_frame: None,
            avoid_rect: None,
            function_key: None,
            key_pop: None,
            launcher_key_shine: None,
            last_caps: Vec::new(),
            pass_scratch: OskPassScratch::default(),
        }
    }
}

fn dispatch_osk_feedback(
    live: bool,
    strength: client::pads::haptics::HapticUiStrength,
    side: client::HapticSide,
    kind: client::TouchpadHaptic,
    dispatch: impl FnOnce(client::HapticSide, client::TouchpadHaptic, client::pads::haptics::HapticUiStrength),
) {
    if live && strength != client::pads::haptics::HapticUiStrength::Off {
        dispatch(side, kind, strength);
    }
}

fn emit_osk_haptic(
    live: bool, strength: client::pads::haptics::HapticUiStrength,
    side: client::HapticSide, kind: client::TouchpadHaptic,
) {
    // Virtual input tests never reach an OS or a hardware queue.
    #[cfg(test)]
    dispatch_osk_feedback(live, strength, side, kind, |_, _, _| {});
    #[cfg(not(test))]
    dispatch_osk_feedback(live, strength, side, kind, client::pads::trigger_osk_haptic);
}

impl OskState {
    /// A local, single-line draft has no system clipboard, tabs or
    /// launcher function-key actions. Those caps offer editing actions instead.
    pub(super) fn local_draft() -> Self {
        Self { local_draft: true, ..Default::default() }
    }

    pub(super) fn game_draft() -> Self {
        Self {
            cancel_owner: true,
            position_surface: OskPositionSurface::GameOverlay,
            ..Self::local_draft()
        }
    }

    pub(super) fn owned_game_layer_draft() -> Self {
        Self { game_layer_back: true, ..Self::game_draft() }
    }

    pub(super) fn game_layer_back_cancels(&self) -> bool {
        self.game_layer_back
    }

    /// A key can be committed on release. A release from the previous field,
    /// layout or composition must never type into a new one.
    pub(super) fn discard_presses(&mut self) {
        // A held touch cannot lend its queued trigger to the new cap map.
        self.trigger_click.retire(self.touchpads);
        self.launcher_caret = LauncherCaretTap::default();
        self.pending_emoji_edit = None;
        self.function_key = None;
        self.pad_clicks.clear();
        self.last_hovered_key = [None; 2];
        self.pad_holds = [None; 2];
        self.pointer_hold = None;
        self.extended_release_fence |= self.native_extended_touch.is_some();
        self.native_extended_touch = None;
        self.native_candidate_press = None;
        self.emoji_pointer_nav = None;
        self.owned_asset_drag = None;
        self.game_cancel_pointer_pending = false;
        self.confirm_hold = None;
        self.set_launcher_osk_x_down(false);
        self.backspace_repeat = None;
        self.extended_release_fence |= self.extended_popup.is_some() || self.emoji_tint_popup.is_some();
        self.extended_popup = None;
        self.emoji_tint_popup = None;
        self.key_pop = None;
        self.launcher_key_shine = None;
        // egui can still report a click when an old pointer press ends.
        self.ignore_pointer_release = true;
    }

    /// Suppress underlying focus and editor confirmation without exposing popup text.
    pub(super) fn has_extended_popup(&self) -> bool {
        self.extended_popup.is_some() || self.emoji_tint_popup.is_some()
    }

    /// Return the currently open extended accented-character popup, if any.
    #[cfg(test)]
    pub(crate) fn extended_popup(&self) -> Option<&ExtendedKeysPopup> {
        self.extended_popup.as_ref()
    }

    /// Open the inline extended accented-character strip for `base_char`, if supported.
    pub(crate) fn open_extended_popup(
        &mut self,
        anchor_id: Id,
        anchor_rect: Rect,
        base_char: char,
    ) -> bool {
        let Some(variants) = extended_keys_for(base_char) else {
            return false;
        };
        self.extended_popup = Some(ExtendedKeysPopup {
            anchor_id,
            anchor_rect,
            base_char,
            variants,
            selected: 0,
            pointer_capture: None,
        });
        true
    }

    /// Step selection horizontally within an open extended accented-character popup.
    pub(crate) fn extended_popup_step(&mut self, dir: Dir) -> bool {
        let Some(popup) = self.extended_popup.as_mut() else {
            return false;
        };
        let len = popup.variants.len();
        if len == 0 {
            return false;
        }
        match dir {
            Dir::Left => {
                popup.selected = if popup.selected == 0 { len - 1 } else { popup.selected - 1 };
                true
            }
            Dir::Right => {
                popup.selected = (popup.selected + 1) % len;
                true
            }
            Dir::Up | Dir::Down => false,
        }
    }

    /// Confirm and commit the selected accented character, closing the popup.
    pub(crate) fn extended_popup_confirm(&mut self) -> Option<char> {
        let popup = self.extended_popup.take()?;
        popup.variants.get(popup.selected).copied()
    }

    /// Dismiss any active extended accented-character popup without emitting a character.
    pub(crate) fn extended_popup_cancel(&mut self) -> bool {
        if self.extended_popup.is_none() && self.emoji_tint_popup.is_none() { return false; }
        let tint_anchor=self.emoji_tint_popup.as_ref().map(|p|p.anchor_id);
        self.discard_presses();
        self.cancel_confirm();
        if let Some(anchor)=tint_anchor {self.focus.current=Some(anchor);self.focus.by_pointer=false;}
        true
    }

    fn open_emoji_tint_popup(&mut self,id:Id,rect:Rect,base:EmojiItem,viewport:egui::ViewportId)->bool {
        let Some(variants)=base.tint_variants() else{return false;};
        if self.steam_extra_page!=SteamExtraPage::Emoji || self.cancel_owner || self.game_layer_back
            || (self.active_target.is_none() && !self.local_draft) {return false;}
        let selected=variants.iter().position(|item|item.0==base.0).unwrap_or(0);
        self.discard_presses();
        self.cancel_confirm();
        self.emoji_tint_popup=Some(EmojiTintPopup {anchor_id:id,anchor_rect:rect,
            target:self.active_target,viewport,category:self.steam_emoji_category,page:self.steam_emoji_page,
            base,variants,selected,pointer_capture:None});
        true
    }

    fn steam_shift_cycle(&self, ctx: &egui::Context) -> bool {
        self.steam_extra_layout(ctx) && !self.cancel_owner && !self.game_layer_back_cancels()
    }

    fn steam_shift_visual(&self) -> SteamOskShiftVisual {
        if !self.shift { SteamOskShiftVisual::Idle }
        else if self.shift_locked { SteamOskShiftVisual::Locked }
        else { SteamOskShiftVisual::OneShot }
    }

    fn clear_shift(&mut self) {
        self.shift = false;
        self.shift_locked = false;
    }

    fn consume_shift(&mut self) {
        if !self.shift_locked || !self.shift { self.clear_shift(); }
    }

    // This is the original controller/legacy toggle, not the new screen cap.
    // LT on a sticky Shift exits it; LT from Off remains the ordinary one-shot.
    fn toggle_legacy_shift(&mut self) {
        self.shift = !self.shift;
        self.shift_locked = false;
    }

    fn toggle_screen_shift(&mut self, cycle: bool) {
        if !cycle { self.toggle_legacy_shift(); return; }
        match self.steam_shift_visual() {
            SteamOskShiftVisual::Idle => { self.shift = true; self.shift_locked = false; }
            SteamOskShiftVisual::OneShot => { self.shift = true; self.shift_locked = true; }
            SteamOskShiftVisual::Locked => self.clear_shift(),
        }
    }

    // Release transient keyboard modifiers when an edit takes over the
    // spelling. Otherwise the next letter could run a clipboard shortcut.
    fn reset_preedit_keys(&mut self) {
        self.discard_presses();
        self.ctrl = false;
        self.alt = false;
        self.clear_shift();
    }

    // The word key becomes Send/Post/Save when the spelling disappears.
    // Cancelling or erasing the word is not permission to focus that action.
    fn retire_word_focus(&mut self) {
        if self.focus.current == Some(submit_key_id()) {
            self.focus.current = None;
        }
    }

    fn erase_preedit(&mut self) {
        self.pinyin.backspace();
        if self.pinyin.is_empty() {
            self.physical_backspace = None;
            self.retire_word_focus();
        }
    }

    fn cancel_preedit(&mut self) {
        self.extra_spelling = None;
        self.cancel_active_preedit();
    }

    fn cancel_active_preedit(&mut self) {
        self.physical_backspace = None;
        self.physical_delete = None;
        self.reset_preedit_keys();
        if self.composing() {
            self.retire_word_focus();
        }
        self.pinyin.clear();
    }

    /// Only one editing stream may mutate an external draft in a frame.
    /// Cancellation still owns the frame when the overlay observes it.
    pub(super) fn reserve_physical_draft_frame(&mut self, ctx: &egui::Context) {
        self.physical_draft_frame = Some(ctx.cumulative_frame_nr());
    }

    pub(super) fn physical_draft_frame(&self, ctx: &egui::Context) -> bool {
        self.physical_draft_frame == Some(ctx.cumulative_frame_nr())
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(super) fn physical_draft_backspace(&mut self) -> Vec<OverlayAction> {
        let mut actions = Vec::new();
        compose(self, OverlayAction::Backspace, &mut actions);
        actions
    }

    /// Committed physical text is literal; an old OSK word or held cap cannot join it.
    pub(super) fn retire_for_physical_text(&mut self) {
        self.cancel_preedit();
        self.cancel_confirm();
    }

    /// Unconditionally clear any active Pinyin composition string and candidate page state.
    #[cfg(test)]
    pub fn clear_composition(&mut self) {
        self.cancel_preedit();
    }

    fn steam_extra_layout(&self, ctx: &egui::Context) -> bool {
        is_steam_skin(ctx) && active_osk_theme(ctx, self) == OskThemePreset::SteamDeckDefault
    }

    fn steam_extra_pages(&self, ctx: &egui::Context) -> bool {
        self.steam_extra_layout(ctx) && !self.composing()
    }

    fn reanchor_layout_navigation(&mut self, focus: Option<Id>) {
        self.last_caps.clear();
        self.focus = Focus::default();
        self.focus.current = focus;
    }

    fn set_steam_extra_page(&mut self, page: SteamExtraPage) {
        if self.steam_extra_page == page {
            return;
        }
        // The picker is a temporary visit, not a language change or commit.
        // Keep one bounded, owner-bound spelling off the active input path.
        // A prior accepted physical candidate's undo receipt is a different
        // edit domain; it cannot retarget an extra page or the restored word.
        self.candidate_undo = None;
        if self.steam_extra_page == SteamExtraPage::Keyboard {
            self.extra_spelling = if self.pinyin_enabled && self.chinese_layout
                && !self.cancel_owner && !self.preview_only
            {
                self.active_target.zip(self.pinyin.spelling())
            } else {
                None
            };
            self.cancel_active_preedit();
            self.emoji_mode = false;
        }
        // Direct "123" and rail entry must share the same category index.
        if page == SteamExtraPage::Symbols {
            self.steam_emoji_category = EMOJI_SYMBOL_CATEGORY;
            self.steam_emoji_page = 0;
        }
        let focus = if page == SteamExtraPage::Keyboard {
            self.steam_extra_entry.take().unwrap_or_else(|| SteamExtraPage::Emoji.entry_id())
        } else {
            if self.steam_extra_page == SteamExtraPage::Keyboard {
                self.steam_extra_entry = Some(page.entry_id());
                if page == SteamExtraPage::Emoji {
                    self.steam_emoji_category = 0;
                    self.steam_emoji_page = 0;
                }
            }
            if page == SteamExtraPage::Emoji {
                if self.steam_emoji_category == EMOJI_SYMBOL_CATEGORY {
                    self.steam_emoji_category = 0;
                    self.steam_emoji_page = 0;
                }
                emoji_category_id(self.steam_emoji_category)
            } else {
                page.tab_id()
            }
        };
        self.steam_extra_page = page;
        if page == SteamExtraPage::Keyboard {
            if let Some((owner, spelling)) = self.extra_spelling.take()
                && self.active_target == Some(owner) && self.pinyin_enabled
                && self.chinese_layout && !self.cancel_owner && !self.preview_only
            {
                self.pinyin.restore(spelling);
            }
        }
        self.retire_activity_ime();
        self.reset_preedit_keys();
        self.cancel_confirm();
        // An old page's navigation rectangles and pressed controls no
        // longer describe the keys now visible to this editor.
        self.reanchor_layout_navigation(Some(focus));
    }

    pub(super) fn sync_owned_asset_view(&mut self, next: Option<Id>) {
        if self.owned_asset_view == next {
            return;
        }
        self.owned_asset_view = next;
        self.discard_presses();
        self.cancel_confirm();
        self.last_caps.clear();
        // A disappearing asset view on Back belongs to the closed Emoji
        // page, not the keyboard's restored opening key.
        if self.steam_extra_page == SteamExtraPage::Emoji
            && ChatAssetKind::category(self.steam_emoji_category).is_some()
        {
            self.steam_emoji_page = 0;
            self.focus.current = Some(emoji_category_id(self.steam_emoji_category));
            self.focus.by_pointer = false;
        }
    }

    fn emoji_items(&self) -> Vec<EmojiItem> {
        if self.preview_only {
            return emoji_catalog(self.steam_emoji_category).to_vec();
        }
        match self.steam_emoji_category {
            0 | 4 if self.emoji_learning
                && self.active_target.is_some()
                && self.steam_emoji_recent_owner == self.active_target => self.steam_emoji_recent.clone(),
            0 | 4 => Vec::new(),
            category => emoji_catalog(category).to_vec(),
        }
    }

    pub(super) fn clear_emoji_recent(&mut self) {
        self.steam_emoji_recent.clear();
        self.steam_emoji_recent_owner = None;
        self.pending_emoji_edit = None;
    }

    /// Only a positively classified local editor learns. An unclassified,
    /// protected or externally committed draft never shares this history.
    pub(super) fn set_emoji_learning(&mut self, allowed: bool) {
        if self.emoji_learning != allowed {
            self.clear_emoji_recent();
            self.discard_presses();
            self.emoji_learning = allowed;
        }
    }

    fn remember_emoji(&mut self, item: EmojiItem) {
        let Some(owner) = self.active_target.filter(|_| self.emoji_learning) else { return; };
        if self.steam_emoji_recent_owner != Some(owner) {
            self.steam_emoji_recent.clear();
            self.steam_emoji_recent_owner = Some(owner);
        }
        self.steam_emoji_recent.retain(|prior| prior.0 != item.0);
        self.steam_emoji_recent.insert(0, item);
        self.steam_emoji_recent.truncate(EMOJI_RECENT_CAPACITY);
    }

    fn select_emoji_category(&mut self, category: usize) {
        let category = category % EMOJI_CATEGORY_COUNT;
        let page = if category == EMOJI_SYMBOL_CATEGORY {
            SteamExtraPage::Symbols
        } else {
            SteamExtraPage::Emoji
        };
        self.set_steam_extra_page(page);
        // Opening Emoji normally chooses Recent; an explicit category wins
        // after that transition (also when the shoulder leaves Symbols).
        self.steam_emoji_category = category;
        self.steam_emoji_page = 0;
        self.discard_presses();
        self.reanchor_layout_navigation(Some(emoji_category_id(category)));
    }

    fn reset_edit_state(&mut self) {
        self.extra_spelling = None;
        self.launcher_paste = None;
        if self.steam_extra_page != SteamExtraPage::Keyboard {
            self.set_steam_extra_page(SteamExtraPage::Keyboard);
            self.focus.current = None;
        }
        self.cancel_preedit();
        self.selected_all = false;
        self.clear_chat_selection_surface();
    }

    pub(super) fn accepts_input(&mut self, ctx: &egui::Context) -> bool {
        // A stale viewport flag can outlive raw focus loss. A blur and
        // refocus in one frame also invalidate old key releases.
        let focused = super::handoff::focused(ctx);
        if !focused {
            self.trigger_click.retire(self.touchpads);
            self.clear_emoji_recent();
            self.reset_edit_state();
            self.confirm_down = false;
            self.focus.pause_frame();
        }
        focused
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn demo_direction(&self, target: Id) -> Option<Dir> {
        self.focus.demo_direction(target, &self.last_caps)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn demo_composition(&self) -> Option<(&str, usize)> {
        self.pinyin_enabled.then(|| (self.pinyin.preedit(), self.pinyin.page()))
    }

    pub(super) fn composing(&self) -> bool {
        !self.pinyin.is_empty()
    }

    #[cfg(test)]
    pub(super) fn seed_bounded_pinyin_fixture(&mut self, raw: &str) {
        self.cancel_preedit();
        self.set_active_layout(OskInputLanguage::ZhCnPinyin);
        for ch in raw.chars() { self.pinyin.push(ch); }
    }

    #[cfg(test)]
    pub(super) fn bounded_pinyin_fixture(&self) -> (&str, usize, &[&'static str]) {
        (self.pinyin.preedit(), self.pinyin.page(), self.pinyin.candidates())
    }

    #[cfg(test)]
    pub(super) fn painted_bounded_candidate_fixture(&self, slot: usize) -> Option<Rect> {
        let id = Id::unique(("bp-osk-pinyin", slot + 2));
        self.last_caps.iter().find_map(|&(cap, rect)| (cap == id).then_some(rect))
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(super) fn draft_spelling(&self) -> Option<super::pinyin::Spelling> {
        self.pinyin.spelling()
    }

    pub(super) fn retry_rejected_word(&mut self, prior: Option<super::pinyin::Spelling>, actions: &[OverlayAction]) {
        // The warning can span frames. Never reverse paging, Back, or an
        // ordinary spelling edit just because the previous word was too long.
        if self.chinese_layout && self.pinyin_enabled
            && let Some(spelling) = prior
            && !actions.is_empty()
            && actions.iter().all(|a| matches!(a, OverlayAction::Char(_)))
        {
            self.pinyin.restore(spelling);
        }
    }

    /// Apply persisted OSK preferences (theme, dock position, scale, opacity,
    /// trackpad sensitivity, keyboard haptics, and enabled language rotation).
    pub fn apply_preferences(&mut self, prefs: OskPreferences) {
        let prefs = prefs.sanitized();
        #[cfg(not(test))]
        if self.prefs_initialized && self.prefs.haptic_strength() != prefs.haptic_strength() {
            client::pads::retire_osk_haptics();
        }
        // Layout/trackpad remapping invalidates a held key and its old hit map.
        // Cosmetic changes (opacity/haptics) do not interrupt normal holds.
        let layout_selected = !self.prefs_initialized || self.prefs.current_layout != prefs.current_layout;
        if layout_selected || self.prefs.enabled_languages != prefs.enabled_languages {
            self.last_settings_layout = None;
        }
        if self.prefs_initialized
            && (self.position_mode() != prefs.position_for(self.position_surface)
                || self.prefs.scale_pct != prefs.scale_pct
                || self.theme_preset != prefs.theme
                || self.prefs.trackpad_sensitivity_pct != prefs.trackpad_sensitivity_pct
                || self.prefs.enabled_languages != prefs.enabled_languages
                || layout_selected)
        {
            self.trigger_click.retire(self.touchpads);
            self.discard_presses();
            self.cancel_confirm();
            self.reanchor_layout_navigation(self.focus.current);
        }
        self.theme_preset = prefs.theme;
        self.prefs = prefs;
        self.prefs_initialized = true;
        let cycle = self.allowed_layout_cycle();
        let selected = if layout_selected { self.prefs.selected_layout_for_field(self.chinese_layout) } else { None };
        let next = selected.or_else(|| (!cycle.contains(&self.current_language())).then_some(cycle[0]));
        if let Some(next) = next.filter(|&layout| layout != self.current_language()) {
            self.cancel_preedit();
            self.set_active_layout(next);
            self.reanchor_layout_navigation(None);
        }
    }

    fn position_mode(&self) -> OskPositionMode {
        self.prefs.position_for(self.position_surface)
    }

    // Saved default belongs to a fresh visit. The existing local-only
    // switch API remains local. Only a scoped ordinary host may consume the
    // visible Globe receipt and confirm a new saved default.
    fn apply_saved_visit_layout(&mut self) -> bool {
        if let Some(layout) = self.prefs.selected_layout_for_field(self.chinese_layout) {
            self.set_active_layout(layout);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(crate) fn load_preferences_from_path(&mut self, path: &std::path::Path) {
        let loaded = OskPreferences::load_from_path(path);
        self.apply_preferences(loaded);
    }

    pub(super) fn sync_prefs(&mut self, ctx: &egui::Context) {
        let ctx_prefs = ctx.data(|d| {
            d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))
                .map(OskPreferences::sanitized)
        });
        if let Some(updated) = ctx_prefs {
            if !self.prefs_initialized || self.last_ctx_prefs.as_ref() != Some(&updated) {
                self.last_ctx_prefs = Some(updated.clone());
                self.retire_globe_write_for_frame(ctx);
                self.apply_preferences(updated);
            }
        } else if !self.prefs_initialized {
            let mut startup = startup_osk_prefs();
            if self.theme_preset != OskThemePreset::default()
                && startup.theme == OskThemePreset::default()
            {
                startup.theme = self.theme_preset;
            }
            self.retire_globe_write_for_frame(ctx);
            self.apply_preferences(startup);
        }
    }

    fn effective_hover_haptics(&self) -> bool {
        self.hover_haptics && self.prefs.haptic_strength() != client::pads::haptics::HapticUiStrength::Off
    }

    fn current_language(&self) -> OskInputLanguage {
        if self.pinyin_enabled {
            OskInputLanguage::ZhCnPinyin
        } else if self.cyrillic {
            OskInputLanguage::RuRu
        } else {
            self.direct_layout.unwrap_or(OskInputLanguage::EnUsQwerty)
        }
    }

    pub(super) fn recent_settings_layout(
        &mut self, prefs: &OskPreferences, language: i18n::Lang,
    ) -> Option<OskInputLanguage> {
        if prefs.current_layout.is_some() || prefs.enabled_languages != self.prefs.enabled_languages {
            // A closed OSK does not necessarily sync every edit. Retire the
            // observation here too so A–B–A cannot re-use it after a change.
            self.last_settings_layout = None;
            return None;
        }
        self.last_settings_layout
            .filter(|(observed_language, _)| *observed_language == language)
            .map(|(_, layout)| layout)
    }

    fn record_settings_layout(&mut self, language: i18n::Lang) {
        let layout = self.current_language();
        if self.launcher_layout_admitted && self.prefs_initialized && !self.preview_only
            && !self.local_draft && !self.cancel_owner && !self.game_layer_back
            && self.prefs.current_layout.is_none() && self.prefs.enabled_languages.contains(&layout)
        {
            self.last_settings_layout = Some((language, layout));
        }
    }

    /// Static layout identity only. Never expose preedit or field contents.
    pub(super) fn qa_language(&self) -> &'static str {
        match self.current_language() {
            OskInputLanguage::EnUsQwerty => "EnUsQwerty",
            OskInputLanguage::ZhCnPinyin => "ZhCnPinyin",
            OskInputLanguage::RuRu => "RuRu",
            OskInputLanguage::DeDeQwertz => "DeDeQwertz",
            OskInputLanguage::FrFrAzerty => "FrFrAzerty",
            OskInputLanguage::EsEsQwerty => "EsEsQwerty",
            OskInputLanguage::DaDkQwerty => "DaDkQwerty",
            OskInputLanguage::NbNoQwerty => "NbNoQwerty",
            OskInputLanguage::SvSeQwerty => "SvSeQwerty",
            OskInputLanguage::FiFiQwerty => "FiFiQwerty",
            OskInputLanguage::EnUsDvorak => "EnUsDvorak",
            OskInputLanguage::EnUsColemak => "EnUsColemak",
            OskInputLanguage::UkUa => "UkUa",
            OskInputLanguage::ElGr => "ElGr",
        }
    }

    /// Preedit character count only. Never expose preedit or field contents.
    pub(super) fn qa_preedit_len(&self) -> usize {
        self.pinyin_enabled
            .then(|| self.pinyin.preedit().chars().count())
            .unwrap_or(0)
    }

    fn set_active_layout(&mut self, lang: OskInputLanguage) {
        let prior = self.current_language();
        self.direct_layout = direct_layouts::matrix(lang).map(|_| lang);
        match lang {
            OskInputLanguage::ZhCnPinyin if self.chinese_layout => {
                self.pinyin_enabled = true;
                self.cyrillic = false;
                self.caps = false;
            }
            OskInputLanguage::RuRu => {
                self.pinyin_enabled = false;
                self.cyrillic = true;
            }
            OskInputLanguage::EnUsQwerty | OskInputLanguage::ZhCnPinyin
            | OskInputLanguage::DeDeQwertz | OskInputLanguage::FrFrAzerty
            | OskInputLanguage::EsEsQwerty | OskInputLanguage::DaDkQwerty
            | OskInputLanguage::NbNoQwerty | OskInputLanguage::SvSeQwerty
            | OskInputLanguage::FiFiQwerty
            | OskInputLanguage::EnUsDvorak | OskInputLanguage::EnUsColemak
            | OskInputLanguage::UkUa | OskInputLanguage::ElGr => {
                // Sensitive fields (`chinese_layout == false`) strictly block Pinyin.
                self.pinyin_enabled = false;
                self.cyrillic = false;
            }
        }
        if prior != self.current_language() {
            self.extra_spelling = None;
            self.retire_activity_ime();
            self.native_layout_revision = self.native_layout_revision.wrapping_add(1);
        }
    }

    fn allowed_layout_cycle(&self) -> Vec<OskInputLanguage> {
        if self.prefs_initialized {
            return self.prefs.languages_for_field(self.chinese_layout);
        }
        let mut out = Vec::with_capacity(3);
        if self.chinese_layout { out.push(OskInputLanguage::ZhCnPinyin); }
        out.push(OskInputLanguage::EnUsQwerty);
        out.push(OskInputLanguage::RuRu);
        out
    }

    fn next_layout(&self) -> Option<OskInputLanguage> {
        let cycle = self.allowed_layout_cycle();
        let current = self.current_language();
        let next = match cycle.iter().position(|&lang| lang == current) {
            Some(idx) => cycle[(idx + 1) % cycle.len()],
            None => *cycle.first()?,
        };
        (next != current).then_some(next)
    }

    fn next_layout_short_label(&self) -> Option<&'static str> {
        self.next_layout().map(OskInputLanguage::short_label)
    }

    pub(super) fn allow_pinyin(&mut self, allowed: bool) {
        // Callers such as the login keyboard explicitly disable composition.
        // Do not carry a prior launcher's learning permission into that field.
        self.launcher_layout_admitted = false;
        if !allowed {
            self.set_emoji_learning(false);
        }
        self.set_pinyin_policy(allowed, true);
    }

    /// For web/Decky fields, the saved language menu (not the UI locale)
    /// admits Pinyin. Only opt into it as the initial layout in Chinese UI.
    /// Protected/numeric fields get literal input and never learn from edits.
    pub(super) fn configure_private_field_pinyin(&mut self, allowed: bool, chinese_ui: bool) {
        self.launcher_layout_admitted = false;
        self.set_emoji_learning(false);
        self.set_pinyin_policy(allowed, allowed && chinese_ui);
    }

    /// The UI language chooses the initial layout, not the languages enabled for Search.
    pub(super) fn configure_launcher_pinyin(&mut self, search: bool, protected: bool, chinese_ui: bool) {
        self.launcher_layout_admitted = !protected;
        self.set_emoji_learning(!protected);
        self.set_pinyin_policy(!protected && (search || chinese_ui), chinese_ui);
    }

    fn set_pinyin_policy(&mut self, allowed: bool, prefer_pinyin: bool) {
        if !allowed { self.extra_spelling = None; }
        if allowed != self.chinese_layout {
            self.reset_edit_state();
            self.chinese_layout = allowed;
            if self.apply_saved_visit_layout() { return; }
            let pinyin_in_prefs = !self.prefs_initialized
                || self.prefs.enabled_languages.contains(&OskInputLanguage::ZhCnPinyin);
            if allowed && prefer_pinyin && pinyin_in_prefs {
                self.pinyin_enabled = true;
                self.cyrillic = false;
                if self.direct_layout.take().is_some() {
                    self.native_layout_revision = self.native_layout_revision.wrapping_add(1);
                }
            } else {
                self.pinyin_enabled = false;
                if self.prefs_initialized {
                    let cycle = self.allowed_layout_cycle();
                    if !cycle.contains(&self.current_language()) {
                        self.set_active_layout(cycle[0]);
                    }
                } else {
                    self.cyrillic = false;
                }
            }
        } else if !allowed && (self.pinyin_enabled || self.composing()) {
            self.reset_edit_state();
            self.pinyin_enabled = false;
        }
    }

    fn switch_layout(&mut self) -> bool {
        let Some(next) = self.next_layout() else {
            return false;
        };
        self.candidate_undo = None;
        self.extra_spelling = None;
        self.physical_backspace = None;
        self.physical_delete = None;
        self.set_steam_extra_page(SteamExtraPage::Keyboard);
        self.emoji_mode = false;
        if self.composing() {
            self.cancel_preedit();
        } else {
            // Clear transient Shift/Ctrl/Alt when changing layouts so switching
            // from EN to Pinyin does not uppercase the first Pinyin key.
            self.reset_preedit_keys();
        }
        // Retire held confirm state, stale physical-edit fences, and old cap
        // rectangles so rapid EN <-> Pinyin toggling never leaks a release or
        // wraps focus onto a vanished candidate/123 cap on the next frame.
        self.cancel_confirm();
        self.preedit_edit_frame = None;
        self.set_active_layout(next);
        // If focus sat on a Pinyin candidate slot or the EN-only `123` cap
        // that disappears across the layout boundary, anchor cleanly on Lang.
        let dangling_focus = self.focus.current.is_some_and(|id| {
            id == SteamExtraPage::Symbols.entry_id()
                || (1usize..=7).any(|slot| id == Id::unique(("bp-osk-pinyin", slot)))
        });
        let anchor = if dangling_focus {
            Some(Id::unique(("bp-osk-k", 4usize, 1usize)))
        } else {
            self.focus.current
        };
        // Focus also owns a previous-pass directional map, separate from last_caps.
        self.reanchor_layout_navigation(anchor);
        true
    }

    // A preference/route refresh may change what the visible Globe means.
    // Retire only durable admission for this frame, not existing local keys.
    pub(super) fn retire_globe_write_for_frame(&mut self, ctx: &egui::Context) {
        self.globe_switch = None;
        self.globe_last_frame = Some((ctx.viewport_id(), ctx.cumulative_frame_nr()));
    }

    // Only actual accepted KeyOp::ToggleLang invokes this. Automatic layout
    // fallback, direct switch_layout callers, filtered composition and
    // stale input cannot create a durable receipt.
    fn switch_layout_from_globe(&mut self, ctx: &egui::Context) -> bool {
        if self.next_layout().is_none() {
            return false;
        }
        let frame = (ctx.viewport_id(), ctx.cumulative_frame_nr());
        // A retired write alone can still permit a local switch. An actual
        // layout transition, however, owns every pass of this physical frame.
        if self.layer_transition_on == Some(frame) { return false; }
        let pass = (frame.0, frame.1, ctx.cumulative_pass_nr());
        let from = self.current_language();
        let cycle = self.allowed_layout_cycle();
        let target = self.active_target;
        let candidate = self.prefs_initialized && !self.composing()
            && !self.physical_draft_frame(ctx) && self.preedit_edit_frame != Some(frame.1)
            && cycle == self.prefs.enabled_languages && cycle.len() > 1
            && cycle.contains(&from) && target.is_some()
            && self.globe_last_frame != Some(frame)
            && ctx.current_pass_index() == 0 && !ctx.will_discard()
            && super::handoff::focused(ctx);
        let before = candidate.then(|| self.prefs.clone());
        if !self.switch_layout() {
            return false;
        }
        self.fence_layer(ctx);
        self.globe_last_frame = Some(frame);
        self.globe_switch = before.and_then(|before| {
            let to = self.current_language();
            (to != from && before.enabled_languages.contains(&to)).then(|| GlobeLayoutSwitch {
                before, from, to, pass, target: target.unwrap(), revision: self.native_layout_revision,
            })
        });
        true
    }

    pub(super) fn take_globe_switch(&mut self, ctx: &egui::Context) -> Option<GlobeLayoutSwitch> {
        let receipt = self.globe_switch.take()?;
        (receipt.pass == (ctx.viewport_id(), ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr())
            && ctx.current_pass_index() == 0 && !ctx.will_discard()
            && super::handoff::focused(ctx) && self.active_target == Some(receipt.target)
            && self.native_layout_revision == receipt.revision && self.current_language() == receipt.to
            && self.prefs == receipt.before && !self.composing()).then_some(receipt)
    }

    pub(super) fn accept_globe_confirmation(&mut self, prefs: OskPreferences) {
        self.last_ctx_prefs = Some(prefs.clone());
        self.apply_preferences(prefs);
    }

    pub fn rows(&self) -> [std::borrow::Cow<'static, str>; 4] {
        use std::borrow::Cow;
        if let Some(matrix) = direct_layouts::matrix(self.current_language()) {
            return if self.symbols { direct_layouts::compact_symbols(self.current_language()) }
                else { matrix.compact_rows(self.shift, self.caps) }.map(Cow::Owned);
        }
        let rows = if self.symbols {
            KEYS_SYM
        } else if self.cyrillic {
            if self.shift { KEYS_RU_SHIFT } else { KEYS_RU }
        } else if self.shift {
            KEYS_EN_SHIFT
        } else {
            KEYS_EN
        };
        rows.map(Cow::Borrowed)
    }

    // The legacy sign-in keyboard has a literal EN/RU switch, independent
    // of the overlay's composition admission. Only when a new native layout
    // is explicitly enabled, cycle the saved direct-only choices.
    fn compact_native_next(&self) -> Option<OskInputLanguage> {
        let cycle = self.prefs.languages_for_field(false);
        if !cycle.iter().any(|lang| direct_layouts::matrix(*lang).is_some()) {
            return None;
        }
        Some(match cycle.iter().position(|lang| *lang == self.current_language()) {
            Some(index) => cycle[(index + 1) % cycle.len()],
            None => cycle[0],
        })
    }

    fn fence_layer(&mut self, ctx: &egui::Context) {
        self.discard_presses();
        self.cancel_confirm();
        self.layer_transition_on = Some((ctx.viewport_id(), ctx.cumulative_frame_nr()));
    }

    fn compact_cap_id(&self, row: usize, col: usize) -> Id {
        let lang = self.current_language();
        if direct_layouts::matrix(lang).is_some() {
            Id::unique(("desk-osk-native-key", lang, self.native_layout_revision,
                self.shift, self.caps, self.symbols, row, col))
        } else {
            Id::unique(("desk-osk-key", self.cyrillic, self.shift, self.caps, self.symbols,
                self.native_layout_revision, row, col))
        }
    }

    #[cfg(test)]
    pub fn max_cols(&self) -> usize {
        self.rows().iter().map(|r| r.chars().count()).max().unwrap_or(10)
    }

    // A modal sublayer owned the last overlay input before its editor
    // disappeared. Never interpret its closing batch against a replacement
    // field's base keyboard. No draft contents or field identity are retained.
    fn retire_steam_layer_for_editor_change(&mut self) {
        if self.active_target.is_some() && !self.cancel_owner
            && (self.extended_popup.is_some() || self.composing()
                || self.steam_extra_page != SteamExtraPage::Keyboard)
        {
            self.retired_steam_layer = RetiredSteamLayer::AwaitVisibleFrame;
        }
    }

    fn draining_steam_layer(&mut self, ctx: &egui::Context, owner_visible: bool) -> bool {
        if !self.steam_extra_layout(ctx) || self.cancel_owner {
            self.retired_steam_layer = RetiredSteamLayer::None;
            return false;
        }
        let frame = ctx.cumulative_frame_nr();
        match self.retired_steam_layer {
            RetiredSteamLayer::AwaitVisibleFrame => {
                if owner_visible {
                    self.retired_steam_layer = RetiredSteamLayer::Draining(frame);
                    ctx.request_repaint();
                }
                true
            }
            RetiredSteamLayer::Draining(retired_frame) if retired_frame == frame => true,
            _ => {
                self.retired_steam_layer = RetiredSteamLayer::None;
                false
            }
        }
    }

    /// Only the root launcher action router can arm a foreground ticket.
    pub(super) fn request_launcher_paste(&mut self, ctx: &egui::Context, scope: LauncherPasteScope) {
        self.launcher_paste = None;
        if self.active_target != Some(scope.target) || scope.viewport != ctx.viewport_id()
            || !super::handoff::focused(ctx)
        {
            return;
        }
        self.launcher_paste = eframe::scoped_text_paste::request(ctx)
            .map(|ticket| LauncherPaste { scope, ticket });
    }

    pub(super) fn retire_launcher_paste_unless(&mut self, scope: Option<LauncherPasteScope>) {
        if self.launcher_paste.as_ref().is_some_and(|pending|
            Some(pending.scope) != scope || self.active_target != Some(pending.scope.target))
        {
            self.launcher_paste = None;
        }
    }

    pub(super) fn take_launcher_paste(
        &mut self, ctx: &egui::Context, scope: Option<LauncherPasteScope>,
    ) -> Option<String> {
        self.retire_launcher_paste_unless(scope);
        let pending = self.launcher_paste.take()?;
        if !super::handoff::focused(ctx) {
            return None;
        }
        pending.ticket.take(ctx)
    }

    /// Bind the OSK cursor cleanly whenever the edited text field changes.
    pub fn sync_target(&mut self, target_id: Id, text: &str) {
        let len = text.chars().count();
        if self.active_target != Some(target_id) {
            self.trigger_click.retire(self.touchpads);
            self.retire_steam_layer_for_editor_change();
            self.clear_emoji_recent();
            self.reset_edit_state();
            self.cancel_confirm();
            self.focus = Focus::default();
            self.last_caps.clear();
            self.active_target = Some(target_id);
            self.apply_saved_visit_layout();
            self.caret = len;
            self.reveal_pending = true;
        } else {
            self.caret = self.caret.min(len);
        }
    }

    /// Route the utility row through the app's normal keyboard shortcut handler.
    pub fn queue_function_key(&mut self, action: OverlayAction) {
        if let OverlayAction::FunctionKey(n) = action {
            self.function_key = [
                egui::Key::F1, egui::Key::F2, egui::Key::F3, egui::Key::F4,
                egui::Key::F5, egui::Key::F6, egui::Key::F7, egui::Key::F8,
                egui::Key::F9, egui::Key::F10, egui::Key::F11, egui::Key::F12,
            ].get(usize::from(n.saturating_sub(1))).copied();
        }
    }

    pub fn restore_function_key(&mut self, ctx: &egui::Context) {
        if !self.accepts_input(ctx) {
            return;
        }
        if let Some(key) = self.function_key.take() {
            ctx.input_mut(|input| input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }));
        }
    }

    pub fn update_touchpads(&mut self, pads: [client::TouchpadFinger; 2], accept_clicks: bool) {
        self.trigger_click.observe(pads, accept_clicks);
        if accept_clicks {
            for (index, &finger) in pads.iter().enumerate() {
                let valid = trigger_click::valid_contact(finger);
                if let Some((_, press)) = self.pad_clicks.iter_mut().rev().find(|(side, _)| *side == index) {
                    press.observe(finger);
                }
                if let Some(press) = self.pad_holds[index].as_mut() { press.observe(finger); }
                if !valid && (finger.down || finger.click) {
                    // A claimed but invalid contact is not a clean release.
                    // Retire only the still-held press, not already-ended taps.
                    self.pad_clicks.retain(|(side, press)| *side != index || press.released);
                    if self.pad_holds[index].is_some_and(|hold| !hold.released) {
                        self.pad_holds[index] = None;
                    }
                    self.last_hovered_key[index] = None;
                } else if !finger.click {
                    if let Some((_, press)) = self.pad_clicks.iter_mut().rev().find(|(side, _)| *side == index) {
                        press.released = true;
                    }
                    if let Some(hold) = self.pad_holds[index].as_mut() {
                        hold.released = true;
                    }
                } else if valid && !self.touchpads[index].click {
                    // Reacquiring coordinates while the raw switch stays
                    // clicked is not a new physical press.
                    self.pad_clicks.push((index, PadPress::held(finger)));
                }
                if (!valid || !finger.click) && self.backspace_repeat.is_some_and(
                    |hold| hold.origin == BackspaceOrigin::Pad(index),
                ) {
                    self.backspace_repeat = None;
                }
            }
        } else {
            self.pad_clicks.clear();
            self.pad_holds = [None; 2];
            self.last_hovered_key = [None; 2];
            if self.backspace_repeat.is_some_and(|hold| matches!(hold.origin, BackspaceOrigin::Pad(_))) {
                self.backspace_repeat = None;
            }
        }
        self.touchpads = pads;
    }

    pub(super) fn cancel_confirm(&mut self) {
        self.confirm_hold = None;
        self.confirm_down = false;
        if self.backspace_repeat.is_some_and(|hold| hold.origin == BackspaceOrigin::Confirm) {
            self.backspace_repeat = None;
        }
    }

    pub fn set_confirm_down(&mut self, down: bool) {
        self.confirm_down = down;
    }

    /// A paired physical launcher edge, not a synthetic or keyboard X.
    pub(super) fn set_launcher_osk_x_down(&mut self, down: bool) {
        if down {
            self.launcher_x_fresh = !self.launcher_x_down;
        } else {
            self.launcher_x_fresh = false;
            if self.backspace_repeat.is_some_and(|hold| matches!(hold.origin, BackspaceOrigin::LauncherX(_))) {
                self.backspace_repeat = None;
            }
        }
        self.launcher_x_down = down;
    }

    pub fn take_field_reveal(&mut self) -> Option<Rect> {
        let rect = self.field_rect?;
        std::mem::take(&mut self.reveal_pending).then_some(rect)
    }

    // Closing or reopening this same composer keyboard resets only keyboard
    // focus and transient input, not a committed selection in its own draft.
    pub(super) fn clear_chat_selection_surface(&mut self) {
        self.candidate_undo = None;
        self.chat_selection = None;
        self.chat_selection_surface = None;
        self.retire_activity_ime();
        self.activity_ime_frame = None;
    }

    /// The local reply field lost its paint witness, not its visit. Retire
    /// inputs which could replay into a later field without resetting the
    /// user's OSK layout or committed draft/cursor.
    pub(super) fn retire_occluded_activity_input(&mut self) {
        self.cancel_preedit();
        self.clear_chat_selection_surface();
        self.activity_ime_retired = true;
        self.discard_presses();
        self.cancel_confirm();
    }


    // Called by the authenticated chat composer, never by a plain/secret
    // field. The previous frame's paint can authorize this frame's edit.
    pub(super) fn observe_chat_selection_surface(
        &mut self, ctx: &egui::Context, target: super::ChatTarget,
    ) {
        self.observe_selection_owner(ctx, Id::unique(("bp-osk-chat", target)), false);
    }

    pub(super) fn observe_activity_selection(&mut self, ctx: &egui::Context, target: Id) {
        self.observe_selection_owner(ctx, target, true);
    }

    fn observe_selection_owner(&mut self, ctx: &egui::Context, target: Id, activity: bool) {
        if self.active_target == Some(target) {
            let v = ctx.viewport_id();
            let frame = ctx.cumulative_frame_nr();
            if self.chat_selection_surface.map_or(!activity, |prior| {
                prior.activity != activity || prior.target != target || prior.viewport != v || frame.saturating_sub(prior.frame) > 1
            }) {
                self.candidate_undo = None;
                self.chat_selection = None;
            }
            self.chat_selection_surface = Some(ChatSelectionSurface { activity, target, viewport: v, frame });
        }
    }

    fn retire_activity_ime(&mut self) {
        self.activity_ime_retired |= self.activity_ime_armed || self.activity_ime_composing;
        self.activity_ime_armed = false;
        self.activity_ime_composing = false;
    }

    /// Normalize the actual platform commit in event order, without saving
    /// preedit characters. A late commit from the old target cannot insert.
    #[allow(deprecated)] // Accept older backends’ Enabled/Disabled, too.
    pub(super) fn route_activity_ime(&mut self, ctx: &egui::Context, target: Id) {
        use egui::{Event, ImeEvent, Key};
        let live = self.active_target == Some(target) && self.chat_selection_surface_current(ctx)
            && self.chat_selection_surface.is_some_and(|s| s.activity) && super::handoff::focused(ctx);
        if !live { self.retire_activity_ime(); }
        let stamp=(ctx.viewport_id(),ctx.cumulative_frame_nr());
        let replay=self.activity_ime_frame==Some(stamp) || ctx.current_pass_index()!=0 || ctx.will_discard();
        let touched=ctx.input_mut(|i| {
            if !self.activity_ime_composing && !i.events.iter().any(|e| matches!(e,Event::Ime(_))) {
                return false;
            }
            let events=std::mem::take(&mut i.events);
            let editing=self.activity_ime_composing || events.iter().any(|e| matches!(e,
                Event::Ime(ImeEvent::Commit(_) | ImeEvent::Preedit {..} | ImeEvent::DeleteSurrounding {..})));
            let cancel=editing && events.iter().any(draft_escape_edge);
            if cancel { self.retire_activity_ime(); }
            // A surrounding-text replacement requires its own verified context.
            // Don't apply just the insertion portion to this local selection.
            let replacement=events.iter().any(|e| matches!(e,Event::Ime(ImeEvent::DeleteSurrounding {..})));
            // Enabled and empty preedit carry no new ownership. After a
            // retirement only a nonempty preedit without a terminal event in
            // that batch can start a fresh stream; never qualify a coalesced
            // old Commit (or its Text echo) with a new marker.
            let retired = self.activity_ime_retired;
            let terminal = replacement || events.iter().any(|e| matches!(e,
                Event::Ime(ImeEvent::Commit(_))));
            let echo: Vec<bool> = events.iter().enumerate().map(|(n,e)| {
                let Event::Text(value)=e else {return false;};
                [n.checked_sub(1),n.checked_add(1)].into_iter().flatten()
                    .any(|k| matches!(events.get(k),Some(Event::Ime(ImeEvent::Commit(text))) if value==text))
            }).collect();
            for (n,event) in events.into_iter().enumerate() {
                match event {
                    Event::Ime(ImeEvent::Preedit {text,..}) if live && !replay && !cancel
                        && (!retired || (!text.is_empty() && !terminal)) =>
                    {
                        self.activity_ime_retired = false;
                        self.activity_ime_armed = true;
                        self.activity_ime_composing = !text.is_empty();
                    }
                    Event::Ime(ImeEvent::Commit(text)) => {
                        if live && !replay && !cancel && !replacement && self.activity_ime_armed && !text.is_empty() {
                            i.events.push(Event::Text(text));
                        }
                        self.activity_ime_armed=false; self.activity_ime_composing=false;
                    }
                    Event::Ime(ImeEvent::Enabled) if live && !replay && !cancel && !retired => self.activity_ime_armed=true,
                    Event::Ime(ImeEvent::Disabled | ImeEvent::DeleteSurrounding {..}) => {
                        self.activity_ime_armed=false; self.activity_ime_composing=false;
                    }
                    Event::Ime(_) => {}
                    Event::Text(_) if echo[n] || self.activity_ime_composing || cancel || replacement => {}
                    Event::Key { key:Key::Enter|Key::Escape|Key::Space|Key::Backspace|Key::Delete|
                        Key::ArrowLeft|Key::ArrowRight|Key::ArrowUp|Key::ArrowDown,.. } if editing => {}
                    other => i.events.push(other),
                }
            }
            editing
        });
        if touched {
            self.activity_ime_frame=Some(stamp);
            self.reserve_physical_draft_frame(ctx);
        }
    }

    pub(super) fn activity_cursor(&self, target: Id, text: &str) -> Option<ActivityCursor> {
        if self.active_target != Some(target) { return None; }
        let anchor = self.chat_selection_range(text).and_then(|_| self.chat_selection.map(|s| s.anchor));
        Some(ActivityCursor::capture(text, self.caret, anchor, self.selected_all))
    }

    pub(super) fn restore_activity_cursor(&mut self, text: &str, saved: ActivityCursor) {
        if !saved.current(text) { return; }
        self.caret = saved.caret;
        self.selected_all = saved.all;
        self.chat_selection = saved.anchor.map(|anchor| ChatSelection {
            anchor, active: self.caret, revision: Id::new(text),
        });
    }

    pub(super) fn bind_activity_cursor(&mut self, target: Id, text: &str, saved: Option<ActivityCursor>) {
        let changed = self.active_target != Some(target);
        self.sync_target(target, text);
        // Activity's visit-local reply uses the same private-field policy as
        // edit_template_search_physical. Establish it before restoring any
        // committed selection or observing this visit's painted surface.
        // Its first real transition calls reset_edit_state (intentionally
        // retires IME/preedit and prior owner), so doing that on the first
        // physical edit would discard a fresh/restored selection witness.
        // The shared launcher status editor already establishes its own
        // policy; never change that or another owner here.
        if changed && self.local_draft {
            self.configure_private_field_pinyin(true,
                i18n::language() == i18n::Lang::SimplifiedChinese);
        }
        if changed && let Some(saved) = saved { self.restore_activity_cursor(text, saved); }
    }

    pub(super) fn activity_selection_range(&self, text: &str) -> Option<std::ops::Range<usize>> {
        if self.selected_all { Some(0..text.chars().count()) } else { self.chat_selection_range(text) }
    }

    fn chat_selection_surface_current(&self, ctx: &egui::Context) -> bool {
        self.chat_selection_surface.is_some_and(|surface|
            Some(surface.target) == self.active_target && surface.viewport == ctx.viewport_id()
            && ctx.cumulative_frame_nr().checked_sub(surface.frame).is_some_and(|age| age <= 1))
    }

    pub(super) fn chat_selection_range(&self, text: &str) -> Option<std::ops::Range<usize>> {
        let selection = self.chat_selection?;
        (selection.active == self.caret && self.caret != selection.anchor
            && selection.revision == Id::new(text))
            .then(|| selection.anchor.min(self.caret)..selection.anchor.max(self.caret))
    }

    fn extend_chat_selection(&mut self, text: &str, action: OverlayAction) {
        let curr = osk_snap_caret(text, self.caret);
        let anchor = if self.selected_all {
            0
        } else if self.chat_selection_range(text).is_some() {
            self.chat_selection.map_or(curr, |selection| selection.anchor)
        } else {
            curr
        };
        let len = text.chars().count();
        self.selected_all = false;
        self.chat_selection = None;
        self.caret = match action {
            OverlayAction::CaretLeft => osk_cluster(text, curr, true)
                .map_or_else(|| curr.saturating_sub(1), |(start, _)| start),
            OverlayAction::CaretRight => osk_cluster(text, curr, false)
                .map_or_else(|| (curr + 1).min(len), |(_, end)| end),
            OverlayAction::Home => 0,
            OverlayAction::End => len,
            _ => return,
        };
        if self.caret != anchor {
            self.chat_selection = Some(ChatSelection { anchor, active: self.caret, revision: Id::new(text) });
        }
    }

    pub(super) fn chat_keyboard_epoch(&self) -> u64 {
        self.chat_keyboard_epoch
    }

    pub(super) fn reset_chat_focus(&mut self, target: Id) {
        self.chat_keyboard_epoch = self.chat_keyboard_epoch.wrapping_add(1);
        // Cancelling an uncommitted word does not cancel the underlying
        // selection that the word would have replaced in this same draft.
        let selected_all = self.active_target == Some(target) && self.selected_all;
        self.reset_focus();
        self.cancel_confirm();
        self.selected_all = selected_all;
    }

    /// Clear transient focus so opening the overlay starts at the center home key.
    pub fn reset_focus(&mut self) {
        self.trigger_click.retire(self.touchpads);
        self.retire_steam_layer_for_editor_change();
        self.owned_asset_view = None;
        self.owned_asset_drag = None;
        self.launcher_caret = LauncherCaretTap::default();
        self.clear_emoji_recent();
        self.emoji_learning = false;
        self.reset_edit_state();
        self.apply_saved_visit_layout();
        self.emoji_mode = false;
        self.extended_popup = None;
        self.focus.current = None;
        self.opened_at = None;
        self.launcher_motion_settled = false;
        self.reveal_pending = true;
        self.last_caps.clear();
    }
}


#[cfg(test)]
#[test]
fn m24z_settings_layout_receipt_rejects_private_preview_and_stale_config() {
    use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, ZhCnPinyin as Zh};
    use i18n::Lang::{English, SimplifiedChinese};
    let mut state = OskState::default();
    let prefs = OskPreferences {
        current_layout: None,
        enabled_languages: vec![Zh, En, Ru],
        ..Default::default()
    };
    state.apply_preferences(prefs.clone());
    assert_eq!(state.recent_settings_layout(&prefs, English), None);
    state.configure_launcher_pinyin(true, false, false);
    state.set_active_layout(Ru);
    state.record_settings_layout(English);
    assert_eq!(state.recent_settings_layout(&prefs, English), Some(Ru));
    assert_eq!(state.recent_settings_layout(&prefs, SimplifiedChinese), None);

    state.configure_launcher_pinyin(false, true, false);
    state.set_active_layout(En);
    state.record_settings_layout(English);
    state.configure_private_field_pinyin(true, true);
    state.record_settings_layout(English);
    assert_eq!(state.recent_settings_layout(&prefs, English), Some(Ru));
    state.configure_launcher_pinyin(true, false, true);
    state.preview_only = true;
    state.record_settings_layout(English);
    assert_eq!(state.recent_settings_layout(&prefs, English), Some(Ru));
    state.preview_only = false;
    state.reset_focus();
    assert_eq!(state.recent_settings_layout(&prefs, English), Some(Ru));

    let mut changed = prefs.clone();
    changed.enabled_languages.reverse();
    assert_eq!(state.recent_settings_layout(&changed, English), None);
    assert_eq!(state.recent_settings_layout(&prefs, English), None, "closed OSK cannot revive A–B–A");
    state.record_settings_layout(English);
    assert!(state.recent_settings_layout(&prefs, English).is_some());
    state.apply_preferences(changed);
    state.apply_preferences(prefs.clone());
    assert_eq!(state.recent_settings_layout(&prefs, English), None, "old observation never revives");
}

#[cfg(test)]
mod w52_activity_edit_restore_tests {
    use super::*;

    fn input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {focused:true,events,..Default::default()}
    }
    // These synthetic frames deliberately have no renderer. Clear every
    // returned texture update before dropping FullOutput. Snapshot assertions
    // at their original in-pass points, then check all passes after clearing,
    // so a failed assertion cannot be replaced by a texture-drop assertion.
    fn shift_right() -> egui::Event {
        egui::Event::Key {key:egui::Key::ArrowRight,physical_key:None,pressed:true,
            repeat:false,modifiers:egui::Modifiers::SHIFT}
    }
    #[test]
    fn w52_activity_real_selection_reopens_reversed_uses_ime_once_and_rejects_late_commit() {
        let ctx=egui::Context::default();
        let a=Id::new("synthetic-status-A"); let b=Id::new("synthetic-status-B");
        let prefix="中Ae\u{301}".repeat(60);
        let pos=prefix.chars().count();
        let mut text=format!("{prefix}👩‍🚀末");
        let mut k=OskState::local_draft();
        let mut other=String::from("B");
        k.bind_activity_cursor(a,&text,None); k.caret=pos;
        assert!(k.chinese_layout, "visit policy must be installed before its first paint");
        let mut out=ctx.run_ui(input(vec![]),|_| k.observe_activity_selection(&ctx,a));
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut selections=Vec::new();
        let mut out=ctx.run_ui(input(vec![shift_right()]),|_| {
            k.route_activity_ime(&ctx,a);
            edit_template_search_physical(&mut k,&mut text,&ctx,false);
            selections.push(k.chat_selection_range(&text));
            k.observe_activity_selection(&ctx,a);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!selections.is_empty());
        for selection in selections { assert_eq!(selection,Some(pos..pos+3)); }
        let saved=k.activity_cursor(a,&text).unwrap();
        k.bind_activity_cursor(b,&other,Some(saved));
        assert_eq!(k.caret,1); assert!(k.chat_selection_range(&other).is_none());
        let mut late_values=Vec::new();
        let mut out=ctx.run_ui(input(vec![egui::Event::Ime(egui::ImeEvent::Commit("旧".into()))]),|_| {
            k.route_activity_ime(&ctx,b); edit_template_search_physical(&mut k,&mut other,&ctx,false);
            late_values.push(other.clone());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!late_values.is_empty());
        for value in late_values { assert_eq!(value,"B"); }
        k.bind_activity_cursor(a,&text,Some(saved));
        assert_eq!(k.caret,pos+3);
        let mut out=ctx.run_ui(input(vec![]),|_| k.observe_activity_selection(&ctx,a));
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut committed=Vec::new();
        let mut out=ctx.run_ui(input(vec![
            egui::Event::Ime(egui::ImeEvent::Preedit{text:"han".into(),active_range_chars:None}),
            egui::Event::Ime(egui::ImeEvent::Commit("汉".into())),egui::Event::Text("汉".into()),
        ]),|_| {
            k.route_activity_ime(&ctx,a);
            edit_template_search_physical(&mut k,&mut text,&ctx,false);
            committed.push((text.clone(),k.caret,k.chat_selection_range(&text),k.physical_draft_frame(&ctx)));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!committed.is_empty());
        for (actual,caret,selection,physical) in committed {
            assert_eq!(actual,format!("{prefix}汉末")); assert_eq!(caret,pos+1);
            assert!(selection.is_none()); assert!(physical);
        }
        let reversed=ActivityCursor::capture(&text,pos,Some(pos+1),false);
        k.bind_activity_cursor(b,&other,None);
        k.bind_activity_cursor(a,&text,Some(reversed));
        assert_eq!(k.caret,pos); assert_eq!(k.chat_selection_range(&text),Some(pos..pos+1));
        assert!(delete_after_caret(&mut k,&mut text)); assert_eq!(text,format!("{prefix}末"));
    }

    #[test]
    fn w52_activity_new_local_keyboard_retains_reversed_cursor_before_first_physical_edit() {
        let ctx=egui::Context::default();
        let target=Id::new("synthetic-new-activity-visit");
        let mut text=String::from("abc");
        let saved=ActivityCursor::capture(&text,1,Some(2),false);
        // The real thread detail creates a new local keyboard on reopen.
        let mut k=OskState::local_draft();
        assert!(!k.chinese_layout);
        k.bind_activity_cursor(target,&text,Some(saved));
        assert!(k.chinese_layout);
        assert_eq!(k.caret,1);
        assert_eq!(k.chat_selection_range(&text),Some(1..2));
        let mut out=ctx.run_ui(input(vec![]),|_| k.observe_activity_selection(&ctx,target));
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut preedit=Vec::new();
        let mut out=ctx.run_ui(input(vec![
            egui::Event::Ime(egui::ImeEvent::Preedit{text:"fixture".into(),active_range_chars:None})
        ]),|_| {
            k.route_activity_ime(&ctx,target);
            edit_template_search_physical(&mut k,&mut text,&ctx,false);
            preedit.push((k.activity_ime_armed,k.activity_ime_composing,text.clone(),k.chat_selection_range(&text)));
            k.observe_activity_selection(&ctx,target);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!preedit.is_empty());
        for (armed,composing,value,selection) in preedit {
            assert!(armed && composing);
            assert_eq!(value,"abc");
            assert_eq!(selection,Some(1..2));
        }
        let mut committed=Vec::new();
        let mut out=ctx.run_ui(input(vec![
            egui::Event::Ime(egui::ImeEvent::Commit("X".into())),egui::Event::Text("X".into())
        ]),|_| {
            k.route_activity_ime(&ctx,target);
            edit_template_search_physical(&mut k,&mut text,&ctx,false);
            committed.push((text.clone(),k.caret,k.chat_selection_range(&text),k.activity_ime_armed,k.activity_ime_composing));
            k.observe_activity_selection(&ctx,target);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!committed.is_empty());
        for (value,caret,selection,armed,composing) in committed {
            assert_eq!(value,"aXc");
            assert_eq!(caret,2);
            assert!(selection.is_none());
            assert!(!armed && !composing);
        }
        let mut late_values=Vec::new();
        let mut out=ctx.run_ui(input(vec![
            egui::Event::Ime(egui::ImeEvent::Commit("late".into()))
        ]),|_| {
            k.route_activity_ime(&ctx,target);
            edit_template_search_physical(&mut k,&mut text,&ctx,false);
            late_values.push(text.clone());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!late_values.is_empty());
        for value in late_values { assert_eq!(value,"aXc"); }
    }

    #[test]
    fn w52_activity_avoid_band_never_overlaps_either_dock() {
        let screen=Rect::from_min_max(pos2(12.0,20.0),pos2(812.0,420.0));
        for h in [0.0_f32,153.5,400.0,999.0] {
            let h_clamped=h.min(400.0_f32);
            let top=activity_editor_band(screen,h,true);
            let bottom=activity_editor_band(screen,h,false);
            assert_eq!((top.top(),top.bottom()),(20.0+h_clamped,420.0));
            assert_eq!((bottom.top(),bottom.bottom()),(20.0,420.0-h_clamped));
        }
    }
}

#[cfg(test)]
mod w35_owned_asset_tests {
    use super::*;

    #[test]
    fn distinguishes_owner_unknown_empty_and_invalid_and_preserves_order() {
        let scope = Id::unique(("synthetic-chat", 1));
        let view = |inventory| Some(ChatOskAssets { scope, inventory });
        let e = ChatAssetKind::Emoticon;
        let s = ChatAssetKind::Sticker;
        let names = ["fixture_two".into(), "fixture_one".into()];
        let stickers = ["Sticker_Fixture".into()];
        assert_eq!(ChatAssetView::from_frame(None, e), ChatAssetView::Unavailable);
        assert_eq!(ChatAssetView::from_frame(view(None), s), ChatAssetView::Unknown);
        assert_eq!(ChatAssetView::from_frame(view(Some((&[], &[]))), e), ChatAssetView::Empty);
        assert_eq!(ChatAssetView::from_frame(view(Some((&names, &stickers))), e).items(), &names);
        assert_eq!(ChatAssetView::from_frame(view(Some((&names, &stickers))), s).items(), &stickers);
        let invalid = ["../fixture".into()];
        assert_eq!(ChatAssetView::from_frame(view(Some((&invalid, &stickers))), e), ChatAssetView::Invalid);
        assert_eq!(ChatAssetView::from_frame(view(Some((&invalid, &stickers))), s).items(), &stickers);
    }

    #[test]
    fn retires_old_contact_on_account_or_inventory_change() {
        let mut osk = OskState::default();
        osk.select_emoji_category(EMOJI_OWNED_EMOTICONS);
        assert_eq!(osk.steam_extra_page, SteamExtraPage::Emoji);
        assert_eq!(osk.steam_emoji_category, EMOJI_OWNED_EMOTICONS);
        let prior = Id::unique(("synthetic-owner", 1, "list-a"));
        let newer = Id::unique(("synthetic-owner", 1, "list-b"));
        osk.sync_owned_asset_view(Some(prior));
        osk.steam_emoji_page = 2;
        osk.owned_asset_drag = Some((prior, Rect::EVERYTHING, pos2(20.0, 20.0)));
        osk.sync_owned_asset_view(Some(prior));
        assert_eq!(osk.steam_emoji_page, 2);
        assert!(osk.owned_asset_drag.is_some());
        osk.sync_owned_asset_view(Some(newer));
        assert_eq!(osk.steam_emoji_page, 0);
        assert_eq!(osk.focus.current, Some(emoji_category_id(EMOJI_OWNED_EMOTICONS)));
        assert!(osk.owned_asset_drag.is_none());
        assert!(osk.ignore_pointer_release);
        osk.sync_owned_asset_view(None);
        assert_eq!(osk.owned_asset_view, None);
        assert_eq!(own_inventory_page_direction(vec2(0.0, -40.0), 24.0), Some(true));
        assert_eq!(own_inventory_page_direction(vec2(0.0, 40.0), 24.0), Some(false));
        assert_eq!(own_inventory_page_direction(vec2(60.0, 30.0), 24.0), None);
        assert_eq!(own_inventory_page_direction(vec2(0.0, -5.0), 24.0), None);
    }

    #[test]
    fn rc38_owned_asset_replacement_retires_real_release_but_accepts_a_fresh_tap() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let originals = [String::from("fixture_old")];
        let replacements = [String::from("fixture_new")];
        for (change_owner, change_inventory) in [(true, false), (false, true)] {
            // Only a default egui context: no network or account image loaders.
            let ctx = egui::Context::default();
            super::super::steam_skin_switch::publish_active_skin(
                &ctx, super::super::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
            let mut osk = OskState {
                instant_menus: true, nav_sounds: false, ..OskState::local_draft()
            };
            osk.select_emoji_category(EMOJI_OWNED_EMOTICONS);
            let owner = Id::unique("rc38-synthetic-owner");
            let old = ChatOskAssets { scope: owner, inventory: Some((&originals, &[])) };
            let names = if change_inventory { &replacements } else { &originals };
            let next = ChatOskAssets {
                scope: if change_owner { owner.with("new-login") } else { owner },
                inventory: Some((names, &[])),
            };
            let cell = |state: &OskState, assets: ChatOskAssets<'_>| {
                let (emotes, _) = assets.inventory.unwrap();
                let key = assets.scope.with(assets.inventory).with((
                    "bp-osk-owned-asset", EMOJI_OWNED_EMOTICONS, 0usize, &emotes[0],
                ));
                state.last_caps.iter().find(|(id, _)| *id == key)
                    .expect("real registered asset cell").1.center()
            };
            let run = |state: &mut OskState, at, assets, events| {
                let mut pending = Some(assets);
                let mut picked = None;
                let mut edits = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    time: Some(at), screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    if let Some(assets) = pending.take() {
                        let (actions, name) = draw_overlay_for_chat(state, ui, &Theme::default(),
                            1.0, screen, at, "Done", OskInput::default(), Some(assets));
                        edits = Some(actions);
                        picked = name.map(str::to_owned);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                assert!(edits.expect("production frame rendered").is_empty());
                picked
            };
            let edge = |pos, pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            for at in [1.0, 1.1] {
                assert_eq!(run(&mut osk, at, old, vec![]), None);
            }
            let origin = cell(&osk, old);
            assert_eq!(run(&mut osk, 1.2, old, edge(origin, true)), None);
            assert!(osk.owned_asset_drag.is_some(), "old grid really captured the press");
            assert_eq!(run(&mut osk, 1.3, next, vec![]), None);
            assert!(osk.owned_asset_drag.is_none(), "epoch change retired the captured press");
            assert!(osk.ignore_pointer_release, "retire the live contact through its release");
            let target = cell(&osk, next);
            assert_eq!(origin, target, "same geometry must not authorize another asset");
            assert_eq!(run(&mut osk, 1.4, next, edge(target, false)), None);
            assert_eq!(run(&mut osk, 1.5, next, edge(target, true)), None);
            assert_eq!(run(&mut osk, 1.6, next, edge(target, false)).as_deref(),
                Some(names[0].as_str()), "fresh current press/release remains usable");
        }
    }

    #[test]
    fn inserts_one_text_emoticon_without_splitting_unicode_or_existing_token() {
        let mut osk = OskState::default();
        for grapheme in ["\u{2764}\u{FE0F}", "\u{1F469}\u{200D}\u{1F4BB}", ":old_fixture:"] {
            let mut draft = format!("{grapheme}!");
            osk.caret = 1;
            assert!(insert_owned_emoticon(&mut osk, &mut draft, "fixture_one"));
            assert_eq!(draft, format!("{grapheme}:fixture_one:!"));
        }
        let mut draft = "hi".to_owned();
        osk.caret = 2;
        assert!(insert_owned_emoticon(&mut osk, &mut draft, "fixture_one"));
        assert_eq!(draft, "hi :fixture_one:");
        assert!(!insert_owned_emoticon(&mut osk, &mut draft, "../bad"));
        assert_eq!(draft, "hi :fixture_one:");
        let mut full = "a".repeat(4095);
        osk.caret = full.len();
        assert!(!insert_owned_emoticon(&mut osk, &mut full, "fixture_one"));
        assert_eq!(full.len(), 4095);
        assert_eq!(osk.caret, 4095);
        osk.selected_all = true;
        assert!(insert_owned_emoticon(&mut osk, &mut full, "fixture_one"));
        assert_eq!(full, ":fixture_one:");
        assert!(!osk.selected_all);
    }
}

/// Legacy desktop key event used by [`draw_desktop`] and [`apply_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Del,
    Clear,
    Go,
}

/// Apply a [`Key`] event directly to `target`. Returns `true` on [`Key::Go`].
pub fn apply_key(target: &mut String, key: Key, max_chars: Option<usize>, uppercase: bool) -> bool {
    match key {
        Key::Char(ch) => {
            if uppercase {
                for up in ch.to_uppercase() {
                    if max_chars.is_none_or(|m| target.chars().count() < m) {
                        target.push(up);
                    }
                }
            } else if max_chars.is_none_or(|m| target.chars().count() < m) {
                target.push(ch);
            }
            false
        }
        Key::Del => {
            if let Some((start, _)) = osk_cluster(target, target.chars().count(), true) {
                target.truncate(char_to_byte(target, start));
            }
            false
        }
        Key::Clear => {
            target.clear();
            false
        }
        Key::Go => true,
    }
}

/// Action emitted by the SteamOS bottom glass overlay keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayAction {
    Char(char),
    Tab,
    BackTab,
    Backspace,
    ForwardDelete,
    CaretLeft,
    CaretRight,
    Home,
    End,
    PageUp,
    PageDown,
    SelectAll,
    Copy,
    Cut,
    Paste,
    Submit,
    Hide,
    Escape,
    FunctionKey(u8),
}

/// Controller/keyboard inputs routed exclusively to the overlay when open.
#[derive(Default, Clone, Copy, Debug)]
pub struct OskInput {
    pub dir: Option<Dir>,
    pub confirm: bool,
    pub back: bool,
    pub toggle: bool,
    pub x: bool,
    pub y: bool,
    pub lt: bool,
    pub rt: bool,
    pub lb: bool,
    pub rb: bool,
    pub l3: bool,
    /// Distinguish real controller edges from keyboard Enter/bracket shortcuts.
    pub physical_triggers: [bool; 2],
}

impl OskInput {
    pub fn handle_press(&mut self, press: super::input::Press, from_keys: bool) {
        use super::input::Press;
        match press {
            Press::Move(dir) => self.dir = Some(dir),
            Press::A if from_keys => self.rt = true,
            Press::A => self.confirm = true,
            Press::B => self.back = true,
            Press::ToggleOsk => self.toggle = true,
            Press::X => self.x = true,
            Press::Y => self.y = true,
            Press::Lt => { self.lt = true; self.physical_triggers[0] |= !from_keys; }
            Press::Rt => { self.rt = true; self.physical_triggers[1] |= !from_keys; }
            Press::Lb => self.lb = true,
            Press::Rb => self.rb = true,
            Press::L3 => self.l3 = true,
            _ => {}
        }
    }
}

/// Side effects returned by [`apply_overlay_action`] so callers can handle focus/clipboard/scroll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EditOutcome {
    pub changed: bool,
    pub submitted: bool,
    pub hide: bool,
    /// `1` for Tab (next field), `-1` for Shift+Tab (previous field), `0` for none.
    pub tab_dir: i8,
    pub copy: bool,
    pub cut: bool,
    pub request_paste: bool,
    pub scroll_page: i8,
}

enum PhysicalEdit {
    Insert(String),
    Paste(String),
    ChatPaste(String),
    CancelChatPreedit,
    UndoCandidate,
    ExtendChatSelection(OverlayAction),
    // A Key+Text pair claimed at capture remains a candidate (or a retired
    // event), never literal text. Only an explicit Space with no visible
    // candidates can finish the raw spelling instead of selecting a word.
    Candidate { slot: usize, repeat: bool, raw_space: bool },
    Backspace { word: bool, repeat: bool },
    BackspaceRelease,
    Delete { repeat: bool },
    DeleteRelease,
    Action(OverlayAction),
}

/// egui-winit emits Key followed immediately by Text. Only an exact pair
/// can pick a visible slot; paste and standalone text remain literal.
fn physical_candidate(key: egui::Key, text: &str) -> Option<usize> {
    use egui::Key;
    match (key, text) {
        (Key::Space, " ") | (Key::Num1, "1") => Some(0),
        (Key::Num2, "2") => Some(1),
        (Key::Num3, "3") => Some(2),
        (Key::Num4, "4") => Some(3),
        (Key::Num5, "5") => Some(4),
        _ => None,
    }
}

/// Consume text-editing events in their original order and leave navigation to Big Picture.
#[cfg(test)]
pub fn edit_physical(
    state: &mut OskState,
    text: &mut String,
    ctx: &egui::Context,
    arrows_navigate: bool,
    guard_code: bool,
    copy_allowed: bool,
) -> bool {
    edit_physical_segment(state, text, ctx, arrows_navigate, guard_code, copy_allowed, false).0
}

/// Stop at each field switch so later edits use the new target's permissions.
/// The caller must bind the next field and repeat until the direction is zero.
pub(super) fn edit_physical_segment(
    state: &mut OskState,
    text: &mut String,
    ctx: &egui::Context,
    arrows_navigate: bool,
    guard_code: bool,
    copy_allowed: bool,
    split_tabs: bool,
) -> (bool, i8) {
    edit_physical_with_policy(state, text, ctx, arrows_navigate, split_tabs, PhysicalFieldPolicy {
        guard_code,
        copy_allowed,
        composition_allowed: !guard_code && copy_allowed,
        chat_paste: false,
        alias_max_chars: None, candidate_limit: None,
    })
}

/// Same existing launcher physical policy, with an already validated literal
/// from this field's own foreground request, never an anonymous egui Event.
pub(super) fn edit_launcher_physical_segment(
    state: &mut OskState, text: &mut String, ctx: &egui::Context,
    arrows_navigate: bool, copy_allowed: bool, split_tabs: bool, managed: Option<String>,
) -> (bool, i8) {
    edit_physical_with_managed_paste(state, text, ctx, arrows_navigate, split_tabs,
        PhysicalFieldPolicy {
            guard_code: false, copy_allowed, composition_allowed: copy_allowed,
            chat_paste: false, alias_max_chars: None, candidate_limit: None,
        }, managed)
}

/// Apply the alias limit per edit, before text or selection is changed.
/// Keep the real key/Text pairing, repeat ownership and event ordering.
pub(super) fn edit_alias_physical(
    state: &mut OskState, text: &mut String, ctx: &egui::Context, max_chars: usize,
) {
    edit_physical_with_policy(state, text, ctx, true, false, PhysicalFieldPolicy {
        guard_code: false,
        copy_allowed: true,
        composition_allowed: true,
        chat_paste: false,
        alias_max_chars: Some(max_chars), candidate_limit: None,
    });
    if state.preedit_edit_frame == Some(ctx.cumulative_frame_nr()) {
        state.reserve_physical_draft_frame(ctx);
    }
}

/// Only the current conversation owns multiline clipboard events. A modal
/// field on the same page keeps the ordinary single-line policy.
pub(super) fn edit_chat_physical(
    state: &mut OskState, text: &mut String, ctx: &egui::Context,
    arrows_navigate: bool, target: super::ChatTarget,
) -> (bool, i8) {
    edit_launcher_chat_physical(state, text, ctx, arrows_navigate, target, None)
}

pub(super) fn edit_launcher_chat_physical(
    state: &mut OskState, text: &mut String, ctx: &egui::Context,
    arrows_navigate: bool, target: super::ChatTarget, managed: Option<String>,
) -> (bool, i8) {
    if state.active_target != Some(Id::unique(("bp-osk-chat", target))) {
        return (false, 0);
    }
    if !state.accepts_input(ctx) {
        return (false, 0);
    }
    let has_paste = managed.is_some()
        || ctx.input(|input| input.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
    if has_paste {
        // Pad/pointer Send and the later chat confirmation are separate from
        // egui's physical keys. None can authorize the same paste frame.
        super::chat_drafts::mark_chat_paste_frame(ctx, target);
        state.reserve_physical_draft_frame(ctx);
    }
    let composing = state.composing();
    let child_open = composing || state.extended_popup.is_some() || state.emoji_mode
        || state.steam_extra_page != SteamExtraPage::Keyboard;
    if arrows_navigate && (child_open || has_paste) {
        let cancel = ctx.input_mut(|input| {
            if !input.events.iter().any(draft_escape_edge) {
                return false;
            }
            // Leave the fresh Escape to the existing OSK Back dispatcher.
            // The closing candidate cannot also insert literal text or paste.
            input.events.retain(|event| draft_escape_edge(event) || !matches!(event,
                egui::Event::Key { .. } | egui::Event::Ime(_) | egui::Event::Text(_)
                | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut));
            true
        });
        if cancel {
            return (false, 0);
        }
    }
    let result = edit_physical_with_managed_paste(state, text, ctx, arrows_navigate, false, PhysicalFieldPolicy {
        guard_code: false,
        copy_allowed: true,
        composition_allowed: true,
        chat_paste: true,
        alias_max_chars: None, candidate_limit: None,
    }, managed);
    if composing && !state.composing() && state.preedit_edit_frame == Some(ctx.cumulative_frame_nr()) {
        state.chat_preedit_retired_on = Some((ctx.viewport_id(), ctx.cumulative_frame_nr()));
    }
    result
}

/// The controller template filter is a visit-local draft, not a protected
/// field. Let it compose without granting any system copy or cut operation.
pub(super) fn edit_template_search_physical(
    state: &mut OskState,
    text: &mut String,
    ctx: &egui::Context,
    chinese_ui: bool,
) {
    state.configure_private_field_pinyin(true, chinese_ui);
    edit_physical_with_policy(state, text, ctx, false, false, PhysicalFieldPolicy {
        guard_code: false,
        copy_allowed: false,
        composition_allowed: true,
        chat_paste: false,
        alias_max_chars: None, candidate_limit: None,
    });
}

/// The activity reply retains its own existing policy for plain physical
/// input, but a candidate or literal spelling is accepted as one bounded edit.
pub(super) fn edit_bounded_reply_physical(
    state: &mut OskState, text: &mut String, ctx: &egui::Context, chinese_ui: bool, max: usize,
) -> bool {
    state.configure_private_field_pinyin(true, chinese_ui);
    let mut rejected_word = false;
    edit_physical_with_policy(state, text, ctx, false, false, PhysicalFieldPolicy {
        guard_code: false, copy_allowed: false, composition_allowed: true,
        chat_paste: false, alias_max_chars: None, candidate_limit: Some((max, &mut rejected_word)),
    });
    if rejected_word {
        state.reserve_physical_draft_frame(ctx);
    }
    rejected_word
}

struct PhysicalFieldPolicy<'a> {
    guard_code: bool,
    copy_allowed: bool,
    composition_allowed: bool,
    chat_paste: bool,
    alias_max_chars: Option<usize>,
    candidate_limit: Option<(usize, &'a mut bool)>,
}

fn edit_physical_with_policy(
    state: &mut OskState,
    text: &mut String,
    ctx: &egui::Context,
    arrows_navigate: bool,
    split_tabs: bool,
    policy: PhysicalFieldPolicy<'_>,
) -> (bool, i8) {
    edit_physical_with_managed_paste(state, text, ctx, arrows_navigate, split_tabs, policy, None)
}

fn edit_physical_with_managed_paste(
    state: &mut OskState,
    text: &mut String,
    ctx: &egui::Context,
    arrows_navigate: bool,
    split_tabs: bool,
    PhysicalFieldPolicy { guard_code, copy_allowed, composition_allowed, chat_paste, alias_max_chars, mut candidate_limit }: PhysicalFieldPolicy<'_>,
    managed: Option<String>,
) -> (bool, i8) {
    use egui::{Event, Key};
    // Retire the previous field's candidate page and held touch/controller actions
    // even when a blur means this frame will not process keyboard events.
    if !composition_allowed {
        state.allow_pinyin(false);
    }
    if !state.accepts_input(ctx) {
        return (false, 0);
    }
    let mut edits = Vec::new();
    // The completed prior-frame launcher request belongs to this first
    // field, before a physical Tab changes target. It is never requeued as
    // a raw event, so unrelated or later physical Ctrl+V stays independent.
    if let Some(literal) = managed {
        edits.push(if chat_paste {
            PhysicalEdit::ChatPaste(super::chat_drafts::chat_paste_literal(&literal))
        } else {
            PhysicalEdit::Paste(literal)
        });
    }
    let mut tab = 0;
    let mut navigating = false;
    let mut pairs = Vec::new();
    if composition_allowed && state.pinyin_enabled && state.composing() {
        ctx.input(|input| {
            for (at, pair) in input.events.windows(2).enumerate() {
                if split_tabs && matches!(pair[0], Event::Key { key: Key::Tab, pressed: true, .. }) {
                    break;
                }
                if let [Event::Key { key, pressed: true, modifiers, repeat, .. }, Event::Text(text)] = pair
                    && modifiers.is_none()
                    && let Some(slot) = physical_candidate(*key, text)
                    && (*key == Key::Space || slot < state.pinyin.candidates().len())
                {
                    let raw_space = *key == Key::Space && state.pinyin.candidates().is_empty();
                    pairs.push((at, slot, *repeat, raw_space));
                }
            }
        });
    }
    let mut pairs = pairs.into_iter().peekable();
    let mut position = 0;
    let composing = state.composing();
    // Only the painted Activity editor opts in. This does not grant chat's
    // paste, multiline or clipboard permissions to a visit-local reply.
    let activity_owner = state.chat_selection_surface.is_some_and(|s| s.activity);
    let activity_visible = activity_owner && state.chat_selection_surface_current(ctx);
    if activity_owner && !activity_visible { state.clear_chat_selection_surface(); }
    let chat_selection_visible = (chat_paste || activity_visible) && state.chat_selection_surface_current(ctx);
    let undo_scope = state.chat_selection_surface
        .filter(|_| chat_selection_visible && (!chat_paste || !arrows_navigate) && composition_allowed && !guard_code && alias_max_chars.is_none())
        .map(|surface| CandidateUndoScope {
            target: surface.target,
            viewport: surface.viewport,
            activity: surface.activity,
            layout: state.native_layout_revision,
        });
    if state.candidate_undo.as_ref().is_some_and(|undo| !undo.still_matches(state, text, undo_scope)) {
        state.candidate_undo = None;
    }
    let candidate_can_undo = state.candidate_undo.is_some() && !composing
        && state.steam_extra_page == SteamExtraPage::Keyboard && state.extra_spelling.is_none();
    let extend_selection = chat_selection_visible && (!arrows_navigate || activity_visible) && !composing;
    if chat_paste && (!chat_selection_visible || arrows_navigate) {
        state.clear_chat_selection_surface();
    }
    ctx.input_mut(|input| input.events.retain(|event| {
        if tab != 0 {
            return true;
        }
        let at = position;
        position += 1;
        if let Some(&(start, slot, repeat, raw_space)) = pairs.peek() {
            if at == start {
                return false;
            }
            if at == start + 1 && matches!(event, Event::Text(_)) {
                pairs.next();
                edits.push(PhysicalEdit::Candidate { slot, repeat, raw_space });
                return false;
            }
        }
        let edit = match event {
            Event::Key { key: Key::Tab, pressed: true, modifiers, .. }
                if split_tabs && !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd =>
            {
                tab = if modifiers.shift { -1 } else { 1 };
                return false;
            }
            Event::Paste(text) if chat_paste => PhysicalEdit::ChatPaste(super::chat_drafts::chat_paste_literal(text)),
            Event::Paste(text) => PhysicalEdit::Paste(text.clone()),
            Event::Text(text) => PhysicalEdit::Insert(text.clone()),
            // A refused clipboard shortcut is not an edit to the local preedit.
            Event::Copy | Event::Cut if composition_allowed && !copy_allowed => return false,
            Event::Copy => PhysicalEdit::Action(OverlayAction::Copy),
            Event::Cut => PhysicalEdit::Action(OverlayAction::Cut),
            Event::Key { key: Key::Delete, pressed: false, .. } => {
                edits.push(PhysicalEdit::DeleteRelease);
                return false;
            }
            Event::Key { key: Key::Backspace, pressed: false, .. } => {
                edits.push(PhysicalEdit::BackspaceRelease);
                return false;
            }
            Event::Key { key, pressed: true, modifiers, repeat, .. } => {
                let action = match key {
                    Key::ArrowLeft | Key::ArrowRight | Key::Home | Key::End if extend_selection
                        && modifiers.shift && !modifiers.alt && !modifiers.ctrl && !modifiers.command
                        && !modifiers.mac_cmd =>
                    {
                        let movement = match key {
                            Key::ArrowLeft => OverlayAction::CaretLeft,
                            Key::ArrowRight => OverlayAction::CaretRight,
                            Key::Home => OverlayAction::Home,
                            _ => OverlayAction::End,
                        };
                        edits.push(PhysicalEdit::ExtendChatSelection(movement));
                        return false;
                    }
                    Key::PageUp | Key::PageDown | Key::Tab | Key::Escape => {
                        navigating = true;
                        return true;
                    }
                    Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight if arrows_navigate => {
                        navigating = true;
                        // Unmodified arrows navigate OSK keys/candidates via drain_pad_and_keys -> OskInput;
                        // modified arrows are consumed so they never leak to background widgets.
                        return modifiers.is_none();
                    }
                    Key::ArrowUp | Key::ArrowDown if composing => {
                        navigating = true;
                        return false;
                    }
                    Key::Backspace => {
                        edits.push(PhysicalEdit::Backspace {
                            word: modifiers.ctrl || modifiers.mac_cmd || modifiers.alt,
                            repeat: *repeat,
                        });
                        return false;
                    }
                    Key::Z if chat_paste && composing && modifiers.command_only() => {
                        if !*repeat { edits.push(PhysicalEdit::CancelChatPreedit); }
                        return false;
                    }
                    Key::Z if candidate_can_undo && modifiers.command_only() => {
                        if !*repeat { edits.push(PhysicalEdit::UndoCandidate); }
                        return false;
                    }
                    Key::Delete => {
                        edits.push(PhysicalEdit::Delete { repeat: *repeat });
                        return false;
                    }
                    Key::Home => OverlayAction::Home,
                    Key::End => OverlayAction::End,
                    Key::ArrowLeft if !arrows_navigate && modifiers.is_none() => OverlayAction::CaretLeft,
                    Key::ArrowRight if !arrows_navigate && modifiers.is_none() => OverlayAction::CaretRight,
                    Key::ArrowLeft | Key::ArrowRight if composing => {
                        navigating = true;
                        return false;
                    }
                    Key::A if modifiers.command => OverlayAction::SelectAll,
                    _ => return true,
                };
                PhysicalEdit::Action(action)
            }
            _ => return true,
        };
        edits.push(edit);
        false
    }));

    // Keyboard navigation runs after editing. An Enter aimed at the
    // old preedit must not submit the draft after Backspace or paste.
    // Secret/guard owners deliberately do not enter the composition path.
    // Keep their physical Enter for the owning form's existing navigation.
    // For the template draft this only owns a frame with active preedit.
    let has_edit = edits.iter().any(|edit| !matches!(edit, PhysicalEdit::BackspaceRelease | PhysicalEdit::DeleteRelease));
    let restoring_candidate = edits.iter().any(|edit| matches!(edit, PhysicalEdit::UndoCandidate));
    if composition_allowed && (copy_allowed || composing || restoring_candidate) && (has_edit || tab != 0) {
        state.preedit_edit_frame = Some(ctx.cumulative_frame_nr());
        ctx.input_mut(|input| input.events.retain(|e|
            !matches!(e, Event::Key { key: Key::Enter, .. })));
    }
    let has_paste = edits.iter().any(|edit|matches!(edit,PhysicalEdit::Paste(_) | PhysicalEdit::ChatPaste(_)));
    let max_chars = guard_code.then_some(5).or(alias_max_chars);
    let mut handled = false;
    let mut edit_index = 0;
    for edit in edits {
        let edit = match edit {
            PhysicalEdit::DeleteRelease => { state.physical_delete = None; continue; }
            PhysicalEdit::Delete { repeat } => {
                let composing = state.composing();
                if repeat && state.physical_delete != Some(composing) { continue; }
                state.physical_delete = Some(composing);
                PhysicalEdit::Action(OverlayAction::ForwardDelete)
            }
            other => other,
        };
        if matches!(edit, PhysicalEdit::BackspaceRelease) {
            state.physical_backspace = None;
            continue;
        }
        let index = edit_index;
        edit_index += 1;
        if let PhysicalEdit::Backspace { word, repeat } = &edit {
            let domain = (state.composing(), *word);
            if *repeat && state.physical_backspace != Some(domain) {
                // The last syllable, modifier mode or owner changed. A held
                // key is not a new request to erase committed Han/emoji text.
                state.physical_backspace = None;
                continue;
            }
            state.physical_backspace = Some(domain);
        } else {
            state.physical_backspace = None;
        }
        if matches!(edit, PhysicalEdit::UndoCandidate) {
            if index == 0 && !navigating && !has_paste
                && !state.composing() && restore_physical_candidate(state, text, undo_scope)
            {
                state.reserve_physical_draft_frame(ctx);
                handled = true;
                ctx.request_repaint();
            } else {
                state.candidate_undo = None;
            }
            continue;
        }
        if !matches!(edit, PhysicalEdit::Candidate { .. } | PhysicalEdit::CancelChatPreedit) {
            state.candidate_undo = None;
        }
        if let PhysicalEdit::Candidate { slot, repeat, raw_space } = &edit {
            // Candidate identity belongs to the visible preedit at capture,
            // not the current string length. A prior candidate/correction
            // may retire every syllable; consume the remainder of that queue
            // instead of reinterpreting its already-consumed Key+Text pairs.
            // A correction or page turn wins; a held key cannot pick an
            // unseen suffix. Standalone Text/Paste remains literal.
            // A real first Space on an unmatched spelling is an explicit
            // literal commit, not a visible candidate selection. Preserve
            // its order before a later physical Paste; a managed reply or
            // earlier edit still owns index zero, and stale/repeat picks
            // remain fenced. Visible candidates keep the paste-wide veto.
            let raw_commit = *raw_space && *slot == 0 && state.pinyin.candidates().is_empty();
            let visible_pick = !*raw_space && state.pinyin.candidates().get(*slot).is_some();
            if !state.pinyin.is_empty() && index == 0 && !navigating && !*repeat
                && (raw_commit || (visible_pick && !has_paste)) {
                let candidate_max = alias_max_chars.or(candidate_limit.as_ref().map(|(max, _)| *max));
                if let Some(max) = candidate_max {
                    let word = state.pinyin.candidates().get(*slot).copied()
                        .unwrap_or_else(|| state.pinyin.preedit());
                    if word.chars().count() > alias_room_for_insert(state, text, max) {
                        // The recognized candidate edge is consumed, but the
                        // composition, selection, and committed draft stay put.
                        if let Some((_, rejected)) = candidate_limit.as_mut() { **rejected = true; }
                        continue;
                    }
                }
                state.reset_preedit_keys();
                if let Some(word) = state.pinyin.commit(*slot) {
                    handled = insert_physical_candidate(state, text, word, candidate_max, undo_scope);
                } else if raw_commit {
                    // Space also mirrors the OSK's literal spelling fallback.
                    // A formerly visible slot never falls back to raw text.
                    let raw = state.pinyin.preedit().to_owned();
                    // The exact raw spelling has already passed the shared
                    // budget check above on this same synchronous edit.
                    state.pinyin.clear();
                    handled = insert_text_at_caret(state, text, &raw, candidate_max, false);
                }
                // A physical pick can turn the focused word key into
                // Send before the next pad press. Keep suffixes usable.
                if !state.composing() {
                    state.retire_word_focus();
                }
                ctx.request_repaint();
            }
            continue;
        }
        if matches!(edit, PhysicalEdit::CancelChatPreedit) {
            // Undo the uncommitted word only; never synthesize a committed
            // draft edit or replay the preceding candidate as plain text.
            if state.composing() {
                state.cancel_preedit();
                ctx.request_repaint();
            }
            continue;
        }
        // A paste request has no textual authority. Only its actual filtered,
        // capacity-fitting literal can replace a selection and retire an active
        // spelling. Empty, control-only or refused payloads leave all of it
        // intact, but the frame's old candidate/submit edges remain fenced.
        if let PhysicalEdit::Paste(literal) | PhysicalEdit::ChatPaste(literal) = &edit {
            let multiline = matches!(&edit, PhysicalEdit::ChatPaste(_));
            let limit = if multiline { Some(super::chat_drafts::MAX_DRAFT_CHARS) } else { max_chars };
            let inserted = insert_text_at_caret_with_linebreaks(state,text,literal,limit,
                !multiline && guard_code,multiline);
            if inserted {
                if state.composing() || state.extra_spelling.is_some() { state.cancel_preedit(); }
                handled = true;
                ctx.request_repaint();
            }
            continue;
        }
        if !state.pinyin.is_empty() {
            // Delete cancels the visible spelling without also erasing the
            // selection in the committed field.
            if matches!(&edit, PhysicalEdit::Action(OverlayAction::ForwardDelete)) {
                state.cancel_preedit();
                ctx.request_repaint();
                continue;
            }
            // Backspace first edits the preedit, just like X on the controller.
            if let PhysicalEdit::Backspace { word, .. } = &edit {
                if *word {
                    state.cancel_preedit();
                } else {
                    state.reset_preedit_keys();
                    state.erase_preedit();
                }
                ctx.request_repaint();
                continue;
            }
            if matches!(&edit, PhysicalEdit::Action(OverlayAction::CaretLeft)) {
                if state.pinyin.prev_page() {
                    state.discard_presses();
                }
                ctx.request_repaint();
                continue;
            }
            if matches!(&edit, PhysicalEdit::Action(OverlayAction::CaretRight)) {
                if state.pinyin.next_page() {
                    state.discard_presses();
                }
                ctx.request_repaint();
                continue;
            }
            state.cancel_preedit();
        }
        // Physical edits belong to the live field, not the parked soft word.
        // Navigation changes its insertion anchor as well; never restore an old
        // word over a different physical selection/caret.
        if state.extra_spelling.is_some() { state.cancel_preedit(); }
        handled = true;
        match edit {
            PhysicalEdit::Paste(_) | PhysicalEdit::ChatPaste(_) => continue,
            PhysicalEdit::Insert(insert) => {
                insert_text_at_caret(state, text, &insert, max_chars, guard_code);
            }
            // Fail closed even if this match is later moved or reused:
            // a candidate has no literal payload and is consumed above.
            PhysicalEdit::Candidate { .. } => continue,
            PhysicalEdit::Backspace { word, .. } => {
                delete_before_caret(state, text, word);
            }
            PhysicalEdit::Delete { .. } | PhysicalEdit::DeleteRelease |
            PhysicalEdit::BackspaceRelease | PhysicalEdit::CancelChatPreedit | PhysicalEdit::UndoCandidate => continue,
            PhysicalEdit::ExtendChatSelection(action) => state.extend_chat_selection(text, action),
            PhysicalEdit::Action(OverlayAction::Cut) if !copy_allowed => {}
            PhysicalEdit::Action(action) => {
                if chat_selection_visible && matches!(action, OverlayAction::Copy | OverlayAction::Cut)
                    && let Some(range) = state.chat_selection_range(text)
                {
                    if copy_allowed {
                        ctx.copy_text(text[char_to_byte(text, range.start)..char_to_byte(text, range.end)].to_owned());
                        if action == OverlayAction::Cut {
                            delete_caret_span(state, text, range.start, range.end);
                        }
                    }
                    continue;
                }
                let outcome = apply_overlay_action(state, text, action, max_chars, guard_code);
                if outcome.copy && copy_allowed {
                    ctx.copy_text(text.clone());
                }
                if outcome.cut {
                    delete_before_caret(state, text, false);
                }
            }
        }
    }
    (handled, tab)
}

fn insert_physical_candidate(
    state: &mut OskState, text: &mut String, word: &'static str, max: Option<usize>,
    scope: Option<CandidateUndoScope>,
) -> bool {
    let undo = scope.and_then(|scope| {
        // This route never receives protected fields. Limit the transient
        // displaced range anyway; large selections can still be edited.
        let range = state.activity_selection_range(text).unwrap_or_else(|| {
            let caret = osk_snap_caret(text, state.caret);
            caret..caret
        });
        let a = char_to_byte(text, range.start);
        let b = char_to_byte(text, range.end);
        let displaced = text.get(a..b).filter(|old| old.len() <= 4096)?.to_owned();
        Some(CandidateUndo {
            scope, bytes: a..a + word.len(), displaced, word,
            before_caret: state.caret, before_selected_all: state.selected_all,
            before_selection: state.chat_selection, after_caret: 0, after_revision: Id::NULL,
        })
    });
    let accepted = insert_text_at_caret(state, text, word, max, false);
    if accepted {
        state.candidate_undo = undo.map(|mut edit| {
            edit.after_caret = state.caret;
            edit.after_revision = Id::new(text);
            edit
        });
    }
    accepted
}

fn restore_physical_candidate(
    state: &mut OskState, text: &mut String, scope: Option<CandidateUndoScope>,
) -> bool {
    let Some(undo) = state.candidate_undo.take() else { return false; };
    if !undo.still_matches(state, text, scope) { return false; }
    text.replace_range(undo.bytes, &undo.displaced);
    state.caret = undo.before_caret;
    state.selected_all = undo.before_selected_all;
    state.chat_selection = undo.before_selection;
    true
}

pub(super) fn char_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices().nth(char_idx).map_or(text.len(), |(i, _)| i)
}

/// Insert `insert` at `state.caret`, replacing any active selection and enforcing `max_chars`/`uppercase`.
pub fn insert_text_at_caret(
    state: &mut OskState,
    text: &mut String,
    insert: &str,
    max_chars: Option<usize>,
    uppercase: bool,
) -> bool {
    insert_text_at_caret_with_linebreaks(state, text, insert, max_chars, uppercase, false)
}

/// Only an explicitly multiline owner may request LF; native wire validation
/// still runs at submission. Ordinary/secret fields keep control filtering.
pub(super) fn insert_text_at_caret_with_linebreaks(
    state: &mut OskState,
    text: &mut String,
    insert: &str,
    max_chars: Option<usize>,
    uppercase: bool,
    multiline: bool,
) -> bool {
    let mut cleaned = String::new();
    for ch in insert.chars() {
        if (ch.is_control() && !(multiline && ch == '\n')) || matches!(ch, '\u{2028}' | '\u{2029}') {
            continue;
        }
        if uppercase {
            for up in ch.to_uppercase() {
                cleaned.push(up);
            }
        } else {
            cleaned.push(ch);
        }
    }
    if cleaned.is_empty() {
        return false;
    }
    let len = text.chars().count();
    let span = if state.selected_all {
        0..len
    } else {
        state.chat_selection_range(text).unwrap_or_else(|| {
            let caret = osk_snap_caret(text, state.caret);
            caret..caret
        })
    };
    let room = max_chars.map_or(usize::MAX, |m| m.saturating_sub(len - span.len()));
    let added = fitting_insert_prefix(text, span.start, state.selected_all, &cleaned, room);
    // Do not erase a selection if even the first complete cluster cannot fit.
    if added == 0 {
        return false;
    }
    let bytes = char_to_byte(text, span.start)..char_to_byte(text, span.end);
    text.replace_range(bytes, &cleaned[..char_to_byte(&cleaned, added)]);
    state.candidate_undo = None;
    state.selected_all = false;
    state.chat_selection = None;
    state.caret = osk_snap_caret(text, span.start + added);
    true
}

/// On truncation, respect both the literal chunk's whole clusters and the
/// actual insertion boundary. A leading ZWJ/mark/RI can join a cluster already
/// in the draft; segmenting only the new chunk could admit an orphan suffix.
///
/// Examine only the preceding cluster and the transient literal. No editor
/// contents are retained, logged, sent or used for a new permission.
fn fitting_insert_prefix(text: &str, caret: usize, selected_all: bool, literal: &str, room: usize) -> usize {
    let len = literal.chars().count();
    if len <= room { return len; }
    let prior = (!selected_all).then(|| osk_cluster(text, caret, true)).flatten()
        .filter(|&(_, end)| end == caret);
    let candidates = osk_cluster_spans(literal).into_iter().map(|(_, end)| end)
        .take_while(|&end| end <= room);
    let Some((start, _)) = prior else { return candidates.last().unwrap_or(0); };
    let preceding = &text[char_to_byte(text, start)..char_to_byte(text, caret)];
    let prefix_len = caret - start;
    let mut contextual = String::with_capacity(preceding.len() + literal.len());
    contextual.push_str(preceding);
    contextual.push_str(literal);
    let spans = osk_cluster_spans(&contextual);
    candidates.filter(|&end| spans.binary_search_by_key(&(prefix_len + end), |&(_, end)| end).is_ok())
        .last().unwrap_or(0)
}

/// A single validated chat emoticon, never a submit or generic text event.
pub(super) fn insert_owned_emoticon(state: &mut OskState, text: &mut String, name: &str) -> bool {
    const LIMIT: usize = 4096; // The existing Big Picture chat draft bound.
    if !valid_chat_asset_name(name) {
        return false;
    }
    let used = if state.selected_all { 0 } else { text.chars().count() };
    let mut caret = state.caret.min(used);
    if !state.selected_all {
        if let Some((start, end)) = osk_cluster(text, caret, false)
            && caret > start
        {
            caret = end;
        }
        // Joined emoji and an existing Steam text token are indivisible.
        let mut pos = 0;
        let mut rest = text.as_str();
        while pos < caret {
            let Some(ch) = rest.chars().next() else { break; };
            let size = crate::builtin::chat_render::chat_token_len(rest).unwrap_or(ch.len_utf8());
            pos += rest[..size].chars().count();
            rest = &rest[size..];
        }
        caret = pos;
    }
    // The native chat parser requires a boundary after an ASCII word.
    let separator = caret > 0 && text.chars().nth(caret - 1).is_some_and(|ch| ch.is_ascii_alphanumeric());
    if name.len() + 2 + usize::from(separator) > LIMIT.saturating_sub(used) {
        return false;
    }
    let token = format!("{}:{name}:", if separator { " " } else { "" });
    state.caret = caret;
    insert_text_at_caret(state, text, &token, Some(LIMIT), false)
}

fn delete_caret_span(state: &mut OskState, text: &mut String, start: usize, end: usize) -> bool {
    state.candidate_undo = None;
    state.chat_selection = None;
    text.drain(char_to_byte(text, start)..char_to_byte(text, end));
    // The adjoining text can now form a new cluster, e.g. a pictograph
    // ending in ZWJ joins its suffix when the intervening scalar is removed.
    state.caret = osk_snap_caret(text, start);
    true
}

/// Delete one cluster (or one whitespace-delimited word if `word` is true) before `state.caret`.
pub fn delete_before_caret(state: &mut OskState, text: &mut String, word: bool) -> bool {
    if !state.selected_all && let Some(range) = state.chat_selection_range(text) {
        return delete_caret_span(state, text, range.start, range.end);
    }
    if state.selected_all {
        state.chat_selection = None;
        state.selected_all = false;
        if text.is_empty() {
            state.caret = 0;
            return false;
        }
        text.clear();
        state.caret = 0;
        return true;
    }
    let cur_chars = text.chars().count();
    state.caret = state.caret.min(cur_chars);
    if state.caret == 0 {
        return false;
    }
    if word {
        state.caret = osk_snap_caret(text, state.caret);
    }
    if !word && let Some((start, end)) = osk_cluster(text, state.caret, true) {
        return delete_caret_span(state, text, start, end);
    }
    let new_caret = if word {
        let chars: Vec<char> = text.chars().collect();
        let mut i = state.caret;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    } else {
        state.caret - 1
    };
    // A word boundary must not cut a joined sequence or CRLF.
    let new_caret = osk_cluster(text, new_caret, false)
        .filter(|&(start, _)| start < new_caret).map_or(new_caret, |(start, _)| start);
    let old_caret = state.caret;
    delete_caret_span(state, text, new_caret, old_caret)
}

/// Delete the cluster at `state.caret` (forward Delete).
pub fn delete_after_caret(state: &mut OskState, text: &mut String) -> bool {
    if !state.selected_all && let Some(range) = state.chat_selection_range(text) {
        return delete_caret_span(state, text, range.start, range.end);
    }
    if state.selected_all {
        state.chat_selection = None;
        state.selected_all = false;
        if text.is_empty() {
            state.caret = 0;
            return false;
        }
        text.clear();
        state.caret = 0;
        return true;
    }
    let cur_chars = text.chars().count();
    state.caret = state.caret.min(cur_chars);
    if state.caret >= cur_chars {
        return false;
    }
    let caret = state.caret;
    let (start, end) = osk_cluster(text, caret, false).unwrap_or((caret, caret + 1));
    delete_caret_span(state, text, start, end)
}

/// Apply an [`OverlayAction`] to `text` and `state`, returning high-level side effects.
pub fn apply_overlay_action(
    state: &mut OskState,
    text: &mut String,
    action: OverlayAction,
    max_chars: Option<usize>,
    uppercase: bool,
) -> EditOutcome {
    let mut out = EditOutcome::default();
    state.candidate_undo = None;
    if let Some(mut edit) = state.pending_emoji_edit.take()
        && let OverlayAction::Char(ch) = action
        && edit.item.0[edit.offset..].starts_with(ch)
    {
        if edit.offset == 0 {
            let selection = state.chat_selection_range(text);
            let used = if state.selected_all { 0 } else {
                text.chars().count().saturating_sub(selection.as_ref().map_or(0, |span| span.len()))
            };
            let required = edit.item.0.chars().count();
            // No prefix, selection clearing or history update when a whole
            // grapheme does not fit the owner's existing character limit.
            if max_chars.is_none_or(|max| required <= max.saturating_sub(used)) {
                if !state.selected_all && selection.is_none()
                    && let Some((start, end)) = osk_cluster(text, state.caret, false)
                    && state.caret > start
                {
                    state.caret = end;
                }
                out.changed = insert_text_at_caret(state, text, edit.item.0, max_chars, false);
                if out.changed {
                    state.remember_emoji(edit.item);
                }
            }
        }
        edit.offset += ch.len_utf8();
        if edit.offset < edit.item.0.len() {
            state.pending_emoji_edit = Some(edit);
        }
        return out;
    }
    if state.ctrl && let OverlayAction::Char(ch) = action {
        state.ctrl = false;
        state.alt = false;
        state.clear_shift();
        match ch.to_ascii_lowercase() {
            'a' | 'ф' | 'Ф' => {
                state.chat_selection = None;
                state.selected_all = !text.is_empty();
                state.caret = text.chars().count();
            }
            'c' | 'с' | 'С' => {
                out.copy = !text.is_empty();
            }
            'v' | 'м' | 'М' => {
                out.request_paste = true;
            }
            'x' | 'ч' | 'Ч' => {
                out.copy = state.selected_all;
                out.cut = state.selected_all;
            }
            _ => {}
        }
        return out;
    }

    match action {
        OverlayAction::Char(ch) => {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            out.changed = insert_text_at_caret(state, text, s, max_chars, uppercase);
            state.consume_shift();
            state.alt = false;
        }
        OverlayAction::Tab => {
            out.tab_dir = if state.shift { -1 } else { 1 };
            state.clear_shift();
            state.cancel_preedit();
        }
        OverlayAction::BackTab => {
            out.tab_dir = -1;
            state.clear_shift();
            state.cancel_preedit();
        }
        OverlayAction::Backspace => {
            let word = state.ctrl || state.alt;
            state.ctrl = false;
            state.alt = false;
            out.changed = delete_before_caret(state, text, word);
        }
        OverlayAction::ForwardDelete => {
            state.alt = false;
            out.changed = delete_after_caret(state, text);
        }
        OverlayAction::CaretLeft => {
            state.caret = if state.selected_all {
                0
            } else if let Some(range) = state.chat_selection_range(text) {
                range.start
            } else {
                osk_cluster(text, state.caret, true)
                    .map_or_else(|| state.caret.min(text.chars().count()).saturating_sub(1), |(start, _)| start)
            };
            state.selected_all = false;
            state.chat_selection = None;
        }
        OverlayAction::CaretRight => {
            let len = text.chars().count();
            state.selected_all = false;
            state.caret = if let Some(range) = state.chat_selection_range(text) {
                range.end
            } else {
                osk_cluster(text, state.caret, false)
                    .map_or_else(|| (state.caret.min(len) + 1).min(len), |(_, end)| end)
            };
            state.chat_selection = None;
        }
        OverlayAction::Home => {
            state.selected_all = false;
            state.chat_selection = None;
            state.caret = 0;
        }
        OverlayAction::End => {
            state.selected_all = false;
            state.chat_selection = None;
            state.caret = text.chars().count();
        }
        OverlayAction::PageUp => out.scroll_page = -1,
        OverlayAction::PageDown => out.scroll_page = 1,
        OverlayAction::SelectAll => {
            state.chat_selection = None;
            state.selected_all = !text.is_empty();
            state.caret = text.chars().count();
        }
        OverlayAction::Copy => out.copy = !text.is_empty(),
        OverlayAction::Cut => {
            out.copy = state.selected_all;
            out.cut = state.selected_all;
        }
        OverlayAction::Paste => out.request_paste = true,
        OverlayAction::Submit => out.submitted = true,
        OverlayAction::Hide | OverlayAction::Escape => {
            state.retire_activity_ime();
            state.cancel_preedit();
            out.hide = true;
        }
        OverlayAction::FunctionKey(_) => {}
    }
    out
}

fn play_osk_cue(state: &OskState, ui: &Ui, cue: super::nav_sound::Cue) {
    super::nav_sound::play_input_cue(
        ui.ctx(), cue, state.nav_sounds && ui.is_enabled() && ui.is_visible(),
    );
}

/// Draw a compact, touch-friendly desktop on-screen keyboard inside `ui`.
/// Uses the same base layers as the desktop sign-in screen.
pub fn draw_desktop(ui: &mut Ui, state: &mut OskState, t: &Theme, go_label: &str) -> Option<Key> {
    let _own_cues = super::nav_sound::mute_generic_focus_cues(ui.ctx());
    let mut out = None;
    state.sync_prefs(ui.ctx());
    let steam_skin = is_steam_skin(ui.ctx());
    let osk_colors = active_osk_colors(ui.ctx(), state);
    let stamp = (ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr());
    if ui.input(|i| !i.pointer.primary_released() && (!i.pointer.primary_down() || i.pointer.primary_pressed())) {
        state.ignore_pointer_release = false;
    }
    let compact_armed = !state.ignore_pointer_release && state.layer_transition_on != Some(stamp);
    let row_w = ui.available_width();
    let gap = 6.0;
    let top_pad = 8.0;
    let key_h = ((ui.available_height() - top_pad - 4.0 * gap) / 5.0).clamp(36.0, 42.0);
    let total_h = top_pad + 5.0 * key_h + 4.0 * gap;
    let (panel_rect, _) = ui.allocate_exact_size(vec2(row_w, total_h), egui::Sense::hover());
    if steam_skin {
        ui.painter().rect_filled(
            panel_rect,
            paint::radius(4.0),
            apply_panel_opacity(osk_colors.shell_bg, state),
        );
        ui.painter().line_segment(
            [panel_rect.left_top(), panel_rect.right_top()],
            Stroke::new(1.0, osk_colors.border_subtle),
        );
    } else {
        ui.painter().line_segment(
            [panel_rect.left_top(), panel_rect.right_top()],
            Stroke::new(1.0, t.border.gamma_multiply(0.45)),
        );
    }
    let start_x = panel_rect.left();
    let mut y = panel_rect.top() + top_pad;
    for (ri, row) in state.rows().iter().enumerate() {
        let cols = row.chars().count();
        let key_w = (panel_rect.width() - (cols - 1) as f32 * gap) / cols as f32;
        for (ci, ch) in row.chars().enumerate() {
            let x = start_x + ci as f32 * (key_w + gap);
            let right = if ci + 1 == cols { panel_rect.right() } else { x + key_w };
            let r = Rect::from_min_max(pos2(x, y), pos2(right, y + key_h));
            let label = ch.to_string();
            if desktop_key_cap(ui, t, &osk_colors, state.compact_cap_id(ri, ci), r, &label, false, false, false, true, compact_armed) {
                play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
                out = Some(Key::Char(ch));
            }
        }
        y += key_h + gap;
    }

    let shift_label = if state.shift { "SHIFT" } else { "Shift" };
    let sym_label = if state.symbols { "ABC" } else { "!@#" };
    let next_native = state.compact_native_next();
    let lang_label = next_native.map(OskInputLanguage::short_label)
        .unwrap_or(if state.cyrillic { "ABC" } else { "АБВ" });
    let specials: [(f32, &str, &str, bool, bool); 7] = [
        (1.4, "shift", shift_label, false, state.shift),
        (1.3, "sym", sym_label, false, state.symbols),
        (1.3, "lang", lang_label, false,
            (state.cyrillic || state.direct_layout.is_some()) && !state.symbols),
        (2.4, " ", t!("Space"), false, false),
        (1.4, "del", t!("Delete"), false, false),
        (1.2, "clear", t!("Clear"), false, false),
        (2.0, "go", go_label, true, false),
    ];
    let weight_sum: f32 = specials.iter().map(|x| x.0).sum();
    let avail = row_w - gap * (specials.len() - 1) as f32;
    let mut x = start_x;
    for (i, (weight, what, label, accent, active)) in specials.iter().enumerate() {
        let right = if i + 1 == specials.len() { panel_rect.right() } else { x + avail * weight / weight_sum };
        let r = Rect::from_min_max(pos2(x, y), pos2(right, y + key_h));
        let is_modifier = *what != " ";
        let enabled = *what != "lang" || next_native != Some(state.current_language());
        if desktop_key_cap(ui, t, &osk_colors, Id::unique(("desk-osk-special", i)), r, label,
            *accent, *active && enabled, is_modifier, enabled, compact_armed) {
            play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
            match *what {
                " " => out = Some(Key::Char(' ')),
                "del" => out = Some(Key::Del),
                "clear" => out = Some(Key::Clear),
                "shift" => {
                    state.fence_layer(ui.ctx());
                    state.symbols = false;
                    state.toggle_legacy_shift();
                }
                "sym" => { state.fence_layer(ui.ctx()); state.symbols = !state.symbols; }
                "lang" => {
                    state.fence_layer(ui.ctx());
                    state.symbols = false;
                    if let Some(next) = next_native {
                        if next != state.current_language() {
                            state.reset_preedit_keys();
                            state.cancel_confirm();
                            state.discard_presses();
                            state.set_active_layout(next);
                            state.reanchor_layout_navigation(None);
                        }
                    } else {
                        state.cyrillic = !state.cyrillic;
                    }
                }
                _ => out = Some(Key::Go),
            }
        }
        x = right + gap;
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn desktop_key_cap(
    ui: &Ui,
    t: &Theme,
    osk_colors: &OskSkinColors,
    id: Id,
    r: Rect,
    label: &str,
    accent: bool,
    active: bool,
    modifier: bool,
    enabled: bool,
    armed: bool,
) -> bool {
    let resp = ui.interact(r, id, if enabled { egui::Sense::click() } else { egui::Sense::hover() });
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    if ui.is_rect_visible(r) {
        let steam_skin = is_steam_skin(ui.ctx());
        let hover = ui.ctx().animate_bool_with_time(id.with("h"), enabled && resp.hovered(), 0.1);
        let pressed = enabled && resp.is_pointer_button_down_on();
        let (fill, border, text_color, radius) = if steam_skin {
            let base = if accent || active {
                osk_colors.key_accent
            } else if modifier {
                osk_colors.key_modifier
            } else {
                osk_colors.key_idle
            };
            let fill = if pressed {
                osk_colors.key_focused
            } else if hover > 0.01 {
                w::mix(base, osk_colors.key_focused, 0.14 * hover)
            } else {
                base
            };
            let border = if accent || active {
                Color32::TRANSPARENT
            } else {
                osk_colors.border_subtle
            };
            let tc = if pressed {
                osk_colors.key_focus_text
            } else if accent || active {
                // These caps keep a bright backing even when not pressed.
                SpOskPalette::DARK_TEXT
            } else {
                osk_colors.key_text
            };
            (fill, border, tc, paint::radius(4.0))
        } else {
            let base = if accent {
                t.accent
            } else if active {
                w::mix(t.raised, t.accent, 0.28)
            } else {
                w::mix(t.raised, t.surface, 0.25)
            };
            let fill = if accent {
                w::mix(base, Color32::WHITE, 0.12 * hover)
            } else {
                w::mix(base, t.surface_hover, hover)
            };
            let fill = if pressed { w::mix(fill, Color32::BLACK, 0.14) } else { fill };
            let border = if active && !accent {
                t.accent
            } else if accent {
                Color32::TRANSPARENT
            } else {
                w::mix(t.border.gamma_multiply(0.55), t.accent, hover * 0.55)
            };
            let tc = if accent { t.on_accent } else { t.text };
            (fill, border, tc, t.corner_small())
        };
        ui.painter().rect_filled(r, radius, fill);
        if border != Color32::TRANSPARENT {
            ui.painter().rect_stroke(r, radius, Stroke::new(1.0, border), StrokeKind::Inside);
        }
        let is_single = label.chars().count() == 1;
        let mut font_size = if is_single { 15.5 } else { 12.0 };
        if !is_single {
            let max_w = (r.width() - 6.0).max(8.0);
            let measured = ui.painter().layout_no_wrap(label.to_string(), w::font_semibold(font_size), text_color).size().x;
            if measured > max_w {
                font_size = (font_size * (max_w / measured)).clamp(9.5, font_size);
            }
        }
        let font = if is_single { w::font_semibold(font_size) } else { w::font_medium(font_size) };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, font,
            if enabled { text_color } else { text_color.gamma_multiply(0.55) });
    }
    let active = armed && enabled && ui.is_visible() && ui.is_enabled()
        && complete_cap(r, ui.clip_rect()) && !osk_pointer_scrolled(ui);
    let primary = resp.clicked_by(egui::PointerButton::Primary);
    let pointer = super::steam_ui::primitives::visible_selection_pointer(ui, ui.id().with(id), r,
        ui.clip_rect(), active, primary, resp.is_pointer_button_down_on()).0;
    // Keyboard/accessibility activation has no primary pointer capture.
    pointer || (active && !primary && resp.clicked() && resp.has_focus()
        && !ui.input(|i| i.pointer.primary_down() || i.pointer.primary_released()))
}

/// Paint single-line text inside `inner`, scrolling horizontally to keep `caret` visible
/// and rendering a selection tint + blinking caret bar at `caret`.
#[allow(clippy::too_many_arguments)]
pub fn paint_single_line_field(
    p: &Painter,
    inner: Rect,
    text: &str,
    placeholder: &str,
    font: FontId,
    t: &Theme,
    now: f64,
    active: bool,
    caret: usize,
    selected_all: bool,
) {
    let selection = selected_all.then(|| 0..text.chars().count());
    paint_single_line_selection(p, inner, text, placeholder, font, t, now, active, caret, selection);
}

const SINGLE_LINE_CARET_WIDTH: f32 = 2.5;

fn single_line_ink(
    p: &Painter, inner: Rect, text: &str, font: FontId, color: Color32, caret: usize,
) -> (std::sync::Arc<egui::Galley>, Pos2, f32) {
    let galley = p.layout_no_wrap(text.to_owned(), font, color);
    let caret = egui::text::CCursor::new(osk_snap_caret(text, caret));
    let local_x = galley.pos_from_cursor(caret).min.x.max(0.0);
    let overflow = (galley.size().x - inner.width() + 6.0).max(0.0);
    let scroll_x = (local_x - inner.width() * 0.7).clamp(0.0, overflow);
    let visible = inner.intersect(p.clip_rect());
    // Move the whole shaped line when the owner is partially clipped. A
    // clamped caret alone would draw at a different tap/insertion boundary.
    let x = visible_single_line_origin(inner.left() - scroll_x, local_x, visible,
        SINGLE_LINE_CARET_WIDTH, SINGLE_LINE_CARET_WIDTH * 0.5);
    let origin = pos2(x, inner.center().y - galley.size().y * 0.5);
    (galley, origin, local_x)
}

pub(super) fn library_launcher_caret_at(
    p: &Painter, inner: Rect, text: &str, font: FontId, color: Color32, caret: usize, at: Pos2,
) -> usize {
    if text.is_empty() { return 0; }
    let (galley, origin, _) = single_line_ink(p, inner, text, font, color, caret);
    launcher_caret_from_paint(text, &galley, origin, at)
}

/// Native IME candidates use the same clipped insertion column as the ink.
pub(super) fn single_line_ime_cursor_rect(
    p: &Painter, inner: Rect, text: &str, font: FontId, color: Color32, caret: usize,
) -> Rect {
    let field = inner.intersect(p.clip_rect());
    if !field.is_finite() || !field.is_positive() {
        return Rect::from_center_size(inner.center(), egui::Vec2::ZERO);
    }
    let (galley, origin, local_x) = single_line_ink(p, inner, text, font, color, caret);
    let height = galley.size().y.max(1.0).min(field.height());
    Rect::from_center_size(pos2(origin.x + local_x, field.center().y), vec2(0.0, height))
}

/// The caret and selection use Unicode scalar offsets, as in the OSK editor.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_single_line_selection(
    p: &Painter,
    inner: Rect,
    text: &str,
    placeholder: &str,
    font: FontId,
    t: &Theme,
    now: f64,
    active: bool,
    caret: usize,
    selection: Option<std::ops::Range<usize>>,
) {
    let field_clip = p.clip_rect().intersect(inner);
    if !field_clip.is_finite() || field_clip.width() < 4.0 || field_clip.height() < 4.0 {
        return;
    }
    let clip = p.with_clip_rect(field_clip);
    let caret_x = if text.is_empty() {
        clip.text(pos2(inner.left(), inner.center().y), Align2::LEFT_CENTER, placeholder, font.clone(), t.text_faint);
        visible_single_line_origin(inner.left(), 0.0, field_clip, SINGLE_LINE_CARET_WIDTH,
            SINGLE_LINE_CARET_WIDTH * 0.5)
    } else {
        let (galley, pos, local_x) = single_line_ink(&clip, inner, text, font, t.text, caret);
        if let Some(range) = selection.and_then(|range| launcher_selection_bounds(text, range)) {
            let x = |i| pos.x + galley.pos_from_cursor(egui::text::CCursor::new(i)).min.x;
            let sel = Rect::from_min_max(pos2(x(range.start), pos.y - 2.0), pos2(x(range.end), pos.y + galley.size().y + 2.0));
            clip.rect_filled(sel, paint::radius(4.0), t.accent.gamma_multiply(0.35));
        }
        clip.galley(pos, galley, t.text);
        pos.x + local_x
    };
    if active {
        let blink = if paint::is_reduced_motion_ctx(p.ctx()) || ((now * 2.0) as u64).is_multiple_of(2) {
            1.0
        } else {
            0.25
        };
        // The field may be a very short, clipped preview inside a larger
        // parent (e.g. Decky drawer or scaled game draft). Never paint the
        // caret into a neighbouring row, even at a right/left edge.
        if let Some((x, y, width)) = single_line_caret_stroke(field_clip, caret_x) {
            clip.vline(x, y, Stroke::new(width, t.accent.gamma_multiply(blink)));
        }
    }
}

/// Bound the actual caret stroke (including its width) to the owner field.
/// Preserve the original minimum height whenever its local geometry permits.
fn single_line_caret_stroke(inner: Rect, caret_x: f32) -> Option<(f32, std::ops::RangeInclusive<f32>, f32)> {
    if !inner.is_finite() || inner.width() < 4.0 || inner.height() < 4.0 || !caret_x.is_finite() {
        return None;
    }
    let width = SINGLE_LINE_CARET_WIDTH;
    let radius = width * 0.5;
    let x = caret_x.clamp(inner.left() + radius, inner.right() - radius);
    let half = (inner.height() * 0.36).max(8.0).min(inner.height() * 0.5 - radius);
    Some((x, (inner.center().y - half)..=(inner.center().y + half), width))
}

fn apply_trackpad_sensitivity(coord: f32, sensitivity: f32) -> f32 {
    let gain = if sensitivity.is_finite() {
        sensitivity.clamp(0.5, 2.0)
    } else {
        1.0
    };
    let coord = coord.clamp(0.0, 1.0);
    if gain < 1.0 {
        // Absolute pad coordinates must always reach the whole assigned
        // half, including its outer edge, shared center and the last row.
        // Keep the selected low gain at the center, with a monotone ease
        // toward the endpoints instead of shrinking the reachable area.
        let d = 2.0 * coord - 1.0;
        let mapped = d * (gain + (1.0 - gain) * d * d);
        (0.5 + 0.5 * mapped).clamp(0.0, 1.0)
    } else {
        // Preserve the existing linear high-gain/clamp behavior exactly.
        (0.5 + (coord - 0.5) * gain).clamp(0.0, 1.0)
    }
}

fn project_trackpad_pos_with_sensitivity(
    grid_rect: Rect,
    pad_idx: usize,
    x: f32,
    y: f32,
    sensitivity: f32,
) -> Pos2 {
    let x = apply_trackpad_sensitivity(x, sensitivity);
    let y = apply_trackpad_sensitivity(y, sensitivity);
    let (u0, u1) = if pad_idx == 0 { (0.0, 0.55) } else { (0.45, 1.0) };
    pos2(
        grid_rect.left() + grid_rect.width() * (u0 + (u1 - u0) * x),
        grid_rect.top() + grid_rect.height() * y,
    )
}

fn visible_trackpad_pos(
    grid_rect: Rect,
    clip: Rect,
    pad_idx: usize,
    finger: client::TouchpadFinger,
    sensitivity: f32,
) -> Option<Pos2> {
    if !trigger_click::valid_contact(finger) || !clip.is_positive() {
        return None;
    }
    let pos = project_trackpad_pos_with_sensitivity(grid_rect, pad_idx, finger.x, finger.y, sensitivity);
    clip.contains(pos).then_some(pos)
}

/// Project normalized `(x, y)` coordinates from left (`0`) or right (`1`) controller touchpad
/// onto the keyboard grid with a slight center overlap (`0.0..0.55` and `0.45..1.0`).
#[cfg(test)]
pub fn project_trackpad_pos(grid_rect: Rect, pad_idx: usize, x: f32, y: f32) -> Pos2 {
    project_trackpad_pos_with_sensitivity(grid_rect, pad_idx, x, y, 1.0)
}

#[derive(Clone, Copy)]
enum KeyOp {
    Action(OverlayAction),
    InsertText(&'static str),
    Candidate(usize),
    ToggleShift,
    ToggleCaps,
    ToggleLang,
    ToggleEmoji,
    SteamPage(SteamExtraPage),
    EmojiCategory(usize),
    EmojiPage(bool),
    EmojiItem(EmojiItem),
    EmojiTint(EmojiItem),
    OwnedEmoticon(usize),
    ToggleMasterBar,
    ToggleCtrl,
    ToggleAlt,
    ToggleUtilityPage,
}

fn steam_arrow_pair(left: bool, shift: bool) -> (steam_osk::SteamOskUtilityIcon, OverlayAction, Option<OverlayAction>) {
    use steam_osk::SteamOskUtilityIcon as Icon;
    let (icon, horizontal, vertical) = if left {
        (Icon::ArrowsUpLeft { shift_only: shift }, OverlayAction::CaretLeft, OverlayAction::PageUp)
    } else {
        (Icon::ArrowsDownRight { shift_only: shift }, OverlayAction::CaretRight, OverlayAction::PageDown)
    };
    if shift { (icon, vertical, None) } else { (icon, horizontal, Some(vertical)) }
}

#[test]
fn w14_steam_arrow_pair_primary_secondary_shift() {
    let (_, primary, secondary) = steam_arrow_pair(true, false);
    assert_eq!((primary, secondary), (OverlayAction::CaretLeft, Some(OverlayAction::PageUp)));
    let (_, primary, secondary) = steam_arrow_pair(false, false);
    assert_eq!((primary, secondary), (OverlayAction::CaretRight, Some(OverlayAction::PageDown)));
    assert_eq!((steam_arrow_pair(true, true).1, steam_arrow_pair(true, true).2), (OverlayAction::PageUp, None));
    assert_eq!((steam_arrow_pair(false, true).1, steam_arrow_pair(false, true).2), (OverlayAction::PageDown, None));
}

impl KeyOp {
    fn confirms_word(self) -> bool {
        use OverlayAction::{Char, Submit};
        matches!(self, Self::Candidate(_) | Self::Action(Submit | Char(' ' | '1'..='5')))
    }
}

#[derive(Clone, Copy)]
enum CapStyle {
    Char,
    ExtraCharacter(Option<&'static str>),
    Modifier,
    OneShotShift,
    ActiveModifier,
    Accent,
    Utility,
    UtilityIcon(steam_osk::SteamOskUtilityIcon),
}

struct RenderedCap {
    id: Id,
    rect: Rect,
    op: KeyOp,
    secondary_op: Option<KeyOp>,
    secondary_label: Option<String>,
    extended_base: Option<char>,
}

/// Retains only allocation capacity between passes, never hit targets or edits.
#[derive(Default)]
struct OskPassScratch {
    caps: Vec<RenderedCap>,
    navigation_caps: Vec<(Id, Rect)>,
}


const EN_ROW0: [(&str, &str); 13] = [
    ("`", "~"), ("1", "!"), ("2", "@"), ("3", "#"), ("4", "$"), ("5", "%"),
    ("6", "^"), ("7", "&"), ("8", "*"), ("9", "("), ("0", ")"), ("-", "_"), ("=", "+"),
];
const RU_ROW0: [(&str, &str); 13] = [
    ("ё", "Ё"), ("1", "!"), ("2", "\""), ("3", "№"), ("4", ";"), ("5", "%"),
    ("6", ":"), ("7", "?"), ("8", "*"), ("9", "("), ("0", ")"), ("-", "_"), ("=", "+"),
];
const EN_ROW1: [(&str, &str, f32); 13] = [
    ("q", "Q", 1.0), ("w", "W", 1.0), ("e", "E", 1.0), ("r", "R", 1.0), ("t", "T", 1.0),
    ("y", "Y", 1.0), ("u", "U", 1.0), ("i", "I", 1.0), ("o", "O", 1.0), ("p", "P", 1.0),
    ("[", "{", 1.0), ("]", "}", 1.0), ("\\", "|", 1.7),
];
const RU_ROW1: [(&str, &str, f32); 13] = [
    ("й", "Й", 1.0), ("ц", "Ц", 1.0), ("у", "У", 1.0), ("к", "К", 1.0), ("е", "Е", 1.0),
    ("н", "Н", 1.0), ("г", "Г", 1.0), ("ш", "Ш", 1.0), ("щ", "Щ", 1.0), ("з", "З", 1.0),
    ("х", "Х", 1.0), ("ъ", "Ъ", 1.0), ("\\", "|", 1.7),
];
const EN_ROW2: [(&str, &str); 11] = [
    ("a", "A"), ("s", "S"), ("d", "D"), ("f", "F"), ("g", "G"),
    ("h", "H"), ("j", "J"), ("k", "K"), ("l", "L"), (";", ":"), ("'", "\""),
];
const RU_ROW2: [(&str, &str); 11] = [
    ("ф", "Ф"), ("ы", "Ы"), ("в", "В"), ("а", "А"), ("п", "П"),
    ("р", "Р"), ("о", "О"), ("л", "Л"), ("д", "Д"), ("ж", "Ж"), ("э", "Э"),
];
const EN_ROW3: [(&str, &str); 10] = [
    ("z", "Z"), ("x", "X"), ("c", "C"), ("v", "V"), ("b", "B"),
    ("n", "N"), ("m", "M"), (",", "<"), (".", ">"), ("/", "?"),
];
const RU_ROW3: [(&str, &str); 10] = [
    ("я", "Я"), ("ч", "Ч"), ("с", "С"), ("м", "М"), ("и", "И"),
    ("т", "Т"), ("ь", "Ь"), ("б", "Б"), ("ю", "Ю"), (".", ","),
];

fn apply_panel_opacity(color: Color32, state: &OskState) -> Color32 {
    color.gamma_multiply(state.prefs.opacity_alpha())
}

pub fn dock_at_top(state: &OskState, screen: Rect) -> bool {
    if let Some(avoid) = state.avoid_rect {
        let h = screen.height();
        if h > 1.0 && h.is_finite() && avoid.center().y.is_finite() {
            let frac = ((avoid.center().y - screen.top()) / h).clamp(0.0, 1.0);
            return frac >= 0.5;
        }
    }
    match state.position_mode() {
        OskPositionMode::DockTop => true,
        OskPositionMode::DockBottom => false,
        OskPositionMode::AutoAvoidFocus => {
            let Some(field) = state.field_rect else {
                return false;
            };
            let h = screen.height();
            if h <= 1.0 || !h.is_finite() || !field.center().y.is_finite() {
                return false;
            }
            let frac = ((field.center().y - screen.top()) / h).clamp(0.0, 1.0);
            frac >= 0.5
        }
    }
}

// Steam reference measurements are at 1x, in logical points. Apply host scale
// and the independent OSK preference once each.
#[derive(Clone, Copy)]
struct SteamOskGeometry {
    total: f32,
    key: f32,
    utility: f32,
    row_gap: f32,
    top: f32,
    bottom: f32,
    candidate_ink: f32,
    candidate_hit: f32,
    scale: f32,
}

impl SteamOskGeometry {
    fn measure(s: f32, state: &OskState) -> Self {
        let k = (if s.is_finite() && s > 0.0 { s } else { 1.0 }) * state.prefs.scale_factor();
        let exact = state.theme_preset == OskThemePreset::SteamDeckDefault;
        if exact && state.steam_extra_page != SteamExtraPage::Emoji {
            let key = (OSK_KEY_HEIGHT_CSS * k).max(paint::MIN_HIT_TARGET_PX);
            let candidate = if state.pinyin_enabled && !state.pinyin.is_empty() { CANDIDATE_BAR_HEIGHT_CSS * k } else { 0.0 };
            let candidate_hit = if candidate > 0.0 { candidate.max(paint::MIN_HIT_TARGET_PX) } else { 0.0 };
            let row_gap = OSK_ROW_GAP_CSS * k;
            let top = OSK_FIRST_FACE_TOP_CSS * k;
            let bottom = OSK_LAST_FACE_BOTTOM_CSS * k;
            return Self { total: 5.0 * key + 4.0 * row_gap + top + bottom + candidate_hit,
                key, utility: 0.0, row_gap, top, bottom,
                candidate_ink: candidate, candidate_hit, scale: k };
        }
        let key = (OSK_KEY_HEIGHT_CSS * k).max(paint::MIN_HIT_TARGET_PX);
        let composing = state.pinyin_enabled && !state.pinyin.is_empty() && !state.emoji_mode;
        let candidate_ink = if composing { CANDIDATE_BAR_HEIGHT_CSS * k } else { 0.0 };
        let candidate_hit = if composing { key } else { 0.0 };
        // Buy 16 additional hit points out of the ordinary 19 points of
        // vertical gutters, not out of a neighbouring cap. At small zoom,
        // allow the panel to grow rather than reducing an active hit target.
        let gutters = (19.0 * k - (candidate_hit - candidate_ink)).max(3.0 * k);
        // qa-dsh46: uncomposed Steam Default has 44px painted rows, 47px
        // pitch and 2.5px at the bottom. Keep the previous total 239px;
        // an actual preedit or a non-reference preset retains its old gutters.
        let reference_grid = !composing && state.theme_preset == OskThemePreset::SteamDeckDefault;
        let (top_weight, bottom_weight) = if reference_grid { (4.5, 2.5) } else { (3.0, 2.0) };
        let top = gutters * (top_weight / 19.0);
        let bottom = gutters * (bottom_weight / 19.0);
        let row_gap = (gutters - top - bottom) / 4.0;
        let utility = 0.0;
        let emoji_shell = state.steam_extra_page == SteamExtraPage::Emoji
            && (state.preview_only || state.theme_preset == OskThemePreset::SteamDeckDefault)
            && !composing;
        let total = if emoji_shell {
            (EMOJI_PANEL_HEIGHT_CSS * k)
                .max(2.0 * EMOJI_CATEGORY_BAR_HEIGHT_CSS * k + 3.0 * key + 4.0 * k)
        } else {
            5.0 * key + gutters + candidate_hit

        };
        Self { total, key, utility, row_gap, top, bottom, candidate_ink, candidate_hit, scale: k }
    }

    fn panel(self, screen: Rect, top: bool) -> Rect {
        let width = screen.width().min(OSK_PANEL_WIDTH_CSS * self.scale);
        Rect::from_min_size(
            pos2(screen.center().x - width * 0.5, if top { screen.top() } else { screen.bottom() - self.total }),
            vec2(width, self.total),
        )
    }

    /// At large UI zoom use the actual floating keyboard width and height
    /// when choosing which side obscures the least of the owner's input.
    fn dock_top(self, screen: Rect, state: &OskState) -> bool {
        let preferred = dock_at_top(state, screen);
        let field = state.avoid_rect.or_else(|| {
            (state.position_mode() == OskPositionMode::AutoAvoidFocus).then_some(state.field_rect).flatten()
        });
        self.dock_top_avoiding(screen, preferred, field)
    }

    /// Launcher Search owns its original current header field. Ignore any
    /// retired external draft avoid rect rather than letting it change dock.
    fn search_dock_top(self, screen: Rect, state: &OskState, anchor: Rect) -> bool {
        match state.position_mode() {
            OskPositionMode::DockTop => true,
            OskPositionMode::DockBottom => false,
            OskPositionMode::AutoAvoidFocus => self.dock_top_avoiding(screen,
                anchor.center().y >= screen.center().y, Some(anchor)),
        }
    }

    fn dock_top_avoiding(self, screen: Rect, preferred: bool, field: Option<Rect>) -> bool {
        let Some(field) = field.filter(|r| r.is_finite() && r.is_positive()) else { return preferred };
        let overlap = |top| {
            let both = self.panel(screen, top).intersect(field).intersect(screen);
            if both.is_positive() { both.area() } else { 0.0 }
        };
        match overlap(true).total_cmp(&overlap(false)) {
            std::cmp::Ordering::Less => true,
            std::cmp::Ordering::Greater => false,
            std::cmp::Ordering::Equal => preferred,
        }
    }

    fn candidate_face(self, hit: Rect) -> Rect {
        // The candidate uses the hit cell's entire width. Rebuilding both x
        // edges from its rounded f32 midpoint can put one edge outside it.
        let y = hit.center().y;
        let half_height = self.candidate_ink * 0.5;
        Rect::from_min_max(
            pos2(hit.left(), y - half_height),
            pos2(hit.right(), y + half_height),
        )
    }
}

// The proportions refer to the entire key row (not the remaining flex space).
// Preserve the existing semantic caps and all of their IDs. A narrow physical
// half key still owns its full target; if a viewport cannot fit n targets,
// divide its actual width instead of extending into an adjacent hit cell.
fn steam_osk_cells(left: f32, y: f32, width: f32, height: f32, gap: f32,
                   weights: &[f32], fixed: &[(usize, f32)]) -> Vec<Rect> {
    let n = weights.len();
    if n == 0 { return vec![]; }
    let gap = gap.min((width / (2 * n) as f32).max(0.0));
    let avail = (width - gap * (n - 1) as f32).max(0.0);
    let floor = paint::MIN_HIT_TARGET_PX.min(avail / n as f32);
    let spare = (avail - floor * n as f32).max(0.0);
    let mut extra = vec![0.0; n];
    let mut locked = vec![false; n];
    for &(i, fraction) in fixed {
        locked[i] = true;
        extra[i] = (fraction * width - floor).max(0.0);
    }
    let requested: f32 = extra.iter().sum();
    let fixed_ratio = if requested > spare { spare / requested } else { 1.0 };
    let mut rest = avail - extra.iter().map(|v| v * fixed_ratio).sum::<f32>()
        - locked.iter().filter(|&&v| v).count() as f32 * floor;
    let mut flex: Vec<usize> = (0..n).filter(|&i| !locked[i]).collect();
    let mut widths = vec![floor; n];
    for (i, w) in widths.iter_mut().enumerate() {
        if locked[i] { *w += extra[i] * fixed_ratio; }
    }
    // Ordinary caps share the remainder by their original flex weights.
    while !flex.is_empty() {
        let sum: f32 = flex.iter().map(|&i| weights[i]).sum();
        if let Some(p) = flex.iter().position(|&i| rest * weights[i] / sum < floor) {
            flex.swap_remove(p);
            rest -= floor;
        } else {
            for &i in &flex { widths[i] = rest * weights[i] / sum; }
            break;
        }
    }
    let mut x = left;
    widths.iter().enumerate().map(|(i, &w)| {
        let right = if i + 1 == n { left + width } else { x + w };
        let r = Rect::from_min_max(pos2(x, y), pos2(right.max(x), y + height));
        x = right + gap;
        r
    }).collect()
}

fn steam_bottom_fixed_columns(width: f32, gap: f32, multi_ime: bool) -> Vec<(usize, f32)> {
    let utility = steam_osk::wash::steam_osk_bottom_utility_fraction(width, gap);
    let (n, space_idx) = if multi_ime { (7, 2) } else { (6, 1) };
    (0..n).filter(|&i| i != space_idx).map(|i| (i, utility)).collect()
}

fn overlay_metrics(screen: Rect, s: f32, state: &OskState) -> (f32, f32, f32, f32, f32) {
    let scale_mul = state.prefs.scale_factor();
    let eff_s = s * scale_mul;
    let height = screen.height().max(0.0);
    let gap = (6.0 * eff_s).clamp(4.0 * scale_mul, 9.0 * scale_mul);
    let pad_y = (12.0 * eff_s).clamp(8.0 * scale_mul, 16.0 * scale_mul);
    let key_h = (height * 0.084 * scale_mul).clamp(
        (44.0 * eff_s).max(36.0 * scale_mul),
        (80.0 * eff_s).max(56.0 * scale_mul),
    );
    let extra_rows = usize::from(state.master_bar)
        + usize::from(state.pinyin_enabled && !state.emoji_mode);
    let master_h = if extra_rows > 0 {
        (key_h * 0.78).clamp(
            paint::MIN_HIT_TARGET_PX,
            (54.0 * scale_mul).max(paint::MIN_HIT_TARGET_PX),
        )
    } else {
        0.0
    };
    let total_h = pad_y * 2.0
        + 5.0 * key_h
        + 4.0 * gap
        + extra_rows as f32 * (master_h + gap * 1.2);
    let max_ratio = (0.55 * scale_mul.max(1.0)).min(0.68);
    let fit = (height * max_ratio / total_h).min(1.0);
    let out_gap = gap * fit;
    let out_pad_y = pad_y * fit;
    let mut out_master_h = master_h * fit;
    let mut out_key_h = key_h * fit;
    if extra_rows > 0 && height >= 480.0 && out_master_h < paint::MIN_HIT_TARGET_PX {
        out_master_h = paint::MIN_HIT_TARGET_PX;
        let budget = height * max_ratio;
        let fixed = out_pad_y * 2.0
            + 4.0 * out_gap
            + extra_rows as f32 * (out_master_h + out_gap * 1.2);
        let avail_for_keys = (budget - fixed).max(0.0);
        out_key_h = out_key_h
            .min(avail_for_keys / 5.0)
            .max(paint::MIN_HIT_TARGET_PX);
    }
    let out_total_h = out_pad_y * 2.0
        + 5.0 * out_key_h
        + 4.0 * out_gap
        + extra_rows as f32 * (out_master_h + out_gap * 1.2);
    (out_total_h, out_key_h, out_master_h, out_gap, out_pad_y)
}

pub(super) fn keyboard_neighbor(
    caps: &[(Id, Rect)], source: Option<Id>, dir: Dir, stepped: Option<Id>,
) -> Option<Id> {
    // Pinyin and the first key row can share a hit-band edge. Geometric
    // Focus then considers a key with a smaller x-gap a horizontal neighbor.
    // The candidate row owns Left/Right, including its painted page arrows.
    if matches!(dir, Dir::Left | Dir::Right)
        && let Some(source) = source
    {
        let candidate = |slot: usize| Id::unique(("bp-osk-pinyin", slot));
        let visible = |id| caps.iter().any(|&(cap, _)| cap == id);
        if let Some(slot) = (1..=7).find(|&slot| candidate(slot) == source)
            && visible(source)
        {
            let adjacent = if dir == Dir::Right {
                (slot + 1..=7).chain(1..slot).find(|&i| visible(candidate(i)))
            } else {
                (1..slot).rev().chain((slot + 1..=7).rev()).find(|&i| visible(candidate(i)))
            };
            // A one-item rail keeps its focus rather than leaking sideways.
            return Some(adjacent.map_or(source, candidate));
        }
    }
    if stepped.is_none() || matches!(dir, Dir::Left | Dir::Right) {
        wrap_focus_target(caps, source, dir).or(stepped)
    } else {
        stepped
    }
}

fn wrap_focus_target(caps: &[(Id, Rect)], current: Option<Id>, dir: Dir) -> Option<Id> {
    let cur_id = current?;
    let (_, from) = caps.iter().find(|(id, _)| *id == cur_id)?;
    let row_tol = (from.height() * 0.5).max(8.0);
    // Horizontal wrapping is only legal at the actual end of this row.
    // Interior keys still use Focus's normal directional navigation.
    if matches!(dir, Dir::Left | Dir::Right) && caps.iter().any(|(_, r)| {
        (r.center().y - from.center().y).abs() <= row_tol
            && match dir {
                Dir::Left => r.center().x < from.center().x,
                Dir::Right => r.center().x > from.center().x,
                _ => false,
            }
    }) {
        return None;
    }
    let target = match dir {
        Dir::Left => caps
            .iter()
            .filter(|(_, r)| (r.center().y - from.center().y).abs() <= row_tol)
            .max_by(|(_, a), (_, b)| a.center().x.total_cmp(&b.center().x))
            .map(|(id, _)| *id),
        Dir::Right => caps
            .iter()
            .filter(|(_, r)| (r.center().y - from.center().y).abs() <= row_tol)
            .min_by(|(_, a), (_, b)| a.center().x.total_cmp(&b.center().x))
            .map(|(id, _)| *id),
        Dir::Up => {
            let bottom_y = caps
                .iter()
                .map(|(_, r)| r.center().y)
                .fold(f32::NEG_INFINITY, f32::max);
            if (bottom_y - from.center().y).abs() <= row_tol {
                return None;
            }
            caps.iter()
                .filter(|(_, r)| (bottom_y - r.center().y).abs() <= row_tol)
                .min_by(|(_, a), (_, b)| {
                    (a.center().x - from.center().x)
                        .abs()
                        .total_cmp(&(b.center().x - from.center().x).abs())
                })
                .map(|(id, _)| *id)
        }
        Dir::Down => {
            let top_y = caps
                .iter()
                .map(|(_, r)| r.center().y)
                .fold(f32::INFINITY, f32::min);
            if (top_y - from.center().y).abs() <= row_tol {
                return None;
            }
            caps.iter()
                .filter(|(_, r)| (r.center().y - top_y).abs() <= row_tol)
                .min_by(|(_, a), (_, b)| {
                    (a.center().x - from.center().x)
                        .abs()
                        .total_cmp(&(b.center().x - from.center().x).abs())
                })
                .map(|(id, _)| *id)
        }
    };
    target.filter(|&id| id != cur_id)
}

/// Preserve an explicitly chosen scale whenever its *actual* panel fits.
/// A narrow/high-zoom viewport can otherwise clip the entire first candidate
/// row. Reserve one minimum-hit-height for the owner if possible, keeping
/// the real key height floor (never squash live keys to make the fit pass).
fn fit_steam_osk_height(screen: Rect, preferred: f32, state: &OskState) -> f32 {
    let preferred = if preferred.is_finite() && preferred > 0.0 {preferred} else {1.0};
    if !screen.is_finite() || !screen.is_positive() { return preferred; }
    let floor = preferred.min(0.5);
    let floor_h = SteamOskGeometry::measure(floor,state).total;
    let reserve = (screen.height()-floor_h).clamp(0.0,paint::MIN_HIT_TARGET_PX);
    let budget = screen.height()-reserve;
    if SteamOskGeometry::measure(preferred,state).total <= budget {return preferred;}
    // Below the physical floor the existing clip still disables incomplete
    // targets. Do not invent clickable rows or claim that they fit.
    if floor_h >= budget {return floor;}
    let mut lo=floor;
    let mut hi=preferred;
    for _ in 0..20 {
        let mid=(lo+hi)*0.5;
        if SteamOskGeometry::measure(mid,state).total <= budget {lo=mid;}
        else {hi=mid;}
    }
    lo
}

/// Resolve the single effective CSS scale shared by both `draw_overlay` and
/// `overlay_height_for_ctx` so in-game `draft_roi` / `draft_band` inset height
/// always matches the actual painted OSK panel with zero gap or overlap.
fn effective_steam_osk_scale(ctx: &egui::Context, screen: Rect, s: f32, state: &OskState) -> f32 {
    let preset = active_osk_theme(ctx, state);
    let live_high_contrast = ctx.data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    let scale_pct = if state.preview_only {
        // A preview is isolated: never size its local preset from another owner.
        state.prefs.scale_pct
    } else {
        ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))
            .map(|prefs| prefs.sanitized().scale_pct)).unwrap_or(state.prefs.scale_pct)
    };
    let preferred=if preset == OskThemePreset::SteamDeckDefault && !live_high_contrast && scale_pct == 100 {
        steam_osk_single_css_scale(screen, s, ctx.pixels_per_point())
    } else {
        s
    };
    fit_steam_osk_height(screen,preferred,state)
}

/// Current-frame launcher Search geometry, not the previous painted reserve.
/// The top bar is drawn before the keyboard. Reserve the real current dock's
/// resting shell (the moving shell is always a clipped subset) and carry the
/// exact dock decision to its painter so an adjusted field cannot flip Auto.
#[derive(Clone, Copy, Debug)]
struct SearchDockFrame {
    frame: u64,
    viewport: egui::ViewportId,
    screen: Rect,
    field: Option<Rect>,
    top: bool,
}

fn search_field_outside_shell(screen: Rect, field: Rect, shell: Rect, top: bool) -> Option<Rect> {
    let field = field.intersect(screen);
    let shell = shell.intersect(screen);
    if !screen.is_finite() || !field.is_finite() || !field.is_positive() || !shell.is_finite() {
        return None;
    }
    if !field.intersect(shell).is_positive() { return Some(field); }
    let clear = if top {
        Rect::from_min_max(pos2(screen.left(), shell.bottom()), screen.max)
    } else {
        Rect::from_min_max(screen.min, pos2(screen.right(), shell.top()))
    };
    if !clear.is_positive() { return None; }
    // Keep the same horizontal origin and width, moving the *one* input
    // into the free band. Clamp only its height when the viewport is tiny.
    let height = field.height().min(clear.height());
    let y = if top { clear.top() } else { clear.bottom() - height };
    let adjusted = Rect::from_min_size(pos2(field.left(), y), vec2(field.width(), height));
    (adjusted.is_positive() && clear.contains_rect(adjusted)
        && !adjusted.intersect(shell).is_positive()).then_some(adjusted)
}

impl OskState {
    pub(super) fn prepare_overlay_preferences(&mut self, ctx: &egui::Context) -> bool {
        self.sync_prefs(ctx);
        // Existing callers can still clear the public effective boolean.
        // Never preserve a latent lock across a different surface/theme.
        if self.shift_locked && (!self.shift || !self.steam_shift_cycle(ctx)) {
            self.clear_shift();
        }
        let steam_extra_pages = self.steam_extra_pages(ctx);
        if !steam_extra_pages && self.steam_extra_page != SteamExtraPage::Keyboard {
            self.extra_spelling = None;
            self.set_steam_extra_page(SteamExtraPage::Keyboard);
            self.focus.current = None;
        }
        steam_extra_pages
    }

    fn measure_search_dock(&self,ctx:&egui::Context,screen:Rect,host_scale:f32,anchor:Rect)
        ->(Rect,Option<Rect>,bool)
    {
        let metrics=SteamOskGeometry::measure(effective_steam_osk_scale(ctx,screen,host_scale,self),self);
        let top=metrics.search_dock_top(screen,self,anchor);
        let shell=metrics.panel(screen,top);
        (shell,search_field_outside_shell(screen,anchor,shell,top),top)
    }

    /// Search body draws before the expanded header and OSK. Its reserved
    /// header band has the same vertical extent as the actual search cell
    /// (the right indicator cluster only changes that cell's width).
    /// Reuse the real dock and relocated field geometry. Reserve a complete
    /// horizontal result band, not a fake hit under either panel or field.
    /// This is only layout: the actual header still owns its field and the
    /// subsequent current-frame dock receipt; no input authority is issued.
    pub(super) fn search_results_band(&mut self,ctx:&egui::Context,screen:Rect,host_scale:f32,
        header_band:Rect)->Option<Rect>
    {
        if !is_steam_skin(ctx)||!screen.is_finite()||!screen.is_positive()
            ||!header_band.is_finite()||!header_band.is_positive()||self.cancel_owner
        {return None;}
        // Same existing idempotent overlay preparation as the real header.
        // Never use an earlier field_rect/foreign avoid_rect to pick the dock.
        self.prepare_overlay_preferences(ctx);
        let (shell,field,top)=self.measure_search_dock(ctx,screen,host_scale,header_band);
        let shell=shell.intersect(screen);
        if !shell.is_finite()||!shell.is_positive(){return None;}
        let mut band=screen;
        if top {
            band.min.y=shell.bottom().max(field.map_or(shell.bottom(),|r|r.bottom()));
        }else{
            band.max.y=shell.top();
            if let Some(field)=field.filter(|r|*r!=header_band.intersect(screen)){
                band.max.y=band.bottom().min(field.top());
            }
        }
        Some(band.intersect(screen))
    }

    pub(super) fn prepare_search_field(&mut self, ctx: &egui::Context, screen: Rect,
        host_scale: f32, anchor: Rect) -> Option<Rect> {
        self.search_dock_frame = None;
        if !is_steam_skin(ctx) || !screen.is_finite() || !screen.is_positive()
            || !anchor.is_finite() || !anchor.is_positive() || self.cancel_owner
        { return None; }
        self.prepare_overlay_preferences(ctx);
        // Auto chooses against the unshifted current Search field. The
        // adjusted field is then the one real owner's rect; do not feed it
        // back into the dock choice during this same frame.
        self.field_rect = Some(anchor);
        let (_,field,top)=self.measure_search_dock(ctx,screen,host_scale,anchor);
        self.field_rect = field;
        self.search_dock_frame = Some(SearchDockFrame {
            frame: ctx.cumulative_frame_nr(), viewport: ctx.viewport_id(), screen, field, top,
        });
        field
    }

    /// Only the renderer's already-visible text clip can accept this release.
    /// No focus/button registration and no keyboard reopen, submit or draft change.
    pub(super) fn launcher_caret_release(
        &mut self,
        ui: &Ui,
        expected: LauncherCaretScope,
        text: &str,
        clip: Rect,
        paint_scale: f32,
        now: f64,
    ) -> Option<Pos2> {
        let ctx = ui.ctx();
        let key = launcher_caret_key(ctx);
        let permit = ctx.data(|data| {
            data.get_temp::<(u64, Option<LauncherCaretScope>, Rect, f32)>(key)
        });
        let witness = permit.and_then(|(pass, scope, screen, host_scale)| {
            let opened_at = self.opened_at?;
            let clip = clip.intersect(ui.clip_rect()).intersect(screen);
            if pass != ctx.cumulative_pass_nr() || scope != Some(expected)
                || self.active_target != Some(expected.field.target())
                || !ui.is_visible() || !super::handoff::focused(ctx) || ctx.will_discard()
                || !is_steam_skin(ctx) || self.cancel_owner || self.local_draft || self.game_layer_back
                || self.extended_popup.is_some() || self.emoji_tint_popup.is_some() || self.extended_release_fence
                || self.ignore_pointer_release || self.physical_draft_frame(ctx)
                || self.preedit_edit_frame == Some(ctx.cumulative_frame_nr())
                || !clip.is_finite() || !clip.is_positive()
                || !screen.is_finite() || !screen.is_positive() || !host_scale.is_finite()
                || host_scale <= 0.0 || !paint_scale.is_finite() || paint_scale <= 0.0
                || !opened_at.is_finite() || !now.is_finite() || now < opened_at
                || (!is_reduced_motion(ctx, self) && now - opened_at < 0.16)
            {
                return None;
            }
            let pixels_per_point = ctx.pixels_per_point();
            if !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
                return None;
            }
            let metrics = SteamOskGeometry::measure(
                effective_steam_osk_scale(ctx, screen, host_scale, self), self,
            );
            let top = match expected.field {
                LauncherCaretField::Search => {
                    let frame = self.search_dock_frame.as_ref()?;
                    if frame.frame != ctx.cumulative_frame_nr() || frame.viewport != ctx.viewport_id()
                        || frame.screen != screen || frame.field != self.field_rect
                        || !frame.field.is_some_and(|field| field.contains_rect(clip))
                    {
                        return None;
                    }
                    frame.top
                }
                LauncherCaretField::Library => metrics.dock_top(screen, self),
            };
            let dock = metrics.panel(screen, top);
            if !dock.is_finite() || !dock.is_positive() || clip.intersect(dock).is_positive() {
                return None;
            }
            Some(LauncherCaretWitness {
                scope: expected,
                opened_at: opened_at.to_bits(),
                clip,
                dock,
                draft: Id::new((text, self.caret, self.selected_all)),
                paint_scale,
                pixels_per_point,
            })
        });
        let Some(witness) = witness else {
            self.launcher_caret = LauncherCaretTap::default();
            return None;
        };
        let frame = ctx.cumulative_frame_nr();
        ctx.input(|input| self.launcher_caret.release(frame, witness, &input.events))
    }

    pub(super) fn apply_launcher_caret(&mut self, ctx: &egui::Context, caret: usize) {
        // An existing preedit and its candidate page still belong to this
        // editor. Moving the insertion point does not clear or confirm them.
        if self.caret != caret || self.selected_all {
            self.caret = caret;
            self.selected_all = false;
            ctx.request_repaint();
        }
    }

    fn take_current_search_dock(&mut self, ctx: &egui::Context, screen: Rect) -> Option<bool> {
        self.search_dock_frame.take().filter(|plan| !self.cancel_owner
            && plan.frame == ctx.cumulative_frame_nr() && plan.viewport == ctx.viewport_id()
            && plan.screen == screen && plan.field == self.field_rect).map(|plan| plan.top)
    }
}

/// Register only a region actually drawn by the active keyboard owner.
pub(crate) fn reserve_keyboard_rect(ctx: &egui::Context, rect: Rect) {
    crate::shell::reserve_keyboard_rect(ctx, rect);
}

/// A clipped keyboard region actually drawn in this viewport and pass.
pub(crate) fn painted_keyboard_rect(ctx: &egui::Context) -> Option<Rect> {
    crate::shell::painted_keyboard_rect(ctx)
}

pub(super) fn overlay_dock_at_top_for_ctx(
    ctx: &egui::Context, screen: Rect, s: f32, state: &OskState,
) -> bool {
    if is_steam_skin(ctx) {
        SteamOskGeometry::measure(effective_steam_osk_scale(ctx, screen, s, state), state).dock_top(screen, state)
    } else {
        dock_at_top(state, screen)
    }
}

/// Explicit first-frame measurement for hosts (e.g. standalone game OSK)
/// outside the Big Picture frame guard, including before any OSK has painted.
pub(super) fn overlay_height_for_ctx(ctx: &egui::Context, screen: Rect, s: f32, state: &OskState) -> f32 {
    if is_steam_skin(ctx) {
        let effective_s = effective_steam_osk_scale(ctx, screen, s, state);
        SteamOskGeometry::measure(effective_s, state).total
    } else {
        overlay_metrics(screen, s, state).0
    }
}

/// The destination field follows the same measured dock as the keyboard.
pub(super) fn activity_editor_band(screen: Rect, keyboard_height: f32, dock_top: bool) -> Rect {
    let h = keyboard_height.clamp(0.0, screen.height().max(0.0));
    if dock_top {
        Rect::from_min_max(pos2(screen.left(), screen.top()+h), screen.max)
    } else {
        Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom()-h))
    }
}

/// Compatibility entry point for existing Big Picture frame callers.
pub fn overlay_height(screen: Rect, s: f32, state: &OskState) -> f32 {
    if super::FRAME_STEAM_SKIN.with(std::cell::Cell::get) {
        let effective_s = if state.theme_preset == OskThemePreset::SteamDeckDefault
            && state.prefs.scale_pct == 100
        {
            steam_osk_single_css_scale(screen, s, 1.0)
        } else {
            s
        };
        SteamOskGeometry::measure(fit_steam_osk_height(screen,effective_s,state), state).total
    } else {
        overlay_metrics(screen, s, state).0
    }
}

fn first_char(s: &str) -> char {
    s.chars().next().unwrap_or(' ')
}

fn key_legends<'a>(base: &'a str, shifted: &'a str, shift: bool, caps: bool) -> (&'a str, &'a str) {
    if shift ^ (caps && first_char(base).is_alphabetic()) {
        (shifted, base)
    } else {
        (base, shifted)
    }
}

fn submit_key_id() -> Id {
    Id::unique(("bp-osk-k", 2usize, 12usize))
}

fn alias_room_for_insert(state: &OskState, text: &str, max: usize) -> usize {
    let used = if state.selected_all { 0 } else {
        text.chars().count() - state.chat_selection_range(text).map_or(0, |span| span.len())
    };
    max.saturating_sub(used)
}

fn alias_can_emit_chunk(state: &OskState, out: &[OverlayAction], text: &str) -> bool {
    state.alias_overlay_edit.as_ref().is_none_or(|edit| {
        // Only preceding literal edits have an unambiguous capacity effect
        // before application. A simultaneous caret/delete/shortcut must not
        // be guessed at to authorize an oversized candidate.
        out.iter().all(|action| matches!(action, OverlayAction::Char(_)))
            && text.chars().count() <= edit.room.saturating_sub(out.len())
    })
}

fn emit_overlay_chunk(
    state: &mut OskState, out: &mut Vec<OverlayAction>, text: &str,
    before_candidate: Option<super::pinyin::Spelling>,
) {
    let start = out.len();
    out.extend(text.chars().map(OverlayAction::Char));
    if start < out.len() && let Some(edit) = state.alias_overlay_edit.as_mut() {
        edit.chunks.push(BoundedOverlayChunk { span: start..out.len(), before_candidate });
    }
}

fn commit_candidate(state: &mut OskState, index: usize, out: &mut Vec<OverlayAction>) {
    if state.alias_overlay_edit.is_some() {
        let word = state.pinyin.candidates().get(index).copied()
            .or_else(|| (index == 0).then(|| state.pinyin.preedit()));
        if word.is_some_and(|word| !alias_can_emit_chunk(state, out, word)) {
            if let Some(edit) = state.alias_overlay_edit.as_mut() {
                // A competing caret/shortcut makes the budget unknown,
                // which is not by itself an over-limit result.
                edit.rejected_word |= out.iter().all(|action| matches!(action, OverlayAction::Char(_)));
            }
            return;
        }
    }
    let before_candidate = state.alias_overlay_edit.as_ref()
        .and_then(|_| state.pinyin.spelling());
    // Direct pointer candidate selection bypasses compose, including when
    // it commits only a prefix and leaves a different spelling suffix.
    state.physical_backspace = None;
    state.physical_delete = None;
    if let Some(word) = state.pinyin.commit(index) {
        // The same slot may now show a different word for the remaining syllables.
        state.discard_presses();
        // A direct candidate tap bypasses compose's shortcut handling.
        state.ctrl = false;
        state.alt = false;
        if !state.composing() {
            state.retire_word_focus();
        }
        emit_overlay_chunk(state, out, word, before_candidate);
    } else if index == 0 {
        // An unmatched sequence can still be entered literally.
        state.discard_presses();
        state.ctrl = false;
        state.alt = false;
        if state.alias_overlay_edit.is_some() {
            let raw = state.pinyin.preedit().to_owned();
            emit_overlay_chunk(state, out, &raw, before_candidate);
        } else {
            out.extend(state.pinyin.preedit().chars().map(OverlayAction::Char));
        }
        state.pinyin.clear();
        state.retire_word_focus();
    }
}

/// Ignore auto-repeat/releases from a previous owner. Only a fresh physical
/// Escape is allowed to dismiss a game/Web text request.
pub(super) fn draft_escape_edge(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. })
}

// A literal Paste cap and the already-supported Ctrl+V key are requests,
// not successful edits, including while the candidate rail is active.
fn soft_paste_request(state:&OskState, action:OverlayAction)->bool {
    action==OverlayAction::Paste || (state.ctrl && matches!(action,
        OverlayAction::Char('v'|'V'|'м'|'М')))
}

fn emit_emoji_choice(state:&mut OskState,id:Id,item:EmojiItem,now:f64,actions:&mut Vec<OverlayAction>) {
    state.cancel_active_preedit();
    state.key_pop=Some((id,now));
    // Same established scalar protocol; only full accepted owner insertion
    // acknowledges the cluster for recent history.
    state.pending_emoji_edit=Some(PendingEmojiEdit{item,offset:0});
    actions.extend(item.0.chars().map(OverlayAction::Char));
}

// Preview and live text share the character classification, not the owner or
// OverlayAction output. Missing visible slots must remain literal digits.
fn pinyin_spelling_char(ch: char, pending: bool) -> bool {
    ch.is_ascii_lowercase() || ch == 'ü' || (pending && ch == '\'')
}

fn pinyin_number_slot(ch: char, visible: usize) -> Option<usize> {
    if !('1'..='5').contains(&ch) { return None; }
    let index = (ch as u8 - b'1') as usize;
    (index < visible).then_some(index)
}

/// Only committed text goes to the edit field, search service or chat.
fn compose(state: &mut OskState, action: OverlayAction, out: &mut Vec<OverlayAction>) {
    use OverlayAction::*;
    // A soft-key or pad action is a different edit stream. It may reopen or
    // replace the spelling without granting the old physical repeat a lease.
    state.physical_backspace = None;
    state.physical_delete = None;
    if state.cancel_owner && matches!(action, Escape | Hide) {
        state.reset_focus();
        state.cancel_confirm();
        out.clear();
        out.push(action);
        return;
    }
    if soft_paste_request(state,action) {
        // The provider can be absent, return nothing or deliver a literal
        // that fails the owner's current character/selection limit. Keep
        // the word, page and selection until the accepted physical payload.
        out.push(action);
        return;
    }
    // Extra-page caps are literal. A Done/RT while a word is parked must
    // return to its candidate rail, never submit the incomplete draft.
    if state.steam_extra_page != SteamExtraPage::Keyboard {
        match action {
            Submit if state.extra_spelling.is_some() => state.set_steam_extra_page(SteamExtraPage::Keyboard),
            Escape | Hide => { state.cancel_preedit(); out.push(action); }
            _ => out.push(action),
        }
        return;
    }
    // Non-default/legacy emoji mode never enters Pinyin composition or keeps
    // active preedit alongside the 4x8 emoji grid.
    if state.emoji_mode {
        match action {
            Escape | Hide => state.cancel_preedit(),
            _ => state.cancel_active_preedit(),
        }
        out.push(action);
        return;
    }
    // Finish or edit a pending composition before interpreting shortcuts.
    // In particular, RT must not submit the existing draft on Ctrl/Alt.
    if state.pinyin_enabled && !state.pinyin.is_empty() && matches!(
        action, Backspace | ForwardDelete | CaretLeft | CaretRight | PageUp | PageDown |
            Char(' ' | '1'..='5') | Submit | Escape | Hide
    ) {
        state.ctrl = false;
        state.alt = false;
    }
    if !state.pinyin_enabled || state.ctrl || state.alt {
        state.pinyin.clear();
        out.push(action);
        return;
    }
    let pending = !state.pinyin.is_empty();
    match action {
        Char(c) if pinyin_spelling_char(c, pending) => {
            let before = state.pinyin.revision();
            state.pinyin.push(c);
            // A composed letter can change preedit without emitting an
            // OverlayAction to the owner. Consume a real one-shot here too.
            if state.pinyin.revision() != before { state.consume_shift(); }
        }
        Backspace if pending => state.erase_preedit(),
        CaretLeft | PageUp if pending => {
            if state.pinyin.prev_page() {
                state.discard_presses();
            }
        }
        CaretRight | PageDown if pending => {
            if state.pinyin.next_page() {
                state.discard_presses();
            }
        }
        Char(' ') | Submit if pending => commit_candidate(state, 0, out),
        // A number selects only a visible candidate. Missing slots are
        // literal digits, just like 0 and 6..9 below.
        Char(c) if pending && pinyin_number_slot(c, state.pinyin.candidates().len()).is_some() => {
            commit_candidate(state, (c as u8 - b'1') as usize, out);
        }
        Escape | Hide | ForwardDelete if pending => state.cancel_preedit(),
        Char(c) if pending => {
            while !state.pinyin.is_empty() {
                let prior = state.alias_overlay_edit.as_ref().map(|_| state.pinyin.revision());
                commit_candidate(state, 0, out);
                if prior == Some(state.pinyin.revision()) {
                    return; // A rejected word must not turn the suffix into literal text.
                }
            }
            out.push(Char(c));
        }
        _ => {
            state.pinyin.clear();
            out.push(action);
        }
    }
}

/// The existing Steam input gate and private/legacy slide share this clock.
/// The launcher-only paint clock is separate: it must not change when key
/// actions and held presses arm or escape the owning editor.
fn overlay_slide_progress(state: &mut OskState, ctx: &egui::Context, now: f64) -> f32 {
    let opened_at = *state.opened_at.get_or_insert(now);
    if is_reduced_motion(ctx, state) {
        1.0
    } else {
        super::focus::ease(((now - opened_at) / 0.16).clamp(0.0, 1.0) as f32)
    }
}

// A visual settle is not authorization to accept a press. Call only after
// computing the original input gate for this frame; do not modify input,
// holds, events, focus or the opening timestamp here.
fn launcher_dock_interacting(
    state: &OskState, ctx: &egui::Context, input: &OskInput, hit_region: Rect,
) -> bool {
    input.dir.is_some() || input.confirm || input.back || input.toggle
        || input.x || input.y || input.lt || input.rt || input.lb || input.rb || input.l3
        || state.confirm_down || state.confirm_hold.is_some() || state.pointer_hold.is_some()
        || !state.pad_clicks.is_empty() || state.pad_holds.iter().any(Option::is_some)
        || state.touchpads.iter().copied().any(trigger_click::valid_contact)
        || state.preedit_edit_frame == Some(ctx.cumulative_frame_nr())
        || ctx.input(|i| {
            // The launcher may consume physical editing events before painting
            // its OSK. Raw events are a visual witness only, never replayed.
            i.events.iter().chain(&i.raw.events).any(|event| match event {
                egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Paste(_)
                | egui::Event::Copy | egui::Event::Cut => true,
                egui::Event::PointerMoved(pos) | egui::Event::PointerButton { pos, .. }
                | egui::Event::Touch { pos, .. } => hit_region.contains(*pos),
                _ => false,
            }) || (i.pointer.primary_down()
                && i.pointer.interact_pos().is_some_and(|pos| hit_region.contains(pos)))
        })
}

/// Retire both input streams after an external editor closes. The currently
/// captured touch and its queued release must not click the underlying page.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn drain_closed_draft_edges(ctx: &egui::Context) {
    ctx.input_mut(|input| input.events.retain(|event| !matches!(event,
        egui::Event::Key { .. } | egui::Event::Ime(_) | egui::Event::Text(_)
        | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut
        | egui::Event::PointerButton { .. } | egui::Event::Touch { .. }
    )));
}

/// Draw the SteamOS-style translucent bottom overlay keyboard and return any emitted [`OverlayAction`].
#[allow(clippy::too_many_arguments)]
pub fn draw_overlay(
    state: &mut OskState,
    ui: &Ui,
    t: &Theme,
    s: f32,
    screen: Rect,
    now: f64,
    go_label: &str,
    input: OskInput,
) -> Vec<OverlayAction> {
    draw_overlay_for_chat(state, ui, t, s, screen, now, go_label, input, None).0
}

/// Prepared actions belong to this draw only; their owner must still verify
/// visibility and focus before applying them, just as for an ordinary overlay.
pub(super) struct BoundedOverlayActions {
    actions: Vec<OverlayAction>,
    edit: AliasOverlayEdit,
    max: usize,
}

#[derive(Default)]
pub(super) struct BoundedOverlayOutcome {
    pub hide: bool,
    pub submitted: bool,
    pub rejected_word: bool,
}

impl BoundedOverlayActions {
    pub(super) fn contains(&self, action: OverlayAction) -> bool {
        self.actions.contains(&action)
    }

    pub(super) fn single_action(&self) -> bool {
        self.actions.len() == 1
    }

    pub(super) fn apply(
        self, state: &mut OskState, text: &mut String, stop_on_submit: bool,
    ) -> BoundedOverlayOutcome {
        apply_bounded_overlay_edits(state, text, self.max, &self.actions, self.edit, stop_on_submit)
    }
}

/// Draw with the live draft's replacement budget, so an over-limit candidate
/// does not consume its preedit or page. This does not publish any text.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_bounded_overlay(
    state: &mut OskState, text: &str, max: usize,
    ui: &Ui, t: &Theme, s: f32, screen: Rect, now: f64, go_label: &str, input: OskInput,
) -> BoundedOverlayActions {
    state.alias_overlay_edit = Some(AliasOverlayEdit::new(alias_room_for_insert(state, text, max)));
    let actions = draw_overlay(state, ui, t, s, screen, now, go_label, input);
    let edit = state.alias_overlay_edit.take().unwrap_or_else(|| AliasOverlayEdit::new(0));
    BoundedOverlayActions { actions, edit, max }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn edit_alias_overlay(
    state: &mut OskState, text: &mut String, max: usize,
    ui: &Ui, t: &Theme, s: f32, screen: Rect, now: f64, go_label: &str, input: OskInput,
) -> bool {
    let batch = draw_bounded_overlay(state, text, max, ui, t, s, screen, now, go_label, input);
    let result = batch.apply(state, text, true);
    result.hide || result.submitted
}

fn apply_bounded_overlay_edits(
    state: &mut OskState, text: &mut String, max: usize,
    actions: &[OverlayAction], edit: AliasOverlayEdit, stop_on_submit: bool,
) -> BoundedOverlayOutcome {
    let mut result = BoundedOverlayOutcome { rejected_word: edit.rejected_word, ..Default::default() };
    let mut chunks = edit.chunks.into_iter().peekable();
    let mut index = 0;
    while let Some(&action) = actions.get(index) {
        if chunks.peek().is_some_and(|chunk| chunk.span.start == index) {
            let BoundedOverlayChunk { span, before_candidate } = chunks.next().expect("current candidate span");
            let Some(actions) = actions.get(span.clone()) else { break; };
            let literal: String = actions.iter().filter_map(|action| match action {
                OverlayAction::Char(ch) => Some(*ch),
                _ => None,
            }).collect();
            if literal.chars().count() == span.len() && span.len() <= alias_room_for_insert(state, text, max) {
                insert_text_at_caret(state, text, &literal, Some(max), false);
                state.consume_shift();
                state.alt = false;
            } else if let Some(spelling) = before_candidate {
                // The activity painter can retire its selection between
                // drawing and applying. Recheck against the actual draft;
                // never insert a prefix or turn the failed pick into Submit.
                state.retry_rejected_word(Some(spelling), actions);
                result.rejected_word = true;
                break;
            }
            index = span.end;
        } else {
            let outcome = apply_overlay_action(state, text, action, Some(max), false);
            if outcome.hide { result.hide = true; break; }
            result.submitted |= outcome.submitted;
            if outcome.submitted && stop_on_submit { break; }
            index += 1;
        }
    }
    result
}

/// The explicit chat caller is the only source of account assets. The result
/// is separate from generic OSK actions (including Submit and game injection).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_overlay_for_chat<'a>(
    state: &mut OskState,
    ui: &Ui,
    t: &Theme,
    s: f32,
    screen: Rect,
    now: f64,
    go_label: &str,
    input: OskInput,
    assets: Option<ChatOskAssets<'a>>,
) -> (Vec<OverlayAction>, Option<&'a str>) {
    let assets = assets.filter(|_| !state.cancel_owner && !state.game_layer_back);
    let snapshot = assets
        .filter(|_| state.steam_extra_page == SteamExtraPage::Emoji
            && ChatAssetKind::category(state.steam_emoji_category).is_some())
        .map(|a| a.scope.with(a.inventory));
    state.sync_owned_asset_view(snapshot);
    let mut picked = None;
    let mut scratch = std::mem::take(&mut state.pass_scratch);
    let actions = draw_overlay_pass(state, ui, t, s, screen, now, go_label, input, assets, &mut picked, &mut scratch);
    // Every exit (including an unarmed pass, popup or page change) returns
    // empty buffers. Only last_caps owns prior layout for focus/navigation.
    scratch.caps.clear();
    scratch.navigation_caps.clear();
    state.pass_scratch = scratch;
    let emoticon = picked.and_then(|index| {
        let (names, _) = assets?.inventory?;
        names.get(index).map(String::as_str).filter(|name| valid_chat_asset_name(name))
    });
    (actions, emoticon)
}

#[allow(clippy::too_many_arguments)]
fn draw_overlay_pass(
    state: &mut OskState,
    ui: &Ui,
    t: &Theme,
    s: f32,
    screen: Rect,
    now: f64,
    go_label: &str,
    mut input: OskInput,
    assets: Option<ChatOskAssets<'_>>,
    picked: &mut Option<usize>,
    scratch: &mut OskPassScratch,
) -> Vec<OverlayAction> {
    let _own_cues = super::nav_sound::mute_generic_focus_cues(ui.ctx());
    // Never acknowledge unconsumed input in a later render/owner.
    state.pending_emoji_edit = None;
    let globe_frame = (ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr());
    if state.globe_switch.as_ref().is_some_and(|r|
        (r.pass.0, r.pass.1) != globe_frame || state.active_target != Some(r.target)) {
        state.globe_switch = None;
    }
    if !state.accepts_input(ui.ctx()) {
        state.globe_switch = None;
        return Vec::new();
    }
    let physical_draft = state.physical_draft_frame(ui.ctx());
    let activity_ime_frame = state.activity_ime_frame == Some((ui.ctx().viewport_id(),ui.ctx().cumulative_frame_nr()));
    if (state.activity_ime_composing || activity_ime_frame) && (input.back || input.toggle) {
        // Only the system composition layer closes on this physical edge.
        state.retire_activity_ime();
        state.discard_presses(); state.cancel_confirm();
        input=OskInput::default();
    }
    // Save the original competing input batch before popup/trigger routing
    // consumes it. A native slide never shares an edit with A/RT/other keys.
    let native_extended_competing = input.confirm || input.dir.is_some() || input.lt || input.rt
        || input.l3 || input.x || input.y || input.lb || input.rb || input.back || input.toggle;
    if physical_draft {
        input = OskInput { back: input.back, toggle: input.toggle, ..Default::default() };
    }
    // Launcher editors already process keyboard events. External drafts do not:
    // Enter takes the same one-shot path as RT (word first, then submit), and
    // a real Escape beats every edit. Never replay Enter auto-repeat as Send.
    if state.cancel_owner {
        let (escape, enter) = ui.ctx().input_mut(|i| {
            let escape = i.events.iter().any(draft_escape_edge);
            let enter = i.events.iter().any(|e| matches!(e, egui::Event::Key {
                key: egui::Key::Enter, pressed: true, repeat: false, modifiers, ..
            } if modifiers.is_none()));
            i.events.retain(|e| if escape {
                !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Paste(_))
            } else {
                !matches!(e, egui::Event::Key { key: egui::Key::Escape | egui::Key::Enter, .. })
            });
            (escape, enter)
        });
        if escape {
            state.reset_focus();
            state.cancel_confirm();
            return vec![OverlayAction::Hide];
        }
        input.rt |= enter && !physical_draft;
    }
    let steam_extra_pages = state.prepare_overlay_preferences(ui.ctx());
    let steam_skin = is_steam_skin(ui.ctx());
    if steam_skin && (!screen.min.x.is_finite() || !screen.min.y.is_finite()
        || !screen.max.x.is_finite() || !screen.max.y.is_finite()
        || !screen.is_positive())
    {
        state.discard_presses();
        state.cancel_confirm();
        return Vec::new();
    }
    let steam_progress = steam_skin.then(|| overlay_slide_progress(state, ui.ctx(), now));
    let effective_s = if steam_skin {
        effective_steam_osk_scale(ui.ctx(), screen, s, state)
    } else {
        s
    };
    let steam_metrics = steam_skin.then(|| SteamOskGeometry::measure(effective_s, state));
    let planned_search_dock = state.take_current_search_dock(ui.ctx(), screen);
    let dock_top_before_input = steam_metrics.map(|g| planned_search_dock.unwrap_or_else(|| g.dock_top(screen, state)));
    let surface_clip = screen.intersect(ui.clip_rect());
    let reduced_motion = is_reduced_motion(ui.ctx(), state);
    if reduced_motion || !steam_skin || state.cancel_owner || !ui.is_enabled() || !ui.is_visible()
        || state.extended_popup.is_some()
        || state.launcher_key_shine.is_some_and(|(_, at)| steam_osk::osk_motion_tick(now - at).is_none())
    {
        state.launcher_key_shine = None;
    }
    let elapsed = state.opened_at.map_or(0.0, |opened_at| now - opened_at);
    // Private game/Web draft surfaces keep their exact existing geometry and
    // animation. Their input/cancellation policy must not inherit MT-28/29.
    let mut steam_appearance = (steam_skin && !state.cancel_owner)
        .then(|| steam_osk::dock_appearance(elapsed, reduced_motion || state.launcher_motion_settled));
    let steam_resting = steam_metrics.map(|g| g.panel(screen, dock_top_before_input == Some(true)));
    let mut steam_panel = steam_metrics.zip(steam_resting).map(|(g, resting)| {
        let offset = if let Some((slide, _)) = steam_appearance {
            // Keep the calibrated final key grid. Translating behind the
            // viewport edge reveals 40 CSS px first, then the full dock.
            (resting.height() - 40.0 * g.scale).max(0.0) * (1.0 - slide)
        } else {
            resting.height() * (1.0 - steam_progress.unwrap_or(1.0))
        };
        resting.translate(vec2(0.0, if dock_top_before_input == Some(true) {
            -offset
        } else {
            offset
        }))
    });
    let owner_visible = ui.is_enabled() && ui.is_visible() && surface_clip.is_positive();
    // Draw/position the new owner's shell as usual. This one frame, including
    // any egui re-pass, is paint-only: the old sublayer's B, A, RT, or touch
    // release must not dismiss, edit, or submit the new field.
    let overlay_frame = (ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr());
    let replayed_back = state.layer_transition_on == Some(overlay_frame);
    let draining_layer = state.draining_steam_layer(ui.ctx(), owner_visible) || replayed_back;
    let paint_armed = owner_visible && steam_progress.is_none_or(|progress| {
        progress >= 1.0 && steam_panel.is_some_and(|panel| panel.intersect(surface_clip).is_positive())
    });
    let armed = paint_armed && !draining_layer;
    // Consume any lingering physical arrow key events while the OSK is open
    // so they navigate the OSK and never leak to background widgets.
    ui.ctx().input_mut(|i| {
        i.events.retain(|event| match event {
            egui::Event::Key { key, pressed: true, modifiers, .. } => {
                let arrow = match key {
                    egui::Key::ArrowUp => Some(Dir::Up),
                    egui::Key::ArrowDown => Some(Dir::Down),
                    egui::Key::ArrowLeft => Some(Dir::Left),
                    egui::Key::ArrowRight => Some(Dir::Right),
                    _ => None,
                };
                if let Some(dir) = arrow {
                    if modifiers.is_none() && input.dir.is_none() {
                        input.dir = Some(dir);
                    }
                    false
                } else {
                    true
                }
            }
            _ => true,
        });
    });
    // MT-28 extends the passive launcher slide to 300 ms, but the owner
    // allows input after 160 ms. On the first *already armed* interaction,
    // finish the remaining visual translation/opacity before the painter,
    // focus and trackpad map all consume the same stationary key geometry.
    // In particular, do not project y=0/1 onto a clipped moving dock edge.
    // An unarmed/disabled/clipped frame must never advance this latch.
    if armed && steam_appearance.is_some_and(|(slide, opacity)| slide < 1.0 || opacity < 1.0)
        && let (Some(moving), Some(resting)) = (steam_panel, steam_resting)
        && resting.intersect(surface_clip).is_positive()
        && launcher_dock_interacting(state, ui.ctx(), &input, moving.union(resting).intersect(surface_clip))
    {
        state.launcher_motion_settled = true;
        steam_appearance = Some((1.0, 1.0));
        steam_panel = Some(resting);
    }
    if !armed {
        // An active game-layer overlay must still honor immediate B/ToggleOsk
        // dismissal during its 160ms slide-in animation so focus returns cleanly
        // to the game without stalling, while blocking all edits/submits.
        let dismiss_back = !replayed_back && state.game_layer_back_cancels() && input.back;
        let dismiss_toggle = !replayed_back && state.game_layer_back_cancels() && input.toggle;
        input = OskInput { back: dismiss_back, toggle: dismiss_toggle, ..Default::default() };
        state.discard_presses();
        state.cancel_confirm();
    }
    if input.toggle && (!input.back || state.cancel_owner || state.game_layer_back_cancels()) {
        play_osk_cue(state, ui, super::nav_sound::Cue::Back);
        state.reset_focus();
        return vec![OverlayAction::Hide];
    }
    if input.back {
        state.trigger_click.retire(state.touchpads);
        play_osk_cue(state, ui, super::nav_sound::Cue::Back);
        if state.game_layer_back_cancels() {
            state.reset_focus();
            state.discard_presses();
            state.cancel_confirm();
            return vec![OverlayAction::Hide];
        }
        state.layer_transition_on = Some(overlay_frame);
        if state.extended_popup_cancel() {
            ui.ctx().request_repaint();
            return Vec::new();
        }
        if !state.pinyin.is_empty() || state.chat_preedit_retired_on == Some(overlay_frame) {
            state.cancel_preedit();
            state.discard_presses();
            state.cancel_confirm();
            let focus = state.focus.current.filter(|id| {
                *id != submit_key_id()
                    && !(1usize..=7).any(|slot| *id == Id::unique(("bp-osk-pinyin", slot)))
            });
            state.reanchor_layout_navigation(focus);
            ui.ctx().request_repaint();
            return Vec::new();
        }
        if state.steam_extra_page != SteamExtraPage::Keyboard {
            state.set_steam_extra_page(SteamExtraPage::Keyboard);
            ui.ctx().request_repaint();
            return Vec::new();
        }
        if !steam_extra_pages && state.emoji_mode {
            state.emoji_mode = false;
            state.discard_presses();
            state.cancel_confirm();
            state.reanchor_layout_navigation(None);
            ui.ctx().request_repaint();
            return Vec::new();
        }
        state.reset_focus();
        return vec![OverlayAction::Hide];
    }
    // The legacy LT modifier is applied before cap generation. A real
    // trigger with a live corresponding contact must instead wait for the
    // *current* visible cap map; never select against last_caps.
    let (deferred_triggers, legacy_trigger_badges) = if steam_skin && state.prefs.trigger_clicks {
        let frame = (ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr());
        let (defer, consume) = state.trigger_click.plan(
            frame, ui.ctx().current_pass_index() == 0,
            [input.lt && input.physical_triggers[0], input.rt && input.physical_triggers[1]],
            state.touchpads,
        );
        if consume[0] { input.lt = false; }
        if consume[1] { input.rt = false; }
        (defer, state.trigger_click.shortcut_badges(frame))
    } else { ([false; 2], [true; 2]) };
    if state.extended_popup.is_none()
        && state.steam_extra_page == SteamExtraPage::Keyboard
        && (input.lt || input.l3)
    {
        play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
        // Both controller modifiers change the meaning of held character
        // caps (including a held touch whose base has no alternate).
        state.fence_layer(ui.ctx());
        if input.lt { state.toggle_legacy_shift(); }
        state.caps ^= input.l3;
    }
    // Physical Enter and RT both select the first word. A simultaneous
    // correction, page turn or explicit cap selection takes precedence.
    // Also protect the very first letter. A can begin a hold without
    // emitting a character until release, so there may be no operation yet.
    let editing = state.pinyin_enabled && (input.x || input.lb || input.rb || input.confirm);
    let extra_page_edit = state.steam_extra_page != SteamExtraPage::Keyboard
        && (input.dir.is_some() || input.x || input.y || input.lb || input.rb);
    let block_trigger = editing || extra_page_edit
        || input.x || input.y || input.dir.is_some() || input.confirm
        || input.lt || input.l3 || input.lb || input.rb;
    let shortcut = if input.lb && input.rb && state.steam_extra_page == SteamExtraPage::Keyboard {
        state.discard_presses();
        None
    } else if input.rt && !block_trigger {
        Some(OverlayAction::Submit)
    } else if input.x {
        Some(OverlayAction::Backspace)
    } else if input.y && !(editing && state.composing()) {
        Some(OverlayAction::Char(' '))
    } else if input.lb {
        Some(OverlayAction::CaretLeft)
    } else if input.rb {
        Some(OverlayAction::CaretRight)
    } else {
        None
    };

    let (panel_h, key_h, master_h, gap, pad_y) = steam_metrics
        .map(|g| (g.total, g.key, g.utility, g.row_gap, g.top))
        .unwrap_or_else(|| overlay_metrics(screen, s, state));
    let progress = steam_progress.unwrap_or_else(|| overlay_slide_progress(state, ui.ctx(), now));
    let offset = panel_h * (1.0 - progress);
    let dock_top = dock_top_before_input.unwrap_or_else(|| dock_at_top(state, screen));
    let resting = steam_resting.unwrap_or_else(|| if dock_top {
        Rect::from_min_max(screen.min, pos2(screen.right(), screen.top() + panel_h))
    } else {
        Rect::from_min_max(pos2(screen.left(), screen.bottom() - panel_h), screen.max)
    });
    let panel = steam_panel.unwrap_or_else(|| {
        resting.translate(vec2(0.0, if dock_top { -offset } else { offset }))
    });
    // The owner only calls draw_overlay for the visible page (not under its
    // modal/drawer). Also honor the actual viewport clip if called offscreen.
    if !reduced_motion && ui.is_enabled() && ui.is_visible()
        && resting.intersect(surface_clip).is_positive()
    {
        if steam_appearance.is_some() {
            if !state.launcher_motion_settled && let Some(delay) = steam_osk::osk_motion_tick(elapsed) {
                ui.ctx().request_repaint_after(delay);
            }
        } else if progress < 1.0 {
            ui.ctx().request_repaint();
        }
    }
    // The passive tail remains a paint/layout sample only. A fresh eligible
    // interaction above already settled the dock before registering live hits.
    let passive_offset = steam_appearance.filter(|(slide, _)| *slide < 1.0)
        .map(|_| resting.min - panel.min);
    // A separate interaction layer keeps background widgets from taking keyboard clicks.
    egui::Area::new(Id::unique("bp-osk-overlay"))
        .order(egui::Order::Foreground)
        .fixed_pos(panel.min)
        .default_size(panel.size())
        .constrain(false)
        .fade_in(false)
        .show(ui.ctx(), |panel_ui| {
            panel_ui.set_min_size(panel.size());
            if let Some((_, opacity)) = steam_appearance {
                panel_ui.set_clip_rect(surface_clip);
                panel_ui.multiply_opacity(opacity);
            } else {
                panel_ui.set_clip_rect(surface_clip);
            }
            if !paint_armed {
                panel_ui.disable();
            }
            draw_panel(
                state, panel_ui, t, effective_s, screen, panel, dock_top, key_h, master_h, gap, pad_y, steam_metrics,
                now, go_label, input, shortcut, deferred_triggers, legacy_trigger_badges, armed, physical_draft, native_extended_competing, passive_offset, assets, picked, scratch,
            )
        })
        .inner
}

// Controller shortcuts and touch releases can reach the same frame.
// Let the user review a changed local draft before accepting it.
fn prioritize_draft_edit(shortcut: &mut Option<OverlayAction>, operations: &mut Vec<(Id, KeyOp)>) {
    use OverlayAction::Submit;
    // A caret key, layout switch or edit can arrive as a release in the
    // same frame as the trigger. Keep the edit, never submit over it.
    let editing = shortcut.is_some_and(|action| action != Submit)
        || operations.iter().any(|(_, op)| !matches!(op, KeyOp::Action(Submit)));
    if editing {
        if *shortcut == Some(Submit) {
            *shortcut = None;
        }
        operations.retain(|(_, op)| !matches!(op, KeyOp::Action(Submit)));
    }
}

/// Legacy AuroraDefault text guide uses the same mapping as its Back cap.
fn aurora_default_pinyin_hint(local_draft: bool, go_label: &str, swap_ab: bool) -> String {
    let back = super::glyph_for(super::input::Press::B, true, swap_ab).0;
    if local_draft {
        t!("Y Space    LB / RB Move cursor    X Backspace    {back} Cancel    R2 {action}", back = back, action = go_label)
    } else {
        t!("Y Space    LB / RB Move cursor    X Backspace    {back} Hide keyboard", back = back)
    }
}

// Keep the existing host regressions against the now-shared fallback.
#[cfg(test)]
fn paint_steam_launcher_osk_gutters(p: &Painter, screen: Rect, panel: Rect) {
    steam_osk::wash::paint_osk_wash(p, screen, panel, 1.0, false, |_, _, _, _| {});
}

/// One visit's isolated sample and input method. This state has no real
/// edit target, clipboard/asset owner, preference writer or live input host.
pub(super) struct ThemePreviewState {
    state: OskState,
    sample: String,
}

impl ThemePreviewState {
    fn make(prefs: &OskPreferences, interactive: bool) -> Self {
        let mut state = OskState::default();
        state.preview_only = true;
        state.nav_sounds = false;
        state.instant_menus = true;
        // Preview permits the configured Pinyin layout, not just layouts
        // usable by a protected live input field.
        state.chinese_layout = interactive;
        let mut local = prefs.clone();
        local.key_hover_haptics = false;
        local.trigger_clicks = false;
        state.apply_preferences(local);
        Self { state, sample: String::new() }
    }

    pub(super) fn new(prefs: &OskPreferences) -> Self {
        Self::make(prefs, true)
    }

    pub(super) fn sample(&self) -> &str { &self.sample }

    #[cfg(test)]
    pub(super) fn visible_candidates(&self) -> &[&'static str] { self.state.pinyin.candidates() }

    fn append(&mut self, text: &str) {
        let clean: String = text.chars().filter(|ch| !ch.is_control()).collect();
        let end = self.sample.chars().count();
        let fit = fitting_insert_prefix(&self.sample, end, false, &clean, 32usize.saturating_sub(end));
        self.sample.push_str(&clean[..char_to_byte(&clean, fit)]);
    }

    fn choose(&mut self, index: usize) {
        if let Some(word) = self.state.pinyin.commit(index) {
            self.append(word);
        } else if index == 0 && !self.state.pinyin.is_empty() {
            let raw = self.state.pinyin.preedit().to_owned();
            self.state.pinyin.clear();
            self.append(&raw);
        }
    }

    fn flush_preedit(&mut self) {
        // A prefix candidate can leave a new tail: resolve it before appending
        // punctuation/literal numbers, just as the live composition path does.
        while !self.state.pinyin.is_empty() {
            self.choose(0);
        }
    }

    pub(super) fn back_from_emoji(&mut self) -> Option<Id> {
        if self.state.steam_extra_page != SteamExtraPage::Emoji { return None; }
        self.state.set_steam_extra_page(SteamExtraPage::Keyboard);
        Some(SteamExtraPage::Emoji.entry_id())
    }

    pub(super) fn focus_after_activation(&self, hit: ThemePreviewHit) -> Id {
        if let ThemePreviewOp::EmojiPage(next) = hit.op {
            let page = self.state.steam_emoji_page;
            let more = (page + 1) * EMOJI_PAGE_CAPACITY < emoji_catalog(self.state.steam_emoji_category).len();
            if (next && !more) || (!next && page == 0) {
                return emoji_page_id(!next);
            }
        }
        hit.id
    }

    /// Intentionally does not dispatch KeyOp or return OverlayAction to a
    /// caller. Only a closed list of paint-derived operations can reach here.
    pub(super) fn activate(&mut self, hit: ThemePreviewHit) -> bool {
        use ThemePreviewOp::*;
        let pending = !self.state.pinyin.is_empty();
        match hit.op {
            Char(ch) if self.state.pinyin_enabled && pinyin_spelling_char(ch, pending) => {
                let prior = self.state.pinyin.revision();
                self.state.pinyin.push(ch);
                if self.state.pinyin.revision() != prior {
                    self.state.consume_shift();
                }
            }
            Char(' ') | Done if pending => self.choose(0),
            Char(ch) => {
                if pending && let Some(index) = pinyin_number_slot(ch, self.state.pinyin.candidates().len()) {
                    self.choose(index);
                } else {
                    self.flush_preedit();
                    let mut utf8 = [0; 4];
                    self.append(ch.encode_utf8(&mut utf8));
                    self.state.consume_shift();
                }
            }
            Text(text) => self.append(text),
            OpenEmoji if self.state.steam_extra_page == SteamExtraPage::Keyboard => {
                self.flush_preedit();
                self.state.select_emoji_category(5); // Faces, not an account's Recent.
            }
            CloseEmoji => { let _ = self.back_from_emoji(); }
            EmojiCategory(index) if self.state.steam_extra_page == SteamExtraPage::Emoji
                && !emoji_catalog(index).is_empty() => self.state.select_emoji_category(index),
            EmojiPage(next) if self.state.steam_extra_page == SteamExtraPage::Emoji => {
                let page = self.state.steam_emoji_page;
                let count = emoji_catalog(self.state.steam_emoji_category).len();
                if next && (page + 1) * EMOJI_PAGE_CAPACITY < count {
                    self.state.steam_emoji_page += 1;
                } else if !next && page > 0 {
                    self.state.steam_emoji_page -= 1;
                }
            }
            EmojiText(text) if self.state.steam_extra_page == SteamExtraPage::Emoji => {
                self.append(text);
            }
            OpenEmoji | EmojiCategory(_) | EmojiPage(_) | EmojiText(_) => {},
            Erase if !self.state.pinyin.is_empty() => { self.state.pinyin.backspace(); }
            Erase => {
                if let Some((start, _)) = osk_cluster(&self.sample, self.sample.chars().count(), true) {
                    self.sample.truncate(char_to_byte(&self.sample, start));
                }
            }
            Pick(index) => self.choose(index),
            Previous => { self.state.pinyin.prev_page(); }
            Next => { self.state.pinyin.next_page(); }
            // Preview Shift is local and one-shot; Caps is independent.
            // Reuse the same state the real key painter reads for its legends.
            Shift => self.state.toggle_legacy_shift(),
            Caps => self.state.caps = !self.state.caps,
            Layout => { self.state.switch_layout(); }
            Done => return true,
        }
        false
    }

    pub(super) fn paint(
        &mut self, ui: &mut Ui, t: &Theme, screen: Rect, scale: f32,
    ) -> Option<ThemePreviewPaint> {
        paint_theme_preview_state(ui, t, screen, scale, &mut self.state, true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ThemePreviewOp {
    Char(char),
    Text(&'static str),
    Erase,
    Pick(usize),
    Previous,
    Next,
    Shift,
    Caps,
    Layout,
    Done,
    OpenEmoji,
    CloseEmoji,
    EmojiCategory(usize),
    EmojiPage(bool),
    EmojiText(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ThemePreviewHit {
    pub(super) id: Id,
    pub(super) rect: Rect,
    op: ThemePreviewOp,
}

impl ThemePreviewHit {
    #[cfg(test)]
    pub(super) fn operation(self) -> ThemePreviewOp { self.op }

    fn from_cap(cap: &RenderedCap, rect: Rect, state: &OskState) -> Option<Self> {
        use OverlayAction as A;
        use ThemePreviewOp as P;
        let op = match cap.op {
            KeyOp::Action(A::Char(ch)) => P::Char(ch),
            KeyOp::InsertText(text) => P::Text(text),
            KeyOp::Action(A::Backspace | A::ForwardDelete) => P::Erase,
            KeyOp::Candidate(index) => P::Pick(index),
            KeyOp::Action(A::PageUp | A::CaretLeft) if state.pinyin.page() > 1 => P::Previous,
            KeyOp::Action(A::PageDown | A::CaretRight)
                if state.pinyin.page() < state.pinyin.page_count() => P::Next,
            KeyOp::ToggleShift => P::Shift,
            KeyOp::ToggleCaps => P::Caps,
            KeyOp::ToggleLang => P::Layout,
            KeyOp::ToggleEmoji | KeyOp::SteamPage(SteamExtraPage::Emoji)
                if cap.id == SteamExtraPage::Emoji.entry_id() => P::OpenEmoji,
            KeyOp::SteamPage(SteamExtraPage::Keyboard) => P::CloseEmoji,
            KeyOp::EmojiCategory(index) if !emoji_catalog(index).is_empty() => P::EmojiCategory(index),
            KeyOp::EmojiPage(next) => P::EmojiPage(next),
            KeyOp::EmojiItem(item) => P::EmojiText(item.0),
            KeyOp::Action(A::Submit | A::Hide) => P::Done,
            // Clipboard, shortcuts, external links and non-editing caps
            // cannot become interactions in the Settings preview.
            _ => return None,
        };
        Some(Self { id: cap.id, rect, op })
    }
}

pub(super) struct ThemePreviewPaint {
    panel: Rect,
    pub(super) layout: OskInputLanguage,
    pub(super) composition_revision: u64,
    pub(super) modifiers: (bool, bool),
    pub(super) emoji_page: Option<(usize, usize)>,
    pub(super) hits: Vec<ThemePreviewHit>,
}

impl ThemePreviewPaint {
    pub(super) fn panel_rect(&self) -> Rect {
        self.panel
    }

    /// The miniature owns no live Focus map: step over just the caps
    /// witnessed by this paint, then use the OSK's candidate and row wraps.
    pub(super) fn neighbor(&self, current: Option<Id>, dir: Dir) -> Option<Id> {
        let current = current?;
        let from = self.hits.iter().find(|hit| hit.id == current)?.rect;
        let horizontal = matches!(dir, Dir::Left | Dir::Right);
        let distance = |rect: Rect| {
            let delta = rect.center() - from.center();
            let (along, across) = match dir {
                Dir::Left => (-delta.x, delta.y),
                Dir::Right => (delta.x, delta.y),
                Dir::Up => (-delta.y, delta.x),
                Dir::Down => (delta.y, delta.x),
            };
            let row_tolerance = from.height().min(rect.height()) * 0.5;
            (along > 0.0 && (!horizontal || across.abs() <= row_tolerance))
                .then_some(along + across.abs() * if horizontal { 4.0 } else { 0.25 })
        };
        let stepped = self.hits.iter().filter_map(|hit| distance(hit.rect).map(|d| (d, hit.id)))
            .min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, id)| id);
        let caps: Vec<_> = self.hits.iter().map(|hit| (hit.id, hit.rect)).collect();
        keyboard_neighbor(&caps, Some(current), dir, stepped.or(Some(current)))
    }
}

/// Retain the paint-only API used by existing layout and frozen-theme tests.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn paint_theme_preview(
    ui: &mut Ui, t: &Theme, screen: Rect, scale: f32, prefs: &OskPreferences,
) -> Option<Rect> {
    let mut preview = ThemePreviewState::make(prefs, false);
    paint_theme_preview_state(ui, t, screen, scale, &mut preview.state, false)
        .map(|paint| paint.panel_rect())
}

fn paint_theme_preview_state(
    ui: &mut Ui, t: &Theme, screen: Rect, scale: f32, state: &mut OskState, interactive: bool,
) -> Option<ThemePreviewPaint> {
    if !screen.is_finite() || !screen.is_positive() || !is_steam_skin(ui.ctx()) { return None; }
    // Choose against the actual viewport; apply the OSK preference only once.
    let overlay_s = effective_steam_osk_scale(ui.ctx(), ui.ctx().content_rect(), scale, state);
    let s = fit_steam_osk_height(screen, overlay_s, state);
    let g = SteamOskGeometry::measure(s, state);
    let factor = (screen.height() / g.total).min(1.0);
    if !factor.is_finite() || factor <= 0.0 { return None; }
    let (source, tr) = if factor < 1.0 {
        (Rect::from_min_size(egui::Pos2::ZERO, vec2(screen.width()/factor, g.total)),
            egui::emath::TSTransform::new(screen.min.to_vec2(), factor))
    } else { (screen, egui::emath::TSTransform::IDENTITY) };
    if !source.is_finite() || !source.is_positive() { return None; }
    let panel = g.panel(source, false);
    let clip = tr.inverse().mul_rect(screen.intersect(ui.clip_rect())).intersect(source);
    let mut scratch = OskPassScratch::default();
    let mut render = |ui: &mut Ui| {
        let mut picked = None;
        let mut child = ui.new_child(egui::UiBuilder::new().id_salt("settings-keyboard-theme-preview").max_rect(source));
        child.set_clip_rect(clip);
        let actions = draw_panel(state, &mut child, t, s, source, panel, false,
            g.key, g.utility, g.row_gap, g.top, Some(g), 0.0, t!("Done"),
            OskInput::default(), None, [false; 2], [true; 2], false, false, false, None, None,
            &mut picked, &mut scratch);
        debug_assert!(actions.is_empty() && picked.is_none());
    };
    if factor < 1.0 { ui.with_visual_transform(tr, render); } else { render(ui); }
    // The hit geometry travels through exactly the same transformation as
    // the ink, and only completely painted, actionable caps are admitted.
    let hits = if interactive {
        let cap_clip = panel.intersect(clip);
        let physical_clip = screen.intersect(ui.clip_rect());
        scratch.caps.iter().filter(|cap| complete_cap(cap.rect, cap_clip))
            .filter_map(|cap| {
                let rect = tr.mul_rect(cap.rect);
                physical_clip.contains_rect(rect).then_some(())?;
                ThemePreviewHit::from_cap(cap, rect, state)
            }).collect()
    } else {
        Vec::new()
    };
    Some(ThemePreviewPaint {
        panel: tr.mul_rect(panel).intersect(screen),
        layout: state.current_language(),
        composition_revision: state.pinyin.revision(),
        modifiers: (state.shift, state.caps),
        emoji_page: (state.steam_extra_page == SteamExtraPage::Emoji)
            .then_some((state.steam_emoji_category, state.steam_emoji_page)),
        hits,
    })
}

#[cfg(test)]
#[test]
fn w52_theme_preview_native_candidates_switch_and_clip_without_live_edit() {
    let ctx = egui::Context::default();
    ui::install_fonts(&ctx);
    let before = OskPreferences {
        current_layout: Some(OskInputLanguage::ZhCnPinyin),
        enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
        scale_pct: 125,
        ..Default::default()
    };
    let underlying = OskPreferences { scale_pct: 75, ..Default::default() };
    ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), underlying.clone()));
    let mut local = ThemePreviewState::new(&before);
    let viewport = Rect::from_min_size(pos2(10., 11.), vec2(800., 570.));
    let board = Rect::from_min_size(pos2(35., 65.), vec2(540., 185.));
    let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
    let theme = Theme::default();
    let mut frame = ctx.run_ui(raw.clone(), |ui| {
        let caps = local.paint(ui, &theme, board, 1.5).expect("native mini-board");
        assert_eq!(caps.layout, OskInputLanguage::ZhCnPinyin);
        let key = |ch| *caps.hits.iter().find(|h| h.op == ThemePreviewOp::Char(ch)).unwrap();
        assert!(!local.activate(key('n')));
        assert!(!local.activate(key('i')));
        assert!(local.sample().is_empty() && painted_keyboard_rect(ui.ctx()).is_none());
    });
    crate::test_textures::finish_frame(&ctx, &mut frame);
    let mut frame = ctx.run_ui(raw.clone(), |ui| {
        let caps = local.paint(ui, &theme, board, 1.5).unwrap();
        let words: Vec<_> = caps.hits.iter().filter(|h| matches!(h.op, ThemePreviewOp::Pick(_))).collect();
        assert!(!words.is_empty() && words.iter().all(|h| h.rect.is_positive() && board.contains_rect(h.rect)));
        assert!(words.windows(2).all(|w| w[0].rect.right() <= w[1].rect.left()));
        let word = *words[0];
        let lang = *caps.hits.iter().find(|h| h.op == ThemePreviewOp::Layout).unwrap();
        assert!(!local.activate(word));
        assert!(!local.sample().is_empty());
        assert!(!local.activate(lang));
        assert!(local.state.pinyin.is_empty());
        assert_eq!(local.state.prefs.current_layout, before.current_layout);
    });
    crate::test_textures::finish_frame(&ctx, &mut frame);
    let mut frame = ctx.run_ui(raw, |ui| {
        let clip = Rect::from_min_max(board.min, pos2(board.center().x, board.bottom()));
        ui.set_clip_rect(clip);
        let caps = local.paint(ui, &theme, board, 1.5).unwrap();
        assert_eq!(caps.layout, OskInputLanguage::EnUsQwerty);
        assert!(!caps.hits.is_empty());
        assert!(caps.hits.iter().all(|h| clip.contains_rect(h.rect) && !matches!(h.op, ThemePreviewOp::Pick(_))));
        assert!(painted_keyboard_rect(ui.ctx()).is_none());
    });
    crate::test_textures::finish_frame(&ctx, &mut frame);
    assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(underlying));
}


#[cfg(test)]
#[test]
fn w53_m29yu_theme_preview_painted_modifiers_type_locally_in_both_layouts() {
    use OskInputLanguage::{EnUsQwerty, FrFrAzerty};
    use ThemePreviewOp::{Caps, Char, Done, Layout, Shift};

    for scale in [1.0, 1.5] {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let prefs = OskPreferences {
            current_layout: Some(EnUsQwerty),
            enabled_languages: vec![EnUsQwerty, FrFrAzerty],
            ..Default::default()
        };
        let underlying = OskPreferences { scale_pct: 75, ..Default::default() };
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), underlying.clone()));
        let mut preview = ThemePreviewState::new(&prefs);
        let viewport = Rect::from_min_size(pos2(10., 11.), vec2(920., 680.));
        let board = viewport.shrink2(vec2(46., 125.));
        let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
        let theme = Theme::default();
        let tap = |preview: &mut ThemePreviewState, op, expected| {
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                let paint = preview.paint(ui, &theme, board, scale).expect("native preview");
                let cap = *paint.hits.iter().find(|h| h.op == op)
                    .unwrap_or_else(|| panic!("unavailable painted preview operation {op:?}"));
                assert!(board.contains_rect(cap.rect));
                assert_eq!(paint.hits.iter().find(|h| h.rect.contains(cap.rect.center())), Some(&cap));
                assert_eq!(preview.activate(cap), op == Done);
                assert_eq!(preview.sample(), expected);
                assert!(painted_keyboard_rect(ui.ctx()).is_none());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        };
        tap(&mut preview, Shift, "");
        tap(&mut preview, Char('A'), "A");
        tap(&mut preview, Char('a'), "Aa");
        tap(&mut preview, Shift, "Aa");
        tap(&mut preview, Char('!'), "Aa!");
        tap(&mut preview, Char('1'), "Aa!1");
        tap(&mut preview, Caps, "Aa!1");
        tap(&mut preview, Char('A'), "Aa!1A");
        tap(&mut preview, Char('B'), "Aa!1AB");
        tap(&mut preview, Shift, "Aa!1AB");
        tap(&mut preview, Char('a'), "Aa!1ABa");
        tap(&mut preview, Char('B'), "Aa!1ABaB");
        tap(&mut preview, Caps, "Aa!1ABaB");
        tap(&mut preview, Char('a'), "Aa!1ABaBa");

        tap(&mut preview, Shift, "Aa!1ABaBa");
        tap(&mut preview, Layout, "Aa!1ABaBa");
        assert_eq!(preview.state.current_language(), FrFrAzerty);
        tap(&mut preview, Char('\u{e9}'), "Aa!1ABaBa\u{e9}");
        tap(&mut preview, Shift, "Aa!1ABaBa\u{e9}");
        tap(&mut preview, Char('2'), "Aa!1ABaBa\u{e9}2");
        tap(&mut preview, Char('a'), "Aa!1ABaBa\u{e9}2a");
        tap(&mut preview, Done, "Aa!1ABaBa\u{e9}2a");
        assert_eq!(preview.state.prefs.current_layout, prefs.current_layout);
        assert_eq!(ctx.data(|d| d.get_temp::<OskPreferences>(Id::unique(OSK_PREFS_CTX_KEY))), Some(underlying));
    }
}

#[cfg(test)]
#[test]
fn w53_settings_preview_does_not_truncate_an_emoji_cluster_at_the_sample_limit() {
    let mut local = ThemePreviewState::new(&OskPreferences::default());
    local.sample = "a".repeat(30);
    let item = EmojiItem("\u{1f469}\u{200d}\u{1f4bb}", "Technologist");
    local.state.select_emoji_category(5);
    let hit = ThemePreviewHit {
        id: item.id(), rect: Rect::NOTHING, op: ThemePreviewOp::EmojiText(item.0),
    };
    assert!(!local.activate(hit));
    assert_eq!(local.sample, "a".repeat(30), "avoid a broken joined emoji");
    assert_eq!(local.sample.pop(), Some('a'));
    assert!(!local.activate(hit));
    assert_eq!(local.sample, format!("{}{}", "a".repeat(29), item.0));
}

#[cfg(test)]
#[test]
fn m25a_preview_backspace_erases_a_whole_sample_character_after_preedit() {
    let mut local = ThemePreviewState::new(&OskPreferences {
        current_layout: Some(OskInputLanguage::ZhCnPinyin),
        enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
        ..Default::default()
    });
    let sample_hit = |op| ThemePreviewHit { id: Id::NULL, rect: Rect::NOTHING, op };
    assert!(!local.activate(sample_hit(ThemePreviewOp::Text("Aen\u{0301}"))));
    assert!(!local.activate(sample_hit(ThemePreviewOp::Text("\u{1f469}\u{200d}\u{1f4bb}"))));
    let erase = sample_hit(ThemePreviewOp::Erase);
    assert!(!local.activate(sample_hit(ThemePreviewOp::Char('a'))));
    assert!(!local.state.pinyin.is_empty());
    assert!(!local.activate(erase));
    assert_eq!(local.sample(), "Aen\u{0301}\u{1f469}\u{200d}\u{1f4bb}");
    assert!(local.state.pinyin.is_empty());
    assert!(!local.activate(erase));
    assert_eq!(local.sample(), "Aen\u{0301}");
    assert!(!local.activate(erase));
    assert_eq!(local.sample(), "Ae");
}

fn osk_popup_layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Tooltip, Id::unique("bp-osk-popup"))
}

fn osk_popup_painter(ui: &Ui, fallback: &Painter, clip: Rect) -> Painter {
    if ui.is_visible() && !ui.is_sizing_pass() {
        let mut painter = ui.ctx().layer_painter(osk_popup_layer()).with_clip_rect(clip);
        painter.set_opacity(ui.opacity());
        painter
    } else {
        fallback.with_clip_rect(clip)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_panel(
    state: &mut OskState,
    ui: &mut Ui,
    t: &Theme,
    s: f32,
    screen: Rect,
    panel: Rect,
    dock_top: bool,
    key_h: f32,
    master_h: f32,
    gap: f32,
    pad_y: f32,
    steam_metrics: Option<SteamOskGeometry>,
    now: f64,
    go_label: &str,
    input: OskInput,
    mut shortcut: Option<OverlayAction>,
    deferred_triggers: [bool; 2],
    legacy_trigger_badges: [bool; 2],
    armed: bool,
    // The same frame sampled at draw_overlay before controller dispatch.
    physical_draft: bool,
    // Original competing batch, before popup/draft/trigger routing consumes edges.
    native_extended_competing: bool,
    passive_offset: Option<egui::Vec2>,
    assets: Option<ChatOskAssets<'_>>,
    picked: &mut Option<usize>,
    scratch: &mut OskPassScratch,
) -> Vec<OverlayAction> {
    let (grid_left, grid_w, bottom_pad, gap_x) = if let Some(g) = steam_metrics {
        (panel.left() + g.scale, (panel.width() - 4.0 * g.scale).max(0.0), g.bottom, 2.0 * g.scale)
    } else {
        let w = (panel.width() - (28.0 * s).clamp(16.0, 48.0)).min(1680.0 * s).max(0.0);
        (panel.center().x - w * 0.5, w, pad_y, gap)
    };
    let row = |y: f32, h: f32, w: &[f32], fixed: &[(usize, f32)]| {
        if steam_metrics.is_some() { steam_osk_cells(grid_left, y, grid_w, h, gap_x, w, fixed) }
        else { row_rects(grid_left, y, grid_w, h, gap_x, w) }
    };
    let keys_top = panel.top() + pad_y;
    let keys_rect = Rect::from_min_max(pos2(grid_left, keys_top), pos2(grid_left + grid_w, panel.bottom() - bottom_pad));

    let p = ui.painter().with_clip_rect(screen.intersect(ui.clip_rect()));
    let steam_skin = is_steam_skin(ui.ctx());
    let preset = active_osk_theme(ui.ctx(), state);
    let osk_colors = OskSkinColors::for_preset(preset);
    let custom_palette = preset != OskThemePreset::default();
    let default_steam = steam_skin && !custom_palette;
    let steam_extra_pages = state.steam_extra_pages(ui.ctx())
        || (state.preview_only && state.steam_extra_page == SteamExtraPage::Emoji);
    let emoji_mode = state.emoji_mode && !steam_extra_pages;
    let calibrated_shell_layout = steam_skin.then(|| {
        let mode = if steam_extra_pages && state.steam_extra_page == SteamExtraPage::Emoji {
            SteamOskPanelMode::Emoji
        } else if !emoji_mode && state.pinyin_enabled && !state.pinyin.is_empty() {
            SteamOskPanelMode::WithCandidateBar
        } else {
            SteamOskPanelMode::Standard
        };
        let mut lay = layout_steam_osk_panel(screen, steam_metrics.map_or(s, |g| g.scale), mode, dock_top);
        lay.shell_rect = panel;
        lay.outer_band = Rect::from_min_max(pos2(screen.left(), panel.top()), pos2(screen.right(), panel.bottom()));
        lay.inner_rect = keys_rect;
        lay
    });
    let gap_x = calibrated_shell_layout.map_or(gap_x, |lay| lay.key_gap);
    if let Some(shell_layout) = calibrated_shell_layout {
        let _calibrated_metrics = (
            shell_layout.inner_rect.width(),
            shell_layout.candidate_bar.map_or(0.0, |r| r.height()),
            shell_layout.rows[0].height(),
            shell_layout.key_height,
        );
        let high_contrast = ui.ctx().data(|d| {
            d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
        });
        if !custom_palette && !state.cancel_owner && !high_contrast
            && state.prefs.opacity_pct == 100
            && ui.ctx().viewport_id() == egui::ViewportId::ROOT
        {
            paint_steam_osk_shell(&p, screen, &shell_layout);
        } else {
            if !custom_palette && !state.cancel_owner && !high_contrast
                && ui.ctx().viewport_id() == egui::ViewportId::ROOT
            {
                steam_osk::wash::paint_osk_wash(&p, screen, panel, s, false, |_, _, _, _| {});
            }
            let mut backdrop_colors = osk_colors;
            backdrop_colors.shell_bg = apply_panel_opacity(osk_colors.shell_bg, state);
            steam_skin_osk::paint_osk_overlay_backdrop(&p, screen, panel, s, &backdrop_colors, dock_top);
        }
    } else {
        // Interface skin controls layout; an explicit keyboard preset controls
        // color even when the keyboard keeps Aurora's original geometry.
        let (panel_fill, fade_ink, edge_ink) = if custom_palette {
            (osk_colors.shell_bg, osk_colors.shell_bg.gamma_multiply(0.55), osk_colors.key_accent)
        } else {
            (
                w::mix(t.bg, Color32::from_rgb(12, 16, 22), 0.75),
                Color32::from_rgba_unmultiplied(10, 14, 20, 140),
                t.accent,
            )
        };
        let edge_h = (2.0 * s).max(1.5);
        if dock_top {
            let fade_bottom = Rect::from_min_max(
                pos2(screen.left(), panel.bottom()),
                pos2(screen.right(), (panel.bottom() + 28.0 * s).min(screen.bottom())),
            );
            let edge = Rect::from_min_size(pos2(panel.left(), panel.bottom() - edge_h), vec2(panel.width(), edge_h));
            w::gradient(&p, fade_bottom, fade_ink, t.bg.gamma_multiply(0.0), false);
            p.rect_filled(panel, 0.0, apply_panel_opacity(panel_fill, state));
            w::gradient(&p, edge, edge_ink.gamma_multiply(0.25), edge_ink.gamma_multiply(0.75), true);
        } else {
            let fade_top = Rect::from_min_max(pos2(screen.left(), (panel.top() - 28.0 * s).max(screen.top())), pos2(screen.right(), panel.top()));
            let edge = Rect::from_min_size(panel.min, vec2(panel.width(), edge_h));
            w::gradient(&p, fade_top, t.bg.gamma_multiply(0.0), fade_ink, false);
            p.rect_filled(panel, 0.0, apply_panel_opacity(panel_fill, state));
            w::gradient(&p, edge, edge_ink.gamma_multiply(0.25), edge_ink.gamma_multiply(0.75), true);
        }
    }

    if ui.is_visible() && !state.preview_only {
        reserve_keyboard_rect(ui.ctx(), panel.intersect(p.clip_rect()));
    }

    let mut input = input;
    let mut extended_chosen: Option<char> = None;
    let popup_at_start = state.extended_popup.is_some() || state.emoji_tint_popup.is_some();
    // Snapshot the original batch before taking the direction. Even an
    // Up/Down that does not change selection revokes this batch's commit.
    let popup_navigation_batch = popup_at_start && input.dir.is_some();
    // Do not confirm a choice until the current frame has produced the actual
    // visible popup geometry; a stale anchor cannot authorize a character.
    let popup_confirm = popup_at_start && input.confirm && !popup_navigation_batch;
    let modifier_transition = !popup_at_start && state.steam_extra_page == SteamExtraPage::Keyboard
        && (input.lt || input.l3);
    let tint_direction=if state.emoji_tint_popup.is_some(){input.dir.take()}else{None};
    if popup_at_start {
        if let Some(dir) = input.dir.take() {
            if state.extended_popup_step(dir) {
                play_osk_cue(state, ui, super::nav_sound::Cue::FocusMove);
                ui.ctx().request_repaint();
            }
        }
    }
    if popup_at_start || modifier_transition {
        input.confirm = false;
        shortcut = None;
    }

    let surface_clip = screen.intersect(ui.clip_rect());
    let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel));
    panel_ui.set_clip_rect(panel.intersect(surface_clip));
    let cap_scope = CapScope {
        // The Area's cold sizing pass is invisible/non-interactive to egui.
        // Its measured logical targets still serve an already armed owner
        // (instant/reduced motion); never arm on a hidden/disabled parent.
        eligible: armed && !popup_at_start
            && (ui.is_sizing_pass() || (panel_ui.is_enabled() && panel_ui.is_visible())),
        clip: panel_ui.clip_rect(),
        surface_clip,
        passive_offset,
    };
    if popup_at_start {
        // Underlying hit responses must not arm while they are covered, even
        // on the frame that closes the popup.
        panel_ui.disable();
    }
    // Modifier transitions are not covers. Their input is retired below,
    // but the newly painted legends must be armed for the next fresh press.
    let before_step = state.focus.current;
    if !state.preview_only { state.focus.begin(&panel_ui, input.dir, input.confirm); }
    // Honor only directions admitted by this Focus input frame. Then use the
    // last visible caps, not an unregistered target or a replayed raw direction.
    if let Some(dir) = state.focus.last_dir {
        scratch.navigation_caps.extend(
            state.last_caps.iter().copied()
                .filter(|&(_, rect)| complete_cap(rect, cap_scope.clip)),
        );
        if let Some(neighbor) = keyboard_neighbor(
            &scratch.navigation_caps, before_step, dir, state.focus.current.filter(|_| state.focus.moved),
        ) && state.focus.current != Some(neighbor)
        {
            state.focus.redirect_direction(neighbor);
            state.focus.changed_at = now;
            panel_ui.ctx().request_repaint();
        }
    }
    if armed && input.dir.is_some() && state.focus.moved && state.focus.current != before_step {
        play_osk_cue(state, ui, super::nav_sound::Cue::FocusMove);
    }

    let caps = &mut scratch.caps;
    caps.reserve(80);
    let mut op_triggered: Option<(Id, KeyOp)> = None;
    let mut pointer_down_cap: Option<Id> = None;
    let mut y = keys_top;

    let mut steam_candidate_paint = None;
    // AuroraDefault keeps its stable hint row. Steam opens the strip only for real preedit
    // and paints it via the calibrated `osk_extra_paint` candidate bar painter.
    if !emoji_mode && state.pinyin_enabled && steam_metrics.is_none_or(|g| g.candidate_hit > 0.0) {
        if let Some(g) = steam_metrics {
            let hit_h = g.candidate_hit;
            let full_band = Rect::from_min_size(pos2(grid_left, y), vec2(grid_w, hit_h));
            // Keep the exact hit band x-edges and derive only its compact ink height.
            let bar_face = g.candidate_face(full_band);
            let preedit = state.pinyin.preedit().to_owned();
            let limit = state.pinyin.at_capacity().then(|| t!("Pinyin limit reached"));
            let cands: Vec<&str> = state.pinyin.candidates().iter().copied().take(5).collect();
            let bar_layout=layout_candidate_bar_measured(panel_ui.painter(),bar_face,&cands,
                state.pinyin.page(),state.pinyin.page_count(),g.scale);
            let expand_hit = |r: Rect| Rect::from_min_max(pos2(r.left(), y), pos2(r.right(), y + hit_h));

            if state.pinyin.page() > 1 && bar_layout.prev_btn.is_positive() {
                let id = Id::unique(("bp-osk-pinyin", 1usize));
                let hit_rect = expand_hit(bar_layout.prev_btn);
                let (activated, down) = cap_scope.candidate_gesture(state, &panel_ui, id, hit_rect);
                if activated {
                    op_triggered = Some((id, KeyOp::Action(OverlayAction::PageUp)));
                }
                if down {
                    pointer_down_cap = Some(id);
                }
                caps.push(RenderedCap {
                    id, rect: hit_rect, op: KeyOp::Action(OverlayAction::PageUp),
                    secondary_op: None, secondary_label: None, extended_base: None,
                });
            }
            for (slot, &slot_rect) in bar_layout.candidate_rects.iter().enumerate() {
                if !slot_rect.is_positive() { continue; }
                let id = Id::unique(("bp-osk-pinyin", slot + 2));
                let hit_rect = expand_hit(slot_rect);
                let (activated, down) = cap_scope.candidate_gesture(state, &panel_ui, id, hit_rect);
                if activated {
                    op_triggered = Some((id, KeyOp::Candidate(slot)));
                }
                if down {
                    pointer_down_cap = Some(id);
                }
                caps.push(RenderedCap {
                    id, rect: hit_rect, op: KeyOp::Candidate(slot),
                    secondary_op: None, secondary_label: None, extended_base: None,
                });
            }
            if state.pinyin.page() < state.pinyin.page_count() && bar_layout.next_btn.is_positive() {
                let id = Id::unique(("bp-osk-pinyin", 7usize));
                let hit_rect = expand_hit(bar_layout.next_btn);
                let (activated, down) = cap_scope.candidate_gesture(state, &panel_ui, id, hit_rect);
                if activated {
                    op_triggered = Some((id, KeyOp::Action(OverlayAction::PageDown)));
                }
                if down {
                    pointer_down_cap = Some(id);
                }
                caps.push(RenderedCap {
                    id, rect: hit_rect, op: KeyOp::Action(OverlayAction::PageDown),
                    secondary_op: None, secondary_label: None, extended_base: None,
                });
            }
            // Paint only after all caps have registered current geometry and
            // the final-page fallback has selected a live candidate.
            steam_candidate_paint = Some((bar_layout, preedit, limit, cands, g.scale));
            y += hit_h;
        } else {
        let hit_h = master_h;
        let hit_cells = row(y, hit_h, &[2.2, 0.76, 1.35, 1.35, 1.35, 1.35, 1.35, 0.76],
                            &[(0, 0.24), (1, 0.05), (7, 0.05)]);
        let cells = hit_cells.clone();
        let raw = state.pinyin.preedit();
        let page = if raw.is_empty() {
            t!("Pinyin · v = ü").to_owned()
        } else {
            let tail = &raw[raw.char_indices().rev().nth(13).map_or(0, |(i, _)| i)..];
            let mut label = tail.to_owned();
            if state.pinyin.at_capacity() {
                label.push_str("  ");
                label.push_str(t!("Pinyin limit reached"));
            }
            let count = state.pinyin.page_count();
            if count > 0 {
                label.push_str(&format!("  {}/{}", state.pinyin.page(), count));
            }
            label
        };
        // At high zoom keep the latest letters and the page number in view.
        if !raw.is_empty() {
            let pill_r = paint::radius((8.0 * s).clamp(5.0, 12.0));
            p.rect_filled(cells[0], pill_r, w::mix(t.surface, Color32::from_rgb(18, 24, 34), 0.7).gamma_multiply(0.92));
            p.rect_stroke(cells[0], pill_r, Stroke::new(1.0, t.accent.gamma_multiply(0.45)), StrokeKind::Inside);
        }
        let color = if state.pinyin.at_capacity() {
            t.accent
        } else {
            t.text
        };
        let galley = p.layout_no_wrap(page, w::font_semibold((18.0 * s).clamp(11.0, 23.0)), color);
        let size = galley.size();
        let x = (cells[0].center().x - size.x * 0.5).min(cells[0].right() - size.x - 4.0 * s);
        p.with_clip_rect(cells[0]).galley(pos2(x, cells[0].center().y - size.y * 0.5), galley, color);
        if raw.is_empty() {
            let guide = cells[1].union(cells[7]);
            let hint = aurora_default_pinyin_hint(state.local_draft, go_label, super::input::swapped_ab());
            p.with_clip_rect(guide).text(guide.center(), Align2::CENTER_CENTER, hint,
                w::font((17.0 * s).clamp(11.0, 22.0)), t.text_dim);
        } else {
            const SLOT_NUMS: [&str; 5] = ["1", "2", "3", "4", "5"];
            for i in 1..8 {
                let (label, sec, op, style) = match i {
                    1 if state.pinyin.page() > 1 => ("LB ‹", None, KeyOp::Action(OverlayAction::PageUp), CapStyle::Utility),
                    7 if state.pinyin.page() < state.pinyin.page_count() => ("› RB", None, KeyOp::Action(OverlayAction::PageDown), CapStyle::Utility),
                    2..=6 => {
                        let slot = i - 2;
                        let Some(&word) = state.pinyin.candidates().get(slot) else { continue };
                        (word, Some(SLOT_NUMS[slot]), KeyOp::Candidate(slot), if i == 2 { CapStyle::ActiveModifier } else { CapStyle::Char })
                    }
                    _ => continue,
                };
                let id = Id::unique(("bp-osk-pinyin", i));
                let rect = hit_cells[i];
                let (hit, down) = paint_key_cap_with_face(state, &panel_ui, t, &osk_colors, custom_palette, s, cap_scope, id, rect, cells[i], label, sec, None, true, style, now);
                if hit { op_triggered = Some((id, op)); }
                if down { pointer_down_cap = Some(id); }
                caps.push(RenderedCap { id, rect, op, secondary_op: None, secondary_label: None, extended_base: None });
            }
        }
        y += hit_h + gap * 1.2;
        }
    }

    // Optional Master-Keyboard utility / F1..F12 bar.
    if state.master_bar && !steam_skin {
        paint_master_row(
            state,
            &panel_ui,
            t,
            &osk_colors,
            custom_palette,
            s,
            cap_scope,
            grid_left,
            y,
            grid_w,
            master_h,
            gap_x,
            now,
            caps,
            &mut op_triggered,
        );
        y += master_h + gap * 1.2;
    }

    let screen_shift_cycle = state.steam_shift_cycle(ui.ctx());
    let shift_visual = state.steam_shift_visual();
    let OskState { cyrillic, caps: caps_lock, shift, master_bar, .. } = *state;
    let language = state.current_language();
    let native_matrix = direct_layouts::matrix(language);
    let legends = |lo: &'static str, hi: &'static str| {
        if native_matrix.is_some() { direct_layouts::legends(lo, hi, shift, caps_lock) }
        else { key_legends(lo, hi, shift, caps_lock) }
    };
    let extra_page = state.steam_extra_page;
    let in_steam_extra = extra_page != SteamExtraPage::Keyboard;
    let extra_spelling_parked = state.extra_spelling.is_some();
    let pinyin_enabled = state.pinyin_enabled;
    let draft = state.local_draft;
    let cancel_owner = state.cancel_owner;
    let back_to_keyboard = in_steam_extra && !state.game_layer_back_cancels();
    let composing = !emoji_mode && pinyin_enabled && !state.pinyin.is_empty();
    let commit_label = if !composing {
        None
    } else if state.pinyin.candidates().is_empty() {
        Some(t!("Type letters"))
    } else {
        Some(t!("Pick 1st"))
    };
    let next_lang_hint = state.next_layout_short_label();
    let multi_ime = next_lang_hint.is_some();
    let direct_steam_extra = state.steam_extra_layout(ui.ctx());
    let steam_backspace = i18n::steam_loc_or("#Key_Backspace", "Backspace");
    let steam_caps = i18n::steam_loc_or("#Key_Caps", "Caps");
    let steam_enter = i18n::steam_loc_or("#Key_Enter", "Enter");
    let steam_shift = i18n::steam_loc_or("#Key_Shift", "Shift");
    let steam_paste = i18n::steam_loc_or("#Key_Paste", "Paste");

    let emoji_items = if extra_page == SteamExtraPage::Emoji {
        state.emoji_items()
    } else {
        Vec::new()
    };
    let emoji_category = state.steam_emoji_category;
    let owned_kind = ChatAssetKind::category(emoji_category)
        .filter(|_| !state.preview_only && extra_page == SteamExtraPage::Emoji);
    let owned_view = owned_kind.map(|kind| ChatAssetView::from_frame(assets, kind));
    let owned_items = owned_view.map_or(&[][..], |view| view.items());
    let page_count = owned_view.map_or(emoji_items.len(), |_| owned_items.len());
    let emoji_page = state.steam_emoji_page.min(
        page_count.saturating_sub(1) / EMOJI_PAGE_CAPACITY,
    );
    let emoji_start = emoji_page * EMOJI_PAGE_CAPACITY;
    let emoji_prev = emoji_page > 0;
    let emoji_next = emoji_start + EMOJI_PAGE_CAPACITY < page_count;
    let emoji_slice = emoji_items.get(emoji_start..emoji_items.len().min(emoji_start + EMOJI_PAGE_CAPACITY))
        .unwrap_or_default();
    let owned_slice = owned_items.get(emoji_start..owned_items.len().min(emoji_start + EMOJI_PAGE_CAPACITY))
        .unwrap_or_default();
    let owned_snapshot = state.owned_asset_view;

    // Register & paint calibrated Steam Emoji category bar before creating `push_cap`
    // so `state`, `caps`, `op_triggered`, and `pointer_down_cap` have disjoint borrows.
    let steam_emoji_layout = if in_steam_extra && extra_page == SteamExtraPage::Emoji && steam_metrics.is_some() {
        let g = steam_metrics.unwrap();
        let mut emoji_layout = layout_emoji_panel(panel, EMOJI_COLS, g.scale);
        if state.preview_only {
            // Do not advertise Recent, owned assets, Symbols or shortcuts in
            // this local sample. The same rectangles paint and witness hits.
            emoji_layout.lb_rect = Rect::NOTHING;
            emoji_layout.rb_rect = Rect::NOTHING;
            emoji_layout.separator_slot = Rect::NOTHING;
            for (index, rect) in emoji_layout.category_tabs.iter_mut().enumerate() {
                if emoji_catalog(index).is_empty() { *rect = Rect::NOTHING; }
            }
        }
        // Resolve a button turn against this paint's footer, not the old cap
        // map. An inactive or clipped arrow must never acquire focus.
        if cap_scope.eligible && cap_scope.passive_offset.is_none()
            && let Some(direction) = [false, true].into_iter()
                .find(|&next| state.focus.current == Some(emoji_page_focus_intent(next)))
        {
            state.focus.current = [direction, !direction].into_iter().find_map(|next| {
                let available = if next { emoji_next } else { emoji_prev };
                let rect = emoji_layout.bottom_row[4 + usize::from(next)];
                (available && cap_scope.live(rect)).then(|| emoji_page_id(next))
            }).or_else(|| {
                // A visible ABC key stays in the footer without aiming A at an edit or Send.
                cap_scope.live(emoji_layout.bottom_row[0]).then(|| SteamExtraPage::Emoji.entry_id())
            });
            // If even the footer is unavailable, Focus::end picks a live fallback.
            state.focus.by_pointer = false;
        }
        let key_clip = panel.intersect(panel_ui.clip_rect());
        let mut focused_category = None;
        for (idx, &tab_rect) in emoji_layout.category_tabs.iter().enumerate() {
            if !tab_rect.is_positive() { continue; }
            let id = emoji_category_id(idx);
            let op = KeyOp::EmojiCategory(idx);
            let hit = cap_scope.focus(&mut state.focus, &panel_ui, id, tab_rect);
            if hit.focused {
                focused_category = Some(idx);
            }
            // Navigation touch is admitted only by its raw contact below;
            // the generic retained egui click (or move+A) is not that lease.
            let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
            if hit.activated && !clicked && state.focus.last_dir.is_none() {
                op_triggered = Some((id, op));
            }
            if cap_scope.pointer_down(&panel_ui, id, tab_rect) {
                pointer_down_cap = Some(id);
            }
            caps.push(RenderedCap {
                id, rect: tab_rect, op,
                secondary_op: None, secondary_label: None, extended_base: None,
            });
        }
        paint_emoji_panel_chrome(
            &panel_ui.painter().with_clip_rect(key_clip),
            &emoji_layout,
            emoji_category,
            focused_category,
            g.scale,
        );
        let asset_painter = panel_ui.painter().with_clip_rect(key_clip);
        match owned_view {
            Some(ChatAssetView::Unavailable) => {
                steam_osk::paint_emoji_unavailable(&asset_painter, emoji_layout.grid_rect, g.scale);
            }
            Some(ChatAssetView::Unknown) => {
                steam_osk::paint_owned_asset_notice(&asset_painter, emoji_layout.grid_rect, g.scale,
                    t!("Steam chat assets not loaded"));
            }
            Some(ChatAssetView::Empty) => {
                let label = if owned_kind == Some(ChatAssetKind::Sticker) {
                    t!("No owned stickers")
                } else {
                    t!("No owned emoticons")
                };
                steam_osk::paint_owned_asset_notice(&asset_painter, emoji_layout.grid_rect, g.scale, label);
            }
            Some(ChatAssetView::Invalid) => {
                steam_osk::paint_owned_asset_notice(&asset_painter, emoji_layout.grid_rect, g.scale,
                    t!("Steam chat assets are unavailable"));
            }
            _ => {}
        }
        Some(emoji_layout)
    } else {
        None
    };

    let preview_only = state.preview_only;
    // Helper closure-style state via method for crisp 5-row layout.
    let mut push_cap = |id: Id, rect: Rect, primary: &str, secondary: Option<&str>, badge: Option<&str>, style: CapStyle, op: KeyOp, secondary_op: Option<KeyOp>, secondary_label: Option<&str>| {
        // The glyphs in the Steam footer belong to the measured keyboard,
        // not the enclosing page. Include the independent OSK zoom once.
        let paint_scale = if matches!(style, CapStyle::UtilityIcon(_)) {
            steam_metrics.map_or(s, |geometry| geometry.scale)
        } else {
            s
        };
        // A routed contact suppresses only the stale legend ink, not the
        // cap's style, geometry, reserved caption space, or action.
        let show_badge = match badge {
            Some("L2") => legacy_trigger_badges[0],
            Some("R2") => legacy_trigger_badges[1],
            _ => true,
        };
        let (activated, ptr_down) = paint_key_cap_with_face(
            state, &panel_ui, t, &osk_colors, custom_palette, paint_scale, cap_scope,
            id, rect, rect, primary, secondary, badge, show_badge, style, now,
        );
        if activated {
            op_triggered = Some((id, op));
        }
        if ptr_down {
            pointer_down_cap = Some(id);
        }
        let extended_base = match op {
            KeyOp::Action(OverlayAction::Char(ch)) if extended_keys_for(ch).is_some() => Some(ch),
            _ => None,
        };
        caps.push(RenderedCap {
            id,
            rect,
            op,
            secondary_op,
            secondary_label: secondary_label.map(str::to_string),
            extended_base,
        });
    };

    let first_key_row_y = y;
    let owned_grid = steam_emoji_layout.as_ref().filter(|_| !owned_slice.is_empty())
        .map(|layout| layout.grid_rect);
    let mut painted_steam_emoji_panel = false;
    let home_id = if let Some(emoji_layout) = steam_emoji_layout {
        let col_w = emoji_layout.grid_rect.width() / EMOJI_COLS as f32;
        for (&item, &slot) in emoji_slice.iter().zip(&emoji_layout.grid_slots) {
            // The press and focus cap follow the same pitch/center as the ink.
            // Do not grow the touch floor over the next key or a blank final row.
            let width = (slot.width() - gap_x).max(paint::MIN_HIT_TARGET_PX).min(slot.width());
            let rect = Rect::from_center_size(slot.center(), vec2(width, slot.height())).intersect(slot);
            if rect.is_positive() {
                let tint = if preview_only { None } else { item.tint_variants().map(|_| KeyOp::EmojiTint(item)) };
                push_cap(
                    item.id(), rect, item.0, None, None, CapStyle::ExtraCharacter(Some(item.1)),
                    KeyOp::EmojiItem(item), tint, tint.map(|_| "Tone"),
                );
            }
        }
        if let (Some(kind), Some(snapshot)) = (owned_kind, owned_snapshot) {
            let mut grid = emoji_layout.grid_rect;
            let sticker = kind == ChatAssetKind::Sticker;
            if sticker && !owned_slice.is_empty() {
                let notice_h = (24.0 * s).min(grid.height() / 5.0);
                let notice = Rect::from_min_max(pos2(grid.left(), grid.bottom() - notice_h), grid.max);
                steam_osk::paint_owned_asset_notice(panel_ui.painter(), notice, s,
                    t!("Sticker preview only"));
                grid.max.y = notice.top();
            }
            let owned_row_h = grid.height() / 3.0;
            for (i, name) in owned_slice.iter().enumerate() {
                let ri = i / EMOJI_COLS;
                let ci = i % EMOJI_COLS;
                let center = pos2(grid.left() + (ci as f32 + 0.5) * col_w,
                    grid.top() + (ri as f32 + 0.5) * owned_row_h);
                let rect = Rect::from_center_size(center,
                    vec2((col_w - gap_x).max(paint::MIN_HIT_TARGET_PX).min(col_w), owned_row_h))
                    .intersect(grid);
                if !rect.is_positive() { continue; }
                let index = emoji_start + i;
                let id = snapshot.with(("bp-osk-owned-asset", emoji_category, index, name));
                if !sticker {
                    push_cap(id, rect, "", None, None, CapStyle::ExtraCharacter(None),
                        KeyOp::OwnedEmoticon(index), None, None);
                }
                steam_osk::paint_owned_asset(&panel_ui, rect, name, sticker, s);
            }
        }
        // Bottom 7-key calibrated Emoji action row (`ABC`, `Space`, `Delete`, `Done`, `◀`, `▶`, `Back/Cancel`).
        let bot = emoji_layout.bottom_row;
        push_cap(
            SteamExtraPage::Emoji.entry_id(), bot[0], "ABC", None, None,
            CapStyle::ActiveModifier, KeyOp::SteamPage(SteamExtraPage::Keyboard), None, None,
        );
        // Keep the calibrated action-row anchors. Share only the wide second
        // cell: its layout cap is an explicit action, while Y still inserts Space.
        let mut space = bot[1];
        if multi_ime {
            let split = space.left() + space.width() * 0.64;
            let gap = (2.0 * s).min(space.width() * 0.04);
            let layout_cap = Rect::from_min_max(space.min, pos2(split, space.bottom()));
            space.min.x = split + gap;
            let label = if layout_cap.width() >= 145.0 * s {
                language.display_name(i18n::language())
            } else {
                language.short_label()
            };
            push_cap(
                emoji_layout_key_id(), layout_cap, label, next_lang_hint, None,
                CapStyle::Modifier, KeyOp::ToggleLang, None, None,
            );
        }
        push_cap(
            Id::unique(("bp-osk-k", 4usize, 2usize)), space, t!("Space"), None, Some("Y"),
            CapStyle::Char, KeyOp::Action(OverlayAction::Char(' ')), None, None,
        );
        push_cap(
            Id::unique(("bp-osk-k", 0usize, 13usize)), bot[2], t!("Delete"), None, Some("X"),
            CapStyle::Modifier, KeyOp::Action(OverlayAction::Backspace), None, None,
        );
        push_cap(
            extra_page.done_id(), bot[3],
            if extra_spelling_parked { t!("Back") } else { go_label }, None, Some("R2"),
            CapStyle::Modifier, KeyOp::Action(OverlayAction::Submit), None, None,
        );
        for (next, available, rect, label) in [(false, emoji_prev, bot[4], "◀"), (true, emoji_next, bot[5], "▶")] {
            if available {
                push_cap(emoji_page_id(next), rect, label, None, None, CapStyle::Modifier,
                    KeyOp::EmojiPage(next), None, None);
            } else {
                steam_osk::paint_emoji_inactive_arrow(&p, rect, label, s, &osk_colors);
            }
        }
        push_cap(
            Id::unique(("bp-osk-k", 4usize, 6usize)),
            bot[6],
            if back_to_keyboard { t!("Back") } else if draft { t!("Cancel") } else { t!("Hide") },
            None,
            Some(super::glyph_for(super::input::Press::B, true, super::input::swapped_ab()).0),
            CapStyle::Modifier,
            if back_to_keyboard { KeyOp::SteamPage(SteamExtraPage::Keyboard) } else { KeyOp::Action(OverlayAction::Hide) },
            None,
            None,
        );
        painted_steam_emoji_panel = true;
        emoji_category_id(emoji_category)
    } else if in_steam_extra {
        // Keep the same four body rows, dock and bottom editing keys as QWERTY.
        let tabs = row(y, key_h, &[1.0; 4], &[]);
        for (i, (page, label)) in [
            (SteamExtraPage::Symbols, "123"),
            (SteamExtraPage::Emoji, t!("Emoji")),
        ].into_iter().enumerate() {
            let style = if page == extra_page { CapStyle::ActiveModifier } else { CapStyle::Modifier };
            push_cap(page.tab_id(), tabs[i], label, None, None, style, KeyOp::SteamPage(page), None, None);
        }
        push_cap(
            Id::unique(("bp-osk-k", 0usize, 13usize)), tabs[2], &steam_backspace, None, Some("X"),
            CapStyle::Modifier, KeyOp::Action(OverlayAction::Backspace), None, None,
        );
        // Submit through the same owner path as the main keyboard, with
        // a page-specific touch ID so a press cannot migrate between tabs.
        let extra_submit = if extra_spelling_parked {
            t!("Back")
        } else if !go_label.trim().is_empty() && !go_label.eq_ignore_ascii_case("enter") {
            go_label
        } else {
            &steam_enter
        };
        push_cap(
            extra_page.done_id(), tabs[3], extra_submit, None, Some("R2"),
            CapStyle::Modifier, KeyOp::Action(OverlayAction::Submit), None, None,
        );
        y += key_h + gap;
        for ri in 0..3 {
            let rects = row(y, key_h, &[1.0; 8], &[]);
            for (ci, rect) in rects.into_iter().enumerate() {
                if extra_page == SteamExtraPage::Emoji {
                    if let Some(&item) = emoji_slice.get(ri * EMOJI_COLS + ci) {
                        let tint = item.tint_variants().map(|_| KeyOp::EmojiTint(item));
                        push_cap(item.id(), rect, item.0, None, None, CapStyle::ExtraCharacter(Some(item.1)),
                            KeyOp::EmojiItem(item), tint, tint.map(|_| "Tone"));
                    }
                } else {
                    let ch = if native_matrix.is_some() { direct_layouts::symbols(language)[ri][ci] }
                        else { STEAM_SYMBOL_KEYS[ri][ci] };
                    let mut utf8 = [0; 4];
                    push_cap(extra_page.key_id(ri, ci), rect, ch.encode_utf8(&mut utf8), None, None,
                        CapStyle::ExtraCharacter(None), KeyOp::Action(OverlayAction::Char(ch)), None, None);
                }
            }
            y += key_h + gap;
        }
        extra_page.tab_id()
    } else if emoji_mode {
        // Curated 4x8 tofu-safe Emoji / Emoticon grid (>= 44px cells).
        let weights = [1.0_f32; 8];
        for (ri, emoji_row) in EMOJI_GRID.iter().enumerate() {
            let rects = row(y, key_h, &weights, &[]);
            for (ci, &item) in emoji_row.iter().enumerate() {
                push_cap(
                    Id::unique(("bp-osk-emoji", ri, ci)),
                    rects[ci],
                    item,
                    None,
                    None,
                    CapStyle::Char,
                    KeyOp::InsertText(item),
                    None,
                    None,
                );
            }
            y += key_h + gap;
        }
        Id::unique(("bp-osk-emoji", 1usize, 3usize))
    } else {
        // Row 0: 13 dual-legend number/symbol keys + X Backspace (weight 2.2)
        let r0 = native_matrix.map(|m| &m.row0).unwrap_or(if cyrillic { &RU_ROW0 } else { &EN_ROW0 });
        let w0: Vec<f32> = std::iter::repeat_n(1.0, 13).chain(std::iter::once(2.2)).collect();
        // Golden first number row begins with the 3.3%-width half key.
        // Keep its full hit-target floor and leave the Aurora grid untouched.
        let first_row_fixed: &[(usize, f32)] = if steam_skin && preset == OskThemePreset::SteamDeckDefault {
            &[(0, 0.033), (13, 0.117)]
        } else { &[(13, 0.117)] };
        let x0 = row(y, key_h, &w0, first_row_fixed);
        for (ci, (lo, hi)) in r0.iter().enumerate() {
            let (lo, hi) = if steam_skin && pinyin_enabled && ci == 0 { ("·", "~") } else { (*lo, *hi) };
            let (prim, sec) = legends(lo, hi);
            let op = KeyOp::Action(OverlayAction::Char(first_char(prim)));
            let sec_op = (first_char(sec) != first_char(prim)).then(|| KeyOp::Action(OverlayAction::Char(first_char(sec))));
            push_cap(Id::unique(("bp-osk-k", 0usize, ci)), x0[ci], prim, Some(sec), None, CapStyle::Char, op, sec_op, Some(sec));
        }
        push_cap(
            Id::unique(("bp-osk-k", 0usize, 13usize)),
            x0[13],
            if steam_skin { &steam_backspace } else { t!("Delete") },
            None,
            Some("X"),
            CapStyle::Modifier,
            KeyOp::Action(OverlayAction::Backspace),
            None,
            None,
        );
        y += key_h + gap;

        // Row 1: Tab (1.5) + 12 keys (1.0) + backslash (1.7)
        let r1 = native_matrix.map(|m| &m.row1).unwrap_or(if cyrillic { &RU_ROW1 } else { &EN_ROW1 });
        let mut w1 = Vec::with_capacity(14);
        w1.push(1.5);
        w1.extend(r1.iter().map(|k| k.2));
        let x1 = row(y, key_h, &w1, &[(0, 0.07), (13, 0.082)]);
        push_cap(
            Id::unique(("bp-osk-k", 1usize, 0usize)),
            x1[0],
            if steam_skin { "Tab" } else if draft { t!("End") } else if shift { "⇧ Tab" } else { "Tab" },
            None,
            None,
            if shift { CapStyle::ActiveModifier } else { CapStyle::Modifier },
            KeyOp::Action(if draft && !steam_skin { OverlayAction::End } else { OverlayAction::Tab }),
            (!draft).then_some(KeyOp::Action(OverlayAction::BackTab)),
            (!draft).then_some("⇧ Tab"),
        );
        for (ci, (lo, hi, _)) in r1.iter().enumerate() {
            let (lo, hi) = if steam_skin && pinyin_enabled {
                match ci { 10 => ("「", "『"), 11 => ("」", "』"), 12 => ("、", "|"), _ => (*lo, *hi) }
            } else { (*lo, *hi) };
            let (prim, sec) = legends(lo, hi);
            let show_sec = lo.chars().next().is_some_and(|c| !c.is_alphabetic());
            let op = KeyOp::Action(OverlayAction::Char(first_char(prim)));
            let sec_op = (first_char(sec) != first_char(prim)).then(|| KeyOp::Action(OverlayAction::Char(first_char(sec))));
            push_cap(Id::unique(("bp-osk-k", 1usize, ci + 1)), x1[ci + 1], prim, show_sec.then_some(sec), None, CapStyle::Char, op, sec_op, Some(sec));
        }
        y += key_h + gap;

        // Row 2: Caps (1.8, L3) + 11 keys (a..l ; ') + Go/Submit (2.4, R2) -> home key ('g'/'п') is col 5
        let r2 = native_matrix.map(|m| &m.row2).unwrap_or(if cyrillic { &RU_ROW2 } else { &EN_ROW2 });
        let mut w2 = Vec::with_capacity(13);
        w2.push(1.8);
        w2.extend(std::iter::repeat_n(1.0, 11));
        w2.push(2.4);
        let x2 = row(y, key_h, &w2, &[(0, 0.094), (12, 0.117)]);
        push_cap(
            Id::unique(("bp-osk-k", 2usize, 0usize)),
            x2[0],
            if steam_skin { &steam_caps } else { t!("Caps") },
            None,
            Some("L3"),
            if caps_lock { CapStyle::ActiveModifier } else { CapStyle::Modifier },
            KeyOp::ToggleCaps,
            None,
            None,
        );
        for (ci, (lo, hi)) in r2.iter().enumerate() {
            let (prim, sec) = legends(lo, hi);
            let show_sec = lo.chars().next().is_some_and(|c| !c.is_alphabetic());
            let op = KeyOp::Action(OverlayAction::Char(first_char(prim)));
            let sec_op = (first_char(sec) != first_char(prim)).then(|| KeyOp::Action(OverlayAction::Char(first_char(sec))));
            push_cap(Id::unique(("bp-osk-k", 2usize, ci + 1)), x2[ci + 1], prim, show_sec.then_some(sec), None, CapStyle::Char, op, sec_op, Some(sec));
        }
        // A Steam key legend describes the key, not the owner's action. IME
        // composition still controls Submit dispatch and accent, not its caption.
        let submit_label = if steam_skin {
            &steam_enter
        } else {
            commit_label.unwrap_or(go_label)
        };
        push_cap(
            submit_key_id(),
            x2[12],
            submit_label,
            None,
            Some("R2"),
            if steam_skin && preset == OskThemePreset::SteamDeckDefault && !composing {
                CapStyle::Modifier
            } else {
                CapStyle::Accent
            },
            KeyOp::Action(OverlayAction::Submit),
            None,
            None,
        );
        y += key_h + gap;

        // Row 3: Shift (2.6, L2) + 10 keys + Shift (2.6, L2)
        let r3 = native_matrix.map(|m| &m.row3).unwrap_or(if cyrillic { &RU_ROW3 } else { &EN_ROW3 });
        let mut w3 = Vec::with_capacity(12);
        w3.push(2.6);
        w3.extend(std::iter::repeat_n(1.0, 10));
        w3.push(2.6);
        let x3 = row(y, key_h, &w3, &[(0, 0.14), (11, 0.14)]);
        let shift_style = if screen_shift_cycle {
            match shift_visual {
                SteamOskShiftVisual::Idle => CapStyle::Modifier,
                SteamOskShiftVisual::OneShot => CapStyle::OneShotShift,
                SteamOskShiftVisual::Locked => CapStyle::ActiveModifier,
            }
        } else if shift && !caps_lock {
            CapStyle::OneShotShift
        } else if shift {
            CapStyle::ActiveModifier
        } else {
            CapStyle::Modifier
        };
        push_cap(Id::unique(("bp-osk-k", 3usize, 0usize)), x3[0], if steam_skin { &steam_shift } else { "Shift" }, None, Some("L2"), shift_style, KeyOp::ToggleShift, None, None);
        for (ci, (lo, hi)) in r3.iter().enumerate() {
            let (lo, hi) = if steam_skin && pinyin_enabled {
                match ci { 7 => ("，", "<"), 8 => ("。", ">"), 9 => ("/", "?"), _ => (*lo, *hi) }
            } else { (*lo, *hi) };
            let (prim, sec) = legends(lo, hi);
            let show_sec = lo.chars().next().is_some_and(|c| !c.is_alphabetic());
            // Valve's Pinyin key face uses ASCII "?", even though this IME's
            // shifted punctuation must insert the Chinese fullwidth form.
            let input_char = |label: &str| {
                if steam_skin && pinyin_enabled && ci == 9 && label == "?" { '？' }
                else { first_char(label) }
            };
            let op = KeyOp::Action(OverlayAction::Char(input_char(prim)));
            let sec_op = (sec != prim).then(|| KeyOp::Action(OverlayAction::Char(input_char(sec))));
            push_cap(Id::unique(("bp-osk-k", 3usize, ci + 1)), x3[ci + 1], prim, show_sec.then_some(sec), None, CapStyle::Char, op, sec_op, Some(sec));
        }
        push_cap(Id::unique(("bp-osk-k", 3usize, 11usize)), x3[11], if steam_skin { &steam_shift } else { "Shift" }, None, Some("L2"), shift_style, KeyOp::ToggleShift, None, None);
        y += key_h + gap;

        Id::unique(("bp-osk-k", 2usize, 5usize))
    };

    // Row 4: Fn (1.2) + EN/RU (1.2) + Emoji (1.3) + Space (4.9, Y) + Left (1.1, LB) + Right (1.1, RB) + Paste (2.1) + Hide (2.3, B)
    if !painted_steam_emoji_panel && steam_skin {
        use steam_osk::SteamOskUtilityIcon as Icon;
        let fixed = steam_bottom_fixed_columns(grid_w, gap_x, multi_ime);
        let columns = row(y, key_h, &vec![1.0; if multi_ime { 7 } else { 6 }], &fixed);
        let space_idx = if multi_ime { 2 } else { 1 };
        let extra = if in_steam_extra { KeyOp::SteamPage(SteamExtraPage::Keyboard) }
            else if direct_steam_extra { KeyOp::SteamPage(SteamExtraPage::Emoji) } else { KeyOp::ToggleEmoji };
        push_cap(SteamExtraPage::Emoji.entry_id(), columns[0], "", None, None,
            CapStyle::UtilityIcon(Icon::Emoji), extra, None, None);
        if multi_ime {
            push_cap(Id::unique(("bp-osk-k", 4usize, 1usize)), columns[1], "", None, None,
                CapStyle::UtilityIcon(Icon::Globe), KeyOp::ToggleLang, None, None);
        }
        push_cap(Id::unique(("bp-osk-k", 4usize, 2usize)), columns[space_idx], "", None, Some("Y"),
            CapStyle::Char, KeyOp::Action(OverlayAction::Char(' ')), None, None);
        for (column, id, left) in [(space_idx+1, 3usize, true), (space_idx+2, 4usize, false)] {
            let (icon, primary, secondary) = steam_arrow_pair(left, shift);
            // One real cap per column: tap horizontal, long-press secondary vertical,
            // and Shift selects the vertical operation outright. No four tiny hitboxes.
            push_cap(Id::unique(("bp-osk-k", 4usize, id)), columns[column], "", None, None,
                CapStyle::UtilityIcon(icon), KeyOp::Action(primary), secondary.map(KeyOp::Action),
                secondary.map(|_| if left { "\u{2191}" } else { "\u{2193}" }));
        }
        push_cap(Id::unique(("bp-osk-k", 4usize, 5usize)), columns[space_idx+3], &steam_paste, None, None,
            CapStyle::Modifier, KeyOp::Action(OverlayAction::Paste), None, None);
        push_cap(Id::unique(("bp-osk-k", 4usize, 6usize)), columns[space_idx+4], "", None, None,
            CapStyle::UtilityIcon(Icon::DismissKeyboard),
            if back_to_keyboard { KeyOp::SteamPage(SteamExtraPage::Keyboard) } else { KeyOp::Action(OverlayAction::Hide) }, None, None);
    } else if !painted_steam_emoji_panel {
    let w4: &[f32] = if multi_ime {
        &[1.2, 1.2, 1.3, 4.9, 1.1, 1.1, 2.1, 2.3]
    } else {
        &[1.2, 1.3, 6.1, 1.1, 1.1, 2.1, 2.3]
    };
    let fixed4: &[(usize, f32)] = if multi_ime {
        &[(0, 0.082), (1, 0.082), (2, 0.07), (4, 0.07), (5, 0.07), (6, 0.094), (7, 0.117)]
    } else {
        &[(0, 0.082), (1, 0.07), (3, 0.07), (4, 0.07), (5, 0.094), (6, 0.117)]
    };
    let x4 = row(y, key_h, w4, fixed4);
    let emoji_idx = if multi_ime { 2 } else { 1 };
    let space_idx = emoji_idx + 1;
    push_cap(
        Id::unique(("bp-osk-k", 4usize, 0usize)),
        x4[0],
        if draft { t!("Line start") } else { "Tools" },
        None,
        None,
        if master_bar { CapStyle::ActiveModifier } else { CapStyle::Utility },
        if draft { KeyOp::Action(OverlayAction::Home) } else { KeyOp::ToggleMasterBar },
        None,
        None,
    );
    if multi_ime {
        push_cap(
            Id::unique(("bp-osk-k", 4usize, 1usize)),
            x4[1],
            if pinyin_enabled { t!("Pinyin") } else { language.short_label() },
            next_lang_hint,
            None,
            if (cyrillic || pinyin_enabled || native_matrix.is_some()) && !emoji_mode && !in_steam_extra { CapStyle::ActiveModifier } else { CapStyle::Modifier },
            KeyOp::ToggleLang,
            None,
            None,
        );
    }
    push_cap(
        SteamExtraPage::Emoji.entry_id(),
        x4[emoji_idx],
        if in_steam_extra { "ABC" } else { t!("Emoji") },
        None,
        None,
        if emoji_mode || in_steam_extra { CapStyle::ActiveModifier } else { CapStyle::Modifier },
        if in_steam_extra { KeyOp::SteamPage(SteamExtraPage::Keyboard) }
        else if steam_extra_pages { KeyOp::SteamPage(SteamExtraPage::Emoji) }
        else { KeyOp::ToggleEmoji },
        None,
        None,
    );
    let space = x4[space_idx];
    push_cap(
        Id::unique(("bp-osk-k", 4usize, 2usize)),
        space,
        commit_label.unwrap_or_else(|| t!("Space")),
        None,
        Some("Y"),
        CapStyle::Char,
        KeyOp::Action(OverlayAction::Char(' ')),
        None,
        None,
    );
    push_cap(
        Id::unique(("bp-osk-k", 4usize, 3usize)),
        x4[space_idx + 1],
        if composing { t!("Previous") } else { "◀" },
        None,
        Some("LB"),
        CapStyle::Modifier,
        KeyOp::Action(OverlayAction::CaretLeft),
        None,
        None,
    );
    push_cap(
        Id::unique(("bp-osk-k", 4usize, 4usize)),
        x4[space_idx + 2],
        if composing { t!("Next") } else { "▶" },
        None,
        Some("RB"),
        CapStyle::Modifier,
        KeyOp::Action(OverlayAction::CaretRight),
        None,
        None,
    );
    push_cap(
        Id::unique(("bp-osk-k", 4usize, 5usize)),
        x4[space_idx + 3],
        if draft { t!("Select all") } else { t!("Paste") },
        None,
        None,
        CapStyle::Modifier,
        KeyOp::Action(if draft { OverlayAction::SelectAll } else { OverlayAction::Paste }),
        None,
        None,
    );
    push_cap(
        Id::unique(("bp-osk-k", 4usize, 6usize)),
        x4[space_idx + 4],
        if back_to_keyboard { t!("Back") } else if composing && !cancel_owner { t!("Cancel Pinyin") } else if draft { t!("Cancel") } else { t!("Hide") },
        None,
        Some(super::glyph_for(super::input::Press::B, true, super::input::swapped_ab()).0),
        CapStyle::Modifier,
        if back_to_keyboard { KeyOp::SteamPage(SteamExtraPage::Keyboard) } else { KeyOp::Action(OverlayAction::Hide) },
        None,
        None,
    );
    }

    // Reconcile a shorter page before drawing focus, not after the visible
    // rail has already been painted without its highlighted live target.
    let count = if emoji_mode { 0 } else { state.pinyin.candidates().len() };
    let candidate = |slot: usize| Id::unique(("bp-osk-pinyin", slot));
    let candidate_fallback = if count > 0 && state.focus.current == Some(candidate(1)) {
        Some(candidate(2))
    } else if count > 0 && (count + 2..=7).any(|i| state.focus.current == Some(candidate(i))) {
        Some(candidate(count + 1))
    } else {
        None
    };
    if let Some(target) = candidate_fallback
        && state.focus.current.is_some_and(|id| !state.focus.exists(id))
        && state.focus.exists(target)
    {
        state.focus.current = Some(target);
        state.focus.by_pointer = false;
    }
    if let Some((layout, preedit, limit, words, scale)) = steam_candidate_paint {
        let focused = state.focus.current.filter(|&id| state.focus.exists(id));
        let focus = focused.and_then(|id| {
            if id == candidate(1) {
                Some(CandidateBarFocus::Previous)
            } else if id == candidate(7) {
                Some(CandidateBarFocus::Next)
            } else {
                (0..words.len()).find(|&i| id == candidate(i + 2)).map(CandidateBarFocus::Word)
            }
        });
        let status = if preedit.is_empty() {
            CandidateBarStatus::Banner("")
        } else {
            CandidateBarStatus::Editing { spelling: &preedit, limit }
        };
        if let Some((bounds, notice)) = paint_candidate_bar(
            panel_ui.painter(), &layout, status, &words, 0, focus,
            state.pinyin.page(), state.pinyin.page_count(), scale,
        ) {
            // Read-only explanation for the compact warning badge; no key or
            // focus target is inserted into the existing candidate rail.
            panel_ui.interact(bounds, Id::unique("bp-osk-pinyin-limit"), egui::Sense::hover())
                .on_hover_text(notice);
        }
    }

    // Do not retain or dispatch a pointer/controller/trackpad event from an
    // unarmed frame. Rendering above stays live for the opening animation.
    if !armed {
        state.backspace_repeat = None;
        state.last_caps.clear();
        state.focus.pause_frame();
        return Vec::new();
    }
    if passive_offset.is_some() {
        state.set_launcher_osk_x_down(false);
        state.backspace_repeat = None;
        // Retain actual moving layout for visual/position checks, but do not
        // project inputs or carry a clipped target into a live release.
        state.last_caps.clear();
        state.last_caps.extend(caps.iter().filter(|c| cap_scope.preview_layout(c.rect))
            .map(|c| (c.id, c.rect)));
        state.focus.end(&[home_id], home_id);
        return Vec::new();
    }

    // Keep only the currently visible, registered targets. A clipped cap
    // cannot enter the previous-frame navigation map, trackpad hit testing,
    // or release-time dispatch after a scale/viewport change.
    let live_clip = panel.intersect(screen).intersect(panel_ui.clip_rect());
    // The disabled base under an accent popup still supplies its anchor
    // geometry for painting, but the popup's exclusive branch owns input.
    caps.retain(|cap| complete_cap(cap.rect, live_clip)
        && (popup_at_start || modifier_transition || state.focus.exists(cap.id)));
    // Observe the displayed alphabetic layout, not a post-paint Globe
    // transition, option preview, or the constructor's default.
    if steam_skin && !popup_at_start && !modifier_transition && !state.symbols && !state.emoji_mode
        && state.steam_extra_page == SteamExtraPage::Keyboard && panel_ui.is_enabled()
        && panel_ui.is_visible() && !ui.ctx().will_discard() && ui.ctx().current_pass_index() == 0
        && caps.iter().any(|cap| matches!(&cap.op, KeyOp::Action(OverlayAction::Char(c)) if c.is_alphabetic()))
    {
        state.record_settings_layout(i18n::language());
    }
    let live = |id| caps.iter().any(|cap| cap.id == id);
    let previous_caps = &state.last_caps;
    let held_live = |id| caps.iter().find(|cap| cap.id == id).is_some_and(|cap| {
        !default_steam || previous_caps.iter().any(|&(old, rect)| old == id && rect == cap.rect)
    });
    let mut retired_hold = false;
    if state.pointer_hold.is_some_and(|h| !held_live(h.id)) {
        state.pointer_hold = None;
        state.ignore_pointer_release = true;
        pointer_down_cap = None;
        retired_hold = true;
    }
    if state.confirm_hold.is_some_and(|h| !held_live(h.id) || input.dir.is_some()
        || (state.focus.current != Some(h.id)
            && (!input.confirm || matches!(h.primary, KeyOp::EmojiItem(_))))) {
        // A fresh second A tap can arrive before a release paint; keep the
        // ordinary character tap pair for the activation code below. A held
        // button with direction/focus movement is not such a pair.
        state.confirm_hold = None;
        // Do not erase an unrelated current A edge when its prior hold is
        // clipped. A release with no new edge has no current authority.
        if !input.confirm { state.confirm_down = false; }
        retired_hold = true;
    }
    for hold in &mut state.pad_holds {
        if hold.is_some_and(|h| !held_live(h.value.id)) {
            *hold = None;
            retired_hold = true;
        }
    }
    // A stale release cannot authorize Send. A distinct fresh edit, page
    // switch or Cancel remains owned by the current visible cap.
    if retired_hold && shortcut == Some(OverlayAction::Submit) {
        shortcut = None;
    }
    if op_triggered.is_some_and(|(id, _)| !live(id)) { op_triggered = None; }
    if pointer_down_cap.is_some_and(|id| !live(id)) { pointer_down_cap = None; }

    // Dual-trackpad projection: project touching fingers onto keys, trigger hover haptics on key transitions, paint hover & L/R reticles.
    let tp_paint = panel_ui.painter();
    let tp_sensitivity = state.prefs.trackpad_sensitivity_factor();
    let exact_pad_hit = default_steam && (composing || extra_page == SteamExtraPage::Emoji);
    let pad_frame_live = panel_ui.is_enabled() && panel_ui.is_visible() && !ui.is_sizing_pass()
        && !popup_at_start && !modifier_transition;
    let trigger_frame_live = pad_frame_live && ui.ctx().current_pass_index() == 0
        && !ui.ctx().will_discard() && !physical_draft;
    let haptic_strength = state.prefs.haptic_strength();
    let feedback = |side, kind| emit_osk_haptic(trigger_frame_live, haptic_strength, side, kind);
    let pad_pos = |idx, finger| visible_trackpad_pos(keys_rect, live_clip, idx, finger, tp_sensitivity);
    let pad_positions = [0, 1].map(|idx| pad_pos(idx, state.touchpads[idx]));
    let pad_sides = [client::HapticSide::Left, client::HapticSide::Right];
    let mut trigger_targets = [None; 2];
    for idx in 0..2usize {
        let finger = state.touchpads[idx];
        if pad_frame_live && let Some(pos) = pad_positions[idx] {
            let hovered = find_key_at(caps, pos, exact_pad_hit);
            let hovered_id = hovered.map(|c| c.id);
            // Reuse the very same mapped/highlighted cap (not a second
            // focus, coordinate estimate or closest stale target).
            if deferred_triggers[idx] && trigger_frame_live && let Some(cap) = hovered
                && state.focus.exists(cap.id)
            {
                trigger_targets[idx] = Some((cap.id, cap.op));
            }
            if hovered_id != state.last_hovered_key[idx] {
                if hovered_id.is_some() && state.effective_hover_haptics() {
                    feedback(pad_sides[idx], client::TouchpadHaptic::KeyCross);
                }
                state.last_hovered_key[idx] = hovered_id;
            }
            let reticle_accent = if steam_skin { osk_colors.key_accent } else { t.accent };
            if let Some(cap) = hovered {
                tp_paint.rect_stroke(
                    cap.rect.expand(1.5),
                    paint::radius(8.0 * s),
                    Stroke::new((2.0 * s).max(1.2), reticle_accent.gamma_multiply(0.85)),
                    StrokeKind::Outside,
                );
            }
            let radius = (15.0 * s).clamp(11.0, 22.0) * if finger.click { 0.85 } else { 1.0 };
            let reticle_fill = if finger.click { reticle_accent.gamma_multiply(0.45) } else { reticle_accent.gamma_multiply(0.20) };
            tp_paint.circle_filled(pos, radius, reticle_fill);
            tp_paint.circle_stroke(pos, radius, Stroke::new((2.0 * s).max(1.4), Color32::from_white_alpha(220)));
            tp_paint.text(
                pos,
                Align2::CENTER_CENTER,
                if idx == 0 { "L" } else { "R" },
                w::font_bold((11.0 * s).clamp(9.0, 14.0)),
                Color32::WHITE,
            );
        } else {
            state.last_hovered_key[idx] = None;
        }
    }

    // A live cursor with no highlighted cap retains the normal shortcut.
    // The late LT fallback must retire the old cap semantics just like
    // the pre-layout modifier branch; paint the new legends next frame.
    let trigger_targeted = trigger_targets.iter().any(Option::is_some);
    if trigger_frame_live && deferred_triggers[0] && !trigger_targeted && !deferred_triggers[1]
        && state.steam_extra_page == SteamExtraPage::Keyboard
    {
        state.fence_layer(ui.ctx());
        state.toggle_legacy_shift();
        state.last_caps.clear();
        state.last_caps.extend(caps.iter().map(|c| (c.id, c.rect)));
        play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
        state.focus.end(&[home_id], home_id);
        ui.ctx().request_repaint();
        return Vec::new();
    }
    if trigger_targeted && shortcut == Some(OverlayAction::Submit) {
        shortcut = None;
    } else if trigger_frame_live && deferred_triggers[1] && trigger_targets[1].is_none()
        && !trigger_targeted && !deferred_triggers[0]
        && !input.lt && !input.l3 && !input.x && !input.y && !input.lb && !input.rb
        && !input.confirm && input.dir.is_none()
    {
        shortcut = Some(OverlayAction::Submit);
    }

    let mut operations: Vec<(Id, KeyOp)> = Vec::new();

    // A pointer can stay down across a field change or a cancellation. Ignore
    // both the old hold and the click egui generates on its release.
    let (pressed, down, released) = ui.input(|i| (
        i.pointer.button_pressed(egui::PointerButton::Primary),
        i.pointer.primary_down(),
        i.pointer.button_released(egui::PointerButton::Primary),
    ));
    let pointer_scrolled = osk_pointer_scrolled(&panel_ui);
    let mut asset_page_turn = None;
    if let (Some(grid), Some(snapshot)) = (owned_grid, owned_snapshot)
        && panel_ui.is_enabled() && !popup_at_start && !modifier_transition
        && panel_ui.ctx().current_pass_index() == 0 && !panel_ui.ctx().will_discard()
    {
        let grid = grid.intersect(live_clip);
        let pointer = panel_ui.input(|i| i.pointer.interact_pos());
        let contains = grid.is_positive() && panel_ui.rect_contains_pointer(grid);
        if pointer_scrolled {
            state.owned_asset_drag = None;
            if contains {
                // Raw wheel input is one page request, not a smooth-tail
                // event that could advance more pages after the edge.
                let delta = panel_ui.input(|i| i.raw.events.iter().fold(egui::Vec2::ZERO, |sum, event| {
                    if let egui::Event::MouseWheel { delta, .. } = event { sum + *delta } else { sum }
                }));
                asset_page_turn = own_inventory_page_direction(delta, f32::EPSILON);
            }
        } else if pressed && !released && contains {
            state.owned_asset_drag = pointer.map(|pos| (snapshot, grid, pos));
        } else if released {
            let capture = state.owned_asset_drag.take();
            if !pressed && !state.ignore_pointer_release
                && let (Some((prior, clip, start)), Some(end)) = (capture, pointer)
                && prior == snapshot && clip == grid && grid.contains(end)
            {
                asset_page_turn = own_inventory_page_direction(end - start, 24.0 * s);
            }
        } else if !down || pressed {
            state.owned_asset_drag = None;
        }
    } else {
        state.owned_asset_drag = None;
    }
    if pointer_scrolled {
        let retiring = pressed || down || released || state.pointer_hold.is_some()
            || state.emoji_pointer_nav.is_some();
        state.pointer_hold = None;
        state.emoji_pointer_nav = None;
        pointer_down_cap = None;
        if retiring {
            state.ignore_pointer_release = true;
            if shortcut == Some(OverlayAction::Submit) { shortcut = None; }
        }
        if let Some((id, _)) = op_triggered
            && ui.ctx().read_response(id).is_some_and(|r| r.clicked())
        {
            op_triggered = None;
        }
    }
    // A retired touch can no longer click its old cap, but a simultaneous
    // RT must not confirm a replacement draft under that same stale gesture.
    // egui may batch an old release and fresh press into one UI frame.
    // A new press alone clears the fence; a mixed frame does not prove
    // the old release belongs to the new owner. Retire both conservatively.
    let game_layer = state.game_layer_back_cancels();
    let stale_pointer = (pointer_scrolled && (pressed || down || released))
        || (state.ignore_pointer_release && (!pressed || ((game_layer || in_steam_extra) && released)));
    let retired_game_touch = game_layer && stale_pointer && (down || released);
    let mut retired_extra_touch = in_steam_extra && stale_pointer && (down || released);
    let retired_popup_touch = state.extended_release_fence && (down || released)
        && (!pressed || released);
    if state.extended_release_fence && (!down || (pressed && !released)) {
        state.extended_release_fence = false;
    }
    if state.ignore_pointer_release {
        state.ignore_pointer_release = down && stale_pointer;
        if stale_pointer {
            pointer_down_cap = None;
            if let Some((id, _)) = op_triggered && ui.ctx().read_response(id).is_some_and(|r| r.clicked()) {
                op_triggered = None;
            }
        }
    }
    // The candidate rail's generic pointer witness validates projected
    // geometry, not the native contact that produced it. Native touches
    // must also keep the same finger, page/owner and visible cap.
    let native_candidate_down = pointer_down_cap.filter(|&id| candidate_rail_id(id));
    let native_candidate_click = op_triggered.and_then(|(id, _)| {
        (candidate_rail_id(id) && ui.ctx().read_response(id).is_some_and(|r| r.clicked()))
            .then_some(id)
    });
    let candidate_view = candidate_semantic_view(state);
    let candidate_frame = panel_ui.ctx().cumulative_frame_nr();
    let retired_candidate_touch = if steam_skin {
        panel_ui.input(|i| guard_native_candidate_touch(
            &mut state.native_candidate_press, candidate_frame,
            candidate_view, caps, cap_scope,
            !stale_pointer && !popup_at_start && !modifier_transition && !pointer_scrolled
                && !input.confirm && input.dir.is_none(),
            &i.raw.events, pressed, down, released, native_candidate_down, native_candidate_click,
        ))
    } else {
        state.native_candidate_press = None;
        false
    };
    if retired_candidate_touch {
        state.discard_presses();
        state.cancel_confirm();
        pointer_down_cap = None;
        op_triggered = None;
    }
    // Emoji navigation tabs and page arrows have a semantic, visible
    // press/release owner. A retained egui response can lag the new page
    // (or its first layout pass); require press and release on the same
    // exact current cap, never replay a click across page/owner changes.
    let nav_cap = |cap: &RenderedCap| matches!(cap.op, KeyOp::EmojiCategory(_) | KeyOp::EmojiPage(_));
    let nav_hit = || {
        let mut hits = caps.iter().filter(|cap| nav_cap(cap)
            && cap.rect.intersect(panel_ui.clip_rect()).is_positive()
            && panel_ui.rect_contains_pointer(cap.rect.intersect(panel_ui.clip_rect())));
        let cap = hits.next()?;
        hits.next().is_none().then_some((cap.id, cap.rect, cap.op))
    };
    let prior_nav = state.emoji_pointer_nav;
    let mut retired_nav = false;
    if !in_steam_extra || !panel_ui.is_enabled() || stale_pointer || popup_at_start
        || modifier_transition || pointer_scrolled || (pressed && released)
        || (prior_nav.is_some() && (input.dir.is_some() || input.confirm))
    {
        retired_nav = prior_nav.is_some() && (down || released);
        state.emoji_pointer_nav = None;
    } else if pressed {
        let fresh_nav = nav_hit();
        if let Some((id, rect, _)) = fresh_nav {
            if emoji_contact_within(&panel_ui, rect, true) && prior_nav.is_none() {
                state.emoji_pointer_nav = Some((id, rect));
            } else {
                state.emoji_pointer_nav = None;
                retired_nav = true;
            }
        } else {
            retired_nav = prior_nav.is_some();
            state.emoji_pointer_nav = None;
        }
    } else if released {
        let captured = state.emoji_pointer_nav.take();
        if let Some((id, rect, op)) = nav_hit()
            && captured == Some((id, rect)) && emoji_contact_within(&panel_ui, rect, false)
        {
            op_triggered = Some((id, op));
        } else {
            retired_nav = captured.is_some();
            if op_triggered.is_some_and(|(_, op)| matches!(op, KeyOp::EmojiCategory(_) | KeyOp::EmojiPage(_))) {
                op_triggered = None;
            }
        }
    } else if down {
        if let Some((id, rect)) = prior_nav
            && (nav_hit().map(|(id, rect, _)| (id, rect)) != Some((id, rect))
                || !emoji_contact_within(&panel_ui, rect, false))
        {
            state.emoji_pointer_nav = None;
            retired_nav = true;
        }
    } else {
        state.emoji_pointer_nav = None;
    }
    // A retired rail/page gesture owns its release even if the new scale's
    // rect or a different cap receives an egui response, or RT is concurrent.
    if retired_nav {
        state.ignore_pointer_release |= down;
        retired_extra_touch = true;
        pointer_down_cap = None;
        op_triggered = None;
    }
    // Long-press emoji is an indivisible secondary item, not a drag-to-select
    // edit. The existing held_live geometry check handles relayout; also
    // retire a finger leaving its cap before the long-press threshold.
    if state.pointer_hold.is_some_and(|hold| matches!(hold.primary, KeyOp::EmojiItem(_))
        && caps.iter().find(|cap| cap.id == hold.id).is_none_or(|cap|
            !emoji_contact_within(&panel_ui, cap.rect, false)
                || (down && !panel_ui.rect_contains_pointer(cap.rect))))
    {
        state.pointer_hold = None;
        state.ignore_pointer_release |= down;
        retired_extra_touch |= down || released;
        pointer_down_cap = None;
        op_triggered = None;
    }
    // Mixed/retired pointer edges cannot activate even a retained nav response.
    if released && (stale_pointer || popup_at_start || modifier_transition || pointer_scrolled || pressed)
        && op_triggered.is_some_and(|(_, op)| matches!(op, KeyOp::EmojiCategory(_) | KeyOp::EmojiPage(_)))
    {
        op_triggered = None;
    }
    // Remember only an actual current, armed Cancel capture, after the
    // stale-pointer fence above. If a drag ends outside the cap, suppress
    // competing actions through that release without inventing a Cancel click.
    let capture_cancel = game_layer || (state.cancel_owner && physical_draft) || state.game_cancel_pointer_pending;
    let game_cancel_down = capture_cancel && pointer_down_cap.is_some_and(|id| {
        caps.iter().any(|cap| cap.id == id && matches!(cap.op,
            KeyOp::Action(OverlayAction::Hide | OverlayAction::Escape)))
    });
    let previous_cancel = state.game_cancel_pointer_pending;
    // The previous gesture's release remains exclusive even if a new
    // touch also begins in this frame. Carry only the new actual Cancel
    // capture (or a still-held old one) into the next frame.
    let game_cancel_gesture = capture_cancel && (game_cancel_down
        || (previous_cancel && (released || (!pressed && down))));
    state.game_cancel_pointer_pending = capture_cancel && down
        && (game_cancel_down || (previous_cancel && !pressed && !released));

    // Official Backspace repeats independently of the accent/secondary
    // hold machines. Only a fresh edge on the exact visible key arms it.
    let can_repeat = steam_skin && !cancel_owner && !physical_draft
        && !deferred_triggers.into_iter().any(|pending| pending)
        && !popup_at_start && !modifier_transition && !retired_popup_touch
        && !pointer_scrolled && input.dir.is_none()
        && !input.lt && !input.l3 && !input.y && !input.lb && !input.rb && !input.rt
        && state.preedit_edit_frame != Some(ui.ctx().cumulative_frame_nr());
    let can_repeat_backspace = can_repeat && !input.x;
    let fresh_launcher_x = std::mem::take(&mut state.launcher_x_fresh);
    let backspace_cap = |id| caps.iter().find(|c| c.id == id && matches!(c.op, KeyOp::Action(OverlayAction::Backspace)));
    let pointer_pos = ui.input(|i| i.pointer.interact_pos());
    // A competing press can own a key before its primary/secondary action fires.
    // Snapshot pending edges before the pointer, confirm and pad holds are drained.
    let pointer_editing = (pressed || down || released)
        && (pointer_down_cap.is_some()
            || pointer_pos.is_some_and(|pos| live_clip.contains(pos))
            || state.pointer_hold.is_some()
            || game_cancel_gesture);
    let confirm_editing = input.confirm || state.confirm_down || state.confirm_hold.is_some();
    let pad_editing = [0usize, 1].map(|side| {
        state.touchpads[side].click
            || state.pad_holds[side].is_some()
            || state.pad_clicks.iter().any(|&(index, _)| index == side)
    });
    let any_pad_editing = pad_editing[0] || pad_editing[1];
    let mut repeat_start = None;
    let mut repeat_conflict = false;
    let mut offer_repeat = |hold| {
        if repeat_start.replace(hold).is_some() { repeat_conflict = true; }
    };
    if pressed && !released {
        state.backspace_pointer_release = false;
    }
    let suppress_backspace_release = state.backspace_pointer_release && released;
    if !down { state.backspace_pointer_release = false; }
    if suppress_backspace_release && !input.confirm
        && op_triggered.is_some_and(|(_, op)| matches!(op, KeyOp::Action(OverlayAction::Backspace)))
    {
        op_triggered = None;
    }
    if can_repeat_backspace && pressed && down && !released && !stale_pointer
        && let Some(cap) = pointer_down_cap.and_then(|id| backspace_cap(id))
        && pointer_pos.is_some_and(|pos| cap.rect.contains(pos))
    {
        state.backspace_pointer_release = true;
        operations.push((cap.id, cap.op));
        // A pointer press commits now, not again on its eventual release.
        if op_triggered.is_some_and(|(id, op)| id == cap.id && matches!(op, KeyOp::Action(OverlayAction::Backspace))) { op_triggered = None; }
        offer_repeat(BackspaceRepeat::new(BackspaceOrigin::Pointer, cap, composing, now));
    }

    // Native extended-letter contact proof is additional to the existing
    // projected primary gesture. Only the ordinary already-authorized Steam
    // keyboard may slide; protected/game/legacy owners keep their policy.
    let native_view = state.active_target.filter(|_| default_steam && !state.cancel_owner
        && !state.game_layer_back_cancels()).map(|owner| NativeExtendedView {
        owner, viewport: ui.ctx().viewport_id(),
        layout: Id::new(((state.current_language(), state.native_layout_revision, state.pinyin.revision()),
            (state.shift, state.shift_locked, state.caps, state.symbols),
            (state.master_bar, state.fn_keys_page, state.steam_extra_page as u8),
            state.opened_at.map(f64::to_bits))),
        cap_clip: panel_ui.clip_rect(), surface_clip: cap_scope.surface_clip,
    });
    let native_frame = ui.ctx().cumulative_frame_nr();
    let native_armed = native_view.is_some() && armed && ui.is_enabled() && ui.is_visible()
        && !ui.ctx().will_discard() && !native_extended_competing
        && !physical_draft && !pointer_scrolled && !any_pad_editing && !confirm_editing;
    let mut native_extended_rejected = false;
    if !popup_at_start {
        let projected_click = op_triggered.and_then(|(id, _)| {
            ui.ctx().read_response(id).is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))
                .then_some(id)
        });
        if let Some(mut capture) = state.native_extended_touch.take() {
            let live = native_armed && !stale_pointer
                && native_view.is_some_and(|view| capture.current_anchor(view, caps))
                && capture.strip.is_none();
            if !live {
                native_extended_rejected = true;
            } else {
                let edge = ui.input(|i| capture.advance(native_frame, &i.raw.events, pressed, down, released));
                match edge {
                    NativeExtendedEdge::Held if pointer_down_cap == Some(capture.anchor) => {
                        state.native_extended_touch = Some(capture);
                    }
                    NativeExtendedEdge::End(_) if projected_click == Some(capture.anchor) => {
                        // A genuine short native tap retains the existing
                        // same-cap short character path, never a variant.
                    }
                    _ => native_extended_rejected = true,
                }
            }
        } else if let Some(view) = native_view {
            let native_start = ui.input(|i| i.raw.events.iter().any(|event| matches!(event,
                egui::Event::Touch { phase: egui::TouchPhase::Start, pos, .. }
                    if caps.iter().any(|cap| cap.extended_base.is_some()
                        && complete_cap(cap.rect, view.cap_clip) && cap.rect.contains(*pos)))));
            if native_start {
                let candidate = pointer_down_cap.or(projected_click).and_then(|id| caps.iter().find(|cap|
                    cap.id == id && cap.extended_base.is_some() && cap_scope.live(cap.rect)));
                let mut short_tap = false;
                if native_armed && !stale_pointer && let Some(cap) = candidate {
                    short_tap = pressed && released && projected_click == Some(cap.id)
                        && ui.input(|i| NativeExtendedTouch::same_batch_short_tap(cap, &i.raw.events));
                    if !short_tap {
                        state.native_extended_touch = ui.input(|i| NativeExtendedTouch::begin(
                            view, cap, &i.raw.events, native_frame, pressed, down, released));
                    }
                }
                native_extended_rejected = !short_tap && state.native_extended_touch.is_none();
            }
        }
        if native_extended_rejected {
            state.discard_presses();
            state.cancel_confirm();
            state.extended_release_fence = true;
            pointer_down_cap = None;
            op_triggered = None;
            operations.clear();
            shortcut = None;
        }
    }

    // Pointer / touch long-press state machine.
    let mut suppress_pointer_click = native_extended_rejected;
    // Restrict the new late-release behavior to the ordinary, owner-bound
    // Steam dual-character face; leave accent/emoji/controller/pad holds alone.
    let symbol_scope = native_view.filter(|_| !state.preview_only
        && !state.symbols && !emoji_mode && !in_steam_extra);
    let symbol_view = symbol_scope.filter(|_| native_armed && !stale_pointer
        && !popup_at_start && !modifier_transition);
    let mut symbol_release = false;
    if let Some(hold) = state.pointer_hold.as_mut()
        && let Some(witness) = hold.symbol_pointer.as_mut()
    {
        let current = caps.iter().find(|cap| cap.id == hold.id
            && cap.extended_base.is_none()
            && matches!((cap.op, cap.secondary_op, hold.primary, hold.secondary),
                (KeyOp::Action(OverlayAction::Char(a)), Some(KeyOp::Action(OverlayAction::Char(b))),
                 KeyOp::Action(OverlayAction::Char(c)), KeyOp::Action(OverlayAction::Char(d)))
                 if a == c && b == d));
        let live = symbol_view.zip(current).is_some_and(|(view, cap)| {
            cap_scope.live(cap.rect)
                && (released || pointer_down_cap == Some(hold.id))
                && witness.advance(view, &panel_ui, cap.rect, native_frame, pressed, down, released)
        });
        if !live {
            state.pointer_hold = None;
            state.ignore_pointer_release |= down;
            pointer_down_cap = None;
            suppress_pointer_click = true;
            retired_hold = true;
            if shortcut == Some(OverlayAction::Submit) { shortcut = None; }
        } else {
            symbol_release = released;
        }
    }
    if let Some(down_id) = pointer_down_cap {
        let same = state.pointer_hold.as_ref().is_some_and(|h| h.id == down_id);
        if !same {
            let mut rejected_symbol = false;
            state.pointer_hold = caps
                .iter()
                .find(|c| c.id == down_id)
                .and_then(|c| {
                    let sec = c.secondary_op.or_else(|| c.extended_base.map(|_| c.op))?;
                    let symbol_pointer = if symbol_scope.is_some()
                        && c.extended_base.is_none()
                        && matches!((c.op, sec), (KeyOp::Action(OverlayAction::Char(_)),
                            KeyOp::Action(OverlayAction::Char(_))))
                    {
                        let capture = symbol_view.filter(|_| pressed && !released && down)
                            .and_then(|view| SymbolPointerWitness::begin(view, &panel_ui, c.rect, native_frame));
                        if capture.is_none() { rejected_symbol = true; return None; }
                        capture
                    } else { None };
                    Some(HoldState {
                        id: c.id,
                        primary: c.op,
                        secondary: sec,
                        extended_base: c.extended_base,
                        started_at: now,
                        long_fired: false,
                        symbol_pointer,
                    })
                });
            if rejected_symbol {
                state.ignore_pointer_release |= down;
                pointer_down_cap = None;
                suppress_pointer_click = true;
                retired_hold = true;
                if shortcut == Some(OverlayAction::Submit) { shortcut = None; }
            }
        }
        let mut open_ext_from_pointer: Option<(Id, Rect, char)> = None;
        if let Some(hold) = state.pointer_hold.as_mut() {
            let threshold = if hold.extended_base.is_some() {
                EXTENDED_KEY_LONG_PRESS_SECS
            } else {
                LONG_PRESS_SECS
            };
            let elapsed = now - hold.started_at;
            if !hold.long_fired && now >= hold.started_at + threshold {
                hold.long_fired = true;
                if let Some(base_ch) = hold.extended_base
                    && let Some(cap) = caps.iter().find(|c| c.id == hold.id)
                {
                    open_ext_from_pointer = Some((hold.id, cap.rect, base_ch));
                } else {
                    operations.push((hold.id, hold.secondary));
                }
                feedback(client::HapticSide::Both, client::TouchpadHaptic::LongPress);
            } else if !hold.long_fired {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((threshold - elapsed).max(0.016)));
            }
        }
        if let Some((anchor_id, anchor_rect, base_ch)) = open_ext_from_pointer {
            state.open_extended_popup(anchor_id, anchor_rect, base_ch);
            ui.ctx().request_repaint();
        }
    } else if let Some(hold) = state.pointer_hold.take() {
        if hold.long_fired {
            suppress_pointer_click = true;
        } else if symbol_release && now.is_finite()
            && now >= hold.started_at + LONG_PRESS_SECS {
            // The original press is still proven on this exact current face.
            // Dispatch the same secondary op as a retained threshold frame;
            // suppress even a simultaneous egui-generated primary click.
            operations.push((hold.id, hold.secondary));
            suppress_pointer_click = true;
            feedback(client::HapticSide::Both, client::TouchpadHaptic::LongPress);
        }
    }

    // Controller A / pointer click activation.
    if let Some((id, op)) = op_triggered {
        if can_repeat_backspace && input.confirm && state.confirm_down
            && state.focus.current == Some(id)
            && let Some(cap) = backspace_cap(id)
        {
            offer_repeat(BackspaceRepeat::new(BackspaceOrigin::Confirm, cap, composing, now));
        }
        if input.confirm && state.confirm_down {
            if let Some(cap) = caps.iter().find(|c| c.id == id)
                && let Some(sec) = cap.secondary_op.or_else(|| cap.extended_base.map(|_| op))
            {
                // Rapid controller taps can activate a second cap before a
                // release frame is polled; commit the previous unfired primary
                // (mirroring pad_holds) so letters like `d` -> `a` never drop.
                if let Some(prev) = state.confirm_hold.take()
                    && !prev.long_fired
                    && prev.id != id
                {
                    operations.push((prev.id, prev.primary));
                }
                let threshold = if cap.extended_base.is_some() {
                    EXTENDED_KEY_LONG_PRESS_SECS
                } else {
                    LONG_PRESS_SECS
                };
                state.confirm_hold = Some(HoldState {
                    id,
                    primary: op,
                    secondary: sec,
                    extended_base: cap.extended_base,
                    started_at: now,
                    long_fired: false,
                    symbol_pointer: None,
                });
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(threshold));
            } else {
                // Non-hold activation (e.g. Candidate/Submit/ToggleLang/Space):
                // flush an unfired prior character tap unless we are cancelling
                // or switching layouts, which atomically discards pending holds.
                if let Some(prev) = state.confirm_hold.take()
                    && !prev.long_fired
                    && !matches!(
                        op,
                        KeyOp::ToggleLang
                            | KeyOp::ToggleEmoji
                            | KeyOp::SteamPage(_)
                            | KeyOp::Action(OverlayAction::Hide | OverlayAction::Escape)
                    )
                {
                    operations.push((prev.id, prev.primary));
                }
                operations.push((id, op));
            }
        } else if !suppress_pointer_click {
            operations.push((id, op));
        }
    }

    // Controller A long-press progression / release.
    if let Some(mut hold) = state.confirm_hold {
        if state.confirm_down {
            let threshold = if hold.extended_base.is_some() {
                EXTENDED_KEY_LONG_PRESS_SECS
            } else {
                LONG_PRESS_SECS
            };
            let elapsed = now - hold.started_at;
            if !hold.long_fired && elapsed >= threshold {
                hold.long_fired = true;
                if let Some(base_ch) = hold.extended_base
                    && let Some(cap) = caps.iter().find(|c| c.id == hold.id)
                {
                    state.open_extended_popup(hold.id, cap.rect, base_ch);
                    ui.ctx().request_repaint();
                } else {
                    operations.push((hold.id, hold.secondary));
                }
                feedback(client::HapticSide::Both, client::TouchpadHaptic::LongPress);
            } else if !hold.long_fired {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((threshold - elapsed).max(0.016)));
            }
            state.confirm_hold = Some(hold);
        } else {
            state.confirm_hold = None;
            if !hold.long_fired {
                operations.push((hold.id, hold.primary));
            }
        }
    }

    // Dual-trackpad rising clicks & long-press holds.
    let pad_shine = steam_skin && !cancel_owner && osk_colors.reference_action_label
        && !is_reduced_motion(ui.ctx(), state) && ui.is_visible();
    let conflicting_pad = !state.pad_clicks.is_empty() || state.pad_holds.iter().any(Option::is_some)
        || state.touchpads.iter().any(|finger| finger.click);
    // The ordinary reduced-motion launcher is already armed on its first
    // cold sizing pass. CapScope registers its measured current visible
    // targets deliberately, even though the child has no live egui pointer
    // response yet. A completed physical pad tap can use that existing
    // contract; a hold, repeat, trigger or protected/retired owner cannot.
    let cold_completed_pad_tap = default_steam && is_reduced_motion(ui.ctx(), state) && armed
        && !state.cancel_owner && !state.game_layer_back_cancels()
        && ui.is_sizing_pass() && ui.ctx().current_pass_index() == 0
        && state.opened_at == Some(now) && state.last_caps.is_empty()
        && cap_scope.eligible && !popup_at_start && !modifier_transition
        && !physical_draft && !composing && extra_page == SteamExtraPage::Keyboard
        && !retired_hold && !retired_popup_touch && !stale_pointer
        && !pointer_editing && !confirm_editing && input.dir.is_none()
        && operations.is_empty() && shortcut.is_none()
        && state.pad_clicks.len() == 1 && state.pad_holds.iter().all(Option::is_none)
        && state.touchpads.iter().all(|finger| !finger.down && !finger.click);
    let stayed_on_cap = |side, rect: Rect, trail: Option<Rect>| trail.is_none_or(|trail|
        [trail.min,trail.max].iter().all(|pt| {
            let pos = project_trackpad_pos_with_sensitivity(keys_rect,side,pt.x,pt.y,tp_sensitivity);
            live_clip.contains(pos) && rect.contains(pos)
        }));
    for (index, press) in state.pad_clicks.drain(..) {
        let cold_tap = !pad_frame_live && cold_completed_pad_tap && press.released;
        if (!pad_frame_live && !cold_tap) || !press.value.click {
            continue;
        }
        let Some(cap) = pad_pos(index, press.value).and_then(|pos| find_key_at(caps, pos, exact_pad_hit))
        else { continue; };
        // Only one already completed ordinary character edit, from the
        // exact current complete registered cap. No cold Submit, B, page
        // switch, new hold or backspace/repeat grant. The queue is drained
        // exactly once, so a later pass cannot replay the tap.
        if cold_tap && !(cap_scope.live(cap.rect) && state.focus.exists(cap.id)
            && matches!(cap.op, KeyOp::Action(OverlayAction::Char(_)))) {
            continue;
        }
        if !stayed_on_cap(index, cap.rect, press.trail) {
            retired_hold = true;
            if shortcut == Some(OverlayAction::Submit) { shortcut = None; }
            continue;
        }
        let held = !press.released && state.touchpads[index].click && pad_positions[index].is_some();
        if !press.released && !held {
            continue;
        }
        // A valid lift belongs to its original cap, never to the latest
        // contact in this batch. Flush it before starting the next press.
        if state.pad_holds[index].is_some_and(|prev| prev.released)
            && let Some(prev) = state.pad_holds[index].take()
            && !prev.value.long_fired
        {
            if caps.iter().any(|c| c.id == prev.value.id && stayed_on_cap(index,c.rect,prev.trail)) {
                operations.push((prev.value.id, prev.value.primary));
            } else {
                retired_hold = true;
                if shortcut == Some(OverlayAction::Submit) { shortcut = None; }
            }
        }
        state.focus.current = Some(cap.id);
        feedback(pad_sides[index], client::TouchpadHaptic::PressClick);
        if pad_shine && state.extended_popup.is_none() && cap.rect.intersect(ui.clip_rect()).is_positive() {
            state.launcher_key_shine = Some((cap.id, now));
            // The pad is resolved after the cap paint; show the first sample next frame.
            ui.ctx().request_repaint();
        }
        if held && can_repeat_backspace && matches!(cap.op, KeyOp::Action(OverlayAction::Backspace)) {
            offer_repeat(BackspaceRepeat::new(BackspaceOrigin::Pad(index), cap, composing, now));
        }
        if held && let Some(sec) = cap.secondary_op {
            state.pad_holds[index] = Some(PadPress::held(HoldState {
                id: cap.id,
                primary: cap.op,
                secondary: sec,
                extended_base: None,
                started_at: now,
                long_fired: false,
                symbol_pointer: None,
            }));
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(LONG_PRESS_SECS));
        } else {
            operations.push((cap.id, cap.op));
        }
    }
    for idx in 0..2usize {
        if let Some(press) = state.pad_holds[idx].take() && pad_frame_live {
            let mut hold = press.value;
            if !caps.iter().any(|cap| cap.id == hold.id && stayed_on_cap(idx, cap.rect, press.trail)
                && (press.released || pad_positions[idx].is_some_and(|pos| cap.rect.contains(pos)))) {
                retired_hold=true;
                if shortcut==Some(OverlayAction::Submit){shortcut=None;}
                continue;
            }
            if press.released {
                if !hold.long_fired {
                    operations.push((hold.id, hold.primary));
                }
            } else if state.touchpads[idx].click && pad_positions[idx].is_some() {
                let elapsed = now - hold.started_at;
                if !hold.long_fired && elapsed >= LONG_PRESS_SECS {
                    hold.long_fired = true;
                    operations.push((hold.id, hold.secondary));
                    feedback(pad_sides[idx], client::TouchpadHaptic::LongPress);
                } else if !hold.long_fired {
                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((LONG_PRESS_SECS - elapsed).max(0.016)));
                }
                state.pad_holds[idx] = Some(PadPress::held(hold));
            }
        }
    }

    let x_exclusive = can_repeat && state.launcher_x_down
        && !confirm_editing && !any_pad_editing && !pressed && !down && !released
        && state.touchpads.iter().all(|finger| !finger.down && !finger.click);
    if x_exclusive && fresh_launcher_x && input.x
        && shortcut == Some(OverlayAction::Backspace) && operations.is_empty()
        && let Some(cap) = caps.iter().find(|c| matches!(c.op, KeyOp::Action(OverlayAction::Backspace)))
    {
        // The existing X shortcut produces the first deletion; its physical
        // witness admits only subsequent deletes on this layout and focus.
        offer_repeat(BackspaceRepeat::new(BackspaceOrigin::LauncherX(state.focus.current), cap, composing, now));
    }

    // Only the same live release owner may produce subsequent operations.
    // A different edit, input, focus, layout or preedit retires the hold.
    let repeat_valid = |hold: BackspaceRepeat| {
        hold.composing == composing
            && backspace_cap(hold.id).is_some_and(|cap| cap.rect == hold.rect)
            && match hold.origin {
                BackspaceOrigin::LauncherX(focus) => x_exclusive && (!input.x || fresh_launcher_x)
                    && state.focus.current == focus,
                BackspaceOrigin::Confirm => can_repeat_backspace && state.confirm_down
                    && !pointer_editing && !any_pad_editing
                    && state.focus.current == Some(hold.id),
                BackspaceOrigin::Pointer => can_repeat_backspace && down && !released && !stale_pointer
                    && !confirm_editing && !any_pad_editing
                    && pointer_down_cap == Some(hold.id)
                    && pointer_pos.is_some_and(|pos| hold.rect.contains(pos)),
                BackspaceOrigin::Pad(index) => {
                    can_repeat_backspace && pad_frame_live && state.touchpads[index].click
                        && !pointer_editing && !confirm_editing && !pad_editing[1 - index]
                        && pad_positions[index].is_some_and(|pos| hold.rect.contains(pos))
                }
            }
    };
    if repeat_conflict || !can_repeat
        || operations.iter().any(|(_, op)| !matches!(op, KeyOp::Action(OverlayAction::Backspace)))
    {
        state.backspace_repeat = None;
    } else if let Some(start) = repeat_start {
        state.backspace_repeat = (now.is_finite() && repeat_valid(start)).then_some(start);
    } else if let Some(mut hold) = state.backspace_repeat {
        // A new deletion edge without the matching captured start is not
        // permission to keep an old repeating gesture alive.
        state.backspace_repeat = if operations.is_empty() && repeat_valid(hold) {
            hold.tick(now).map(|due| {
                if due { operations.push((hold.id, KeyOp::Action(OverlayAction::Backspace))); }
                hold
            })
        } else { None };
    }
    if let Some(hold) = state.backspace_repeat {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(
            (hold.next_at - now).max(0.001)));
    }

    // Dispatch a trigger as one explicit cap operation through the normal
    // composition/owner path. A competing actual click/hold/cancel or edit
    // owns the batch; never reinterpret the targeted trigger as Send.
    if trigger_targeted && trigger_frame_live && !conflicting_pad
        && !pressed && !down && !released && !pointer_scrolled
        && !retired_hold && !game_cancel_gesture && !retired_popup_touch
        && !input.confirm && !state.confirm_down && input.dir.is_none()
        && !input.lt && !input.l3 && !input.x && !input.y && !input.lb && !input.rb
        && state.confirm_hold.is_none() && state.pointer_hold.is_none()
        && state.extended_popup.is_none() && state.backspace_repeat.is_none()
        && operations.is_empty() && shortcut.is_none()
        && state.preedit_edit_frame != Some(ui.ctx().cumulative_frame_nr())
    {
        for (idx, target) in trigger_click::unique_targets(trigger_targets).into_iter().enumerate() {
            if let Some((id, op)) = target {
                state.focus.current = Some(id);
                state.focus.by_pointer = false;
                if pad_shine { state.launcher_key_shine = Some((id, now)); }
                operations.push((id, op));
                feedback(pad_sides[idx], client::TouchpadHaptic::PressClick);
            }
        }
    }

    // Enter was consumed by edit_physical_segment, but RT, A and touch
    // arrive separately. Never confirm a word or submit a field that
    // changed under those presses. Leave navigation and cancel intact.
    if state.preedit_edit_frame == Some(ui.ctx().cumulative_frame_nr()) {
        use OverlayAction::{CaretLeft, CaretRight, Char, PageDown, PageUp, Submit};
        if matches!(shortcut, Some(Submit | Char(' ')))
            || (!composing && matches!(shortcut, Some(CaretLeft | CaretRight | PageUp | PageDown)))
        {
            shortcut = None;
        }
        operations.retain(|(_, op)| match op {
            KeyOp::Candidate(_) | KeyOp::Action(Submit) => false,
            // After the spelling was cleared, these are literal text keys.
            KeyOp::Action(Char(' ' | '1'..='5')) => !composing,
            // A shoulder/page press aimed at the vanished candidate bar must not move the caret.
            KeyOp::Action(CaretLeft | CaretRight | PageUp | PageDown) => composing,
            _ => true,
        });
    }

    // Paint floating secondary-symbol preview pill above any key currently being long-pressed
    // (when the extended accented-character popup is not already open for that key).
    let active_holds = [
        state.pad_holds[0].map(|press| press.value), state.pad_holds[1].map(|press| press.value),
        state.pointer_hold, state.confirm_hold,
    ];
    for hold in active_holds.into_iter().flatten() {
        if state.extended_popup.as_ref().is_some_and(|ep| ep.anchor_id == hold.id) {
            continue;
        }
        if let Some(cap) = caps.iter().find(|c| c.id == hold.id)
            && let Some(sec_label) = cap.secondary_label.as_deref()
        {
            let threshold = if hold.extended_base.is_some() {
                EXTENDED_KEY_LONG_PRESS_SECS
            } else {
                LONG_PRESS_SECS
            };
            let progress = ((now - hold.started_at) / threshold).clamp(0.0, 1.0) as f32;
            let pill_w = (cap.rect.width().max(38.0 * s)).min(74.0 * s);
            let pill_h = (34.0 * s).clamp(24.0, 44.0);
            let pill = Rect::from_center_size(
                pos2(cap.rect.center().x, (cap.rect.top() - pill_h * 0.65).max(screen.top() + pill_h * 0.55)),
                vec2(pill_w, pill_h),
            );
            let pill_accent = if steam_skin { osk_colors.key_accent } else { t.accent };
            let pill_base = if steam_skin { osk_colors.key_idle } else { t.raised };
            let pill_fill = if hold.long_fired {
                pill_accent
            } else {
                w::mix(pill_base, pill_accent, 0.22 + 0.35 * progress)
            };
            let pill_text = if hold.long_fired {
                if steam_skin { SpOskPalette::DARK_TEXT } else { t.on_accent }
            } else {
                Color32::WHITE
            };
            p.rect_filled(pill, paint::radius(8.0 * s), pill_fill);
            p.rect_stroke(pill, paint::radius(8.0 * s), Stroke::new(1.5, pill_accent), StrokeKind::Inside);
            if !hold.long_fired {
                let bar = Rect::from_min_size(
                    pos2(pill.left() + 4.0 * s, pill.bottom() - 4.0 * s),
                    vec2((pill.width() - 8.0 * s).max(0.0) * progress, (2.5 * s).max(2.0)),
                );
                p.rect_filled(bar, paint::radius(2.0), pill_accent);
            }
            if let KeyOp::EmojiItem(item) = hold.secondary {
                steam_osk::paint_emoji_label(&p, pill, item.0, item.1, s, pill_text);
            } else {
                p.text(
                    pill.center(), Align2::CENTER_CENTER, sec_label,
                    w::font_bold((18.0 * s).clamp(13.0, 24.0)), pill_text,
                );
            }
        }
    }

    // Paint inline extended accented-character popup (`s_rgExtendedKeys`) if open, and handle pointer clicks.
    let had_tint_popup=state.emoji_tint_popup.is_some();
    let popup_owned_frame = popup_at_start || state.extended_popup.is_some() || had_tint_popup;
    let mut tint_chosen=None;
    if let Some(popup) = state.extended_popup.clone() {
        let popup_colors = if steam_skin {
            osk_colors
        } else {
            OskSkinColors {
                shell_bg: t.surface,
                key_idle: t.raised,
                key_focused: Color32::WHITE,
                key_focus_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
                key_accent: t.accent,
                key_text: t.text,
                key_secondary_text: t.text_dim,
                border_subtle: t.border,
                ..osk_colors
            }
        };
        let clip = p.clip_rect().intersect(screen);
        let (popup_rect, pill_rects) = if let Some(metrics) = steam_metrics {
            // Use the visible key's current rect after a preference/viewport
            // change, not the position remembered when its hold started.
            if let Some(cap) = caps.iter().find(|cap| cap.id == popup.anchor_id
                && complete_cap(cap.rect, panel_ui.clip_rect())) {
                let popup_p = osk_popup_painter(ui, &p, clip);
                steam_osk::paint_extended_row(
                    &popup_p, screen, cap.rect, popup.variants, popup.selected, metrics.scale,
                    cap.rect.top() == first_key_row_y, &popup_colors,
                )
            } else {
                (Rect::NOTHING, Vec::new())
            }
        } else {
            let popup_p = osk_popup_painter(ui, &p, clip);
            steam_skin_osk::paint_extended_keys_popup(
                &popup_p,
                screen,
                popup.anchor_rect,
                popup.variants,
                popup.selected,
                s,
                &popup_colors,
                t!("Hold A for accented characters"),
            )
        };
        if ui.is_visible() && !state.preview_only && !pill_rects.is_empty() {
            let visible_popup = popup_rect.intersect(clip);
            if visible_popup.is_positive() {
                reserve_keyboard_rect(ui.ctx(), visible_popup);
            }
        }
        if steam_metrics.is_some() && pill_rects.is_empty() {
            state.extended_popup = None;
        } else if let Some(mut capture) = state.native_extended_touch.take() {
            // The original touch can enter a pill only after the actual strip
            // has painted. New mouse presses are handled by the old path,
            // after this original contact has retired.
            let same_anchor = native_view.is_some_and(|view| capture.current_anchor(view, caps))
                && capture.anchor == popup.anchor_id && capture.base == popup.base_char;
            let geometry_ok = if let Some(strip) = &capture.strip {
                strip.same_geometry(popup_rect, clip, &pill_rects)
            } else {
                capture.strip = NativeExtendedStrip::new(popup_rect, clip, &pill_rects);
                capture.strip.is_some()
            };
            if !native_armed || !same_anchor || !geometry_ok || popup_confirm
                || popup_navigation_batch || native_extended_rejected {
                state.extended_popup = None;
                native_extended_rejected = true;
            } else {
                let edge = ui.input(|i| capture.advance(native_frame, &i.raw.events,
                    pressed, down, released));
                match edge {
                    NativeExtendedEdge::Held => {
                        if let Some(index) = capture.strip.as_ref().and_then(|strip| strip.variant(capture.pos))
                            && let Some(live) = state.extended_popup.as_mut() && live.selected != index {
                            live.selected = index;
                            ui.ctx().request_repaint();
                        }
                        state.native_extended_touch = Some(capture);
                    }
                    NativeExtendedEdge::End(pos) => {
                        if let Some(index) = capture.strip.as_ref().and_then(|strip| strip.variant(pos))
                            && let Some(&ch) = popup.variants.get(index) {
                            extended_chosen = Some(ch);
                            state.extended_popup = None;
                            play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
                        }
                        // Release without a full pill leaves the ordinary
                        // popup available to a fresh tap. This native release
                        // itself never clicks the base or an old projected cap.
                        state.extended_release_fence = true;
                        state.ignore_pointer_release = true;
                        ui.ctx().request_repaint();
                    }
                    NativeExtendedEdge::Retired => {
                        state.extended_popup = None;
                        native_extended_rejected = true;
                    }
                }
            }
        } else if popup_at_start {
            if popup_confirm && !pointer_scrolled {
                // The selected cell must still be fully present in this
                // viewport. The confirmation batch remains popup-owned even
                // when the old anchor vanished during a resize or reflow.
                if pill_rects.get(popup.selected).is_some_and(|&rect| complete_cap(rect, clip)) {
                    if let Some(ch) = state.extended_popup_confirm() {
                        play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
                        extended_chosen = Some(ch);
                        ui.ctx().request_repaint();
                    }
                } else {
                    state.extended_popup_cancel();
                    ui.ctx().request_repaint();
                }
            } else {
                let (pointer_pos, clicked) = ui.input(|i| {
                    (i.pointer.interact_pos(), i.pointer.primary_clicked())
                });
                let mut resolved = None;
                if let Some(live) = state.extended_popup.as_mut() {
                    // A controller step, scroll, mixed edge, or geometry
                    // change retires the press even if the same absolute
                    // coordinate has become a different valid pill.
                    if popup_navigation_batch || pointer_scrolled || (pressed && released)
                        || live.pointer_capture.as_ref().is_some_and(|capture|
                            !capture.same_geometry(popup_rect, clip, &pill_rects))
                    {
                        live.pointer_capture = None;
                    } else if pressed {
                        live.pointer_capture = pointer_pos.and_then(|pos|
                            ExtendedPointerCapture::begin(pos, popup_rect, clip, &pill_rects));
                    } else if released {
                        if clicked && let (Some(capture), Some(to)) = (live.pointer_capture.take(), pointer_pos) {
                            resolved = capture.finish(to, popup_rect, clip, &pill_rects);
                        } else {
                            live.pointer_capture = None;
                        }
                    } else if !down {
                        live.pointer_capture = None;
                    }
                }
                match resolved {
                    Some(ExtendedPointerRelease::Variant(idx)) => {
                        if let Some(&ch) = popup.variants.get(idx) {
                            play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
                            extended_chosen = Some(ch);
                            state.extended_popup = None;
                            ui.ctx().request_repaint();
                        }
                    }
                    Some(ExtendedPointerRelease::Dismiss) => {
                        state.extended_popup = None;
                        ui.ctx().request_repaint();
                    }
                    None => {}
                }
            }
        }
    }

    if let Some(mut tint)=state.emoji_tint_popup.take() {
        let clip=p.clip_rect().intersect(screen);
        let scope_ok=tint.current(state,ui.ctx().viewport_id(),caps,live_clip)
            && !modifier_transition && !physical_draft && ui.is_visible() && ui.is_enabled()
            && !ui.is_sizing_pass() && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard();
        if scope_ok && let Some(layout)=steam_osk::layout_emoji_tint_popup(tint.anchor_rect,clip,s) {
            if let Some(dir)=tint_direction {
                tint.step(dir,layout.columns);
                ui.ctx().request_repaint();
            }
            let tint_p = osk_popup_painter(ui, &p, clip);
            steam_osk::paint_emoji_tint_popup(&tint_p,&layout,tint.selected,s);
            for (item,pill) in tint.variants.iter().zip(&layout.pills) {
                let ink=if layout.pills.get(tint.selected)==Some(pill) {Color32::from_rgb(0x0e,0x14,0x1b)}else{Color32::WHITE};
                steam_osk::paint_emoji_label(&tint_p,pill.shrink2(vec2(3.0*s,5.0*s)),item.0,item.1,s,ink);
            }
            if !state.preview_only {
                let visible_tint = layout.panel.intersect(clip);
                if visible_tint.is_positive() {
                    reserve_keyboard_rect(ui.ctx(), visible_tint);
                }
            }
            let conflict=input.lt || input.rt || input.x || input.y || input.lb || input.rb || input.l3;
            let selected=layout.pills.get(tint.selected).copied();
            let mut dismiss=false;
            if popup_confirm && !pointer_scrolled && !conflict && !pressed && !down && !released {
                if selected.is_some_and(|r|complete_cap(r,clip)) {
                    tint_chosen=tint.variants.get(tint.selected).copied().map(|item|(tint.anchor_id,item));
                } else {dismiss=true;}
            } else if popup_navigation_batch || pointer_scrolled || conflict || (pressed && released)
                || tint.pointer_capture.as_ref().is_some_and(|c| !c.same_geometry(layout.panel,clip,&layout.pills))
            {
                tint.pointer_capture=None;
            } else if pressed {
                tint.pointer_capture=ui.input(|i|i.pointer.interact_pos())
                    .and_then(|pos|ExtendedPointerCapture::begin(pos,layout.panel,clip,&layout.pills));
            } else if released {
                let (position,clicked)=ui.input(|i|(i.pointer.interact_pos(),i.pointer.primary_clicked()));
                if clicked && let (Some(capture),Some(pos))=(tint.pointer_capture.take(),position) {
                    match capture.finish(pos,layout.panel,clip,&layout.pills) {
                        Some(ExtendedPointerRelease::Variant(i))=>{
                            tint_chosen=tint.variants.get(i).copied().map(|item|(tint.anchor_id,item));
                        }
                        Some(ExtendedPointerRelease::Dismiss)=>dismiss=true,
                        None=>{},
                    }
                } else {tint.pointer_capture=None;}
            } else if !down {tint.pointer_capture=None;}
            if tint_chosen.is_none() && !dismiss {state.emoji_tint_popup=Some(tint);}
            else {ui.ctx().request_repaint();}
        } else {
            // A changed owner, page, scale or incomplete layout owns this
            // closing batch; never retarget to a new base or candidate.
            ui.ctx().request_repaint();
        }
    }

    let symbols_entry = SteamExtraPage::Symbols.entry_id();
    let emoji_entry = SteamExtraPage::Emoji.entry_id();
    if state.focus.current == Some(symbols_entry)
        && !state.focus.exists(symbols_entry) && state.focus.exists(emoji_entry)
    {
        state.focus.current = Some(emoji_entry);
        state.focus.by_pointer = false;
    }
    let fallback = candidate_fallback.unwrap_or(home_id);
    state.last_caps.clear();
    state.last_caps.extend(caps.iter().map(|c| (c.id, c.rect)));
    state.focus.end(&[fallback, home_id], home_id);
    if !steam_skin {
        state.focus.paint_ring(&panel_ui, t, s, (9.0 * s).clamp(6.0, 12.0), panel);
    }

    let mut actions = Vec::new();
    if physical_draft {
        // Do not compose a touch, Bumper or held-cap edit as well as physical
        // text. A genuine Cancel gesture still wins, including its release.
        if let Some(cancel) = operations.iter().find_map(|(_, op)| match op {
            KeyOp::Action(action @ (OverlayAction::Hide | OverlayAction::Escape)) => Some(*action),
            _ => None,
        }) {
            state.physical_draft_frame = None;
            compose(state, cancel, &mut actions);
        } else if game_cancel_gesture {
            state.physical_draft_frame = None;
            // Keep a valid captured Cancel armed until its own release.
            state.cancel_confirm();
            return actions;
        }
        state.discard_presses();
        state.cancel_confirm();
        return actions;
    }
    // Includes the long-press opening frame, RT during an open strip, and
    // the closing frame. Raw popup gestures cannot fall through to a draft.
    if popup_owned_frame {
        if !popup_navigation_batch && let Some(ch) = extended_chosen {
            compose(state, OverlayAction::Char(ch), &mut actions);
        }
        if state.extended_popup.is_none() && state.emoji_tint_popup.is_none() {
            state.extended_release_fence = true;
            state.discard_presses();
            state.cancel_confirm();
            if !popup_navigation_batch && let Some((id,item))=tint_chosen {
                emit_emoji_choice(state,id,item,now,&mut actions);
                state.layer_transition_on = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
            }
        } else {
            state.pointer_hold = None;
            state.confirm_hold = None;
            state.pad_holds = [None; 2];
            state.pad_clicks.clear();
        }
        return actions;
    }
    if modifier_transition || retired_popup_touch || native_extended_rejected {
        state.discard_presses();
        state.cancel_confirm();
        return actions;
    }

    let cancel_action = operations.iter().find_map(|(_, op)| match op {
        KeyOp::Action(action @ (OverlayAction::Hide | OverlayAction::Escape)) => Some(*action),
        _ => None,
    });
    // Cancel wins among the base keyboard's edit/submit operations.
    if let Some(cancel) = cancel_action {
        compose(state, cancel, &mut actions);
        state.discard_presses();
        ui.ctx().request_repaint();
        return actions;
    }
    // A valid Cancel capture (including a drag-off release), or a retired
    // touch after reactivation, cannot share its frame with Done/edit/RT.
    // A real Cancel operation above already won; a fresh later RT is allowed.
    if game_cancel_gesture || retired_game_touch || retired_extra_touch || retired_candidate_touch {
        return actions;
    }
    // A panel or language change invalidates the old caps/IME mode. Never
    // commit an old release or same-frame shortcut (including RT/Y/X/LB/RB)
    // under the stale layout, and never let a preedit shortcut swallow a
    // user-initiated EN <-> Pinyin toggle.
    if let Some(page) = operations.iter().find_map(|&(_, op)| match op {
        KeyOp::SteamPage(page) => Some(page),
        _ => None,
    }) {
        // The actual page transition parks the same owner's word, retires
        // the old input batch and restores only on an explicit return.
        state.layer_transition_on = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
        state.set_steam_extra_page(page);
        ui.ctx().request_repaint();
        return actions;
    }
    if operations.iter().any(|(_, op)| matches!(op, KeyOp::ToggleEmoji)) {
        // Non-default/legacy emoji transitions retire preedit, old presses,
        // and same-frame shortcuts (RT/Y/X/LB/RB) before editing operations.
        state.layer_transition_on = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
        state.emoji_mode = !state.emoji_mode;
        state.retire_activity_ime();
        state.cancel_preedit();
        state.discard_presses();
        state.cancel_confirm();
        state.reanchor_layout_navigation(None);
        ui.ctx().request_repaint();
        return actions;
    }
    if operations.iter().any(|(_, op)| matches!(op, KeyOp::ToggleLang)) {
        if state.switch_layout_from_globe(ui.ctx()) {
            ui.ctx().request_repaint();
            return actions;
        }
        operations.retain(|(_, op)| !matches!(op, KeyOp::ToggleLang));
    }
    // The top rail owns shoulders. Page buttons change the current category's
    // contents, not the caret. Either change retires old-cell releases.
    if in_steam_extra && (extra_page == SteamExtraPage::Emoji || emoji_category == EMOJI_SYMBOL_CATEGORY)
        && (input.lb || input.rb)
    {
        if input.lb != input.rb {
            let offset = if input.lb { EMOJI_CATEGORY_COUNT - 1 } else { 1 };
            state.select_emoji_category((emoji_category + offset) % EMOJI_CATEGORY_COUNT);
        } else {
            state.discard_presses();
        }
        ui.ctx().request_repaint();
        return actions;
    }
    if let Some(index) = operations.iter().find_map(|&(_, op)| match op {
        KeyOp::EmojiCategory(index) => Some(index),
        _ => None,
    }) {
        state.select_emoji_category(index);
        ui.ctx().request_repaint();
        return actions;
    }
    if let Some(next) = asset_page_turn.or_else(|| operations.iter().find_map(|&(_, op)| match op {
        KeyOp::EmojiPage(next) => Some(next),
        _ => None,
    })) {
        let changed = if next { emoji_next } else { emoji_prev };
        if changed {
            state.steam_emoji_page = if next { emoji_page + 1 } else { emoji_page - 1 };
            if asset_page_turn.is_none() {
                state.reanchor_layout_navigation(Some(emoji_page_focus_intent(next)));
                state.cancel_confirm();
                // A later egui pass must not replay A or a release on the new page.
                state.layer_transition_on = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
            } else {
                // Keep inventory drag/wheel turns on their existing rail anchor.
                state.reanchor_layout_navigation(Some(emoji_category_id(emoji_category)));
            }
        }
        state.discard_presses();
        ui.ctx().request_repaint();
        return actions;
    }
    if let Some((id,base))=operations.iter().find_map(|&(id,op)|match op {
        KeyOp::EmojiTint(base)=>Some((id,base)),_=>None,
    }) {
        let current_frame=ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
            && state.preedit_edit_frame!=Some(ui.ctx().cumulative_frame_nr());
        if current_frame && operations.len()==1 && !retired_hold
            && let Some(cap)=caps.iter().find(|cap|cap.id==id && complete_cap(cap.rect,live_clip)
                && matches!(cap.op,KeyOp::EmojiItem(item) if item==base))
        {
            state.open_emoji_tint_popup(id,cap.rect,base,ui.ctx().viewport_id());
        } else {
            state.discard_presses();state.cancel_confirm();
        }
        ui.ctx().request_repaint();
        return actions;
    }
    if let Some((id, index)) = operations.iter().find_map(|&(id, op)| match op {
        KeyOp::OwnedEmoticon(index) => Some((id, index)),
        _ => None,
    }) {
        // This frame may edit the draft once, but never share Submit,
        // clipboard operations or a second release.
        if owned_kind == Some(ChatAssetKind::Emoticon)
            && owned_slice.get(index.saturating_sub(emoji_start)).is_some()
            && index >= emoji_start && panel_ui.ctx().current_pass_index() == 0
            && !panel_ui.ctx().will_discard()
        {
            state.cancel_active_preedit();
            state.discard_presses();
            state.cancel_confirm();
            state.key_pop = Some((id, now));
            *picked = Some(index);
            ui.ctx().request_repaint();
        }
        return actions;
    }
    if let Some((id, item)) = operations.iter().find_map(|&(id, op)| match op {
        KeyOp::EmojiItem(item) => Some((id, item)),
        _ => None,
    }) {
        emit_emoji_choice(state,id,item,now,&mut actions);
        state.layer_transition_on = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
        ui.ctx().request_repaint();
        return actions;
    }
    if let Some(op) = operations.iter().find_map(|&(_, op)| match op {
        KeyOp::ToggleShift | KeyOp::ToggleCaps | KeyOp::ToggleUtilityPage | KeyOp::ToggleMasterBar => Some(op),
        _ => None,
    }) {
        state.fence_layer(ui.ctx());
        match op {
            KeyOp::ToggleShift => state.toggle_screen_shift(screen_shift_cycle),
            KeyOp::ToggleCaps => state.caps = !state.caps,
            KeyOp::ToggleUtilityPage => state.fn_keys_page = !state.fn_keys_page,
            KeyOp::ToggleMasterBar => { state.master_bar = !state.master_bar; state.reveal_pending = true; }
            _ => unreachable!(),
        }
        ui.ctx().request_repaint();
        return actions;
    }
    // Only one actual paste request may leave this retained input pass.
    // It never shares a release batch with RT, Done, a candidate or another
    // edit. Cancel and retired owner boundaries above still win.
    if let Some((id,action))=operations.iter().find_map(|&(id,op)|match op {
        KeyOp::Action(action) if soft_paste_request(state,action)=>Some((id,action)),
        _=>None,
    }) {
        if ui.ctx().current_pass_index()!=0 || ui.ctx().will_discard() {return actions;}
        compose(state,action,&mut actions);
        state.preedit_edit_frame=Some(ui.ctx().cumulative_frame_nr());
        state.discard_presses();
        state.cancel_confirm();
        state.key_pop=Some((id,now));
        ui.ctx().request_repaint();
        return actions;
    }
    // A touch on an editing key will commit on release, not on down.
    // Do not let a simultaneous trigger submit the pre-edit draft.
    let submit_id = if in_steam_extra { extra_page.done_id() } else { submit_key_id() };
    let held_edit = pointer_down_cap.is_some_and(|id| id != submit_id)
        || state.confirm_hold.is_some() || state.pointer_hold.is_some()
        || state.pad_holds.iter().any(Option::is_some)
        || state.backspace_repeat.is_some()
        || (stale_pointer && (down || released));
    if (held_edit || !caps.iter().any(|cap| cap.id == submit_id))
        && shortcut == Some(OverlayAction::Submit)
    {
        shortcut = None;
    }
    // Never accept a competing explicit Done release while an editing hold
    // is still outstanding. A fresh, unambiguous confirmation stays usable.
    if held_edit || retired_hold {
        operations.retain(|(_, op)| !matches!(op, KeyOp::Action(OverlayAction::Submit)));
    }
    if !composing {
        prioritize_draft_edit(&mut shortcut, &mut operations);
    } else if matches!(shortcut, Some(OverlayAction::Submit | OverlayAction::Char(' ')))
        && operations.iter().any(|(_, op)| !matches!(op, KeyOp::Action(OverlayAction::Submit)))
    {
        // A release may modify spelling, move a page or pick a word in
        // the same frame as RT/Y. Preserve that explicit operation.
        shortcut = None;
    }
    if let Some(action) = shortcut {
        if in_steam_extra && extra_spelling_parked && action == OverlayAction::Submit {
            state.layer_transition_on = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
        }
        compose(state, action, &mut actions);
        ui.ctx().request_repaint();
        // A second activation was drawn for the previous candidate page.
        // It must not confirm an unseen word or submit after preedit ends.
        if composing || action == OverlayAction::Submit {
            // Keep only this witnessed X hold if it is still editing the
            // same preedit domain. No old candidate or release survives.
            let held_x = if action == OverlayAction::Backspace && state.composing() {
                state.backspace_repeat.filter(|hold| matches!(hold.origin, BackspaceOrigin::LauncherX(_)))
            } else { None };
            state.discard_presses();
            if let Some(hold) = held_x {
                state.launcher_x_down = true;
                state.backspace_repeat = Some(hold);
            }
            return actions;
        }
    }
    // Keep simultaneous trackpad letters, but do not reuse a candidate
    // or confirm key after another release has changed its meaning.
    if composing && operations.len() > 1 && !operations.iter().all(|(_, op)| {
        matches!(op, KeyOp::Action(OverlayAction::Char('a'..='z')))
    }) {
        operations.truncate(1);
        state.discard_presses();
    }
    // Space, Done and number keys can also confirm a word on release.
    let holding_word = pointer_down_cap.is_some_and(|id| caps.iter().any(|cap| cap.id == id && cap.op.confirms_word()));
    let previous_revision = state.pinyin.revision();
    for (id, op) in operations {
        ui.ctx().request_repaint();
        state.key_pop = Some((id, now));
        match op {
            KeyOp::Action(action) => {
                if in_steam_extra && extra_spelling_parked && action == OverlayAction::Submit {
                    state.layer_transition_on = Some((ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr()));
                }
                compose(state, action, &mut actions)
            }
            KeyOp::InsertText(text) => {
                if alias_can_emit_chunk(state, &actions, text) {
                    state.cancel_preedit();
                    emit_overlay_chunk(state, &mut actions, text, None);
                }
            }
            KeyOp::Candidate(index) => commit_candidate(state, index, &mut actions),
            KeyOp::ToggleShift | KeyOp::ToggleCaps | KeyOp::ToggleLang |
            KeyOp::ToggleMasterBar | KeyOp::ToggleUtilityPage => {}
            // Page and emoji mode transitions are retired before processing edit operations.
            KeyOp::ToggleEmoji | KeyOp::SteamPage(_) => {}
            KeyOp::EmojiCategory(_) | KeyOp::EmojiPage(_) | KeyOp::EmojiItem(_) | KeyOp::EmojiTint(_) | KeyOp::OwnedEmoticon(_) => {}
            KeyOp::ToggleCtrl => state.ctrl = !state.ctrl,
            KeyOp::ToggleAlt => state.alt = !state.alt,
        }
        // The caller may change text fields immediately after applying this
        // action. Do not replay additional releases into the next field.
        if matches!(op, KeyOp::Action(
            OverlayAction::Tab | OverlayAction::BackTab | OverlayAction::Hide | OverlayAction::Escape | OverlayAction::Submit
        )) {
            state.discard_presses();
            break;
        }
    }
    // A finger may still be down over the old candidate when another
    // controller types a letter. A click is reported only on release.
    if holding_word && state.pinyin.revision() != previous_revision {
        state.ignore_pointer_release = true;
    }
    actions
}

#[allow(clippy::too_many_arguments)]
fn paint_master_row(
    state: &mut OskState,
    ui: &Ui,
    t: &Theme,
    osk_colors: &OskSkinColors,
    custom_palette: bool,
    s: f32,
    cap_scope: CapScope,
    left: f32,
    y: f32,
    width: f32,
    h: f32,
    gap: f32,
    now: f64,
    caps: &mut Vec<RenderedCap>,
    op_triggered: &mut Option<(Id, KeyOp)>,
) {
    if !state.fn_keys_page {
        let items: [(&str, CapStyle, KeyOp); 11] = [
            ("Esc", CapStyle::Utility, KeyOp::Action(OverlayAction::Escape)),
            ("Ctrl", if state.ctrl { CapStyle::ActiveModifier } else { CapStyle::Utility }, KeyOp::ToggleCtrl),
            ("Alt", if state.alt { CapStyle::ActiveModifier } else { CapStyle::Utility }, KeyOp::ToggleAlt),
            ("Home", CapStyle::Utility, KeyOp::Action(OverlayAction::Home)),
            ("End", CapStyle::Utility, KeyOp::Action(OverlayAction::End)),
            ("PgUp", CapStyle::Utility, KeyOp::Action(OverlayAction::PageUp)),
            ("PgDn", CapStyle::Utility, KeyOp::Action(OverlayAction::PageDown)),
            ("Del", CapStyle::Utility, KeyOp::Action(OverlayAction::ForwardDelete)),
            ("All", CapStyle::Utility, KeyOp::Action(OverlayAction::SelectAll)),
            (t!("Copy"), CapStyle::Utility, KeyOp::Action(OverlayAction::Copy)),
            ("F1-F12", CapStyle::Modifier, KeyOp::ToggleUtilityPage),
        ];
        let weights = [1.0; 11];
        let rects = row_rects(left, y, width, h, gap, &weights);
        for (i, (label, style, op)) in items.into_iter().enumerate() {
            let id = Id::unique(("bp-osk-m", 0usize, i));
            if paint_key_cap(state, ui, t, osk_colors, custom_palette, s, cap_scope, id, rects[i], label, None, None, style, now).0 {
                *op_triggered = Some((id, op));
            }
            caps.push(RenderedCap { id, rect: rects[i], op, secondary_op: None, secondary_label: None, extended_base: None });
        }
    } else {
        let weights = [1.0; 14];
        let rects = row_rects(left, y, width, h, gap, &weights);
        let items: Vec<(String, CapStyle, KeyOp)> = std::iter::once(("Esc".to_string(), CapStyle::Utility, KeyOp::Action(OverlayAction::Escape)))
            .chain((1u8..=12).map(|n| (format!("F{n}"), CapStyle::Utility, KeyOp::Action(OverlayAction::FunctionKey(n)))))
            .chain(std::iter::once(("Tools".to_string(), CapStyle::ActiveModifier, KeyOp::ToggleUtilityPage)))
            .collect();
        for (i, (label, style, op)) in items.into_iter().enumerate() {
            let id = Id::unique(("bp-osk-m", 1usize, i));
            if paint_key_cap(state, ui, t, osk_colors, custom_palette, s, cap_scope, id, rects[i], &label, None, None, style, now).0 {
                *op_triggered = Some((id, op));
            }
            caps.push(RenderedCap { id, rect: rects[i], op, secondary_op: None, secondary_label: None, extended_base: None });
        }
    }
}

fn row_rects(left: f32, y: f32, total_w: f32, h: f32, gap: f32, weights: &[f32]) -> Vec<Rect> {
    let n = weights.len().max(1);
    let avail = (total_w - gap * (n - 1) as f32).max(n as f32);
    let sum: f32 = weights.iter().sum::<f32>().max(0.01);
    let mut x = left;
    let mut out = Vec::with_capacity(n);
    for (i, w) in weights.iter().enumerate() {
        let right = if i + 1 == n { left + total_w } else { x + avail * (*w / sum) };
        out.push(Rect::from_min_max(pos2(x, y), pos2(right, y + h)));
        x = right + gap;
    }
    out
}

#[derive(Clone, Copy)]
struct CapScope {
    eligible: bool,
    clip: Rect,
    surface_clip: Rect,
    passive_offset: Option<egui::Vec2>,
}

impl CapScope {
    fn live(self, rect: Rect) -> bool {
        self.eligible && self.passive_offset.is_none() && complete_cap(rect, self.clip)
    }

    fn preview_layout(self, rect: Rect) -> bool {
        self.eligible && self.passive_offset.is_some_and(|delta| {
            complete_cap(rect.translate(delta), self.surface_clip)
        })
    }

    fn focus(self, focus: &mut Focus, ui: &Ui, id: Id, rect: Rect) -> super::focus::Hit {
        if self.live(rect) || (self.preview_layout(rect) && rect.intersect(self.clip).is_positive()) {
            let mut hit = focus.item(ui, id, rect, self.clip, Place::Page);
            hit.activated &= self.live(rect);
            hit
        } else {
            super::focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
        }
    }

    fn candidate_gesture(self, state: &mut OskState, ui: &Ui, id: Id, rect: Rect) -> (bool, bool) {
        let hit = self.focus(&mut state.focus, ui, id, rect);
        let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
        let fresh = ui.input(|i| i.pointer.primary_pressed() && !i.pointer.primary_released());
        // Keep the Focus ID stable for navigation, but independently retire
        // the existing geometry-only mouse/touch release witness when the
        // actual composition/page/field changed, even an equal-view ABA.
        let same_view=candidate_previous_view(ui,id,candidate_semantic_view(state),rect,self.clip,
            self.live(rect)&&ui.is_visible()&&ui.is_enabled());
        let owner_armed = ((!state.ignore_pointer_release && !state.extended_release_fence) || fresh)
            && (same_view || fresh);
        let (click_ok, down) = self.pointer_gesture(ui, id, rect, &hit, owner_armed);
        // Confirm must also follow a current painted semantic candidate;
        // a direction+confirm batch only moves, never selects a retargeted word.
        let activated = hit.activated && if clicked { click_ok } else {
            same_view && state.focus.last_dir.is_none()
        };
        (activated, down)
    }

    fn pointer_down(self, ui: &Ui, id: Id, rect: Rect) -> bool {
        self.live(rect) && ui.is_visible() && ui.is_enabled() && !osk_pointer_scrolled(ui)
            && ui.ctx().read_response(id).is_some_and(|r| r.is_pointer_button_down_on())
    }

    fn pointer_gesture(self, ui: &Ui, id: Id, rect: Rect, hit: &super::focus::Hit, owner_armed: bool) -> (bool, bool) {
        let primary = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let down_on = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
        let active = owner_armed && self.live(rect) && ui.is_enabled() && ui.is_visible()
            && !osk_pointer_scrolled(ui);
        super::steam_ui::primitives::visible_selection_pointer(
            ui, ui.id().with(id), rect, self.clip, active, primary, down_on)
    }
}

fn candidate_semantic_view(state:&OskState)->Id {
    Id::new((state.active_target,state.pinyin_enabled,state.pinyin.revision()))
}

// Fixed one temporary slot per existing rail ID, not an ever-growing
// per-keystroke owner key. No spelling or candidate text is retained here.
fn candidate_previous_view(ui:&Ui,id:Id,view:Id,rect:Rect,clip:Rect,active:bool)->bool {
    let key=ui.id().with(("candidate-semantic-view",id));
    let frame=ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|data|{
        let old=data.get_temp::<(Id,u64,Rect,Rect)>(key);
        if !active {
            data.remove::<(Id,u64,Rect,Rect)>(key);
            return false;
        }
        data.insert_temp(key,(view,frame,rect,clip));
        old.is_some_and(|(prior,seen,old_rect,old_clip)|prior==view
            &&seen.checked_add(1)==Some(frame)&&old_rect==rect&&old_clip==clip)
    })
}

fn candidate_rail_id(id: Id) -> bool {
    (1usize..=7).any(|slot| id == Id::unique(("bp-osk-pinyin", slot)))
}

#[derive(Clone, Copy)]
struct NativeCandidatePress {
    device: egui::TouchDeviceId,
    finger: egui::TouchId,
    cap: Id,
    rect: Rect,
    clip: Rect,
    view: Id,
    frame: u64,
}

/// Native contact identity is a second, negative gate on the projected
/// primary click. It never manufactures an activation; ordinary mouse
/// input still uses the existing fully-visible pointer witness.
#[allow(clippy::too_many_arguments)]
fn guard_native_candidate_touch(
    capture: &mut Option<NativeCandidatePress>,
    frame: u64,
    view: Id,
    caps: &[RenderedCap],
    scope: CapScope,
    armed: bool,
    events: &[egui::Event],
    pressed: bool,
    down: bool,
    released: bool,
    projected_down: Option<Id>,
    projected_click: Option<Id>,
) -> bool {
    use egui::{Event, TouchPhase};
    let prior = capture.take();
    if prior.is_none() && !events.iter().any(|e| matches!(e, Event::Touch { .. })) {
        return false;
    }
    let hit_at = |pos: Pos2| {
        let mut hits = caps.iter().filter(|cap| candidate_rail_id(cap.id)
            && scope.live(cap.rect) && cap.rect.contains(pos) && scope.clip.contains(pos));
        let cap = hits.next()?;
        hits.next().is_none().then_some((cap.id, cap.rect))
    };
    let involved = prior.is_some() || projected_down.is_some() || projected_click.is_some()
        || events.iter().any(|e| matches!(e, Event::Touch { phase: TouchPhase::Start, pos, .. }
            if hit_at(*pos).is_some()));
    if !involved {
        return false;
    }
    if !armed || prior.is_some_and(|old| old.view != view || old.clip != scope.clip
        || (old.frame != frame && old.frame.checked_add(1) != Some(frame))
        || !caps.iter().any(|cap| cap.id == old.cap && cap.rect == old.rect && scope.live(cap.rect)))
    {
        return true;
    }
    let mut current = prior;
    let mut ended = None;
    let mut saw_touch = false;
    for event in events {
        let Event::Touch { device_id, id, phase, pos, .. } = *event else { continue };
        let same = current.is_some_and(|old| old.device == device_id && old.finger == id
            && old.rect.contains(pos) && scope.clip.contains(pos));
        match phase {
            TouchPhase::Start if !saw_touch && current.is_none() && ended.is_none() && pressed => {
                let Some((cap, rect)) = hit_at(pos) else { return true };
                if projected_down.or(projected_click) != Some(cap) {
                    return true;
                }
                current = Some(NativeCandidatePress { device: device_id, finger: id, cap,
                    rect, clip: scope.clip, view, frame });
            }
            TouchPhase::Move if same => {}
            TouchPhase::End if same && ended.is_none() => {
                ended = current.take().map(|old| old.cap);
            }
            // A second contact, cancellation, or movement beyond its cap
            // revokes this native gesture, even if its projected click
            // later lands inside the original rectangle.
            _ => return true,
        }
        saw_touch = true;
    }
    if ended != projected_click || (released && ended.is_none())
        || current.is_some_and(|old| !down || projected_down != Some(old.cap))
    {
        return true;
    }
    *capture = current.map(|old| NativeCandidatePress { frame, ..old });
    false
}

// Raw contact can leave and re-enter the same rectangle within one frame;
// a final hover alone is not evidence of an uninterrupted gesture. Ignore
// pre-press movement, but keep all post-press edges bound to the actual cap.
fn emoji_contact_within(ui: &Ui, rect: Rect, fresh: bool) -> bool {
    use egui::{Event, PointerButton};
    ui.input(|i| {
        let mut started = !fresh;
        let mut ended = false;
        for event in &i.raw.events {
            match *event {
                Event::PointerButton {pos,button:PointerButton::Primary,pressed:true,..} => {
                    if started || !rect.contains(pos) { return false; }
                    started = true;
                }
                Event::PointerButton {pos,button:PointerButton::Primary,pressed:false,..} => {
                    if !started || ended || !rect.contains(pos) { return false; }
                    ended = true;
                }
                Event::PointerMoved(pos) if started && !ended && !rect.contains(pos) => return false,
                Event::PointerGone if started && !ended => return false,
                Event::WindowFocused(false) => return false,
                _ => {}
            }
        }
        started
    })
}

fn osk_pointer_scrolled(ui: &Ui) -> bool {
    ui.input(|i| i.smooth_scroll_delta.length_sq() > 0.01 || i.raw.events.iter().any(
        |event| matches!(event, egui::Event::MouseWheel { delta, .. } if *delta != egui::Vec2::ZERO)))
}

fn complete_cap(rect: Rect, clip: Rect) -> bool {
    rect.is_positive() && clip.is_positive()
        && rect.min.x.is_finite() && rect.min.y.is_finite()
        && rect.max.x.is_finite() && rect.max.y.is_finite()
        && clip.expand(0.01).contains_rect(rect)
}

#[test]
fn w14_osk_scroll_and_clip_retire_real_pointer_capture() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 200.0));
    let cap = Rect::from_min_size(pos2(50.0, 50.0), vec2(80.0, 48.0));
    let pos = cap.center();
    let id = Id::unique("w14-real-osk-pointer-scroll");
    let mut focus = Focus::default();
    let mut time = 0.0;
    let mut run = |events: Vec<egui::Event>, clip: Rect| {
        let mut gesture = (false, false);
        time += 1.0 / 60.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, time: Some(time), ..Default::default() }, |ui| {
            let scope = CapScope { eligible: true, clip, surface_clip: screen, passive_offset: None };
            focus.begin(ui, None, false);
            let hit = scope.focus(&mut focus, ui, id, cap);
            gesture = scope.pointer_gesture(ui, id, cap, &hit, true);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        gesture
    };
    let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    run(vec![egui::Event::PointerMoved(pos)], screen);
    assert_eq!(run(vec![button(true)], screen), (false, true));
    assert_eq!(run(vec![button(false)], screen), (true, false));
    assert_eq!(run(vec![button(true)], screen), (false, true));
    assert_eq!(run(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 12.0),
        phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: egui::Modifiers::NONE,
    }], screen), (false, false));
    assert_eq!(run(vec![button(false)], screen), (false, false));
    for _ in 0..60 { run(vec![], screen); }
    assert_eq!(run(vec![button(true)], screen), (false, true));
    assert_eq!(run(vec![button(false)], screen), (true, false));
    assert_eq!(run(vec![button(true)], screen), (false, true));
    let clipped = Rect::from_min_max(screen.min, pos2(cap.center().x, screen.max.y));
    assert_eq!(run(vec![button(false)], clipped), (false, false));
}

fn find_key_at(caps: &[RenderedCap], pos: Pos2, exact: bool) -> Option<&RenderedCap> {
    let mut hits = caps.iter().filter(|c| c.rect.contains(pos));
    if exact {
        // A blank slot/seam isn't a shorter way to a neighboring action.
        let cap = hits.next()?;
        return hits.next().is_none().then_some(cap);
    }
    hits.next().or_else(|| {
        caps.iter()
            .filter(|c| c.rect.distance_to_pos(pos) <= 10.0)
            .min_by(|a, b| a.rect.center().distance_sq(pos).total_cmp(&b.rect.center().distance_sq(pos)))
    })
}

// The ordinary Steam Default keyboard uses sd_l2/sd_r2, not the generic
// PlayStation trigger painter. Keep the latter's fixed L2/R2 lettering on
// custom/compact faces and the separate Symbols/Emoji Done button.
fn steam_osk_family(hint: Option<SteamGlyph>, key: Id, reference_face: bool) -> paint::GlyphFamily {
    match hint {
        Some(SteamGlyph::Lt) if reference_face => paint::GlyphFamily::SteamDeck,
        Some(SteamGlyph::Rt) if reference_face && key == submit_key_id() => paint::GlyphFamily::SteamDeck,
        Some(SteamGlyph::Lt | SteamGlyph::Rt) => paint::GlyphFamily::PlayStation,
        _ => paint::GlyphFamily::from_controller_hint(true, false, None),
    }
}

fn steam_osk_key_kind(style: CapStyle) -> steam_osk::SteamOskKeyKind {
    use steam_osk::SteamOskKeyKind as Kind;
    match style {
        CapStyle::Char => Kind::Character,
        CapStyle::ExtraCharacter(fallback) => Kind::ExtraCharacter(fallback),
        CapStyle::Modifier | CapStyle::Utility => Kind::Modifier,
        CapStyle::UtilityIcon(icon) => Kind::UtilityIcon(icon),
        CapStyle::OneShotShift => Kind::OneShotShift,
        CapStyle::ActiveModifier | CapStyle::Accent => Kind::ToggleOn,
    }
}

/// Active toggles and the first Pinyin candidate must retain AA contrast on the accent fill.
fn steam_key_cap_text_color(focused: bool, style: CapStyle, colors: &OskSkinColors) -> Color32 {
    if focused {
        colors.key_focus_text
    } else if matches!(style, CapStyle::ActiveModifier | CapStyle::Accent) {
        SpOskPalette::DARK_TEXT
    } else {
        colors.key_text
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_key_cap(
    state: &mut OskState,
    ui: &Ui,
    t: &Theme,
    osk_colors: &OskSkinColors,
    custom_palette: bool,
    s: f32,
    cap_scope: CapScope,
    id: Id,
    rect: Rect,
    primary: &str,
    secondary: Option<&str>,
    badge: Option<&str>,
    style: CapStyle,
    now: f64,
) -> (bool, bool) {
    paint_key_cap_with_face(state, ui, t, osk_colors, custom_palette, s, cap_scope, id, rect, rect,
                            primary, secondary, badge, true, style, now)
}

#[allow(clippy::too_many_arguments)]
fn paint_key_cap_with_face(
    state: &mut OskState,
    ui: &Ui,
    t: &Theme,
    osk_colors: &OskSkinColors,
    custom_palette: bool,
    s: f32,
    cap_scope: CapScope,
    id: Id,
    hit_rect: Rect,
    rect: Rect,
    primary: &str,
    secondary: Option<&str>,
    badge: Option<&str>,
    show_badge: bool,
    style: CapStyle,
    now: f64,
) -> (bool, bool) {
    let steam_skin = is_steam_skin(ui.ctx());
    // Keep the current owner and passive sizing prediction. Pointer activation
    // additionally needs the actual child clip and one uninterrupted gesture.
    let cap_scope = CapScope { clip: cap_scope.clip.intersect(ui.clip_rect()), ..cap_scope };
    let key_clip = cap_scope.clip;
    let visible_and_armed = cap_scope.live(hit_rect);
    let hit = cap_scope.focus(&mut state.focus, ui, id, hit_rect);
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
    let fresh_pointer = ui.input(|i| i.pointer.primary_pressed() && !i.pointer.primary_released());
    let owner_armed = (!state.ignore_pointer_release && !state.extended_release_fence)
        || fresh_pointer;
    let (click_ok, ptr_down) = cap_scope.pointer_gesture(ui, id, hit_rect, &hit, owner_armed);
    let secondary_already_fired = state.pointer_hold.as_ref()
        .is_some_and(|hold| hold.id == id && hold.long_fired);
    let activated = visible_and_armed && hit.activated
        && if clicked { click_ok && !secondary_already_fired } else { state.focus.last_dir.is_none() };
    let reduced_motion = is_reduced_motion(ui.ctx(), state);
    if activated {
        play_osk_cue(state, ui, super::nav_sound::Cue::Confirm);
        if !reduced_motion {
            state.key_pop = Some((id, now));
        }
    }
    // Only a Steam IME cap owns a larger hit rectangle than its ink face.
    // Color and outline still communicate focus/touch; key motion must not
    // stretch or shrink the fixed candidate strip or paint into its gutters.
    let fixed_ime_face = steam_skin && hit_rect != rect;
    let default_shine = steam_skin && !state.cancel_owner
        && !fixed_ime_face && osk_colors.reference_action_label;
    let key_elapsed = state.key_pop
        .filter(|(key, _)| *key == id)
        .map(|(_, at)| now - at)
        .filter(|elapsed| elapsed.is_finite() && *elapsed >= 0.0);
    let visible_motion = !reduced_motion && visible_and_armed && ui.is_visible()
        && rect.intersect(key_clip).is_positive();
    if default_shine && visible_motion && state.extended_popup.is_none() {
        let pointer_press = (ptr_down || (click_ok && !secondary_already_fired))
            && ui.input(|i| i.pointer.primary_pressed());
        let controller_press = activated && !clicked;
        if pointer_press || controller_press {
            state.launcher_key_shine = Some((id, now));
        }
    }
    let pop = key_elapsed
        .filter(|elapsed| visible_motion && !default_shine && *elapsed < 0.14)
        .map(|elapsed| (elapsed / 0.14) as f32);
    let bump = pop.map(|e| (e * std::f32::consts::PI).sin() * 0.08).unwrap_or(0.0);
    if pop.is_some() {
        ui.ctx().request_repaint();
    }
    // Keep footer glyphs in the exact cap used by pointer and controller.
    // The existing focus fill and press shine still provide feedback.
    let utility_face = steam_skin && matches!(style, CapStyle::UtilityIcon(_));
    let shown = if reduced_motion || fixed_ime_face || utility_face {
        rect
    } else {
        paint::grow(rect, 1.0 + 0.03 * hit.glow - bump)
    };
    if steam_skin {
        let hint = match badge {
            // A/B is only present on the host Back cap; the visual mapper
            // resolves the preference independently of its existing KeyOp.
            Some("A" | "B") => Some(SteamGlyph::FaceBack),
            Some("X") => Some(SteamGlyph::FaceX),
            Some("Y") => Some(SteamGlyph::FaceY),
            Some("LB") => Some(SteamGlyph::Lb),
            Some("RB") => Some(SteamGlyph::Rb),
            Some("L2") => Some(SteamGlyph::Lt),
            Some("R2") => Some(SteamGlyph::Rt),
            Some("L3") => Some(SteamGlyph::L3),
            _ => None,
        };
        let mut effective_colors = *osk_colors;
        if !custom_palette {
            effective_colors.key_secondary_text = Color32::from_white_alpha(STEAM_OSK_SHIFT_LABEL_ALPHA);
            let shift_state = if matches!(style, CapStyle::OneShotShift) {
                Some(SteamOskShiftVisual::OneShot)
            } else if matches!(hint, Some(SteamGlyph::Lt)) {
                Some(if matches!(style, CapStyle::ActiveModifier) {
                    SteamOskShiftVisual::Locked
                } else {
                    SteamOskShiftVisual::Idle
                })
            } else {
                None
            };
            if let Some(shift_vis) = shift_state {
                let cap_style = steam_osk_shift_style(shift_vis, hit.focused, ptr_down);
                let _ = (cap_style.bold, cap_style.radius);
                if hit.focused {
                    effective_colors.key_focused = cap_style.fill;
                    effective_colors.key_focus_text = cap_style.ink;
                } else {
                    match shift_vis {
                        SteamOskShiftVisual::Idle => {
                            effective_colors.key_modifier = cap_style.fill;
                            effective_colors.key_text = cap_style.ink;
                        }
                        SteamOskShiftVisual::OneShot => {
                            effective_colors.key_oneshot_shift = cap_style.fill;
                            effective_colors.oneshot_shift_ink = Some(cap_style.ink);
                        }
                        SteamOskShiftVisual::Locked => {
                            effective_colors.key_accent = cap_style.fill;
                        }
                    }
                }
            }
        }
        let reference_face = effective_colors.reference_action_label && !fixed_ime_face;
        let painter = ui.painter().with_clip_rect(key_clip);
        let cap = steam_osk::SteamOskHostKey {
            label: primary, secondary_label: secondary, badge: hint,
            kind: steam_osk_key_kind(style), compact_ime_face: fixed_ime_face,
        };
        let family = Some(steam_osk_family(hint, id, reference_face));
        let swapped = super::input::swapped_ab();
        if default_shine && visible_motion && state.extended_popup.is_none()
            && let Some((key, at)) = state.launcher_key_shine
            && key == id
            && let elapsed = now - at
            && let Some(delay) = steam_osk::osk_motion_tick(elapsed)
        {
            steam_osk::paint_host_cap_with_shine(
                &painter, shown, cap, &effective_colors, hit.focused, ptr_down,
                family, swapped, s, Some(elapsed), show_badge,
            );
            ui.ctx().request_repaint_after(delay);
        } else if show_badge {
            steam_osk::paint_host_cap(
                &painter, shown, cap, &effective_colors, hit.focused, ptr_down, family, swapped, s,
            );
        } else {
            steam_osk::paint_host_cap_with_shine(
                &painter, shown, cap, &effective_colors, hit.focused, ptr_down,
                family, swapped, s, None, false,
            );
        }
        return (activated, ptr_down);
    }
    let radius = (8.0 * s).clamp(5.0, 12.0);
    let (fill, border_width, border_col, text_col, sec_col, badge_bg, badge_fg) = if custom_palette {
        // Paint the chosen preset on the legacy cap without moving anything
        // or changing its text badge, hit rectangle, focus ring, or KeyOp.
        let accented = matches!(style, CapStyle::ActiveModifier | CapStyle::Accent);
        let fill = if hit.focused {
            osk_colors.key_focused
        } else {
            match style {
                CapStyle::Char | CapStyle::ExtraCharacter(_) => osk_colors.key_idle,
                CapStyle::Modifier | CapStyle::Utility | CapStyle::UtilityIcon(_) => osk_colors.key_modifier,
                CapStyle::OneShotShift => osk_colors.key_oneshot_shift,
                CapStyle::ActiveModifier | CapStyle::Accent => osk_colors.key_accent,
            }
        };
        let ink = steam_key_cap_text_color(hit.focused, style, osk_colors);
        let secondary_ink = if hit.focused || accented { ink } else { osk_colors.key_secondary_text };
        let border = if hit.focused { osk_colors.key_accent } else { osk_colors.border_subtle };
        let border_width = if hit.focused { (2.0 * s).max(1.5) } else { 1.0 };
        (
            fill, border_width, border, ink, secondary_ink,
            ink.gamma_multiply(0.18), ink,
        )
    } else {
        let base = match style {
            CapStyle::Char | CapStyle::ExtraCharacter(_) => w::mix(t.raised, Color32::from_rgb(36, 44, 58), 0.55),
            CapStyle::Modifier => w::mix(t.surface, Color32::from_rgb(24, 30, 42), 0.65),
            CapStyle::Utility | CapStyle::UtilityIcon(_) => w::mix(t.surface, Color32::from_rgb(20, 26, 36), 0.72),
            CapStyle::OneShotShift | CapStyle::ActiveModifier => w::mix(t.raised, t.accent, 0.36),
            CapStyle::Accent => t.accent,
        };
        let fill = if matches!(style, CapStyle::Accent) {
            if hit.focused {
                w::mix(base, Color32::WHITE, 0.24 * hit.glow.max(0.65))
            } else {
                w::mix(base, Color32::WHITE, hit.glow * 0.22)
            }
        } else if hit.focused {
            let lifted = w::mix(base, t.accent, 0.38);
            w::mix(lifted, Color32::WHITE, 0.16)
        } else {
            w::mix(base, t.accent, hit.glow * 0.25)
        };
        let (bw, bc) = if hit.focused {
            let col = match style {
                CapStyle::Accent | CapStyle::ActiveModifier | CapStyle::OneShotShift => Color32::from_white_alpha(235),
                _ => w::mix(t.accent, Color32::WHITE, 0.55),
            };
            ((2.0 * s).max(1.5), col)
        } else {
            let col = match style {
                CapStyle::Accent => Color32::TRANSPARENT,
                CapStyle::ActiveModifier | CapStyle::OneShotShift => t.accent,
                _ => Color32::from_white_alpha(24),
            };
            (1.0, col)
        };
        let tc = if matches!(style, CapStyle::Accent) {
            t.on_accent
        } else if hit.focused {
            Color32::WHITE
        } else {
            t.text
        };
        let sc = if hit.focused {
            Color32::from_white_alpha(210)
        } else {
            t.text_faint
        };
        (fill, bw, bc, tc, sc, Color32::from_white_alpha(28), Color32::from_white_alpha(230))
    };
    let p = ui.painter();
    p.rect_filled(shown, paint::radius(radius), fill);
    if border_col != Color32::TRANSPARENT {
        p.rect_stroke(shown, paint::radius(radius), Stroke::new(border_width, border_col), StrokeKind::Inside);
    }

    if let Some(sec) = secondary {
        let sec_size = (11.5 * s).clamp(9.0, 15.0);
        p.text(
            pos2(shown.left() + 7.0 * s, shown.top() + 5.0 * s),
            Align2::LEFT_TOP,
            sec,
            w::font_medium(sec_size),
            sec_col,
        );
    }
    let single = primary.chars().count() == 1;
    let mut size = if single { (22.0 * s).clamp(15.0, 28.0) } else { (15.5 * s).clamp(11.0, 20.0) };
    let badge_reserve = if badge.is_some() { 26.0 * s } else { 0.0 };
    let max_text_w = (shown.width() - 10.0 * s - badge_reserve).max(10.0);
    if !single {
        let measured = p.layout_no_wrap(primary.to_string(), w::font_semibold(size), text_col).size().x;
        if measured > max_text_w {
            size = (size * (max_text_w / measured)).clamp(9.5, size);
        }
    }
    let label_pos = if badge.is_some() && !single {
        pos2(shown.center().x + badge_reserve * 0.35, shown.center().y)
    } else if secondary.is_some() {
        pos2(shown.center().x, shown.center().y + 3.0 * s)
    } else {
        shown.center()
    };
    p.text(label_pos, Align2::CENTER_CENTER, primary, w::font_semibold(size), text_col);

    if let Some(b) = badge {
        let round = b.len() == 1;
        let bh = (20.0 * s).clamp(14.0, 24.0);
        let bw = if round { bh } else { (p.layout_no_wrap(b.to_string(), w::font_bold(11.0 * s), text_col).size().x + 10.0 * s).max(bh * 1.15) };
        let br = Rect::from_center_size(pos2(shown.left() + 7.0 * s + bw * 0.5, shown.center().y), vec2(bw, bh));
        p.rect_filled(br, paint::radius(if round { bh * 0.5 } else { 5.0 * s }), badge_bg);
        p.text(br.center(), Align2::CENTER_CENTER, b, w::font_bold((11.0 * s).clamp(9.0, 14.0)), badge_fg);
    }

    if hit.focused {
        state.focus.ring_around_clipped(shown, radius, key_clip);
    }
    (activated, ptr_down)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aurora_default_pinyin_hint_maps_back_in_all_locales_without_replacing_action() {
        // The actual formatter is exercised without mutating the process-wide
        // locale: these placeholder and spacing invariants hold in every locale.
        let action = "Synthetic action: B {back}";
        for (swapped, back, other) in [(false, "B", "A"), (true, "A", "B")] {
            let hide = aurora_default_pinyin_hint(false, action, swapped);
            let cancel = aurora_default_pinyin_hint(true, action, swapped);
            let (guide, tail) = cancel.rsplit_once("    R2 ").unwrap();
            assert_eq!(tail, action, "format substitution must not rescan the caller's action");
            for hint in [&hide, guide] {
                assert!(hint.contains(&format!("    {back} ")), "{hint}");
                assert!(!hint.contains(&format!("    {other} ")), "{hint}");
                assert!(!hint.contains("{back}"), "{hint}");
            }
            assert!(!hide.contains(action));
        }

        // Check every committed translation independently, without a racy
        // i18n::set_language call. For a normal B layout only the tokenized
        // label changes internally, not the old text or order.
        for (locale, prefix, cancel, hide) in [
            (include_str!("../../../../crates/i18n/locales/es.toml"), "Y Espacio    LB / RB Mover cursor    X Retroceso", "Cancelar", "Ocultar teclado"),
            (include_str!("../../../../crates/i18n/locales/fr.toml"), "Y Espace    LB / RB Déplacer le curseur    X Retour arrière", "Annuler", "Masquer le clavier"),
            (include_str!("../../../../crates/i18n/locales/ru.toml"), "Y Пробел    LB / RB Курсор    X Стереть", "Отмена", "Скрыть клавиатуру"),
            (include_str!("../../../../crates/i18n/locales/zh-CN.toml"), "Y 空格    LB / RB 移动光标    X 退格", "取消", "隐藏键盘"),
        ] {
            let cancel_line = format!(
                "\"Y Space    LB / RB Move cursor    X Backspace    {{back}} Cancel    R2 {{action}}\" = \"{prefix}    {{back}} {cancel}    R2 {{action}}\""
            );
            let hide_line = format!(
                "\"Y Space    LB / RB Move cursor    X Backspace    {{back}} Hide keyboard\" = \"{prefix}    {{back}} {hide}\""
            );
            assert_eq!(locale.lines().filter(|line| *line == cancel_line).count(), 1);
            assert_eq!(locale.lines().filter(|line| *line == hide_line).count(), 1);
        }
    }


    fn m5_run_real_overlay(
        ctx: &egui::Context,
        state: &mut OskState,
        now: f64,
        input: OskInput,
        enabled: bool,
    ) -> Vec<OverlayAction> {
        state.nav_sounds = false;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut pending = Some(input);
        let mut outcome = Vec::new();
        let mut frame = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                if !enabled {
                    ui.disable();
                }
                if let Some(input) = pending.take() {
                    outcome = draw_overlay(state, ui, &Theme::default(), 1.0, screen, now, "Done", input);
                }
            },
        );
        crate::test_textures::finish_frame(ctx, &mut frame);
        outcome
    }

    pub(super) fn m5_steam_context() -> egui::Context {
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
            super::super::steam_skin_switch::ActiveSkin::SteamGameMode));
        ctx
    }

    fn w112_aurora_default_context() -> egui::Context {
        let ctx = egui::Context::default();
        super::super::steam_skin_switch::publish_active_skin(
            &ctx, super::super::steam_skin_switch::ActiveSkin::AuroraDefault,
        );
        ctx
    }

    // Editing assertions below are about a visible keyboard, not an opening
    // animation. Drive two real production frames before injecting input; do
    // not set instant_menus, opened_at, or bypass the visible input guard.
    fn w112_settle_overlay(
        ctx: &egui::Context, state: &mut OskState, theme: &Theme,
        screen: Rect, scale: f32, start: f64, go_label: &str,
    ) {
        // Use a real opening frame 320 ms before the original settle time;
        // leave the later input timestamps and all their assertions intact.
        for now in [start - 0.12, start + 0.20] {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                assert!(draw_overlay(state, ui, theme, scale, screen, now, go_label,
                    OskInput::default()).is_empty());
            });
            crate::test_textures::finish_frame(ctx, &mut output);
        }
        assert!(!state.last_caps.is_empty(), "settled keyboard must register real visible caps");
    }

    #[test]
    fn mt28_launcher_dock_visual_tail_does_not_delay_existing_input_gate() {
        let ctx = m5_steam_context();
        let mut state = OskState::local_draft();
        state.instant_menus = false;
        state.nav_sounds = false;
        state.allow_pinyin(false);
        let space = OskInput { y: true, ..Default::default() };
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.00, OskInput::default(), true).is_empty());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.15, space, true).is_empty());
        assert_no_pending_input(&state);
        assert_eq!(
            m5_run_real_overlay(&ctx, &mut state, 1.19, space, true),
            vec![OverlayAction::Char(' ')],
            "do not extend the pre-existing input gate to the visual tail",
        );
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.35, OskInput::default(), true).is_empty());
    }

    #[test]
    fn m5_osk_real_opening_and_disabled_frames_are_inert_then_edit_only_memory() {
        let ctx = m5_steam_context();
        let mut state = OskState::local_draft();
        let field = Id::unique("in-memory-osk-field");
        let mut text = String::new();
        state.sync_target(field, &text);
        state.allow_pinyin(false);
        held_keys(&mut state);
        let same_frame = OskInput { confirm: true, y: true, rt: true, ..Default::default() };
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.0, same_frame, true).is_empty());
        assert_no_pending_input(&state);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.24, OskInput::default(), true).is_empty());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.30, OskInput { x: true, rt: true, ..Default::default() }, false).is_empty());
        // A visible launcher is not proof that its bottom-docked keyboard
        // lies inside the current surface clip.
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut clipped = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                ui.set_clip_rect(Rect::from_min_size(screen.min, vec2(screen.width(), 65.0)));
                assert!(draw_overlay(&mut state, ui, &Theme::default(), 1.0, screen, 1.34, "Done",
                    OskInput { x: true, rt: true, ..Default::default() }).is_empty());
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut clipped);

        let key_a = Id::unique(("bp-osk-k", 2usize, 1usize));
        state.focus.current = Some(key_a);
        // Disabled and clipped passes retired the previous Focus registration.
        // The first returned visible frame is reveal-only; a new edge may
        // edit only after that actual cap has been drawn.
        for at in [1.36, 1.38] {
            assert!(m5_run_real_overlay(&ctx, &mut state, at, OskInput::default(), true).is_empty());
        }
        assert_eq!(state.focus.current, Some(key_a));
        assert!(state.last_caps.iter().any(|&(id, rect)| id == key_a && screen.contains_rect(rect)));
        let chars = m5_run_real_overlay(&ctx, &mut state, 1.40, OskInput { confirm: true, ..Default::default() }, true);
        assert_eq!(chars, [OverlayAction::Char('a')]);
        for action in chars {
            let _ = apply_overlay_action(&mut state, &mut text, action, None, false);
        }
        assert_eq!(text, "a");
        let erase = m5_run_real_overlay(&ctx, &mut state, 1.5, OskInput { x: true, ..Default::default() }, true);
        assert_eq!(erase, [OverlayAction::Backspace]);
        let _ = apply_overlay_action(&mut state, &mut text, erase[0], None, false);
        assert!(text.is_empty());
        assert_eq!(m5_run_real_overlay(&ctx, &mut state, 1.6, OskInput { y: true, ..Default::default() }, true),
            [OverlayAction::Char(' ')]);
    }

    #[test]
    fn m5_osk_real_candidate_and_cancel_never_submit_over_an_edit() {
        let ctx = m5_steam_context();
        let mut state = OskState::local_draft();
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true).is_empty());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.2, OskInput::default(), true).is_empty());
        preedit(&mut state, "nihao");
        let expected = state.pinyin.candidates()[0].to_string();
        let word = Id::unique(("bp-osk-pinyin", 2usize));
        let pick = OskInput { confirm: true, rt: true, ..Default::default() };
        // The previous 250 ms paint is still the passive part of the dock
        // slide. Its candidate has no live semantic/geometry witness.
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.25, OskInput::default(), true).is_empty());
        state.focus.current = Some(word);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.30, pick, true).is_empty(),
            "a passive candidate paint cannot authorize either word selection or Submit");
        assert_eq!(state.pinyin.preedit(), "nihao");

        // Paint the same candidate with the dock at rest, then issue a fresh
        // confirm edge instead of weakening the production witness.
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.34, OskInput::default(), true).is_empty());
        assert!(state.last_caps.iter().any(|&(id, rect)| id == word && rect.is_positive()));
        state.focus.current = Some(word);
        let actions = m5_run_real_overlay(&ctx, &mut state, 1.36, pick, true);
        let mut text = String::new();
        let mut immutable_submission = false;
        for action in actions {
            immutable_submission |= action == OverlayAction::Submit;
            let _ = apply_overlay_action(&mut state, &mut text, action, None, false);
        }
        assert_eq!(text, expected);
        assert!(!immutable_submission && !state.composing());
        preedit(&mut state, "nihao");
        held_keys(&mut state);
        let cancel = Id::unique(("bp-osk-k", 4usize, 6usize));
        state.focus.current = Some(cancel);
        let actions = m5_run_real_overlay(&ctx, &mut state, 1.40, OskInput { confirm: true, rt: true, ..Default::default() }, true);
        assert!(actions.is_empty() && !state.composing());
        assert_no_pending_input(&state);
        assert_eq!(m5_run_real_overlay(&ctx, &mut state, 1.50, OskInput { back: true, ..Default::default() }, true),
            [OverlayAction::Hide]);
    }

    #[test]
    fn m5_osk_real_extended_hold_does_not_dispatch_before_release_or_after_back() {
        let ctx = m5_steam_context();
        let mut state = OskState::local_draft();
        state.allow_pinyin(false);
        m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true);
        m5_run_real_overlay(&ctx, &mut state, 1.25, OskInput::default(), true);
        let held = Id::unique(("bp-osk-k", 2usize, 1usize));
        state.focus.current = Some(held);
        state.set_confirm_down(true);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.4, OskInput { confirm: true, ..Default::default() }, true).is_empty());
        assert!(state.confirm_hold.is_some());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.4 + EXTENDED_KEY_LONG_PRESS_SECS + 0.05, OskInput::default(), true).is_empty());
        assert!(state.extended_popup().is_some());
        assert!(m5_run_real_overlay(&ctx, &mut state, 2.1, OskInput { back: true, ..Default::default() }, true).is_empty());
        assert!(state.extended_popup().is_none());
        state.set_confirm_down(false);
        assert!(m5_run_real_overlay(&ctx, &mut state, 2.2, OskInput::default(), true).is_empty());
    }

    pub(super) fn preedit(state: &mut OskState, raw: &str) {
        state.allow_pinyin(true);
        let mut actions = Vec::new();
        for c in raw.chars() {
            compose(state, OverlayAction::Char(c), &mut actions);
        }
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), raw);
    }

    fn held_keys(state: &mut OskState) {
        let hold = HoldState {
            id: Id::unique("previous-key"),
            primary: KeyOp::Action(OverlayAction::Char('a')),
            secondary: KeyOp::Action(OverlayAction::Char('A')),
            extended_base: Some('a'),
            started_at: 1.0,
            long_fired: false,
            symbol_pointer: None,
        };
        state.confirm_hold = Some(hold);
        state.pointer_hold = Some(hold);
        state.pad_holds = [Some(PadPress::held(hold)); 2];
        state.pad_clicks.push((0, PadPress::held(Default::default())));
        state.key_pop = Some((hold.id, 1.0));
    }

    #[test]
    fn cancelling_one_source_does_not_commit_or_clear_other_holds() {
        let mut state = OskState::default();
        held_keys(&mut state);
        state.set_confirm_down(true);
        state.cancel_confirm();
        assert!(!state.confirm_down && state.confirm_hold.is_none());
        assert!(state.pointer_hold.is_some() && state.pad_holds[0].is_some());
        state.update_touchpads(Default::default(), false);
        assert!(state.pad_clicks.is_empty() && state.pad_holds.iter().all(Option::is_none));
        assert!(state.pointer_hold.is_some());
    }

    fn assert_no_pending_input(state: &OskState) {
        assert!(state.pinyin.is_empty() && state.pinyin.candidates().is_empty());
        assert_eq!((state.pinyin.page(), state.pinyin.page_count()), (0, 0));
        assert!(state.confirm_hold.is_none() && state.pointer_hold.is_none());
        assert!(state.pad_holds.iter().all(Option::is_none));
        assert!(state.pad_clicks.is_empty() && state.key_pop.is_none());
    }

    #[test]
    fn direct_candidate_after_modifier_keeps_first_character() {
        for (raw, page, index) in [("nihao", 1, 0), ("shi", 2, 1)] {
            let mut state = OskState::default();
            preedit(&mut state, raw);
            if page == 2 {
                assert!(state.pinyin.next_page());
            }
            let expected = state.pinyin.candidates()[index];
            state.ctrl = true;
            state.alt = true;
            let mut actions = Vec::new();
            commit_candidate(&mut state, index, &mut actions);
            let mut text = String::new();
            for action in actions {
                let effect = apply_overlay_action(&mut state, &mut text, action, None, false);
                assert!(!effect.submitted && !effect.copy && !effect.request_paste);
            }
            assert_eq!(text, expected);
            assert!(!state.ctrl && !state.alt && state.pinyin.is_empty());
        }
    }

    #[test]
    fn pinyin_nonfirst_choice_and_punctuation_preserve_word_boundaries() {
        use OverlayAction::*;
        let mut state = OskState::default();
        let mut actions = Vec::new();
        preedit(&mut state, "shi");
        compose(&mut state, PageDown, &mut actions);
        let word = state.pinyin.candidates()[1];
        compose(&mut state, Char('2'), &mut actions);
        assert_eq!(actions, word.chars().map(Char).collect::<Vec<_>>());
        assert!(state.pinyin.is_empty());
        actions.clear();
        preedit(&mut state, "nihaoyouxi");
        compose(&mut state, Char('!'), &mut actions);
        assert_eq!(actions, [Char('你'), Char('好'), Char('游'), Char('戏'), Char('!')]);
        assert!(state.pinyin.is_empty());
    }

    #[test]
    fn launch_error_blocks_held_keys_without_discarding_preedit() {
        let mut bp = crate::bigpicture::BigPicture::default();
        preedit(&mut bp.osk, "shi");
        assert!(bp.osk.pinyin.next_page());
        held_keys(&mut bp.osk);
        bp.osk.set_confirm_down(true);
        bp.queued.push(super::super::input::Press::B);
        assert!(bp.take_launch_failure(true));
        assert!(bp.osk.confirm_hold.is_none() && !bp.osk.confirm_down && bp.osk.pointer_hold.is_none());
        assert!(bp.osk.pad_clicks.is_empty() && bp.osk.pad_holds.iter().all(Option::is_none));
        assert_eq!(bp.osk.pinyin.preedit(), "shi");
        assert_eq!(bp.osk.pinyin.page(), 2);
    }

    #[test]
    fn discarding_presses_cancels_function_key_but_preserves_preedit() {
        let mut state = OskState::default();
        preedit(&mut state, "shi");
        assert!(state.pinyin.next_page());
        held_keys(&mut state);
        state.queue_function_key(OverlayAction::FunctionKey(2));
        state.discard_presses();
        assert!(state.function_key.is_none());
        assert!(state.confirm_hold.is_none());
        assert_eq!(state.pinyin.preedit(), "shi");
        assert_eq!(state.pinyin.page(), 2);
        let ctx = egui::Context::default();
        ctx.input_mut(|i| i.raw.focused = true);
        state.restore_function_key(&ctx);
        assert!(ctx.input(|i| i.events.is_empty()));
    }

    #[test]
    fn field_and_sensitive_layout_changes_drop_held_keys_and_composition() {
        let mut state = OskState::default();
        let field = Id::unique("initial-field");
        state.sync_target(field, "中文");
        preedit(&mut state, "shi");
        assert!(state.pinyin.next_page());
        held_keys(&mut state);
        state.sync_target(field, "中文");
        assert_eq!(state.pinyin.page(), 2);
        assert!(state.confirm_hold.is_some());
        state.caps = true;
        state.master_bar = true;
        state.shift = true;
        state.ctrl = true;
        state.alt = true;
        state.selected_all = true;
        state.queue_function_key(OverlayAction::FunctionKey(2));
        state.sync_target(Id::unique("next-field"), "字");
        assert_no_pending_input(&state);
        assert_eq!(state.caret, 1);
        assert!(!state.shift && !state.ctrl && !state.alt && !state.selected_all);
        assert!(state.function_key.is_none());
        assert!(state.caps && state.master_bar && state.pinyin_enabled);

        preedit(&mut state, "youxi");
        held_keys(&mut state);
        state.allow_pinyin(false);
        assert_no_pending_input(&state);
        assert!(!state.pinyin_enabled);
        let mut actions = Vec::new();
        compose(&mut state, OverlayAction::Char('q'), &mut actions);
        assert_eq!(actions, [OverlayAction::Char('q')]);
        state.allow_pinyin(true);
        assert_no_pending_input(&state);
    }

    fn chord(raw: &str, id: Id, input: OskInput) -> (Vec<OverlayAction>, OskState) {
        chord_in(OskState::default(), raw, id, input)
    }

    fn chord_in(mut state: OskState, raw: &str, id: Id, input: OskInput) -> (Vec<OverlayAction>, OskState) {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        preedit(&mut state, raw);
        let draw = |state: &mut OskState, input, now| {
            let mut output = Vec::new();
            let mut pending = Some(input);
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if let Some(input) = pending.take() {
                    output = draw_overlay(state, ui, &Theme::default(), 0.72, screen, now, "Send", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            output
        };
        assert!(draw(&mut state, OskInput::default(), 1.0).is_empty());
        // Opening can pause Focus. The first settled frame only restores
        // registration, and the next visibly presents the actual target.
        // Do not let an unpainted restoration swallow the chord under test.
        assert!(draw(&mut state, OskInput::default(), 1.34).is_empty());
        state.focus.current = Some(id);
        assert!(draw(&mut state, OskInput::default(), 1.36).is_empty());
        assert_eq!(state.focus.current, Some(id));
        assert!(state.last_caps.iter().any(|&(key, rect)| key == id && screen.contains_rect(rect)));
        let actions = draw(&mut state, OskInput { confirm: true, ..input }, 1.4);
        assert!(draw(&mut state, OskInput::default(), 1.5).is_empty());
        (actions, state)
    }

    #[test]
    fn local_draft_candidate_activation_beats_first_word_shortcuts() {
        let slot = |i: usize| Id::unique(("bp-osk-pinyin", i));
        let rt = OskInput { rt: true, ..Default::default() };
        let (actions, _) = chord_in(OskState::local_draft(), "shi", slot(3), rt);
        assert_eq!(actions, [OverlayAction::Char('时')]);
        let space = OskInput { y: true, ..Default::default() };
        let (actions, state) = chord_in(OskState::local_draft(), "shi", slot(7), space);
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.page(), 2);
    }

    #[test]
    fn disappearing_next_page_arrow_leaves_focus_on_a_candidate() {
        let slot = |i: usize| Id::unique(("bp-osk-pinyin", i));
        let (actions, state) = chord("a", slot(7), OskInput::default());
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.page(), 2);
        assert_eq!(state.focus.current, Some(slot(state.pinyin.candidates().len() + 1)));
    }

    #[test]
    fn local_draft_caret_and_spelling_are_not_lost_to_a_trigger() {
        let page = Id::unique(("bp-osk-k", 4usize, 4usize));
        let letter = Id::unique(("bp-osk-k", 1usize, 3usize)); // e
        let rt = || OskInput { rt: true, ..Default::default() };
        let (actions, state) = chord_in(OskState::local_draft(), "shi", page, rt());
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.page(), 2);
        let (actions, state) = chord_in(OskState::local_draft(), "h", letter, rt());
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), "he");
        let mut shortcut = Some(OverlayAction::Submit);
        let mut operations = vec![(page, KeyOp::Action(OverlayAction::CaretRight))];
        prioritize_draft_edit(&mut shortcut, &mut operations);
        assert!(shortcut.is_none() && operations.len() == 1);
    }

    #[test]
    fn controller_and_touch_edits_cannot_also_accept_a_local_draft() {
        use OverlayAction::{Backspace, Char, Submit};
        let key = Id::unique("edit");
        let mut x = Some(Backspace);
        let mut touch = vec![(key, KeyOp::Action(Submit))];
        prioritize_draft_edit(&mut x, &mut touch);
        assert!(touch.is_empty() && x == Some(Backspace));
        let mut rt = Some(Submit);
        touch.push((key, KeyOp::Action(Char('a'))));
        prioritize_draft_edit(&mut rt, &mut touch);
        assert!(rt.is_none() && matches!(touch[0].1, KeyOp::Action(Char('a'))));
    }

    #[test]
    fn entering_the_first_pinyin_letter_cannot_post_the_existing_field() {
        let e = Id::unique(("bp-osk-k", 1usize, 3usize));
        let rt = OskInput { rt: true, ..Default::default() };
        let (actions, state) = chord("", e, rt);
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), "e");
        let (actions, state) = chord("h", e, rt);
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), "he");
        let (actions, _) = chord("", submit_key_id(), OskInput { y: true, ..rt });
        assert_eq!(actions, [OverlayAction::Char(' ')]);
        assert_eq!(chord("", submit_key_id(), rt).0, [OverlayAction::Submit]);
    }

    #[test]
    fn keyboard_enter_never_replaces_an_explicit_page_or_word_choice() {
        let word = Id::unique(("bp-osk-pinyin", 3usize));
        let mut input = OskInput::default();
        input.handle_press(super::super::Press::A, true); // physical Enter
        let (actions, state) = chord("shi", word, OskInput { rb: true, ..input });
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.page(), 2);
        let (actions, _) = chord("shi", word, input);
        assert_eq!(actions, [OverlayAction::Char('时')]);
        let (actions, state) = chord("shi", word, OskInput { x: true, ..input });
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), "sh");
        let (_, state) = chord("shi", word, OskInput { back: true, l3: true, ..input });
        assert!(!state.caps && !state.composing());
    }

    #[test]
    fn picking_or_erasing_preedit_cannot_also_send() {
        let send = Id::unique(("bp-osk-k", 2usize, 12usize));
        let (actions, state) = chord("nihao", send, OskInput { y: true, ..Default::default() });
        assert_eq!(actions, [OverlayAction::Char('你'), OverlayAction::Char('好')]);
        assert!(!state.composing());
        let (actions, state) = chord("n", send, OskInput { x: true, ..Default::default() });
        assert!(actions.is_empty() && !state.composing());
        assert_eq!(chord("", send, OskInput::default()).0, [OverlayAction::Submit]);
    }

    #[test]
    fn cancel_wins_over_simultaneous_trigger() {
        let cancel = Id::unique(("bp-osk-k", 4usize, 6usize));
        let rt = OskInput { rt: true, ..Default::default() };
        let (actions, state) = chord("nihao", cancel, rt);
        assert!(actions.is_empty() && !state.composing());
        assert_eq!(chord("", cancel, rt).0, [OverlayAction::Hide]);
    }

    #[test]
    fn changing_candidate_slots_retires_earlier_pointer_and_pad_holds() {
        let mut state = OskState::default();
        preedit(&mut state, "nihaoyouxi");
        let mut actions = Vec::new();
        for action in [OverlayAction::PageDown, OverlayAction::PageUp] {
            held_keys(&mut state);
            state.ignore_pointer_release = false;
            compose(&mut state, action, &mut actions);
            assert!(state.ignore_pointer_release && state.pointer_hold.is_none());
            assert!(state.pad_holds.iter().all(Option::is_none));
        }
        assert!(actions.is_empty());
        let slot = state.pinyin.candidates().iter().position(|&s| s == "你好").unwrap();
        held_keys(&mut state);
        state.ignore_pointer_release = false;
        commit_candidate(&mut state, slot, &mut actions);
        assert_eq!(state.pinyin.preedit(), "youxi");
        assert!(state.ignore_pointer_release && state.confirm_hold.is_none());
    }

    #[test]
    fn paging_does_not_select_an_unseen_candidate() {
        let first = Id::unique(("bp-osk-pinyin", 2usize));
        let (actions, state) = chord("shi", first, OskInput { rb: true, ..Default::default() });
        assert!(actions.is_empty());
        assert_eq!(state.demo_composition(), Some(("shi", 2)));
    }

    #[test]
    fn paired_releases_preserve_letters_but_do_not_send_a_pick() {
        use OverlayAction::*;
        let ctx = m5_steam_context();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        preedit(&mut state, "nih");
        w112_settle_overlay(&ctx, &mut state, &Theme::default(), screen, 0.72, 0.7, "Send");
        let release = |state: &mut OskState, keys: [(Id, KeyOp); 2], now| {
            state.pad_holds = keys.map(|(id, primary)| {
                assert!(state.last_caps.iter().any(|(key, _)| *key == id), "release must originate on a real cap");
                Some(PadPress {
                    value: HoldState {
                        id, primary, secondary: primary, started_at: now, long_fired: false, extended_base: None, symbol_pointer: None,
                    },
                    released: true, trail: None,
                })
            });
            let mut output = None;
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                output.get_or_insert_with(|| draw_overlay(
                    state, ui, &Theme::default(), 0.72, screen, now, "Send", OskInput::default(),
                ));
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            output.unwrap()
        };
        let a = Id::unique(("bp-osk-k", 2usize, 1usize));
        let o = Id::unique(("bp-osk-k", 1usize, 9usize));
        assert!(release(&mut state, [(a, KeyOp::Action(Char('a'))), (o, KeyOp::Action(Char('o')))], 1.0).is_empty());
        assert_eq!(state.pinyin.preedit(), "nihao");
        let candidate = Id::unique(("bp-osk-pinyin", 2usize));
        assert_eq!(release(&mut state, [(candidate, KeyOp::Candidate(0)), (submit_key_id(), KeyOp::Action(Submit))], 1.3), [Char('你'), Char('好')]);
    }


    #[test]
    fn cancel_then_release_cannot_reopen_the_composition() {
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        preedit(&mut state, "nihao");
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 0.8, "Search");
        held_keys(&mut state);
        let draw = |state: &mut OskState, input, now| {
            let mut output = Vec::new();
            let mut pending = Some(input);
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if let Some(input) = pending.take() {
                    output = draw_overlay(state, ui, &theme, 0.72, screen, now, "Search", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            output
        };
        let back = OskInput { back: true, ..Default::default() };
        state.ctrl = true;
        state.alt = true;
        state.shift = true;
        state.selected_all = true;
        assert!(draw(&mut state, back, 1.1).is_empty());
        assert!(!state.ctrl && !state.alt && !state.shift);
        assert!(state.selected_all);
        assert_no_pending_input(&state);
        state.set_confirm_down(false);
        assert!(draw(&mut state, OskInput::default(), 1.2).is_empty());
        assert_no_pending_input(&state);
        assert_eq!(draw(&mut state, back, 1.3), [OverlayAction::Hide]);
        preedit(&mut state, "youxi");
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 1.4, "Search");
        held_keys(&mut state);
        let mut toggle = OskInput::default();
        toggle.handle_press(super::super::input::Press::ToggleOsk, false);
        assert_eq!(draw(&mut state, toggle, 1.7), [OverlayAction::Hide]);
        assert_no_pending_input(&state);
    }

    #[test]
    fn release_on_first_word_after_another_controller_edits_the_spelling_is_stale() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        preedit(&mut state, "n");
        let draw = |state: &mut OskState, now, events, confirm| {
            let mut output = None;
            let raw = egui::RawInput { events, screen_rect: Some(screen), time: Some(now), ..Default::default() };
            let mut rendered = ctx.run_ui(raw, |ui| {
                output.get_or_insert_with(|| {
                    let actions = draw_overlay(
                        state, ui, &Theme::default(), 0.72, screen, now, "Send", OskInput { confirm, ..Default::default() },
                    );
                    let hit = ctx.read_response(submit_key_id()).map(|r| (r.is_pointer_button_down_on(), r.clicked()));
                    (actions, hit)
                });
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            output.unwrap()
        };
        for at in [1.0, 1.3, 1.4] {
            assert!(draw(&mut state, at, vec![], false).0.is_empty());
        }
        let pos = ctx.read_response(submit_key_id()).unwrap().rect.center();
        let touch = |pressed| vec![Event::PointerMoved(pos), Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        }];
        let letter_i = Id::unique(("bp-osk-k", 1usize, 8usize));
        let hit_rect = state.last_caps.iter().find(|&&(id, _)| id == letter_i).unwrap().1;
        // A physical pointer press now owns Focus against a simultaneous
        // controller A. A separate actual trackpad edge still edits the
        // spelling, independently of that pointer capture. Drive the real
        // normalized controller projection rather than forcing an operation.
        let g = SteamOskGeometry::measure(effective_steam_osk_scale(&ctx, screen, 0.72, &state), &state);
        let panel = g.panel(screen, dock_at_top(&state, screen));
        let left = panel.left() + g.scale;
        let grid = Rect::from_min_max(pos2(left, panel.top() + g.top),
            pos2(left + (panel.width() - 4.0 * g.scale).max(0.0), panel.bottom() - g.bottom));
        let u = (hit_rect.center().x - grid.left()) / grid.width();
        let v = (hit_rect.center().y - grid.top()) / grid.height();
        let gain = state.prefs.trackpad_sensitivity_factor();
        let x = 0.5 + ((u - 0.45) / 0.55 - 0.5) / gain;
        let y = 0.5 + (v - 0.5) / gain;
        assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y));
        assert!(hit_rect.contains(project_trackpad_pos_with_sensitivity(grid, 1, x, y, gain)));
        state.focus.current = Some(letter_i);
        w112_pad_tap(&mut state, 1, x, y);
        let (down, hit) = draw(&mut state, 1.5, touch(true), true);
        assert_eq!(hit, Some((true, false)));
        assert!(down.is_empty() && state.ignore_pointer_release);
        assert_eq!(state.pinyin.preedit(), "ni");
        let (released, hit) = draw(&mut state, 1.6, touch(false), false);
        assert_eq!(hit, Some((false, true)));
        assert!(released.is_empty() && !state.ignore_pointer_release);
        assert_eq!(state.pinyin.preedit(), "ni");
        assert!(draw(&mut state, 1.7, touch(true), false).0.is_empty());
        assert_eq!(draw(&mut state, 1.8, touch(false), false).0, [OverlayAction::Char('你')]);
    }

    #[test]
    fn cancelled_pinyin_does_not_leave_a_submit_button_focused() {
        let send = submit_key_id();
        for input in [
            OskInput { back: true, ..Default::default() },
            OskInput { x: true, ..Default::default() },
        ] {
            let (actions, state) = chord("n", send, input);
            assert!(actions.is_empty() && !state.composing());
            assert_ne!(state.focus.current, Some(send));
        }
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        preedit(&mut state, "shi");
        state.focus.current = Some(send);
        state.erase_preedit();
        assert_eq!(state.focus.current, Some(send)); // Still selecting a word.
        ctx.input_mut(|i| i.raw.focused = false);
        assert!(!state.accepts_input(&ctx));
        assert!(state.focus.current.is_none());
        ctx.input_mut(|i| i.raw.focused = true);
        assert!(state.accepts_input(&ctx));
        assert_ne!(state.focus.current, Some(send));

        preedit(&mut state, "ni");
        state.focus.current = Some(send);
        state.switch_layout();
        assert!(!state.composing() && state.focus.current.is_none());
        state.switch_layout();
        state.switch_layout();
        let letter = Id::unique(("bp-osk-k", 1usize, 3usize));
        preedit(&mut state, "ni");
        state.focus.current = Some(letter);
        state.cancel_preedit();
        assert_eq!(state.focus.current, Some(letter));
    }

    #[test]
    fn stale_viewport_and_same_frame_refocus_cannot_replay_input() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        for raw_focus in [false, true] {
            preedit(&mut state, "nihao");
            held_keys(&mut state);
            ctx.input_mut(|i| {
                i.raw.focused = raw_focus;
                i.raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
                if raw_focus {
                    i.events.extend([egui::Event::WindowFocused(false), egui::Event::WindowFocused(true)]);
                }
            });
            assert!(!state.accepts_input(&ctx));
            assert_no_pending_input(&state);
            ctx.input_mut(|i| {
                i.raw.focused = true;
                i.events.clear();
            });
            assert!(state.accepts_input(&ctx));
        }
    }

    #[test]
    fn focus_loss_discards_held_keys_and_does_not_replay_shortcuts() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        preedit(&mut state, "youxi");
        held_keys(&mut state);
        state.queue_function_key(OverlayAction::FunctionKey(3));
        state.set_confirm_down(true);
        ctx.input_mut(|i| i.raw.focused = false);
        state.restore_function_key(&ctx);
        assert_no_pending_input(&state);
        assert!(!state.confirm_down && state.function_key.is_none());
        ctx.input_mut(|i| i.raw.focused = true);
        state.restore_function_key(&ctx);
        assert!(ctx.input(|i| i.events.is_empty()));
    }

    #[test]
    fn tab_rebinds_before_paste_copy_and_backspace() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut fields = [String::new(), String::new()];
        let key = |key, modifiers| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers,
        };
        let mut index = 0;
        let events = vec![
            egui::Event::Text("甲".into()), key(egui::Key::Tab, egui::Modifiers::NONE),
            egui::Event::Paste("乙😀".into()), egui::Event::Copy,
            key(egui::Key::Backspace, egui::Modifiers::NONE), key(egui::Key::Tab, egui::Modifiers::SHIFT),
            egui::Event::Text("丙".into()),
        ];
        let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            loop {
                state.sync_target(Id::unique(("synthetic", index)), &fields[index]);
                let (_, dir) = edit_physical_segment(
                    &mut state, &mut fields[index], ui.ctx(), false, false, index == 0, true,
                );
                if dir == 0 {
                    break;
                }
                index ^= 1;
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        assert!(fields[0] == "甲丙" && fields[1] == "乙");
        assert_eq!(index, 0);
        assert!(!frame.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_))));
    }



    #[test]
    fn wave35a_masked_transition_discards_a_paged_word_and_all_previous_holds() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("mask");
        preedit(&mut state, "shi");
        assert!(state.pinyin.next_page());
        held_keys(&mut state);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            edit_physical_segment(&mut state, &mut text, ui.ctx(), false, false, false, false);
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        assert_eq!(text, "mask");
        assert!(!state.pinyin_enabled && !state.chinese_layout);
        assert_no_pending_input(&state);
    }

    #[test]
    fn w33_template_search_keeps_pinyin_but_never_copies_or_cuts() {
        use egui::{Event, Key, Modifiers};

        let ctx = egui::Context::default();
        let mut state = OskState::game_draft();
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
            ..Default::default()
        });
        let mut text = String::from("pad");
        state.sync_target(Id::unique("template-filter"), &text);

        let edit = |state: &mut OskState, text: &mut String, events| {
            let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                edit_template_search_physical(state, text, ui.ctx(), true);
                assert!(ui.ctx().input(|i| i.events.is_empty()));
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            assert!(!frame.platform_output.commands.iter().any(|c| {
                matches!(c, egui::OutputCommand::CopyText(_))
            }));
        };

        edit(&mut state, &mut text, vec![]);
        assert_eq!(state.current_language(), OskInputLanguage::ZhCnPinyin);
        state.caret = text.chars().count();
        let mut actions = Vec::new();
        for letter in ['d', 'a'] {
            compose(&mut state, OverlayAction::Char(letter), &mut actions);
        }
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), "da");
        let word = state.pinyin.candidates().first().expect("da candidate").to_string();

        edit(&mut state, &mut text, vec![]);
        edit(&mut state, &mut text, vec![Event::Copy, Event::Cut]);
        assert_eq!(state.pinyin.preedit(), "da");
        assert_eq!(state.pinyin.candidates().first().copied(), Some(word.as_str()));
        assert_eq!(text, "pad");

        let press = |key| Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };
        edit(&mut state, &mut text, vec![
            press(Key::Space), Event::Text(" ".into()), press(Key::Enter),
        ]);
        assert!(!state.composing());
        assert_eq!(text, format!("pad{word}"));

        state.selected_all = true;
        edit(&mut state, &mut text, vec![Event::Copy, Event::Cut]);
        assert_eq!(text, format!("pad{word}"));
        assert!(state.selected_all);

        for letter in ['d', 'a'] {
            compose(&mut state, OverlayAction::Char(letter), &mut actions);
        }
        assert!(state.composing());
        compose(&mut state, OverlayAction::Hide, &mut actions);
        assert!(matches!(actions.as_slice(), [OverlayAction::Hide]));
        assert!(!state.composing());
        assert_eq!(text, format!("pad{word}"));
    }

    #[test]
    fn masked_input_never_copies_or_cuts_into_the_system_clipboard() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("synthetic");
        state.sync_target(Id::unique("masked-field"), &text);
        state.selected_all = true;
        let mut frame = ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::Copy, egui::Event::Cut],
            ..Default::default()
        }, |ui| {
            edit_physical(&mut state, &mut text, ui.ctx(), true, false, false);
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        assert_eq!(text, "synthetic");
        assert!(!frame.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_))));
        state.reset_focus();
        assert!(!state.selected_all);
        assert_no_pending_input(&state);
    }

    #[test]
    fn forward_delete_cancels_preedit_before_touching_the_selection() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("原名");
        state.sync_target(Id::unique("delete-selection"), &text);
        preedit(&mut state, "shi");
        state.selected_all = true;
        state.ctrl = true;
        let mut actions = Vec::new();
        compose(&mut state, OverlayAction::ForwardDelete, &mut actions);
        assert!(actions.is_empty() && state.selected_all && !state.composing());
        preedit(&mut state, "ni");
        let delete = || ctx.input_mut(|i| i.events.push(egui::Event::Key {
            key: egui::Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        }));
        delete();
        assert!(!edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert!(!state.composing() && state.selected_all);
        assert_eq!(text, "原名");
        delete();
        assert!(edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert!(text.is_empty());
    }

    #[test]
    fn physical_backspace_edits_preedit_first_and_paste_replaces_stale_input() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("原文");
        state.sync_target(Id::unique("field"), &text);
        preedit(&mut state, "shi");
        state.ctrl = true;
        state.alt = true;
        state.shift = true;
        ctx.input_mut(|i| i.events.push(egui::Event::Key {
            key: egui::Key::Backspace, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        }));
        assert!(!edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert_eq!(text, "原文");
        assert_eq!(state.pinyin.preedit(), "sh");
        assert!(!state.ctrl && !state.alt && !state.shift);
        let mut actions = Vec::new();
        compose(&mut state, OverlayAction::Char('i'), &mut actions);
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), "shi");
        assert!(ctx.input(|i| i.events.is_empty()));
        ctx.input_mut(|i| i.events.push(egui::Event::Paste("已选".into())));
        assert!(edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert_eq!(text, "原文已选");
        assert_no_pending_input(&state);
    }

    #[test]
    fn w52_launcher_paste_scope_retires_on_target_visit_and_reopen() {
        let ctx = egui::Context::default();
        ctx.input_mut(|input| input.raw.focused = true);
        let mut state = OskState::default();
        let target = Id::new("synthetic launcher target");
        let scope = LauncherPasteScope {
            owner: 42, login: 7, connection: (None, 9), logged_in: true,
            online: true, visit: 5, target, viewport: ctx.viewport_id(),
        };
        state.sync_target(target, "");
        state.request_launcher_paste(&ctx, scope);
        assert!(state.launcher_paste.is_some());
        // Exact same owner retains pending acknowledgement, but a threshold
        // or timestamp does not confer authority to a different field.
        state.retire_launcher_paste_unless(Some(scope));
        assert!(state.launcher_paste.is_some());
        state.retire_launcher_paste_unless(Some(LauncherPasteScope { visit: 6, ..scope }));
        assert!(state.launcher_paste.is_none());
        for changed in [
            LauncherPasteScope { owner: 43, ..scope },
            LauncherPasteScope { login: 8, ..scope },
            LauncherPasteScope { connection: (Some(10), 10), ..scope },
            LauncherPasteScope { online: false, ..scope },
            LauncherPasteScope { viewport: egui::ViewportId::from_hash_of("other"), ..scope },
        ] {
            state.request_launcher_paste(&ctx, scope);
            assert!(state.launcher_paste.is_some());
            state.retire_launcher_paste_unless(Some(changed));
            assert!(state.launcher_paste.is_none());
        }
        state.request_launcher_paste(&ctx, scope);
        state.sync_target(Id::new("another field"), "");
        assert!(state.launcher_paste.is_none());
        state.sync_target(target, "");
        state.request_launcher_paste(&ctx, scope);
        state.reset_focus(); // same numeric target after closing and reopening
        state.sync_target(target, "");
        assert!(state.take_launcher_paste(&ctx, Some(scope)).is_none());
        state.request_launcher_paste(&ctx, scope);
        // No provider delivery: physical Paste is independent even if a
        // managed request expires on this frame.
        assert!(state.take_launcher_paste(&ctx, Some(scope)).is_none());
        let mut text = String::new();
        ctx.input_mut(|i| i.events.push(egui::Event::Paste("physical".into())));
        assert!(edit_launcher_physical_segment(&mut state, &mut text, &ctx,
            true, true, false, None).0);
        assert_eq!(text, "physical");
    }

    #[test]
    fn w52_launcher_managed_literal_uses_existing_preedit_and_chat_paste_policy() {
        let ctx = egui::Context::default();
        ctx.input_mut(|input| input.raw.focused = true);
        let mut state = OskState::local_draft();
        let mut text = "old".to_owned();
        state.sync_target(Id::new("synthetic first field"), &text);
        // Like the launcher, establish the current field's input policy
        // before editing. A change of policy must retire old selection.
        state.allow_pinyin(true);
        apply_overlay_action(&mut state, &mut text, OverlayAction::SelectAll, None, false);
        preedit(&mut state, "shi");
        assert!(state.selected_all);
        let before = state.pinyin.revision();
        assert!(!edit_launcher_physical_segment(&mut state, &mut text, &ctx,
            true, true, false, Some("\u{0000}".into())).0);
        assert_eq!(text, "old");
        assert_eq!(state.pinyin.revision(), before);
        assert!(state.selected_all);
        ctx.input_mut(|i| i.events.push(egui::Event::Paste("+physical".into())));
        assert!(edit_launcher_physical_segment(&mut state, &mut text, &ctx,
            true, true, false, Some("managed".into())).0);
        assert_eq!(text, "managed+physical");
        assert!(!state.composing());
        assert!(ctx.input(|i| i.events.is_empty()));
        assert!(!edit_launcher_physical_segment(&mut state, &mut text, &ctx,
            true, true, false, None).0);
        assert_eq!(text, "managed+physical");

        // A physical Tab splits the real edit stream. The accepted old
        // reply cannot be passed again to the field selected by that Tab.
        ctx.input_mut(|i| i.events.extend([
            egui::Event::Key { key: egui::Key::Tab, physical_key: None,
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE },
            egui::Event::Paste("new-field-physical".into()),
        ]));
        assert_eq!(edit_launcher_physical_segment(&mut state, &mut text, &ctx,
            true, true, true, Some("-old-field".into())), (true, 1));
        assert_eq!(text, "managed+physical-old-field");
        let mut next = String::new();
        state.sync_target(Id::new("synthetic second field"), &next);
        assert!(edit_launcher_physical_segment(&mut state, &mut next, &ctx,
            true, true, true, None).0);
        assert_eq!(next, "new-field-physical");

        let target = super::super::ChatTarget::Friend(42);
        state.sync_target(Id::unique(("bp-osk-chat", target)), "");
        text.clear();
        assert!(edit_launcher_chat_physical(&mut state, &mut text, &ctx, true, target,
            Some("a\r\nb".into())).0);
        assert_eq!(text, "a\nb");
        assert!(state.physical_draft_frame(&ctx));
        let old = text.clone();
        assert!(!edit_launcher_chat_physical(&mut state, &mut text, &ctx, true,
            super::super::ChatTarget::Friend(43), Some("wrong".into())).0);
        assert_eq!(text, old);
    }

    #[test]
    fn w52_soft_paste_preserves_composition_page_and_selection_until_accepted_payload() {
        let ctx=egui::Context::default();
        let mut state=OskState::local_draft();
        let mut text=String::from("original");
        state.sync_target(Id::unique("w52-paste-synthetic"),&text);
        state.allow_pinyin(true);
        let _=apply_overlay_action(&mut state,&mut text,OverlayAction::SelectAll,None,false);
        preedit(&mut state,"shi");
        assert!(state.selected_all);
        assert!(state.pinyin.next_page());
        let revision=state.pinyin.revision();
        let caret=state.caret;
        let mut actions=Vec::new();
        compose(&mut state,OverlayAction::Paste,&mut actions);
        assert_eq!(actions,[OverlayAction::Paste]);
        let request=apply_overlay_action(&mut state,&mut text,actions[0],None,false);
        assert!(request.request_paste && !request.changed);
        assert_eq!(state.pinyin.preedit(),"shi");
        assert_eq!((state.pinyin.page(),state.pinyin.revision()),(2,revision));
        assert!(state.selected_all);
        // Ctrl+V is also a request, not a textual edit.
        state.ctrl = true;
        actions.clear();
        compose(&mut state,OverlayAction::Char('v'),&mut actions);
        assert_eq!(actions,[OverlayAction::Char('v')]);
        let request=apply_overlay_action(&mut state,&mut text,actions[0],None,false);
        assert!(request.request_paste && !request.changed);
        assert!(state.selected_all);
        assert_eq!(state.caret,caret);
        assert_eq!((state.pinyin.page(),state.pinyin.revision()),(2,revision));
        for literal in ["","\u{2028}","\u{0000}"] {
            ctx.input_mut(|i|i.events.push(egui::Event::Paste(literal.into())));
            assert!(!edit_physical(&mut state,&mut text,&ctx,true,false,true));
            assert_eq!(text,"original");
            assert_eq!(state.caret,caret);
            assert!(state.selected_all);
            assert_eq!(state.pinyin.preedit(),"shi");
            assert_eq!((state.pinyin.page(),state.pinyin.revision()),(2,revision));
        }
        ctx.input_mut(|i|i.events.extend([
            egui::Event::Paste("literal".into()),
            egui::Event::Key{key:egui::Key::Enter,physical_key:None,pressed:true,
                repeat:false,modifiers:egui::Modifiers::NONE},
        ]));
        assert!(edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,"literal");
        assert!(!state.selected_all);
        assert!(state.pinyin.is_empty());
        assert!(!ctx.input(|i|i.key_pressed(egui::Key::Enter)));
    }

    #[test]
    fn physical_candidate_uses_the_displayed_page_and_never_submits() {
        use egui::{Event, Key, Modifiers};
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        for (code, literal, slot) in [(Key::Space, " ", 0), (Key::Num2, "2", 1), (Key::Num5, "5", 4)] {
            let ctx = egui::Context::default();
            let mut state = OskState::default();
            let mut text = String::from("甲乙");
            state.caret = 1;
            preedit(&mut state, "shi");
            assert!(state.pinyin.next_page());
            let expected = state.pinyin.candidates()[slot];
            ctx.input_mut(|i| i.events.extend([key(code), Event::Text(literal.into()), key(Key::Enter)]));
            assert!(edit_physical(&mut state, &mut text, &ctx, true, false, true));
            assert_eq!(text, format!("甲{expected}乙"));
            assert_eq!(state.caret, 1 + expected.chars().count());
            assert!(!ctx.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(code)));
            assert_eq!(state.preedit_edit_frame, Some(ctx.cumulative_frame_nr()));
        }
    }

    fn alias_physical_events(state: &mut OskState, text: &mut String, events: Vec<egui::Event>) -> Vec<egui::Event> {
        let ctx = egui::Context::default();
        let mut remaining = None;
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            if remaining.is_none() {
                edit_alias_physical(state, text, ui.ctx(), 80);
                assert!(state.physical_draft_frame(ui.ctx()));
                remaining = Some(ui.input(|i| i.events.clone()));
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        remaining.expect("alias physical pass ran")
    }

    fn alias_key(key: egui::Key) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn w52_alias_physical_rejects_only_the_overflow_and_preserves_the_existing_tail() {
        use egui::{Event, Key};
        let mut keyboard = OskState::local_draft();
        let mut text = format!("前{}尾🎮", "x".repeat(77));
        let before = text.clone();
        keyboard.sync_target(Id::unique("alias"), &text);
        keyboard.caret = 2;
        let rest = alias_physical_events(&mut keyboard, &mut text, vec![Event::Paste("多余".into())]);
        assert!(rest.is_empty());
        assert_eq!((text.as_str(), keyboard.caret, keyboard.selected_all), (before.as_str(), 2, false));

        // Preserve event order. Reject the first insert, then accept a real
        // deletion followed by a fitting insert in the same frame.
        let rest = alias_physical_events(&mut keyboard, &mut text, vec![
            Event::Text("不能插".into()), alias_key(Key::Backspace), Event::Paste("接多".into()),
        ]);
        assert!(rest.is_empty());
        assert_eq!(text, format!("前接{}尾🎮", "x".repeat(76)));
        assert_eq!((text.chars().count(), keyboard.caret, keyboard.selected_all), (80, 2, false));
    }

    #[test]
    fn w52_alias_paste_never_splits_a_cluster_and_preserves_selection_on_refusal() {
        use egui::Event;
        let mut keyboard = OskState::local_draft();
        let mut text = format!("左{}尾", "z".repeat(77));
        let before = text.clone();
        keyboard.sync_target(Id::unique("alias"), &text);
        keyboard.caret = 1;
        alias_physical_events(&mut keyboard, &mut text, vec![Event::Paste("e\u{301}👩‍💻".into())]);
        assert_eq!(text, before);
        assert_eq!(keyboard.caret, 1);

        let _ = apply_overlay_action(&mut keyboard, &mut text, OverlayAction::SelectAll, Some(80), false);
        alias_physical_events(&mut keyboard, &mut text, vec![Event::Paste("\u{2028}".into())]);
        assert_eq!(text, before);
        assert!(keyboard.selected_all);
        assert_eq!(keyboard.caret, 79);
        alias_physical_events(&mut keyboard, &mut text, vec![Event::Paste(format!("{}👩‍💻", "新".repeat(79)))]);
        assert_eq!(text, "新".repeat(79));
        assert_eq!((keyboard.caret, keyboard.selected_all), (79, false));
    }

    #[test]
    fn w52_alias_physical_candidate_is_atomic_and_does_not_leak_its_key() {
        use egui::{Event, Key};
        let mut keyboard = OskState::local_draft();
        preedit(&mut keyboard, "nihaoyouxi");
        let expected = keyboard.pinyin.candidates()[0];
        assert_eq!(expected, "你好");
        let mut text = format!("前{}末", "x".repeat(77));
        let before = text.clone();
        keyboard.caret = 1;
        let pick = || vec![alias_key(Key::Space), Event::Text(" ".into()), alias_key(Key::Enter)];
        assert!(alias_physical_events(&mut keyboard, &mut text, pick()).is_empty());
        assert_eq!((text.as_str(), keyboard.caret), (before.as_str(), 1));
        assert_eq!(keyboard.pinyin.preedit(), "nihaoyouxi");

        text = format!("前{}末", "x".repeat(76));
        assert!(alias_physical_events(&mut keyboard, &mut text, pick()).is_empty());
        assert_eq!(text, format!("前你好{}末", "x".repeat(76)));
        assert_eq!((text.chars().count(), keyboard.caret), (80, 3));
        assert_eq!(keyboard.pinyin.preedit(), "youxi");
    }

    #[test]
    fn w52_alias_overlay_rejects_an_unfitting_word_then_inserts_the_whole_selection() {
        let mut keyboard = OskState::local_draft();
        preedit(&mut keyboard, "nihaoyouxi");
        let mut text = format!("前{}末", "x".repeat(77));
        let before = text.clone();
        keyboard.caret = 1;
        let mut actions = Vec::new();
        keyboard.alias_overlay_edit = Some(AliasOverlayEdit::new(1));
        compose(&mut keyboard, OverlayAction::Submit, &mut actions);
        assert!(actions.is_empty());
        assert_eq!(text, before);
        assert_eq!(keyboard.pinyin.preedit(), "nihaoyouxi");
        assert_eq!(keyboard.caret, 1);

        let _ = apply_overlay_action(&mut keyboard, &mut text, OverlayAction::SelectAll, Some(80), false);
        keyboard.alias_overlay_edit = Some(AliasOverlayEdit::new(alias_room_for_insert(&keyboard, &text, 80)));
        compose(&mut keyboard, OverlayAction::Submit, &mut actions);
        let edit = keyboard.alias_overlay_edit.take().unwrap();
        assert_eq!(edit.chunks.iter().map(|chunk| chunk.span.clone()).collect::<Vec<_>>(), vec![0..2]);
        let outcome = apply_bounded_overlay_edits(&mut keyboard, &mut text, 80, &actions, edit, true);
        assert!(!outcome.hide && !outcome.submitted && !outcome.rejected_word);
        assert_eq!((text.as_str(), keyboard.caret, keyboard.selected_all), ("你好", 2, false));
        assert_eq!(keyboard.pinyin.preedit(), "youxi");
    }

    #[test]
    fn w53_bounded_overlay_rechecks_replacement_budget_before_inserting() {
        let mut keyboard = OskState::local_draft();
        preedit(&mut keyboard, "nihao");
        let mut text = "xyz".to_owned();
        keyboard.caret = 1;
        keyboard.selected_all = true;
        keyboard.alias_overlay_edit = Some(AliasOverlayEdit::new(4));
        let mut actions = Vec::new();
        compose(&mut keyboard, OverlayAction::Submit, &mut actions);
        assert_eq!(actions, vec![OverlayAction::Char('你'), OverlayAction::Char('好')]);
        let edit = keyboard.alias_overlay_edit.take().unwrap();
        // The current paint invalidated the old selection before applying.
        keyboard.selected_all = false;
        let out = apply_bounded_overlay_edits(&mut keyboard, &mut text, 4, &actions, edit, true);
        assert!(out.rejected_word && !out.hide && !out.submitted);
        assert_eq!((text.as_str(), keyboard.caret, keyboard.selected_all), ("xyz", 1, false));
        assert_eq!((keyboard.pinyin.preedit(), keyboard.pinyin.page()), ("nihao", 1));
    }

    #[test]
    fn w52_alias_overlay_joined_literal_has_no_partial_insert() {
        let mut keyboard = OskState::local_draft();
        let mut text = format!("前{}末", "x".repeat(75));
        keyboard.caret = 1;
        let joined = "👩‍💻";
        let mut actions = Vec::new();
        keyboard.alias_overlay_edit = Some(AliasOverlayEdit::new(2));
        assert!(!alias_can_emit_chunk(&keyboard, &actions, joined));
        keyboard.alias_overlay_edit = Some(AliasOverlayEdit::new(3));
        assert!(alias_can_emit_chunk(&keyboard, &actions, joined));
        emit_overlay_chunk(&mut keyboard, &mut actions, joined, None);
        let edit = keyboard.alias_overlay_edit.take().unwrap();
        let outcome = apply_bounded_overlay_edits(&mut keyboard, &mut text, 80, &actions, edit, true);
        assert!(!outcome.hide && !outcome.submitted && !outcome.rejected_word);
        assert_eq!(text, format!("前{joined}{}末", "x".repeat(75)));
        assert_eq!((text.chars().count(), keyboard.caret), (80, 4));
    }

    #[test]
    fn physical_candidate_never_selects_an_unseen_word() {
        use egui::{Event, Key, Modifiers};
        let key = |key, repeat| Event::Key { key, physical_key: None, pressed: true, repeat, modifiers: Modifiers::NONE };
        for (prior, repeated, rest) in [
            (Some(Key::PageDown), false, "shi"),
            (Some(Key::Backspace), false, "sh"),
            (None, true, "shi"),
        ] {
            let ctx = egui::Context::default();
            let mut state = OskState::default();
            let mut text = String::new();
            preedit(&mut state, "shi");
            ctx.input_mut(|i| {
                if let Some(k) = prior {
                    i.events.push(key(k, false));
                }
                i.events.extend([key(Key::Num2, repeated), Event::Text("2".into())]);
            });
            assert!(!edit_physical(&mut state, &mut text, &ctx, true, false, true));
            assert_eq!(state.pinyin.preedit(), rest);
            assert!(text.is_empty());
            assert_eq!(ctx.input(|i| i.key_pressed(Key::PageDown)), prior == Some(Key::PageDown));
        }
    }

    #[test]
    fn physical_candidate_keeps_the_suffix_and_distinguishes_literal_input() {
        use egui::{Event, Key, Modifiers};
        let space = || Event::Key {
            key: Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("旧");
        // Switching layouts clears any old selection. Select the draft in
        // the active layout before composing its replacement.
        state.allow_pinyin(true);
        state.selected_all = true;
        preedit(&mut state, "nihaoyouxi");
        assert!(state.selected_all);
        state.focus.current = Some(submit_key_id());
        ctx.input_mut(|i| i.events.extend([space(), Event::Text(" ".into())]));
        assert!(edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert_eq!(text, "你好");
        assert!(!state.selected_all);
        assert_eq!(state.pinyin.preedit(), "youxi");
        assert_eq!(state.focus.current, Some(submit_key_id()));

        state.cancel_preedit();
        preedit(&mut state, "fps");
        state.focus.current = Some(submit_key_id());
        assert!(state.pinyin.candidates().is_empty());
        ctx.input_mut(|i| i.events = vec![space(), Event::Text(" ".into())]);
        assert!(edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert_eq!(text, "你好fps");
        assert!(!state.composing());
        assert_ne!(state.focus.current, Some(submit_key_id()));

        for (events, allowed, literal) in [
            (vec![Event::Paste("1".into())], true, "1"),
            (vec![Event::Text("2".into())], true, "2"),
            (vec![space(), Event::Text("3".into())], true, "3"),
            (vec![space(), Event::Text(" ".into())], false, " "),
        ] {
            let mut state = OskState::default();
            preedit(&mut state, "ni");
            let mut text = String::new();
            ctx.input_mut(|i| i.events = events);
            assert!(edit_physical(&mut state, &mut text, &ctx, true, false, allowed));
            assert_eq!(text, literal);
        }
    }

    #[test]
    fn w30_retired_same_frame_candidate_pairs_never_become_literal_spaces_or_digits() {
        use egui::{Event, Key, Modifiers};
        let key = |key, repeat| Event::Key { key, physical_key: None, pressed: true, repeat, modifiers: Modifiers::NONE };
        for (spelling, code, literal, slot) in [
            ("fps", Key::Space, " ", None),
            ("shi", Key::Num2, "2", Some(1usize)),
        ] {
            let ctx = egui::Context::default();
            let mut state = OskState::default();
            let mut text = String::from("旧");
            state.sync_target(Id::unique("synthetic-retired-candidate"), &text);
            preedit(&mut state, spelling);
            let expected = if let Some(slot) = slot {
                state.pinyin.candidates()[slot].to_owned()
            } else {
                assert!(state.pinyin.candidates().is_empty());
                spelling.to_owned()
            };
            let tail = if slot.is_some() { (Key::Num3, "3") } else { (Key::Space, " ") };
            ctx.input_mut(|i| i.events.extend([
                key(code, false), Event::Text(literal.into()),
                key(code, true), Event::Text(literal.into()),
                key(tail.0, false), Event::Text(tail.1.into()),
                key(Key::Enter, false),
            ]));
            assert!(edit_physical(&mut state, &mut text, &ctx, true, false, true));
            assert_eq!(text, format!("旧{expected}"));
            assert!(!state.composing());
            assert_eq!(state.caret, text.chars().count());
            assert_eq!(state.preedit_edit_frame, Some(ctx.cumulative_frame_nr()));
            assert!(!ctx.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(code) || i.key_pressed(tail.0)));
            assert!(ctx.input(|i| !i.events.iter().any(|e| matches!(e, Event::Text(_)))));
        }
    }

    #[test]
    fn w30_last_syllable_backspace_retires_pairs_but_next_frame_literal_digits_work() {
        use egui::{Event, Key, Modifiers};
        let key = |key, repeat| Event::Key { key, physical_key: None, pressed: true, repeat, modifiers: Modifiers::NONE };
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("旧");
        state.sync_target(Id::unique("synthetic-correction"), &text);
        preedit(&mut state, "n");
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,800.0));
        let mut run = |events: Vec<Event>, now: f64| {
            let mut handled = None;
            let mut out = ctx.run_ui(egui::RawInput { events, time: Some(now), screen_rect: Some(screen),
                ..Default::default() }, |ui| {
                if handled.is_none() { handled = Some(edit_physical(&mut state, &mut text, ui.ctx(), true, false, true)); }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (handled.unwrap(), text.clone(), state.composing(), state.preedit_edit_frame)
        };
        let first = run(vec![
            key(Key::Backspace,false), key(Key::Space,false), Event::Text(" ".into()),
            key(Key::Space,true), Event::Text(" ".into()),
            key(Key::Enter,false),
        ],1.0);
        assert!(!first.0 && first.1 == "旧" && !first.2);
        assert!(!ctx.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space)));
        let next = run(vec![key(Key::Num2,false),Event::Text("2".into()),
            key(Key::Space,false),Event::Text(" ".into())],1.016);
        assert!(next.0 && next.1 == "旧2 " && !next.2);
        assert_ne!(first.3, next.3, "fresh next-frame literal is not fenced by retired candidate");
    }


    #[test]
    fn w47_physical_backspace_repeat_stays_in_its_preedit_and_owner_domain() {
        use egui::{Event, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = "甲A👩‍💻乙".to_owned();
        state.sync_target(Id::unique("w47-edit-first"), &text);
        state.caret = 5; // after the complete joined emoji, before 乙.
        preedit(&mut state, "sh");
        let key = |pressed, repeat| Event::Key {
            key: Key::Backspace, physical_key: None, pressed, repeat, modifiers: Modifiers::NONE,
        };
        let run = |state: &mut OskState, text: &mut String, events: Vec<Event>, time| {
            let mut pending = Some(events);
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| {
                if let Some(events) = pending.take() {
                    ui.ctx().input_mut(|i| i.events = events);
                    result = Some(edit_physical(state, text, ui.ctx(), true, false, true));
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            result.unwrap()
        };
        // Same down: sh -> s -> empty. Extra repeats in this and later frames
        // cannot delete the committed emoji or neighboring Latin/Han symbols.
        assert!(!run(&mut state, &mut text, vec![key(true, false), key(true, true), key(true, true)], 1.0));
        assert!(!state.composing());
        assert_eq!((text.as_str(), state.caret), ("甲A👩‍💻乙", 5));
        assert!(!run(&mut state, &mut text, vec![key(true, true)], 1.1));
        assert_eq!(text, "甲A👩‍💻乙");
        // Reopening the same spelling domain is not the original down.
        preedit(&mut state, "n");
        assert!(!run(&mut state, &mut text, vec![key(true, true)], 1.15));
        assert_eq!(state.pinyin.preedit(), "n");
        state.cancel_preedit();
        // A fresh down after release may delete; same-domain repeat remains
        // useful and removes only the intended preceding cluster.
        assert!(!run(&mut state, &mut text, vec![key(false, false)], 1.2));
        assert!(run(&mut state, &mut text, vec![key(true, false)], 1.3));
        assert_eq!((text.as_str(), state.caret), ("甲A乙", 2));
        assert!(run(&mut state, &mut text, vec![key(true, true)], 1.4));
        assert_eq!((text.as_str(), state.caret), ("甲乙", 1));

        let mut next = "新👩‍💻B".to_owned();
        state.sync_target(Id::unique("w47-edit-next"), &next);
        assert!(!run(&mut state, &mut next, vec![key(true, true)], 1.5));
        assert_eq!(next, "新👩‍💻B");
        assert!(run(&mut state, &mut next, vec![key(false, false), key(true, false)], 1.6));
        assert_eq!(next, "新👩‍💻");
    }

    #[test]
    fn w30_retired_candidate_preserves_unpaired_text_paste_and_nonvisible_slots() {
        use egui::{Event, Key, Modifiers};
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat:false, modifiers:Modifiers::NONE };
        let ctx=egui::Context::default();
        let mut state=OskState::default();
        let mut text=String::from("旧");
        state.sync_target(Id::unique("synthetic-literal-distinction"),&text);
        preedit(&mut state,"fps");
        assert!(state.pinyin.candidates().is_empty());
        ctx.input_mut(|i| i.events.extend([
            key(Key::Space),Event::Text(" ".into()),
            // Num5 had no visible slot; this is genuine literal text.
            key(Key::Num5),Event::Text("5".into()),
            key(Key::Space),Event::Text(" ".into()),
            // Standalone Text and Paste are never guessed to be candidates.
            Event::Text("5".into()), Event::Paste("!".into()),
        ]));
        assert!(edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,"旧fps55!");
        assert!(!state.composing());
    }

    #[test]
    fn w52_empty_space_raw_commit_is_ordered_but_visible_or_retired_candidates_stay_fenced() {
        use egui::{Event,Key,Modifiers};
        let key = |code,repeat| Event::Key { key:code, physical_key:None, pressed:true,repeat,modifiers:Modifiers::NONE };
        let ctx=egui::Context::default();
        ctx.input_mut(|input| input.raw.focused = true);
        let mut state=OskState::default();
        let mut text="old".to_owned();
        state.sync_target(Id::unique("synthetic-paste-order"),&text);
        preedit(&mut state,"fps");
        assert!(state.pinyin.candidates().is_empty());
        ctx.input_mut(|i| i.events.extend([key(Key::Space,false),Event::Text(" ".into()),
            Event::Paste("!".into()),key(Key::Enter,false)]));
        assert!(edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,"oldfps!");
        assert!(!state.composing());
        assert!(!ctx.input(|i|i.key_pressed(Key::Enter)));

        // A visible candidate in a frame with paste still has no authority
        // to insert before the literal payload.
        preedit(&mut state,"shi");
        assert!(!state.pinyin.candidates().is_empty());
        let revision=state.pinyin.revision();
        ctx.input_mut(|i| {
            i.events.clear();
            i.events.extend([key(Key::Space,false),Event::Text(" ".into()),Event::Paste("\u{0000}".into())]);
        });
        assert!(!edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,"oldfps!");
        assert_eq!((state.pinyin.preedit(),state.pinyin.revision()),("shi",revision));
        ctx.input_mut(|i| {
            i.events.clear();
            i.events.extend([key(Key::Space,false),Event::Text(" ".into()),Event::Paste("?".into())]);
        });
        assert!(edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,"oldfps!?");
        assert!(!state.composing());

        // An earlier rejected literal/managed payload, or a repeat, cannot
        // re-authorize a Space aimed at the old composition.
        for (paste_first, repeat) in [(true,false),(false,true)] {
            state.cancel_preedit();
            preedit(&mut state,"fps");
            let revision=state.pinyin.revision();
            ctx.input_mut(|i| {
                i.events.clear();
                if paste_first { i.events.push(Event::Paste("\u{0000}".into())); }
                i.events.extend([key(Key::Space,repeat),Event::Text(" ".into())]);
                if !paste_first { i.events.push(Event::Paste("\u{0000}".into())); }
            });
            assert!(!edit_physical(&mut state,&mut text,&ctx,true,false,true));
            assert_eq!(text,"oldfps!?");
            assert_eq!((state.pinyin.preedit(),state.pinyin.revision()),("fps",revision));
        }
        // The managed visit's already validated reply occupies the first
        // edit position, even when the literal itself is rejected.
        state.cancel_preedit();
        preedit(&mut state,"fps");
        let revision=state.pinyin.revision();
        ctx.input_mut(|i| {
            i.events.clear();
            i.events.extend([key(Key::Space,false),Event::Text(" ".into())]);
        });
        assert!(!edit_launcher_physical_segment(&mut state,&mut text,&ctx,true,true,false,
            Some("\u{0000}".into())).0);
        assert_eq!(text,"oldfps!?");
        assert_eq!((state.pinyin.preedit(),state.pinyin.revision()),("fps",revision));
        // Genuine policy revocation still retires the old field's selection.
        apply_overlay_action(&mut state,&mut text,OverlayAction::SelectAll,None,false);
        assert!(state.selected_all);
        state.allow_pinyin(false);
        assert!(!state.selected_all && !state.composing());
    }

    #[test]
    fn w30_preedit_retirement_is_not_a_sticky_english_or_new_composition_mask() {
        use egui::{Event, Key, Modifiers};
        let key=|key| Event::Key { key,physical_key:None,pressed:true,repeat:false,modifiers:Modifiers::NONE };
        let ctx=egui::Context::default();
        let mut state=OskState::default();
        let mut text=String::from("旧");
        state.sync_target(Id::unique("synthetic-language-change"),&text);
        preedit(&mut state,"n");
        ctx.input_mut(|i| i.events.extend([key(Key::Delete),key(Key::Space),Event::Text(" ".into())]));
        assert!(!edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,"旧");
        assert!(!state.composing());
        state.allow_pinyin(false);
        ctx.input_mut(|i| i.events.extend([key(Key::Num1),Event::Text("1".into())]));
        assert!(edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,"旧1");
        state.allow_pinyin(true);
        preedit(&mut state,"shi");
        let chosen=state.pinyin.candidates()[0].to_owned();
        ctx.input_mut(|i| i.events.extend([key(Key::Num1),Event::Text("1".into())]));
        assert!(edit_physical(&mut state,&mut text,&ctx,true,false,true));
        assert_eq!(text,format!("旧1{chosen}"));
        assert!(!state.composing());
    }

    #[test]
    fn w30_visible_suffix_requires_a_new_candidate_round() {
        use egui::{Event, Key, Modifiers};
        let key=|pressed, repeat| Event::Key {key:Key::Space,physical_key:None,pressed,repeat,modifiers:Modifiers::NONE};
        let ctx=egui::Context::default();
        let mut state=OskState::default();
        let mut text=String::new();
        state.sync_target(Id::unique("synthetic-visible-suffix"),&text);
        preedit(&mut state,"nihaoyouxi");
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,800.0));
        let mut run=|now,events| {
            let mut handled=None;
            let mut out=ctx.run_ui(egui::RawInput {events,time:Some(now),screen_rect:Some(screen),..Default::default()},|ui| {
                if handled.is_none(){handled=Some(edit_physical(&mut state,&mut text,ui.ctx(),true,false,true));}
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (handled.unwrap(),text.clone(),state.pinyin.preedit().to_owned())
        };
        let initial=run(1.0,vec![key(true,false),Event::Text(" ".into()),key(true,true),Event::Text(" ".into()),
            key(false,false),key(true,false),Event::Text(" ".into())]);
        assert!(initial.0 && initial.1=="你好" && initial.2=="youxi");
        // egui derives repeat from keys_down, overriding a supplied false.
        // A held Space must not choose the suffix in a later frame either.
        let held=run(1.016,vec![key(true,true),Event::Text(" ".into())]);
        assert!(!held.0 && held.1==initial.1 && held.2==initial.2);
        let released=run(1.032,vec![key(false,false)]);
        assert!(!released.0 && released.1==initial.1 && released.2==initial.2);
        // Only this new physical down after a real release starts a new round.
        let fresh=run(1.048,vec![key(true,false),Event::Text(" ".into())]);
        assert!(fresh.0 && fresh.1.starts_with("你好") && fresh.1!="你好" && fresh.2.len()<initial.2.len());
    }

    #[test]
    fn physical_edit_and_enter_cannot_submit_after_preedit_changes() {
        use egui::{Event, Key, Modifiers};
        let key = |key| Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };
        for edit in [key(Key::Backspace), Event::Paste("新".into()), Event::Text("字".into())] {
            for enter_first in [false, true] {
                let ctx = egui::Context::default();
                let mut state = OskState::default();
                let mut text = String::from("旧");
                state.sync_target(Id::unique("field"), &text);
                preedit(&mut state, "n");
                let mut events = [edit.clone(), key(Key::Enter)];
                if enter_first {
                    events.reverse();
                }
                ctx.input_mut(|i| i.events.extend(events));
                edit_physical(&mut state, &mut text, &ctx, true, false, true);
                assert!(!state.composing());
                assert!(!ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)));
                ctx.input_mut(|i| i.events.push(key(Key::Enter)));
                edit_physical(&mut state, &mut text, &ctx, true, false, true);
                assert!(ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)));
            }
        }
    }

    #[test]
    fn tab_leaving_preedit_does_not_forward_enter_to_the_next_field() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::new();
        state.sync_target(Id::unique("old"), &text);
        preedit(&mut state, "shi");
        ctx.input_mut(|i| i.events.extend([egui::Key::Tab, egui::Key::Enter].map(|key| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        })));
        assert_eq!(edit_physical_segment(&mut state, &mut text, &ctx, true, false, true, true), (false, 1));
        state.sync_target(Id::unique("new"), &text);
        assert!(!state.composing());
        assert_eq!(state.preedit_edit_frame, Some(ctx.cumulative_frame_nr()));
        assert!(!ctx.input(|i| i.key_pressed(egui::Key::Enter)));
    }

    #[test]
    fn physical_preedit_correction_blocks_only_the_same_frames_confirmation() {
        use egui::{Event, Key, Modifiers};
        let erase = Event::Key {
            key: Key::Backspace, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };
        for (spelling, edit, confirm, expected) in [
            ("n", erase.clone(), false, "旧"),
            ("n", erase, true, "旧"),
            ("shi", Event::Paste("新".into()), false, "旧新"),
        ] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
            let mut state = OskState::default();
            let mut text = String::from("旧");
            state.sync_target(Id::unique("field"), &text);
            preedit(&mut state, spelling);
            let frame = |state: &mut OskState, text: &mut String, events, input, now| {
                let raw = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
                let mut pending = Some(input);
                let mut actions = Vec::new();
                let mut rendered = ctx.run_ui(raw, |ui| {
                    if let Some(input) = pending.take() {
                        edit_physical(state, text, ui.ctx(), true, false, true);
                        actions = draw_overlay(state, ui, &Theme::default(), 0.72, screen, now, "Done", input);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut rendered);
                actions
            };
            assert!(frame(&mut state, &mut text, vec![], OskInput::default(), 1.0).is_empty());
            state.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 12usize)));
            let press = OskInput { confirm, rt: !confirm, ..Default::default() };
            assert!(frame(&mut state, &mut text, vec![edit], press, 1.3).is_empty());
            assert_eq!(text, expected);
            let rt = OskInput { rt: true, ..Default::default() };
            assert_eq!(frame(&mut state, &mut text, vec![], rt, 1.6), [OverlayAction::Submit]);
        }
    }

    #[test]
    fn composing_with_modifiers_consumes_rt_and_shoulder_keys() {
        use OverlayAction::*;
        for ctrl in [true, false] {
            let mut state = OskState::default();
            let mut actions = Vec::new();
            let mut text = "草稿".to_string();
            state.sync_target(Id::unique("modifier-draft"), &text);
            preedit(&mut state, "nihao");
            state.ctrl = ctrl;
            state.alt = !ctrl;
            compose(&mut state, Submit, &mut actions);
            assert_eq!(actions, [Char('你'), Char('好')]);
            for action in actions.drain(..) {
                assert!(!apply_overlay_action(&mut state, &mut text, action, None, false).submitted);
            }
            assert_eq!(text, "草稿你好");
            preedit(&mut state, "shi");
            state.ctrl = ctrl;
            state.alt = !ctrl;
            compose(&mut state, CaretRight, &mut actions);
            assert!(actions.is_empty());
            assert_eq!(state.pinyin.page(), 2);
            assert_eq!(state.caret, 4);
        }
    }

    #[test]
    fn handheld_pinyin_commits_without_sending_and_never_composes_guard_codes() {
        use OverlayAction::*;
        let mut state = OskState::default();
        state.allow_pinyin(true);
        let mut actions = Vec::new();
        for ch in "nihao".chars() {
            compose(&mut state, Char(ch), &mut actions);
        }
        assert!(actions.is_empty());
        assert!(state.pinyin.candidates().contains(&"你好"));
        let slot = state.pinyin.candidates().iter().position(|&s| s == "你好").unwrap();
        commit_candidate(&mut state, slot, &mut actions);
        assert_eq!(actions, [Char('你'), Char('好')]);
        actions.clear();
        compose(&mut state, Char('n'), &mut actions);
        compose(&mut state, Char('i'), &mut actions);
        compose(&mut state, Backspace, &mut actions);
        assert_eq!(state.pinyin.preedit(), "n");
        compose(&mut state, Escape, &mut actions);
        assert!(state.pinyin.is_empty() && actions.is_empty());
        compose(&mut state, Char('m'), &mut actions);
        state.sync_target(Id::unique("another-field"), "");
        assert!(state.pinyin.is_empty());
        compose(&mut state, Char('n'), &mut actions);
        state.allow_pinyin(false);
        compose(&mut state, Char('a'), &mut actions);
        compose(&mut state, Char('1'), &mut actions);
        assert!(state.pinyin.is_empty());
        assert_eq!(actions, [Char('a'), Char('1')]);
    }

    #[test]
    fn pinyin_confirmation_cannot_submit_a_chat_prefix_with_modifiers() {
        for raw in ["ni", "zzzzzzzzzz"] {
            for (ctrl, alt) in [(false, false), (true, false), (false, true), (true, true)] {
                let mut state = OskState::default();
                preedit(&mut state, raw);
                state.ctrl = ctrl;
                state.alt = alt;
                let mut actions = Vec::new();
                compose(&mut state, OverlayAction::Submit, &mut actions);
                assert!(!actions.is_empty());
                assert!(actions.iter().all(|op| matches!(op, OverlayAction::Char(_))));
                assert!(!state.ctrl && !state.alt);
            }
        }
    }

    #[test]
    fn missing_slots_keep_digits_and_never_submit() {
        use OverlayAction::*;
        for c in "0123456789，。!".chars() {
            let mut state = OskState::default();
            preedit(&mut state, "qqq");
            assert!(state.pinyin.candidates().is_empty());
            let mut out = Vec::new();
            compose(&mut state, Char(c), &mut out);
            assert_eq!(out, [Char('q'), Char('q'), Char('q'), Char(c)]);
            assert!(!state.composing());
        }
        let mut state = OskState::default();
        preedit(&mut state, "shi");
        while state.pinyin.next_page() {}
        assert!(state.pinyin.candidates().len() < 5);
        let first = state.pinyin.candidates()[0];
        let mut out = Vec::new();
        compose(&mut state, Char('5'), &mut out);
        assert_eq!(out, first.chars().chain(['5']).map(Char).collect::<Vec<_>>());
        assert!(!state.composing());
        preedit(&mut state, "nihao");
        let second = state.pinyin.candidates()[1];
        out.clear();
        compose(&mut state, Char('2'), &mut out);
        assert_eq!(out, second.chars().map(Char).collect::<Vec<_>>());
    }

    #[test]
    fn pinyin_pages_do_not_move_the_caret_or_submit_search() {
        use OverlayAction::*;
        let mut state = OskState::default();
        state.allow_pinyin(true);
        let mut actions = Vec::new();
        for ch in "shi".chars() {
            compose(&mut state, Char(ch), &mut actions);
        }
        assert!(state.pinyin.page_count() > 1);
        compose(&mut state, CaretRight, &mut actions);
        assert_eq!(state.pinyin.page(), 2);
        compose(&mut state, CaretLeft, &mut actions);
        assert_eq!(state.pinyin.page(), 1);
        assert!(actions.is_empty());
        compose(&mut state, Submit, &mut actions);
        assert!(!actions.is_empty() && !actions.contains(&Submit));
        assert!(state.pinyin.is_empty());
        state.switch_layout();
        assert!(!state.pinyin_enabled && !state.cyrillic);
        state.switch_layout();
        assert!(state.cyrillic);
        state.switch_layout();
        assert!(state.pinyin_enabled && !state.cyrillic);
    }

    #[test]
    fn osk_layers_have_four_non_empty_rows() {
        for state in [
            OskState { cyrillic: false, shift: false, symbols: false, ..Default::default() },
            OskState { cyrillic: false, shift: true, symbols: false, ..Default::default() },
            OskState { cyrillic: true, shift: false, symbols: false, ..Default::default() },
            OskState { cyrillic: true, shift: true, symbols: false, ..Default::default() },
            OskState { cyrillic: false, shift: false, symbols: true, ..Default::default() },
        ] {
            let rows = state.rows();
            assert_eq!(rows.len(), 4);
            assert!(rows.iter().all(|r| r.chars().count() >= 10));
            assert!(state.max_cols() >= 10);
        }
        assert!(OskState { cyrillic: false, shift: true, symbols: false, ..Default::default() }.rows()[1].starts_with('Q'));
        assert!(OskState { cyrillic: false, shift: false, symbols: true, ..Default::default() }.rows()[0].starts_with('!'));
    }

    #[test]
    fn apply_key_handles_chars_symbols_del_clear_and_go() {
        let mut s = String::new();
        assert!(!apply_key(&mut s, Key::Char('a'), None, false));
        assert!(!apply_key(&mut s, Key::Char('@'), None, false));
        assert!(!apply_key(&mut s, Key::Char('!'), None, false));
        assert!(!apply_key(&mut s, Key::Char(' '), None, false));
        assert!(!apply_key(&mut s, Key::Char('Z'), None, false));
        assert_eq!(s, "a@! Z");
        assert!(!apply_key(&mut s, Key::Del, None, false));
        assert_eq!(s, "a@! ");
        assert!(apply_key(&mut s, Key::Go, None, false));
        assert_eq!(s, "a@! ");
        assert!(!apply_key(&mut s, Key::Clear, None, false));
        assert!(s.is_empty());
        assert!(!apply_key(&mut s, Key::Del, None, false));
        assert!(s.is_empty());
    }

    #[test]
    fn apply_key_enforces_guard_code_uppercase_and_limit() {
        let mut code = String::new();
        for ch in ['a', 'b', '3', 'c', 'd', 'e'] {
            assert!(!apply_key(&mut code, Key::Char(ch), Some(5), true));
        }
        assert_eq!(code, "AB3CD");
        assert!(!apply_key(&mut code, Key::Del, Some(5), true));
        assert_eq!(code, "AB3C");
        assert!(!apply_key(&mut code, Key::Char('z'), Some(5), true));
        assert_eq!(code, "AB3CZ");
        assert!(apply_key(&mut code, Key::Go, Some(5), true));
    }

    #[test]
    fn desktop_key_rows_align_with_sign_in_content() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        for window_width in [600.0, 720.0] {
            let screen = Rect::from_min_max(pos2(44.0, 0.0), pos2(window_width - 44.0, 260.0));
            for mut state in [
                OskState::default(),
                OskState { cyrillic: true, ..Default::default() },
                OskState { symbols: true, ..Default::default() },
            ] {
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let bounds = ui.available_rect_before_wrap().x_range();
                    assert!(draw_desktop(ui, &mut state, &theme, "Continue").is_none());
                    let rect = |id| ctx.read_response(id).unwrap().rect;
                    for (ri, row) in state.rows().iter().enumerate() {
                        assert_eq!(rect(state.compact_cap_id(ri, 0)).left(), bounds.min);
                        assert_eq!(rect(state.compact_cap_id(ri, row.chars().count() - 1)).right(), bounds.max);
                    }
                    assert_eq!(rect(Id::unique(("desk-osk-special", 0usize))).left(), bounds.min);
                    assert_eq!(rect(Id::unique(("desk-osk-special", 6usize))).right(), bounds.max);
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
            }
        }
    }

    #[test]
    fn caret_edits_support_mid_insert_word_delete_forward_del_and_unicode() {
        let mut state = OskState::default();
        let mut text = String::from("привет мир");
        state.sync_target(Id::unique("field"), &text);
        assert_eq!(state.caret, 10);

        // Home, move right 3 chars, insert exclamation.
        apply_overlay_action(&mut state, &mut text, OverlayAction::Home, None, false);
        assert_eq!(state.caret, 0);
        for _ in 0..3 {
            apply_overlay_action(&mut state, &mut text, OverlayAction::CaretRight, None, false);
        }
        assert!(insert_text_at_caret(&mut state, &mut text, "!", None, false));
        assert_eq!(text, "при!вет мир");
        assert_eq!(state.caret, 4);

        // Forward delete removes 'в'.
        assert!(delete_after_caret(&mut state, &mut text));
        assert_eq!(text, "при!ет мир");

        // End and word-backspace deletes "мир".
        apply_overlay_action(&mut state, &mut text, OverlayAction::End, None, false);
        assert!(delete_before_caret(&mut state, &mut text, true));
        assert_eq!(text, "при!ет ");
        assert!(delete_before_caret(&mut state, &mut text, true));
        assert_eq!(text, "");
    }

    #[test]
    fn ctrl_shortcuts_and_shift_vs_caps_behave_cleanly() {
        let mut state = OskState { shift: true, ..Default::default() };
        let mut text = String::new();
        // One-shot Shift clears after typing one character when Caps is off.
        apply_overlay_action(&mut state, &mut text, OverlayAction::Char('H'), None, false);
        assert!(!state.shift);
        // Caps stays active across multiple characters.
        state.caps = true;
        apply_overlay_action(&mut state, &mut text, OverlayAction::Char('i'), None, true);
        assert!(state.caps);
        assert_eq!(text, "HI");
        assert_eq!(key_legends("1", "!", false, true).0, "1");
        assert_eq!(key_legends("1", "!", true, true).0, "!");
        assert_eq!(key_legends("a", "A", false, true).0, "A");
        assert_eq!(key_legends("а", "А", true, true).0, "а");

        // Ctrl+A selects all, Ctrl+C requests copy, next insert replaces selection.
        state.ctrl = true;
        apply_overlay_action(&mut state, &mut text, OverlayAction::Char('a'), None, false);
        assert!(!state.ctrl);
        assert!(state.selected_all);
        state.ctrl = true;
        let cpy = apply_overlay_action(&mut state, &mut text, OverlayAction::Char('c'), None, false);
        assert!(cpy.copy);
        let ins = apply_overlay_action(&mut state, &mut text, OverlayAction::Char('z'), None, false);
        assert!(ins.changed);
        assert_eq!(text, "z");
        assert!(!state.selected_all);

        // Ctrl+V requests paste; Ctrl+X copies and clears.
        state.ctrl = true;
        let pst = apply_overlay_action(&mut state, &mut text, OverlayAction::Char('v'), None, false);
        assert!(pst.request_paste);
        state.selected_all = true;
        state.ctrl = true;
        let cut = apply_overlay_action(&mut state, &mut text, OverlayAction::Char('x'), None, false);
        assert!(cut.copy && cut.cut);
        assert_eq!(text, "z");
    }

    #[test]
    fn left_after_select_all_inserts_before_committed_phrase() {
        let mut state = OskState::default();
        let mut text = String::from("你好世界");
        apply_overlay_action(&mut state, &mut text, OverlayAction::SelectAll, None, false);
        apply_overlay_action(&mut state, &mut text, OverlayAction::CaretLeft, None, false);
        assert!(insert_text_at_caret(&mut state, &mut text, "早安，", None, false));
        assert_eq!(text, "早安，你好世界");
        assert_eq!(state.caret, 3);
    }

    #[test]
    fn ui_w01_search_cycles_enabled_pinyin_without_changing_english_default() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
        let mut state = OskState::default();
        let prefs = |langs| OskPreferences { enabled_languages: langs, ..Default::default() };
        state.apply_preferences(prefs(vec![En, Zh]));
        state.configure_launcher_pinyin(true, false, false);
        assert_eq!(state.current_language(), En);
        state.switch_layout();
        state.configure_launcher_pinyin(true, false, false); // next frame
        assert_eq!(state.current_language(), Zh);
        state.switch_layout();
        assert_eq!(state.current_language(), En);
        state.apply_preferences(prefs(vec![Zh]));
        assert_eq!(state.current_language(), Zh);
        let mut pending = Vec::new();
        compose(&mut state, OverlayAction::Char('n'), &mut pending);
        assert!(state.composing() && pending.is_empty());
        state.configure_launcher_pinyin(true, true, false);
        assert!(!state.composing() && state.qa_preedit_len() == 0);
        state.switch_layout();
        assert_eq!(state.current_language(), En);
        state.configure_launcher_pinyin(true, false, false);
        assert_eq!(state.current_language(), Zh);
        state.apply_preferences(prefs(vec![En]));
        state.switch_layout();
        assert_eq!(state.current_language(), En);
        state.configure_launcher_pinyin(true, true, true);
        state.apply_preferences(prefs(vec![En, Zh]));
        state.configure_launcher_pinyin(true, false, true);
        assert_eq!(state.current_language(), Zh);
    }

    #[test]
    fn w49_english_library_search_globe_candidates_back_and_route_retirement() {
        use super::super::{Page, Tab, launcher_pinyin_search_field};
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};

        let library = Page::Tab(Tab::Library);
        let search_enabled = launcher_pinyin_search_field(&library, true, false, true);
        assert!(search_enabled);
        assert!(!launcher_pinyin_search_field(&library, false, false, true));
        assert!(!launcher_pinyin_search_field(&library, true, false, false));
        assert!(!launcher_pinyin_search_field(&Page::Settings, true, false, true));
        assert!(launcher_pinyin_search_field(&Page::Search, false, false, true));

        let mut state = OskState::default();
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![En, Zh], ..Default::default()
        });
        let mut query = "Game ".to_owned();
        state.sync_target(Id::unique("bp-osk-lib"), &query);
        state.configure_launcher_pinyin(search_enabled, false, false);
        assert_eq!(state.current_language(), En);
        state.switch_layout(); // explicit globe, not automatic locale change
        state.configure_launcher_pinyin(search_enabled, false, false);
        assert_eq!(state.current_language(), Zh);

        let mut out = Vec::new();
        for c in "shi".chars() {
            compose(&mut state, OverlayAction::Char(c), &mut out);
        }
        assert!(out.is_empty() && state.composing());
        assert_eq!(query, "Game ");
        assert!(state.pinyin.page_count() >= 2);
        compose(&mut state, OverlayAction::PageDown, &mut out);
        assert_eq!(state.pinyin.page(), 2);
        let selected = state.pinyin.candidates()[0].to_owned();
        commit_candidate(&mut state, 0, &mut out);
        for action in out.drain(..) {
            apply_overlay_action(&mut state, &mut query, action, None, false);
        }
        assert_eq!(query, format!("Game {selected}"));

        for c in "ni".chars() {
            compose(&mut state, OverlayAction::Char(c), &mut out);
        }
        assert!(state.composing() && out.is_empty());
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 0.7, "Search");
        let draw_back = |state: &mut OskState, now| {
            let mut actions = Vec::new();
            let mut pending = Some(OskInput { back: true, ..Default::default() });
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if let Some(input) = pending.take() {
                    actions = draw_overlay(state, ui, &theme, 0.72, screen, now, "Search", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            actions
        };
        assert!(draw_back(&mut state, 1.0).is_empty());
        assert!(!state.composing());
        assert_eq!(query, format!("Game {selected}"));
        assert_eq!(draw_back(&mut state, 1.1), [OverlayAction::Hide]);

        state.configure_launcher_pinyin(search_enabled, false, false);
        if state.current_language() != Zh { state.switch_layout(); }
        compose(&mut state, OverlayAction::Char('n'), &mut out);
        assert!(state.composing());
        // Even an allowed search-to-search route must retire the old preedit.
        state.sync_target(Id::unique("bp-osk-search"), "new query");
        assert!(!state.composing());
        assert!(state.pinyin.candidates().is_empty());
        // Activation/PIN/private beta owns typing instead of the ordinary field.
        state.configure_launcher_pinyin(true, true, false);
        assert_eq!(state.current_language(), En);
        assert!(!state.composing());
        state.switch_layout();
        assert_eq!(state.current_language(), En);
    }

    #[test]
    fn physical_edits_keep_event_order() {
        use egui::{Event, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("ab");
        state.sync_target(Id::unique("field"), &text);
        ctx.input_mut(|input| {
            input.events = vec![
                Event::Key {
                    key: Key::Home,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
                Event::Paste("z".into()),
            ];
        });
        assert!(edit_physical(&mut state, &mut text, &ctx, false, false, true));
        assert_eq!(text, "zab");
        assert_eq!(state.caret, 1);
        assert!(ctx.input(|input| input.events.is_empty()));
    }

    #[test]
    fn w52_chat_paste_leaves_suffix_and_last_cluster_intact() {
        use super::super::{ChatTarget, chat_drafts::MAX_DRAFT_CHARS};
        let target = ChatTarget::Friend(2);
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::from("ab");
        state.sync_target(Id::unique(("bp-osk-chat", target)), &text);
        state.caret = 1;
        let paste = |value| ctx.input_mut(|i| i.events.push(egui::Event::Paste(value)));
        let prefix = "x".repeat(MAX_DRAFT_CHARS - 4);
        paste(format!("{prefix}\r\n👩‍💻"));
        assert!(edit_chat_physical(&mut state, &mut text, &ctx, false, target).0);
        assert_eq!(text, format!("a{prefix}\nb"));
        assert_eq!(state.caret, MAX_DRAFT_CHARS - 2);
        state.selected_all = true;
        let prefix = "中".repeat(MAX_DRAFT_CHARS - 1);
        paste(format!("{prefix}e\u{301}"));
        edit_chat_physical(&mut state, &mut text, &ctx, false, target);
        assert_eq!(text, prefix);
        assert_eq!(state.caret, MAX_DRAFT_CHARS - 1);
        assert!(!state.selected_all);
        paste("\r\n".into());
        edit_chat_physical(&mut state, &mut text, &ctx, false, target);
        assert_eq!(text, format!("{prefix}\n"));
        assert_eq!(state.caret, MAX_DRAFT_CHARS);
    }

    #[test]
    fn w52_chat_visible_unicode_range_replaces_either_selection_direction() {
        use super::super::ChatTarget;
        use egui::{Event, Key, Modifiers};
        for (target, initial, direction) in [
            (ChatTarget::Friend(2), 6, Key::ArrowLeft),
            (ChatTarget::Group(3, 4), 1, Key::ArrowRight),
        ] {
            let ctx = egui::Context::default();
            let mut osk = OskState::default();
            let mut text = "甲e\u{301}👩‍💻乙".to_owned();
            osk.sync_target(Id::unique(("bp-osk-chat", target)), &text);
            osk.caret = initial;
            let shift = Event::Key { key: direction, physical_key: None, pressed: true, repeat: false,
                modifiers: Modifiers::SHIFT };
            ctx.input_mut(|i| i.events.push(shift.clone()));
            edit_chat_physical(&mut osk, &mut text, &ctx, false, target);
            assert_eq!(osk.chat_selection_range(&text), None);
            assert_eq!(osk.caret, initial);

            osk.observe_chat_selection_surface(&ctx, target);
            ctx.input_mut(|i| i.events = vec![shift.clone(), shift]);
            edit_chat_physical(&mut osk, &mut text, &ctx, false, target);
            assert_eq!(osk.chat_selection_range(&text), Some(1..6));

            ctx.input_mut(|i| i.events.push(Event::Paste("新\r\n🧑🏽‍💻".into())));
            edit_chat_physical(&mut osk, &mut text, &ctx, false, target);
            assert_eq!(text, "甲新\n🧑🏽‍💻乙");
            assert_eq!(osk.caret, 7);
            assert_eq!(osk.chat_selection_range(&text), None);
        }
    }

    #[test]
    fn w52_chat_policy_does_not_follow_background_page_into_single_line_fields() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::new();
        state.sync_target(Id::unique("synthetic-overlay"), &text);
        ctx.input_mut(|i| i.events.push(egui::Event::Paste("a\r\nb\nc".into())));
        assert!(!edit_chat_physical(&mut state, &mut text, &ctx, false, super::super::ChatTarget::Friend(2)).0);
        assert!(text.is_empty());
        assert!(edit_physical(&mut state, &mut text, &ctx, false, false, false));
        assert_eq!(text, "abc");
        ctx.input_mut(|i| i.events.push(egui::Event::Paste("d\ne".into())));
        assert!(edit_physical(&mut state, &mut text, &ctx, false, false, true));
        assert_eq!(text, "abcde");
    }

    #[test]
    fn guard_paste_is_uppercase_and_limited_to_five_characters() {
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::new();
        ctx.input_mut(|input| input.events.push(egui::Event::Paste("ab\n12cd".into())));
        assert!(edit_physical(&mut state, &mut text, &ctx, true, true, true));
        assert_eq!(text, "AB12C");
    }

    #[test]
    fn trackpad_projection_maps_overlapping_halves() {
        let grid = Rect::from_min_max(pos2(100.0, 400.0), pos2(1100.0, 750.0));
        let l0 = project_trackpad_pos(grid, 0, 0.0, 0.0);
        let l1 = project_trackpad_pos(grid, 0, 1.0, 1.0);
        let r0 = project_trackpad_pos(grid, 1, 0.0, 0.0);
        let r1 = project_trackpad_pos(grid, 1, 1.0, 1.0);
        assert!((l0.x - 100.0).abs() < 0.01 && (l0.y - 400.0).abs() < 0.01);
        assert!((l1.x - 650.0).abs() < 0.01 && (l1.y - 750.0).abs() < 0.01);
        assert!((r0.x - 550.0).abs() < 0.01 && (r1.x - 1100.0).abs() < 0.01);
    }

    #[test]
    fn w52_low_pad_gain_preserves_full_halves_center_corners_and_rows() {
        for gain in [0.5_f32, 0.75, 1.0] {
            assert_eq!(apply_trackpad_sensitivity(0.0, gain), 0.0);
            assert_eq!(apply_trackpad_sensitivity(0.5, gain), 0.5);
            assert_eq!(apply_trackpad_sensitivity(1.0, gain), 1.0);
            let mut last = -1.0;
            for step in 0..=1000 {
                let u = step as f32 / 1000.0;
                let now = apply_trackpad_sensitivity(u, gain);
                assert!(now > last && (0.0..=1.0).contains(&now));
                assert!((now + apply_trackpad_sensitivity(1.0 - u, gain) - 1.0).abs() < 0.000_001);
                last = now;
            }
            let near_center = (apply_trackpad_sensitivity(0.501, gain) - 0.5) / 0.001;
            assert!((near_center - gain).abs() < 0.001);
            for height in [720.0, 800.0, 1080.0] {
                for scale in [1.0, 1.42, 1.5] {
                    let grid = Rect::from_min_size(pos2(35.0, height - 232.0 * scale),
                        vec2(1000.0 * scale, 232.0 * scale));
                    // Full left and right halves with their original center overlap.
                    for pad in 0..2 {
                        let (u0, u1) = if pad == 0 { (0.0, 0.55) } else { (0.45, 1.0) };
                        for x in [0.0, 0.5, 1.0] {
                            for y in [0.0, 0.5, 1.0] {
                                let pos = project_trackpad_pos_with_sensitivity(grid, pad, x, y, gain);
                                let expected = pos2(grid.left() + grid.width() * (u0 + (u1-u0)*x),
                                    grid.top() + grid.height() * y);
                                assert!(pos.distance(expected) < 0.001, "{gain} {pad} {x} {y}");
                            }
                        }
                        // Even 50% reaches actual first and last row interiors
                        // near the outer edges, without forcing a cap hit.
                        for (x, y) in [(0.02, 0.02), (0.98, 0.02), (0.02, 0.98), (0.98, 0.98)] {
                            let pos = project_trackpad_pos_with_sensitivity(grid, pad, x, y, gain);
                            assert!(grid.contains(pos));
                            let local_x = (pos.x-grid.left()-grid.width()*u0)/(grid.width()*(u1-u0));
                            let local_y = (pos.y-grid.top())/grid.height();
                            if x < 0.5 { assert!(local_x < 0.05); } else { assert!(local_x > 0.95); }
                            if y < 0.5 { assert!(local_y < 44.0/232.0); }
                            else { assert!(local_y > 188.0/232.0); }
                        }
                    }
                }
            }
        }
        for gain in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for i in 0..=100 {
                let u = i as f32 / 100.0;
                assert_eq!(apply_trackpad_sensitivity(u, gain),
                    (0.5 + (u-0.5)*gain).clamp(0.0,1.0));
            }
        }
    }

    // Invert only in the synthetic fixture to aim a raw pad sample at a
    // measured real key. Neither the production hit map nor click path uses
    // this test helper.
    fn w52_pad_contact_at(grid: Rect, pad: usize, target: Pos2, gain: f32) -> Option<client::TouchpadFinger> {
        let (u0,u1) = if pad == 0 {(0.0,0.55)} else {(0.45,1.0)};
        let u = ((target.x-grid.left())/grid.width()-u0)/(u1-u0);
        let v = (target.y-grid.top())/grid.height();
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) { return None; }
        let inverse = |t| {
            let (mut lo,mut hi) = (0.0,1.0);
            for _ in 0..25 {
                let mid = (lo+hi)*0.5;
                if apply_trackpad_sensitivity(mid,gain) < t { lo=mid; } else { hi=mid; }
            }
            (lo+hi)*0.5
        };
        Some(client::TouchpadFinger { down:true, click:false, x:inverse(u), y:inverse(v) })
    }

    #[test]
    fn w52_low_pad_gain_exact_pinyin_emoji_gap_clip_and_invalid_contact() {
        let grid = Rect::from_min_size(pos2(20.0,40.0), vec2(1000.0,232.0));
        for gain in [0.5,0.75,1.0] {
            for pad in 0..2 {
                let left = if pad == 0 {grid.left()} else {grid.left()+0.45*grid.width()};
                let face = Rect::from_min_size(pos2(left+8.0,grid.bottom()-30.0),vec2(42.0,25.0));
                let caps = [
                    RenderedCap { id:Id::unique(("w52-pad-range",pad,0)), rect:face,
                        op: KeyOp::Candidate(0), secondary_op:None, secondary_label:None, extended_base:None },
                    RenderedCap { id:Id::unique(("w52-pad-range",pad,1)), rect:face.translate(vec2(46.0,0.0)),
                        op: KeyOp::EmojiItem(EMOJI_FACES[0]), secondary_op:None, secondary_label:None, extended_base:None },
                ];
                for cap in &caps {
                    let contact = w52_pad_contact_at(grid,pad,cap.rect.center(),gain).unwrap();
                    let hover = visible_trackpad_pos(grid,grid,pad,contact,gain).unwrap();
                    let click = visible_trackpad_pos(grid,grid,pad,client::TouchpadFinger {click:true,..contact},gain).unwrap();
                    assert_eq!(hover,click);
                    assert_eq!(find_key_at(&caps,hover,true).map(|c|c.id),Some(cap.id));
                    assert_eq!(find_key_at(&caps,click,true).map(|c|c.id),Some(cap.id));
                    let clip = Rect::from_min_max(grid.min, pos2(grid.right(),face.top()-1.0));
                    assert!(visible_trackpad_pos(grid,clip,pad,contact,gain).is_none());
                    assert!(visible_trackpad_pos(grid,grid,pad,client::TouchpadFinger{x:f32::NAN,..contact},gain).is_none());
                    assert!(visible_trackpad_pos(grid,grid,pad,client::TouchpadFinger{y:1.01,..contact},gain).is_none());
                }
                let gap = pos2(face.right()+2.0,face.center().y);
                let contact = w52_pad_contact_at(grid,pad,gap,gain).unwrap();
                let pos = visible_trackpad_pos(grid,grid,pad,contact,gain).unwrap();
                assert!(find_key_at(&caps,pos,false).is_some());
                assert!(find_key_at(&caps,pos,true).is_none(), "Pinyin/Emoji seam must never snap");
            }
        }
    }

    #[test]
    fn w52_low_pad_gain_steam_pinyin_and_emoji_use_same_hover_and_activation() {
        use super::super::input::Press;
        let screen = Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        for pct in [50,75,100] {
            for (pad,trigger) in [(0,false),(0,true),(1,false),(1,true)] {
                for emoji in [false,true] {
                    let ctx = m5_steam_context();
                    let mut state = w41_steam_fixture();
                    let mut prefs = state.prefs.clone();
                    prefs.position = OskPositionMode::DockBottom;
                    prefs.set_trackpad_sensitivity_pct(pct);
                    prefs.trigger_clicks = true;
                    state.apply_preferences(prefs);
                    state.hover_haptics = false;
                    if emoji { state.select_emoji_category(5); }
                    else { preedit(&mut state,"a"); }
                    let scale = 1.42;
                    let frame = |state:&mut OskState,at,input| w41_steam_synthetic_frame(
                        &ctx,state,scale,at,vec![],input).0;
                    assert!(frame(&mut state,1.0,OskInput::default()).is_empty());
                    assert!(frame(&mut state,1.35,OskInput::default()).is_empty());
                    let g=SteamOskGeometry::measure(effective_steam_osk_scale(&ctx,screen,scale,&state),&state);
                    let panel=g.panel(screen,dock_at_top(&state,screen));
                    let left=panel.left()+g.scale;
                    let grid=Rect::from_min_max(pos2(left,panel.top()+g.top),
                        pos2(left+(panel.width()-4.0*g.scale).max(0.0),panel.bottom()-g.bottom));
                    let items: Vec<(Id,Vec<OverlayAction>)> = if emoji {
                        state.emoji_items().into_iter().map(|item|(item.id(),item.0.chars().map(OverlayAction::Char).collect())).collect()
                    } else {
                        state.pinyin.candidates().iter().enumerate().map(|(i,word)|
                            (Id::unique(("bp-osk-pinyin",i+2)),word.chars().map(OverlayAction::Char).collect())).collect()
                    };
                    let gain=state.prefs.trackpad_sensitivity_factor();
                    let mut reachable: Vec<_> = items.into_iter().filter_map(|(id,expected)| {
                        let rect=state.last_caps.iter().find(|(key,_)|*key==id)?.1;
                        let contact=w52_pad_contact_at(grid,pad,rect.center(),gain)?;
                        Some((id,expected,contact,rect.center().x))
                    }).collect();
                    reachable.sort_by(|a,b| a.3.total_cmp(&b.3));
                    let (id,expected,contact,_) = (if pad==0 {reachable.into_iter().next()} else {reachable.into_iter().last()})
                        .expect("actual visible Pinyin/Emoji cap in each assigned half");
                    assert!(!expected.is_empty());
                    let mut pads=[client::TouchpadFinger::default();2];
                    pads[pad]=contact;
                    state.update_touchpads(pads,true);
                    assert!(frame(&mut state,1.45,OskInput::default()).is_empty());
                    assert_eq!(state.last_hovered_key[pad],Some(id),"hover must match real measured cap at {pct}%");
                    let actual=if trigger {
                        let mut input=OskInput::default();
                        input.handle_press(if pad==0 {Press::Lt} else {Press::Rt},false);
                        frame(&mut state,1.55,input)
                    } else {
                        w112_pad_tap(&mut state,pad,contact.x,contact.y);
                        frame(&mut state,1.55,OskInput::default())
                    };
                    assert_eq!(actual,expected,"touchpad click/trigger must activate the exact highlighted cap at {pct}%");
                    state.update_touchpads(Default::default(),true);
                    assert!(frame(&mut state,1.65,OskInput::default()).is_empty());
                }
            }
        }
    }

    #[test]
    fn w53_zh_pinyin_roundtrip_row0_row1_legends_and_pipe_input() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
        for (scale, pct) in [(1.0, 100), (1.42, 142), (1.5, 150)] {
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            state.allow_pinyin(true);
            state.apply_preferences(OskPreferences { enabled_languages: vec![Zh, En],
                current_layout: Some(Zh), scale_pct: pct, ..Default::default() });
            state.sync_target(Id::unique("w53-legend-owner"), "");
            let tick = |state: &mut OskState, at, events, input|
                w41_steam_synthetic_frame(&ctx, state, scale, at, events, input);
            let idle = OskInput::default();
            tick(&mut state, 1.0, vec![], idle);
            tick(&mut state, 1.2, vec![], idle);
            let id = |r:usize,c:usize| Id::unique(("bp-osk-k",r,c));
            let mut now = 1.4;
            for (step, expected) in [Zh, En, Zh].into_iter().enumerate() {
                let (actions, shapes) = tick(&mut state, now, vec![], idle);
                assert!(actions.is_empty());
                assert_eq!(state.current_language(), expected);
                for (key, pair) in [(id(0,0), [if expected==Zh {"·"} else {"\u{60}"}, "~"]),
                    (id(1,13), [if expected==Zh {"、"} else {"\\"}, "|"])] {
                    let hit = w41_cap_rect(&state,key);
                    for legend in pair {
                        let count = shapes.iter().filter(|shape| matches!(&shape.shape,
                            egui::Shape::Text(t) if t.galley.job.text == legend
                                && hit.contains(t.pos + t.galley.size()*0.5))).count();
                        assert_eq!(count,1,"{legend} must be painted once on {key:?} at {scale}");
                    }
                }
                if step < 2 {
                    state.focus.current = Some(id(4,1));
                    assert!(tick(&mut state,now+0.06,vec![],
                        OskInput{confirm:true,..idle}).0.is_empty());
                }
                now += 0.2;
            }
            assert!(tick(&mut state,2.1,vec![], OskInput{lt:true,..idle}).0.is_empty());
            assert!(state.shift);
            tick(&mut state,2.2,vec![],idle);
            let pipe = w41_cap_rect(&state,id(1,13)).center();
            assert!(tick(&mut state,2.3,w18_osk_pointer_edge(pipe,true),idle).0.is_empty());
            assert_eq!(tick(&mut state,2.4,w18_osk_pointer_edge(pipe,false),idle).0, [OverlayAction::Char('|')]);
            assert!(!state.composing());
        }
    }

    #[test]
    fn w53_compact_mouse_slide_and_layer_releases_require_a_fresh_press() {
        use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, RuRu as Ru};
        for lang in [En,Fr,Ru] {
            for scale in [1.0,1.5] {
                let ctx=egui::Context::default();
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(720.0,260.0)*scale);
                let mut state=w41_steam_fixture();
                state.apply_preferences(OskPreferences{enabled_languages:vec![En,Fr,Ru],
                    current_layout:Some(lang),..Default::default()});
                let render=|s:&mut OskState, at, events, change:bool| {
                    let mut outputs=Vec::new();
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(at),
                        events,..Default::default()},|ui|{
                        if let Some(k)=draw_desktop(ui,s,&Theme::default(),"Done"){outputs.push(k);}
                        if change && ui.ctx().current_pass_index()==0 {
                            // A second source can replace the visible locale/layer
                            // while the physical primary pointer is still down.
                            s.fence_layer(ui.ctx());
                            s.toggle_legacy_shift();
                            ui.ctx().request_discard("compact modifier reflow");
                        }
                    });
                    crate::test_textures::finish_frame(&ctx,&mut out);
                    outputs
                };
                render(&mut state,1.0,vec![],false);
                render(&mut state,1.1,vec![],false);
                let original=state.compact_cap_id(1,1);
                let target=ctx.read_response(original).unwrap().rect.center();
                let away=ctx.read_response(state.compact_cap_id(1,3)).unwrap().rect.center();
                assert!(render(&mut state,1.2,w18_osk_pointer_edge(target,true),false).is_empty());
                assert!(render(&mut state,1.3,vec![egui::Event::PointerMoved(away)],false).is_empty());
                assert!(render(&mut state,1.4,vec![egui::Event::PointerMoved(target)],false).is_empty());
                assert!(render(&mut state,1.5,w18_osk_pointer_edge(target,false),false).is_empty());
                assert!(render(&mut state,1.6,w18_osk_pointer_edge(target,true),false).is_empty());
                assert!(render(&mut state,1.7,vec![],true).is_empty());
                assert_ne!(original,state.compact_cap_id(1,1));
                assert!(render(&mut state,1.8,w18_osk_pointer_edge(target,false),false).is_empty());
                let mut at=2.0;
                for special in [0usize,1,2] {
                    let before=state.compact_cap_id(1,1);
                    let pos=ctx.read_response(Id::unique(("desk-osk-special",special))).unwrap().rect.center();
                    assert!(render(&mut state,at,w18_osk_pointer_edge(pos,true),false).is_empty());
                    assert!(render(&mut state,at+0.05,w18_osk_pointer_edge(pos,false),false).is_empty());
                    assert_ne!(before,state.compact_cap_id(1,1), "special {special} changed identity");
                    assert!(render(&mut state,at+0.1,vec![],false).is_empty());
                    at+=0.2;
                }
                let cap=ctx.read_response(state.compact_cap_id(1,1)).unwrap().rect.center();
                let expected=state.rows()[1].chars().nth(1).unwrap();
                assert!(render(&mut state,3.0,w18_osk_pointer_edge(cap,true),false).is_empty());
                assert_eq!(render(&mut state,3.1,w18_osk_pointer_edge(cap,false),false),[Key::Char(expected)]);
            }
        }
    }

    #[test]
    fn w53_pointer_held_across_shift_caps_globe_and_tools_never_types_the_new_face() {
        use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr, RuRu as Ru, ZhCnPinyin as Zh};
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        for (scale,pct) in [(1.0,100),(1.5,150)] {
            for lang in [En,Zh,Fr,Ru] {
                // The legacy skin has the live master/Fn controls; compare it with
                // the Steam skin's genuine cycling Shift/Globe controls.
                for steam in [false,true] {
                    let ctx=if steam {m5_steam_context()} else {w112_aurora_default_context()};
                    let mut state=OskState{instant_menus:true,nav_sounds:false,..Default::default()};
                    state.allow_pinyin(true);
                    state.apply_preferences(OskPreferences{enabled_languages:vec![Zh,En,Fr,Ru],
                        current_layout:Some(lang),scale_pct:pct,..Default::default()});
                    let tick=|state:&mut OskState,at,events,input,discard:bool|{
                        let mut ops=Vec::new();
                        let mut passes=0usize;
                        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(at),
                            events,..Default::default()}, |ui|{
                            ops.extend(draw_overlay(state,ui,&Theme::default(),scale,screen,at,"Done",input));
                            passes+=1;
                            if discard && passes==1 {ui.ctx().request_discard("layer changed");}
                        });
                        crate::test_textures::finish_frame(&ctx,&mut out);
                        (ops,passes)
                    };
                    let idle=OskInput::default();
                    tick(&mut state,1.0,vec![],idle,false);
                    tick(&mut state,1.4,vec![],idle,false);
                    let k=|r:usize,c:usize|Id::unique(("bp-osk-k",r,c));
                    let mut targets=vec![k(3,0),k(2,0),k(4,1)];
                    if !steam {targets.extend([k(4,0),Id::unique(("bp-osk-m",0usize,10usize))]);}
                    let mut at=2.0;
                    for id in targets {
                        let cap=w41_cap_rect(&state,k(0,2)).center();
                        assert!(tick(&mut state,at,w18_osk_pointer_edge(cap,true),idle,false).0.is_empty());
                        assert!(state.last_caps.iter().any(|(key,_)|*key==id),"{id:?} must be live");
                        state.focus.current=Some(id);
                        let before=(state.shift,state.caps,state.current_language(),state.master_bar,state.fn_keys_page);
                        let (ops,passes)=tick(&mut state,at+0.05,vec![],OskInput{confirm:true,rt:true,..idle},true);
                        assert!(passes>=2 && ops.is_empty(),"{passes}: {ops:?}");
                        let after=(state.shift,state.caps,state.current_language(),state.master_bar,state.fn_keys_page);
                        assert_ne!(before,after,"the requested modifier must really have activated");
                        assert!(tick(&mut state,at+0.1,w18_osk_pointer_edge(cap,false),idle,false).0.is_empty());
                        tick(&mut state,at+0.2,vec![],idle,false);
                        at+=0.4;
                    }
                }
            }
        }
    }

    #[test]
    fn w53_delete_repeat_cannot_cross_cancelled_pinyin() {
        use egui::{Event, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let original = "甲👩‍💻Z";
        let mut text = original.to_owned();
        state.sync_target(Id::unique("w53-delete-domain"), &text);
        state.caret = 1;
        preedit(&mut state, "shi");
        let key = |k, pressed, repeat| Event::Key {
            key:k, physical_key:None, pressed, repeat, modifiers:Modifiers::NONE,
        };
        let tick = |state: &mut OskState, text: &mut String, events, now| {
            let mut batch = Some(events);
            let mut changed = false;
            let mut out = ctx.run_ui(egui::RawInput {time:Some(now), ..Default::default()}, |ui| {
                if let Some(events)=batch.take() {
                    ui.ctx().input_mut(|i|i.events=events);
                    changed=edit_physical(state,text,ui.ctx(),true,false,true);
                }
            });
            crate::test_textures::finish_frame(&ctx,&mut out);
            changed
        };
        assert!(!tick(&mut state,&mut text,vec![key(Key::Delete,true,false),key(Key::Delete,true,true)],1.0));
        assert!(!state.composing());
        assert_eq!((text.as_str(),state.caret),(original,1));
        assert!(!tick(&mut state,&mut text,vec![key(Key::Backspace,false,false),key(Key::Delete,true,true)],1.2));
        assert_eq!(text, original, "release of Backspace is not release of Delete");
        assert!(tick(&mut state,&mut text,vec![key(Key::Delete,false,false), key(Key::Delete,true,false)],1.4));
        assert_eq!((text.as_str(),state.caret),("甲Z",1));
    }

    // Derive contacts from the panel actually measured by the production overlay,
    // not from hardcoded screenshot coordinates.
    fn w53_pad_grid(ctx: &egui::Context, state: &OskState, scale: f32) -> Rect {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let g=SteamOskGeometry::measure(effective_steam_osk_scale(ctx,screen,scale,state),state);
        let panel=g.panel(screen,dock_at_top(state,screen));
        let left=panel.left()+g.scale;
        Rect::from_min_max(pos2(left,panel.top()+g.top),
            pos2(left+(panel.width()-4.0*g.scale).max(0.0),panel.bottom()-g.bottom))
    }

    #[test]
    fn w53_main_shoulders_and_competing_trigger_targets() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
        for (scale,pct) in [(1.0,100),(1.5,150)] {
            for lang in [En,Zh] {
                let ctx=m5_steam_context();
                let mut state=w41_steam_fixture();
                state.allow_pinyin(true);
                state.apply_preferences(OskPreferences {enabled_languages:vec![En,Zh],current_layout:Some(lang),
                    trigger_clicks:true, position:OskPositionMode::DockBottom, scale_pct:pct, ..Default::default()});
                state.sync_target(Id::unique("w53-trigger-owner"),"AB");
                let idle=OskInput::default();
                let tick=|s:&mut OskState, time, input|w41_steam_synthetic_frame(&ctx,s,scale,time,vec![],input).0;
                tick(&mut state,1.0,idle); tick(&mut state,1.2,idle);
                let both=OskInput{lb:true,rb:true,..idle};
                let caret=state.caret;
                assert!(tick(&mut state,1.3,both).is_empty());
                assert_eq!(state.caret,caret);
                if lang!=Zh {continue;}
                preedit(&mut state,"shi");
                tick(&mut state,1.4,idle);
                tick(&mut state,1.5,OskInput{rb:true,..idle});
                let page=state.pinyin.page();
                assert!(page>1);
                assert!(tick(&mut state,1.6,both).is_empty());
                assert_eq!(state.pinyin.page(),page);
                let grid=w53_pad_grid(&ctx,&state,scale);
                let gain=state.prefs.trackpad_sensitivity_factor();
                let key=|r:usize,c:usize|Id::unique(("bp-osk-k",r,c));
                let a=w41_cap_rect(&state,key(0,1));
                let b=w41_cap_rect(&state,key(0,2));
                let gap=pos2((a.right()+b.left())*0.5,a.center().y);
                let left=w52_pad_contact_at(grid,0,gap,gain).expect("left can reach exact gap");
                let right_id=key(1,13);
                let right=w52_pad_contact_at(grid,1,w41_cap_rect(&state,right_id).center(),gain)
                    .expect("right can reach punctuation");
                state.update_touchpads([left,right],true);
                tick(&mut state,1.7,idle);
                assert_eq!(state.last_hovered_key,[None,Some(right_id)]);
                let shift=state.shift;
                let ops=tick(&mut state,1.8,OskInput{lt:true,rt:true,physical_triggers:[true;2],..idle});
                assert!(!ops.contains(&OverlayAction::Submit));
                assert_eq!(state.shift,shift,"off-cap left cannot preempt the right target");
                assert_eq!(state.focus.current,Some(right_id));
                assert!(ops.contains(&OverlayAction::Char('、')),"right target must survive: {ops:?}");
                preedit(&mut state,"shi");
                tick(&mut state,1.9,idle);
                state.update_touchpads([left,Default::default()],true);
                tick(&mut state,2.0,idle);
                let ops=tick(&mut state,2.1,OskInput{lt:true,physical_triggers:[true,false],..idle});
                assert!(ops.is_empty() && state.shift!=shift);
                assert!(!state.last_caps.is_empty() && state.layer_transition_on.is_some());
            }
        }
    }

    #[test]
    fn w53_pad_slide_out_and_back_and_confirm_focus_loss_retire_ordinary_cap() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
        for (scale,pct) in [(1.0,100),(1.5,150)] {
            for lang in [En,Zh] {
                let ctx=m5_steam_context();
                let mut state=w41_steam_fixture();
                state.allow_pinyin(true);
                state.apply_preferences(OskPreferences { enabled_languages:vec![Zh,En],current_layout:Some(lang),
                    position:OskPositionMode::DockBottom,scale_pct:pct,..Default::default()});
                state.sync_target(Id::unique("w53-slide-owner"),"");
                let tick=|s:&mut OskState,at,input|w41_steam_synthetic_frame(&ctx,s,scale,at,vec![],input).0;
                let idle=OskInput::default();
                tick(&mut state,1.0,idle); tick(&mut state,1.2,idle);
                let key=Id::unique(("bp-osk-k",0usize,2usize));
                let neighbor=Id::unique(("bp-osk-k",0usize,4usize));
                let grid=w53_pad_grid(&ctx,&state,scale);
                let gain=state.prefs.trackpad_sensitivity_factor();
                let finger=|pos|client::TouchpadFinger {click:true,
                    ..w52_pad_contact_at(grid,0,pos,gain).expect("left pad reaches both caps")};
                let press=finger(w41_cap_rect(&state,key).center());
                let away=finger(w41_cap_rect(&state,neighbor).center());
                let up=client::TouchpadFinger::default();
                for (i,(captured,back)) in [(true,false),(true,true),(false,true)].into_iter().enumerate() {
                    let at=2.0+i as f64;
                    state.update_touchpads([press,up],true);
                    if captured {
                        assert!(tick(&mut state,at,idle).is_empty());
                        assert!(state.pad_holds[0].is_some());
                    }
                    state.update_touchpads([away,up],true);
                    if back {state.update_touchpads([press,up],true);}
                    state.update_touchpads([up;2],true);
                    assert!(tick(&mut state,at+0.55,OskInput{rt:true,..idle}).is_empty());
                    assert!(state.pad_holds[0].is_none());
                    assert!(tick(&mut state,at+0.6,idle).is_empty());
                }
                state.update_touchpads([press,up],true);
                state.update_touchpads([up;2],true);
                assert_eq!(tick(&mut state,5.0,idle),[OverlayAction::Char('2')]);
                state.focus.current=Some(key);
                state.set_confirm_down(true);
                assert!(tick(&mut state,5.1,OskInput{confirm:true,..idle}).is_empty());
                assert!(state.confirm_hold.is_some());
                assert!(tick(&mut state,5.2,OskInput{dir:Some(Dir::Right),rt:true,..idle}).is_empty());
                assert!(state.confirm_hold.is_none());
                assert!(tick(&mut state,5.8,idle).is_empty());
                state.set_confirm_down(false);
                assert!(tick(&mut state,5.9,idle).is_empty() && state.extended_popup.is_none());
            }
        }
    }

    #[test]
    fn w50_trigger_clicks_route_to_current_highlight_once_and_preserve_shortcuts() {
        use super::super::input::Press;
        let ctx = m5_steam_context();
        let mut state = OskState::default();
        state.allow_pinyin(false);
        let input = |press, from_keys| {
            let mut input = OskInput::default();
            input.handle_press(press, from_keys);
            input
        };
        let frame = |state: &mut OskState, now, input| {
            m5_run_real_overlay(&ctx, state, now, input, true)
        };
        assert!(frame(&mut state, 1.0, OskInput::default()).is_empty());
        assert!(frame(&mut state, 1.35, OskInput::default()).is_empty());

        let contact = client::TouchpadFinger { down:true, x:0.5,y:0.5,click:false };
        state.update_touchpads([contact;2], true);
        assert!(frame(&mut state, 1.4, OskInput::default()).is_empty());
        let left = state.last_hovered_key[0].expect("visible left highlight");
        let right = state.last_hovered_key[1].expect("visible right highlight");
        assert_ne!(left, right);
        let original_shift = state.shift;
        for (idx, (press, target)) in [(Press::Lt,left),(Press::Rt,right)].into_iter().enumerate() {
            let actions = frame(&mut state, 1.5 + idx as f64 * 0.2, input(press,false));
            assert!(matches!(actions.as_slice(), [OverlayAction::Char(_)]),
                "corresponding highlighted key should type once, not Shift/Done");
            assert_eq!(state.focus.current,Some(target));
            assert_eq!(state.shift,original_shift);
            assert!(frame(&mut state, 1.6 + idx as f64 * 0.2, OskInput::default()).is_empty());
        }

        // A real pad click and trigger on the same cap must not type twice.
        let clicked = client::TouchpadFinger { click:true,..contact };
        state.update_touchpads([clicked,contact],true);
        state.update_touchpads([contact;2],true);
        let actions = frame(&mut state,2.0,input(Press::Lt,false));
        assert_eq!(actions.len(),1);
        assert!(matches!(actions[0],OverlayAction::Char(_)));
        state.update_touchpads([contact;2],true);
        assert!(frame(&mut state,2.1,OskInput::default()).is_empty());
        // Keyboard Enter does not become a trigger-selection event.
        assert_eq!(frame(&mut state,2.2,input(Press::A,true)),[OverlayAction::Submit]);
        state.update_touchpads(Default::default(),true);
        // The lift batch can still contain the previous contact's edge.
        assert!(frame(&mut state,2.3,input(Press::Lt,false)).is_empty());
        assert_eq!(state.shift,original_shift);
        assert!(frame(&mut state,2.35,input(Press::Lt,false)).is_empty());
        assert_ne!(state.shift,original_shift);
        assert_eq!(frame(&mut state,2.4,input(Press::Rt,false)),[OverlayAction::Submit]);

        // Toggle disabled uses only the original Shift/Done even with a
        // valid contact, never changing a harmless hover into a click.
        let mut prefs = state.prefs.clone();
        prefs.trigger_clicks = false;
        state.apply_preferences(prefs);
        state.update_touchpads([contact;2],true);
        assert_eq!(frame(&mut state,2.5,input(Press::Rt,false)),[OverlayAction::Submit]);
        let before = state.shift;
        assert!(frame(&mut state,2.6,input(Press::Lt,false)).is_empty());
        assert_ne!(state.shift,before);

        // Inspect the actual renderer, not routing booleans. On the default
        // Steam caps the two contained meshes are the SD trigger face/letters.
        fn trigger_mesh_count(shapes: &[egui::epaint::ClippedShape], cap: Rect) -> usize {
            fn count(shape: &egui::Shape, clip: Rect, cap: Rect) -> usize {
                match shape {
                    egui::Shape::Vec(children) => children.iter().map(|s| count(s, clip, cap)).sum(),
                    egui::Shape::Mesh(mesh) => {
                        let bounds = mesh.calc_bounds();
                        (bounds.is_positive() && cap.contains_rect(bounds) && clip.contains_rect(bounds)) as usize
                    }
                    _ => 0,
                }
            }
            shapes.iter().map(|s| count(&s.shape, s.clip_rect, cap)).sum()
        }
        let keys = [
            Id::unique(("bp-osk-k", 3usize, 0usize)),
            Id::unique(("bp-osk-k", 3usize, 11usize)),
            submit_key_id(),
        ];
        for scale in [1.0, 1.5] {
            let ctx = m5_steam_context();
            let mut state = OskState::default();
            state.allow_pinyin(false);
            state.nav_sounds = false;
            state.hover_haptics = false;
            let frame = |state: &mut OskState, now, input| {
                w41_steam_synthetic_frame(&ctx, state, scale, now, vec![], input)
            };
            let _opening = frame(&mut state, 3.0, OskInput::default());
            let (actions, shapes) = frame(&mut state, 3.4, OskInput::default());
            assert!(actions.is_empty());
            let baseline = keys.map(|key| w41_cap_rect(&state, key));
            let badges = |state: &OskState, shapes: &[egui::epaint::ClippedShape],
                          expected: [usize; 3]| {
                let rects = keys.map(|key| w41_cap_rect(state, key));
                assert_eq!(rects, baseline, "shortcut legends must not move hit rectangles");
                assert_eq!(rects.map(|r| trigger_mesh_count(shapes, r)), expected, "scale {scale}");
            };
            badges(&state, &shapes, [2, 2, 2]);

            let neutral = client::TouchpadFinger::default();
            state.update_touchpads([contact, neutral], true);
            let (actions, shapes) = frame(&mut state, 3.5, input(Press::Lt, false));
            badges(&state, &shapes, [0, 0, 2]);
            assert!(matches!(actions.as_slice(), [OverlayAction::Char(_)]));
            let (actions, shapes) = frame(&mut state, 3.6, input(Press::Rt, false));
            badges(&state, &shapes, [0, 0, 2]);
            assert_eq!(actions, [OverlayAction::Submit]);

            state.update_touchpads([contact; 2], true);
            let mut both = input(Press::Lt, false);
            both.handle_press(Press::Rt, false);
            let (actions, shapes) = frame(&mut state, 3.7, both);
            badges(&state, &shapes, [0, 0, 0]);
            assert!(matches!(actions.as_slice(), [OverlayAction::Char(_), OverlayAction::Char(_)]));

            state.update_touchpads([neutral, contact], true);
            let (actions, shapes) = frame(&mut state, 3.8, input(Press::Lt, false));
            badges(&state, &shapes, [0, 0, 0]);
            assert!(actions.is_empty());
            let (actions, shapes) = frame(&mut state, 3.9, input(Press::Rt, false));
            badges(&state, &shapes, [2, 2, 0]);
            assert!(matches!(actions.as_slice(), [OverlayAction::Char(_)]));

            state.update_touchpads([neutral; 2], true);
            let (actions, shapes) = frame(&mut state, 4.0, input(Press::Rt, false));
            badges(&state, &shapes, [2, 2, 0]);
            assert!(actions.is_empty());
            let (actions, shapes) = frame(&mut state, 4.1, input(Press::Rt, false));
            badges(&state, &shapes, [2, 2, 2]);
            assert_eq!(actions, [OverlayAction::Submit]);

            // A cancelled producer batch may carry a late trigger even
            // though no fingers are down. Never label it as a shortcut.
            state.update_touchpads([neutral; 2], false);
            let (actions, shapes) = frame(&mut state, 4.2, input(Press::Rt, false));
            badges(&state, &shapes, [0, 0, 0]);
            assert!(actions.is_empty());
            let (actions, shapes) = frame(&mut state, 4.3, OskInput::default());
            badges(&state, &shapes, [2, 2, 2]);
            assert!(actions.is_empty());

            let mut prefs = state.prefs.clone();
            prefs.trigger_clicks = false;
            state.apply_preferences(prefs);
            state.update_touchpads([contact; 2], true);
            let (actions, shapes) = frame(&mut state, 4.4, input(Press::Rt, false));
            badges(&state, &shapes, [2, 2, 2]);
            assert_eq!(actions, [OverlayAction::Submit]);
        }
    }

    #[test]
    fn w50_trigger_cancel_and_covered_owner_never_click_or_submit() {
        use super::super::input::Press;
        let ctx = m5_steam_context();
        let mut state = OskState::default();
        state.allow_pinyin(false);
        let contact = client::TouchpadFinger { down:true,x:0.5,y:0.5,click:false };
        let mut trigger = OskInput::default();
        trigger.handle_press(Press::Rt,false);
        assert!(m5_run_real_overlay(&ctx,&mut state,1.0,OskInput::default(),true).is_empty());
        assert!(m5_run_real_overlay(&ctx,&mut state,1.35,OskInput::default(),true).is_empty());
        state.update_touchpads([contact;2],true);
        assert!(m5_run_real_overlay(&ctx,&mut state,1.4,trigger,false).is_empty());
        let cancel = OskInput { back:true,..trigger };
        assert_eq!(m5_run_real_overlay(&ctx,&mut state,1.5,cancel,true),[OverlayAction::Hide]);
        // Contact remaining held across reset/open cannot authorize a new draft.
        state.update_touchpads([contact;2],true);
        assert!(m5_run_real_overlay(&ctx,&mut state,1.6,OskInput::default(),true).is_empty());
        assert!(m5_run_real_overlay(&ctx,&mut state,1.95,trigger,true).is_empty());
    }

    #[test]
    fn draw_overlay_preserves_trackpad_clicks_between_frames() {
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0));
        let mut state = OskState::default();
        state.nav_sounds = false;
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 0.7, "Search");
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(
                &mut state, ui, &theme, 0.72, screen, 1.0, "Search",
                OskInput { x: true, ..Default::default() },
            );
            assert_eq!(actions, [OverlayAction::Backspace]);
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);

        let contact = client::TouchpadFinger { down: true, x: 0.5, y: 0.5, click: false };
        let clicked = client::TouchpadFinger { click: true, ..contact };
        state.update_touchpads([contact; 2], true);
        state.update_touchpads([clicked; 2], true);
        state.update_touchpads([clicked; 2], true);
        state.update_touchpads([contact; 2], true);
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(
                &mut state, ui, &theme, 0.72, screen, 1.2, "Search", OskInput::default(),
            );
            assert_eq!(actions.len(), 2);
            assert!(actions.iter().all(|action| matches!(action, OverlayAction::Char(_))));
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(
                &mut state, ui, &theme, 0.72, screen, 1.3, "Search", OskInput::default(),
            );
            assert!(actions.is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
    }

    #[test]
    fn w52_pad_valid_contact_and_visible_clip_gate_production_overlay() {
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let mut state = OskState::default();
        state.allow_pinyin(false);
        state.nav_sounds = false;
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 1.0, "Search");
        let frame = |state: &mut OskState, now, clip| {
            let mut actions = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(clip);
                actions.get_or_insert_with(|| {
                    draw_overlay(state, ui, &theme, 0.72, screen, now, "Search", OskInput::default())
                });
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            actions.unwrap()
        };
        let idle = client::TouchpadFinger::default();
        let contact = client::TouchpadFinger { down: true, x: 0.16, y: 0.08, click: false };
        let pressed = client::TouchpadFinger { click: true, ..contact };
        state.update_touchpads([contact, idle], true);
        assert!(frame(&mut state, 1.3, screen).is_empty());
        let id = state.last_hovered_key[0].expect("positive control: a real visible cap");
        let cap = state.last_caps.iter().find(|(cap, _)| *cap == id).unwrap().1;
        for (i, malformed) in [
            client::TouchpadFinger { down: false, ..pressed },
            client::TouchpadFinger { x: -0.01, ..pressed },
            client::TouchpadFinger { y: 1.01, ..pressed },
            client::TouchpadFinger { x: f32::NAN, ..pressed },
            client::TouchpadFinger { y: f32::INFINITY, ..pressed },
        ].into_iter().enumerate() {
            state.update_touchpads([idle; 2], true);
            state.update_touchpads([malformed, idle], true);
            assert!(state.pad_clicks.is_empty());
            assert!(frame(&mut state, 1.4 + i as f64 * 0.2, screen).is_empty());
            assert!(state.pad_holds[0].is_none() && state.last_hovered_key[0].is_none());
            // Valid coordinates returning under the same high click do not rearm.
            state.update_touchpads([pressed, idle], true);
            assert!(state.pad_clicks.is_empty());
            assert!(frame(&mut state, 1.5 + i as f64 * 0.2, screen).is_empty());
        }
        state.update_touchpads([contact, idle], true);
        state.update_touchpads([pressed, idle], true);
        state.update_touchpads([idle; 2], true);
        let clipped = Rect::from_min_max(pos2(screen.min.x, cap.bottom() + 1.0), screen.max);
        assert!(frame(&mut state, 2.5, clipped).is_empty());
        assert!(!state.last_caps.is_empty() && state.last_caps.iter().all(|(key, _)| *key != id));
        assert!(frame(&mut state, 2.6, screen).is_empty(), "clipped tap must not replay");
        state.update_touchpads([pressed, idle], true);
        state.update_touchpads([idle; 2], true);
        assert!(matches!(frame(&mut state, 2.7, screen).as_slice(), [OverlayAction::Char(_)]));
        assert!(frame(&mut state, 2.8, screen).is_empty());
    }
    #[test]
    fn w52_pad_malformed_contact_retires_press_but_keeps_a_completed_fast_tap() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        let frame = |state: &mut OskState, now| {
            w112_tail_frame(&ctx, state, now, OskInput::default(), vec![], true)
        };
        let idle = client::TouchpadFinger::default();
        let pressed = client::TouchpadFinger { down: true, click: true, x: 0.16, y: 0.08 };
        let stale = client::TouchpadFinger { down: false, ..pressed };
        assert!(frame(&mut state, 1.0).is_empty());
        assert!(frame(&mut state, 1.1).is_empty());
        // A malformed sample cannot impersonate release or let a held
        // secondary fire, even if coordinates come back before the next draw.
        state.update_touchpads([pressed, idle], true);
        assert!(frame(&mut state, 1.2).is_empty());
        assert!(state.pad_holds[0].is_some());
        state.update_touchpads([stale, idle], true);
        state.update_touchpads([pressed, idle], true);
        assert!(frame(&mut state, 1.2 + LONG_PRESS_SECS + 0.1).is_empty());
        assert!(state.pad_holds[0].is_none());
        // The same cancellation applies before the first draw of a press.
        state.update_touchpads([idle; 2], true);
        state.update_touchpads([pressed, idle], true);
        state.update_touchpads([stale, idle], true);
        assert!(state.pad_clicks.is_empty());
        assert!(frame(&mut state, 2.2).is_empty());
        // A clean tap ends while its own good contact is still the witness.
        // A later invalid click or a fresh held press cannot turn it into a hold.
        state.update_touchpads([idle; 2], true);
        state.update_touchpads([pressed, idle], true);
        state.update_touchpads([idle; 2], true);
        state.update_touchpads([stale, idle], true);
        state.update_touchpads([idle; 2], true);
        state.update_touchpads([pressed, idle], true);
        let taps = frame(&mut state, 2.3);
        assert!(matches!(taps.as_slice(), [OverlayAction::Char(_)]));
        assert!(state.pad_holds[0].is_some());
        state.update_touchpads([idle; 2], true);
        assert_eq!(frame(&mut state, 2.4), taps);
        assert!(frame(&mut state, 2.5).is_empty());
    }
    #[test]
    fn w52_pad_outside_clip_cannot_snap_to_a_visible_neighbor() {
        let grid = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0));
        let clip = Rect::from_min_max(pos2(60.0, 0.0), grid.max);
        let finger = client::TouchpadFinger { down: true, click: true, x: 0.5, y: 0.5 };
        let cap = RenderedCap {
            id: Id::unique("clip-neighbor"), rect: Rect::from_min_size(pos2(61.0, 38.0), vec2(20.0, 24.0)),
            op: KeyOp::Action(OverlayAction::Char('a')), secondary_op: None, secondary_label: None, extended_base: None,
        };
        let previous = project_trackpad_pos(grid, 0, finger.x, finger.y);
        let caps = [cap];
        assert!(grid.contains(previous) && complete_cap(caps[0].rect, clip));
        assert!(find_key_at(&caps, previous, false).is_some(), "old full-screen hit would snap");
        assert_eq!(visible_trackpad_pos(grid, clip, 0, finger, 1.0), None);
        let inside = client::TouchpadFinger { x: 0.6, ..finger };
        let hit = visible_trackpad_pos(grid, clip, 0, inside, 1.0).unwrap();
        assert_eq!(find_key_at(&caps, hit, false).map(|cap| cap.id), Some(caps[0].id));
    }

    #[test]
    fn trackpad_long_press_emits_secondary_symbol_once() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0));
        let mut state = OskState::default();

        // Open the overlay first so the slide-in animation settles before pad clicks arrive.
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(draw_overlay(&mut state, ui, &theme, 0.72, screen, 1.0, "Search", OskInput::default()).is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);

        // Touch and hold left pad near top-left ('1' / '!' key in Row 0).
        let contact = client::TouchpadFinger { down: true, x: 0.16, y: 0.08, click: false };
        let clicked = client::TouchpadFinger { click: true, ..contact };
        state.update_touchpads([contact, Default::default()], true);
        state.update_touchpads([clicked, Default::default()], true);

        // Initial press frame starts the hold without firing immediately.
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(&mut state, ui, &theme, 0.72, screen, 1.2, "Search", OskInput::default());
            assert!(actions.is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);

        // Holding past LONG_PRESS_SECS fires the secondary symbol ('!').
        let mut long_actions = Vec::new();
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            long_actions = draw_overlay(&mut state, ui, &theme, 0.72, screen, 1.2 + LONG_PRESS_SECS + 0.05, "Search", OskInput::default());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_eq!(long_actions, [OverlayAction::Char('!')]);

        // Releasing after long press does NOT fire the primary character.
        state.update_touchpads([contact, Default::default()], true);
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(&mut state, ui, &theme, 0.72, screen, 1.8, "Search", OskInput::default());
            assert!(actions.is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
    }

    #[test]
    fn tab_and_shift_tab_emit_signed_direction_and_clear_shift() {
        let mut state = OskState::default();
        let mut text = String::from("abc");
        let fwd = apply_overlay_action(&mut state, &mut text, OverlayAction::Tab, None, false);
        assert_eq!(fwd.tab_dir, 1);

        state.shift = true;
        let back = apply_overlay_action(&mut state, &mut text, OverlayAction::Tab, None, false);
        assert_eq!(back.tab_dir, -1);
        assert!(!state.shift);

        let explicit_back = apply_overlay_action(&mut state, &mut text, OverlayAction::BackTab, None, false);
        assert_eq!(explicit_back.tab_dir, -1);

        let ctx = egui::Context::default();
        ctx.input_mut(|i| {
            i.events.push(egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            });
        });
        assert_eq!(edit_physical_segment(&mut state, &mut text, &ctx, false, false, true, true), (false, -1));
        assert!(ctx.input(|i| i.events.is_empty()));
    }

    #[test]
    fn shoulder_paging_never_moves_caret_while_candidates_open_or_just_cleared() {
        use egui::{Event, Key, Modifiers};
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        let mut text = String::from("你好，世界");
        state.sync_target(Id::unique("shoulder-field"), &text);
        state.caret = 3;
        preedit(&mut state, "shi");
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 0.7, "Send");

        let step = |state: &mut OskState, text: &mut String, events, input, now| {
            let mut actions = Vec::new();
            let mut pending = Some(input);
            let mut rendered = ctx.run_ui(
                egui::RawInput { events, screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    if let Some(input) = pending.take() {
                        edit_physical(state, text, ui.ctx(), true, false, true);
                        actions = draw_overlay(state, ui, &theme, 0.72, screen, now, "Send", input);
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            for action in &actions {
                apply_overlay_action(state, text, *action, None, false);
            }
            actions
        };

        assert!(step(&mut state, &mut text, vec![], OskInput { rb: true, ..Default::default() }, 1.0).is_empty());
        assert_eq!((state.pinyin.page(), state.caret), (2, 3));
        assert!(step(&mut state, &mut text, vec![], OskInput { lb: true, ..Default::default() }, 1.1).is_empty());
        assert_eq!((state.pinyin.page(), state.caret), (1, 3));
        // Repeated LB on page 1 still must not move the text cursor.
        assert!(step(&mut state, &mut text, vec![], OskInput { lb: true, ..Default::default() }, 1.2).is_empty());
        assert_eq!((state.pinyin.page(), state.caret), (1, 3));

        // Clearing the last syllable via physical Backspace in the same frame as LB/RB
        // must not leak CaretLeft/CaretRight into the text field.
        for (idx, shoulder) in [
            OskInput { lb: true, ..Default::default() },
            OskInput { rb: true, ..Default::default() },
        ].into_iter().enumerate() {
            state.cancel_preedit();
            preedit(&mut state, "n");
            let erase = Event::Key {
                key: Key::Backspace,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            assert!(step(&mut state, &mut text, vec![erase], shoulder, 1.4 + idx as f64 * 0.1).is_empty());
            assert!(!state.composing());
            assert_eq!(state.caret, 3);
            assert_eq!(text, "你好，世界");
            // Supply the real key-up before a second independent deletion.
            // egui otherwise treats the next Backspace down as auto-repeat,
            // which the new preedit-domain lease must (correctly) reject.
            let release = Event::Key {
                key: Key::Backspace,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            assert!(step(&mut state, &mut text, vec![release], OskInput::default(),
                1.45 + idx as f64 * 0.1).is_empty());
            assert!(!state.composing());
            assert_eq!(state.caret, 3);
            assert_eq!(text, "你好，世界");
        }
    }

    #[test]
    fn cancelling_unfinished_pinyin_preserves_committed_text_and_punctuation() {
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        let mut text = String::new();
        state.sync_target(Id::unique("cancel-punct"), &text);
        preedit(&mut state, "nihao");

        let mut actions = Vec::new();
        compose(&mut state, OverlayAction::Char('!'), &mut actions);
        compose(&mut state, OverlayAction::Char('，'), &mut actions);
        for action in actions {
            apply_overlay_action(&mut state, &mut text, action, None, false);
        }
        assert_eq!(text, "你好!，");
        assert_eq!(state.caret, 4);

        preedit(&mut state, "shij");
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 0.7, "Send");
        let draw = |state: &mut OskState, input, now| {
            let mut out = Vec::new();
            let mut pending = Some(input);
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if let Some(input) = pending.take() {
                    out = draw_overlay(state, ui, &theme, 0.72, screen, now, "Send", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            out
        };

        let back = OskInput { back: true, ..Default::default() };
        assert!(draw(&mut state, back, 1.0).is_empty());
        assert!(!state.composing());
        assert_eq!(text, "你好!，");
        assert_eq!(state.caret, 4);
        assert_eq!(draw(&mut state, back, 1.1), [OverlayAction::Hide]);
        assert_eq!(text, "你好!，");
    }

    #[test]
    fn secret_and_guard_fields_strictly_bypass_pinyin_for_all_inputs() {
        use egui::{Event, Key, Modifiers};
        let key = |key| Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };
        let ctx = egui::Context::default();

        // Guard code field: Backspace edits the code and leaves Enter intact even with stale preedit.
        let mut state = OskState::default();
        let mut code = String::from("AB12");
        state.sync_target(Id::unique("guard"), &code);
        preedit(&mut state, "ni");
        ctx.input_mut(|i| i.events = vec![key(Key::Backspace), Event::Text("c".into()), key(Key::Enter)]);
        assert!(edit_physical(&mut state, &mut code, &ctx, true, true, true));
        assert_eq!(code, "AB1C");
        assert!(!state.composing());
        assert!(ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)));

        // Masked password field: Backspace edits the password directly and keeps Enter intact.
        let mut state = OskState::default();
        let mut secret = String::from("pass");
        state.sync_target(Id::unique("password"), &secret);
        preedit(&mut state, "ni");
        ctx.input_mut(|i| i.events = vec![key(Key::Backspace), key(Key::Enter)]);
        assert!(edit_physical(&mut state, &mut secret, &ctx, true, false, false));
        assert_eq!(secret, "pas");
        assert!(!state.composing());
        assert!(ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)));

        // Disabling Pinyin for account/password/guard fields prevents layout switching back into Pinyin.
        state.allow_pinyin(false);
        for _ in 0..4 {
            assert!(!state.pinyin_enabled);
            let mut actions = Vec::new();
            compose(&mut state, OverlayAction::Char('a'), &mut actions);
            assert_eq!(actions, [OverlayAction::Char('a')]);
            assert!(!state.composing());
            state.switch_layout();
        }
    }

    #[test]
    fn gamepad_y_partial_commit_and_enter_while_composing_never_submits() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        let mut text = String::new();
        state.sync_target(Id::unique("chat-field"), &text);
        preedit(&mut state, "chuansongmen");

        // Before commit, only the composition string is previewed; target field stays empty.
        assert!(text.is_empty());
        assert_eq!(state.pinyin.preedit(), "chuansongmen");
        assert_eq!(state.pinyin.candidates()[0], "传送");

        let step = |state: &mut OskState, input, now| {
            let mut out = Vec::new();
            let mut pending = Some(input);
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if let Some(input) = pending.take() {
                    out = draw_overlay(state, ui, &theme, 0.72, screen, now, "Send", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            out
        };

        // Prime layout, then focus the word/submit key ("选首词" while composing).
        assert!(step(&mut state, OskInput::default(), 1.0).is_empty());
        state.focus.current = Some(submit_key_id());

        // Y selects the first prefix candidate ("传送"), keeping "men" active and never submitting.
        let actions = step(&mut state, OskInput { y: true, ..Default::default() }, 1.2);
        assert_eq!(actions, [OverlayAction::Char('传'), OverlayAction::Char('送')]);
        for action in actions {
            assert!(!apply_overlay_action(&mut state, &mut text, action, None, false).submitted);
        }
        assert_eq!(text, "传送");
        assert_eq!(state.pinyin.preedit(), "men");
        assert_eq!(state.focus.current, Some(submit_key_id()));

        // Physical Enter while "men" is composing commits a candidate instead of submitting chat.
        let mut enter = OskInput::default();
        enter.handle_press(super::super::input::Press::A, true);
        let actions = step(&mut state, enter, 1.4);
        assert_eq!(actions, [OverlayAction::Char('们')]);
        for action in actions {
            assert!(!apply_overlay_action(&mut state, &mut text, action, None, false).submitted);
        }
        assert_eq!(text, "传送们");
        assert!(!state.composing());
        // Once composition finishes, focus is retired off the Send button.
        assert_ne!(state.focus.current, Some(submit_key_id()));

        // Once composition is empty, Enter submits the completed text cleanly.
        let actions = step(&mut state, enter, 1.6);
        assert_eq!(actions, [OverlayAction::Submit]);
        assert!(apply_overlay_action(&mut state, &mut text, actions[0], None, false).submitted);
    }

    #[test]
    fn gamepad_x_trims_composition_before_field_text_and_b_cancels_cleanly() {
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        let mut text = String::from("你好，世界！");
        state.sync_target(Id::unique("x-b-field"), &text);
        state.caret = 3; // immediately after "你好，"
        preedit(&mut state, "lv");
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 0.7, "Send");

        let step = |state: &mut OskState, text: &mut String, input, now| {
            let mut out = Vec::new();
            let mut pending = Some(input);
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if let Some(input) = pending.take() {
                    out = draw_overlay(state, ui, &theme, 0.72, screen, now, "Send", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            for action in &out {
                apply_overlay_action(state, text, *action, None, false);
            }
            out
        };

        let x = OskInput { x: true, ..Default::default() };
        let b = OskInput { back: true, ..Default::default() };

        // X trims composing letters one by one without touching field text or caret.
        assert!(step(&mut state, &mut text, x, 1.0).is_empty());
        assert_eq!(state.pinyin.preedit(), "l");
        assert_eq!((text.as_str(), state.caret), ("你好，世界！", 3));

        assert!(step(&mut state, &mut text, x, 1.1).is_empty());
        assert!(!state.composing());
        assert_eq!((text.as_str(), state.caret), ("你好，世界！", 3));

        // Once composition is empty, X deletes one UTF-8 char before caret.
        assert_eq!(step(&mut state, &mut text, x, 1.2), [OverlayAction::Backspace]);
        assert_eq!((text.as_str(), state.caret), ("你好世界！", 2));

        // B cancels active composition cleanly without committing partial pinyin or closing OSK.
        preedit(&mut state, "xi'an");
        assert!(step(&mut state, &mut text, b, 1.3).is_empty());
        assert!(!state.composing());
        assert_eq!((text.as_str(), state.caret), ("你好世界！", 2));

        // Pressing B again when composition is empty closes OSK.
        assert_eq!(step(&mut state, &mut text, b, 1.4), [OverlayAction::Hide]);
        assert_eq!((text.as_str(), state.caret), ("你好世界！", 2));
    }

    #[test]
    fn switching_fields_closing_osk_and_layout_punctuation_preserve_utf8_and_clear_preedit() {
        let mut state = OskState::default();
        let mut field_a = String::from("你好，世界！");
        let field_b = String::from("下一栏");
        state.sync_target(Id::unique("field-a"), &field_a);
        state.caret = 3; // after '，'

        // Committing Pinyin followed by Chinese punctuation preserves UTF-8 cursor boundaries.
        preedit(&mut state, "zhongguo");
        let mut actions = Vec::new();
        compose(&mut state, OverlayAction::Char('、'), &mut actions);
        for action in actions.drain(..) {
            apply_overlay_action(&mut state, &mut field_a, action, None, false);
        }
        assert_eq!(field_a, "你好，中国、世界！");
        assert_eq!(state.caret, 6);

        // Direct 'ü' input maps into Pinyin preedit ('v') and layout switching discards preedit cleanly.
        compose(&mut state, OverlayAction::Char('l'), &mut actions);
        compose(&mut state, OverlayAction::Char('ü'), &mut actions);
        assert!(actions.is_empty());
        assert_eq!(state.pinyin.preedit(), "lv");
        state.switch_layout();
        assert!(!state.composing() && !state.pinyin_enabled && !state.cyrillic);
        compose(&mut state, OverlayAction::Char('?'), &mut actions);
        for action in actions.drain(..) {
            apply_overlay_action(&mut state, &mut field_a, action, None, false);
        }
        assert_eq!(field_a, "你好，中国、?世界！");
        assert_eq!(state.caret, 7);

        // Cycle back to Pinyin (EN -> RU -> Pinyin), compose, then switch target field: preedit clears.
        state.switch_layout();
        state.switch_layout();
        assert!(state.pinyin_enabled);
        preedit(&mut state, "nihao");
        state.sync_target(Id::unique("field-b"), &field_b);
        assert_no_pending_input(&state);
        assert_eq!(state.caret, 3);

        // Closing OSK via reset_focus or direct Hide/Tab actions always discards uncommitted preedit.
        preedit(&mut state, "nve");
        state.reset_focus();
        assert_no_pending_input(&state);

        preedit(&mut state, "lve");
        let mut scratch = field_b.clone();
        let hidden = apply_overlay_action(&mut state, &mut scratch, OverlayAction::Hide, None, false);
        assert!(hidden.hide);
        assert!(!state.composing());
        assert_eq!(scratch, "下一栏");

        preedit(&mut state, "xian");
        let tabbed = apply_overlay_action(&mut state, &mut scratch, OverlayAction::Tab, None, false);
        assert_eq!(tabbed.tab_dir, 1);
        assert!(!state.composing());
        assert_eq!(scratch, "下一栏");
    }

    #[test]
    fn secret_password_and_guard_fields_lock_pinyin_and_pass_raw_ascii() {
        let ctx = egui::Context::default();

        // Masked password field (copy_allowed = false) locks out Pinyin even if previously enabled.
        let mut state = OskState::default();
        let mut password = String::new();
        state.sync_target(Id::unique("secret-password"), &password);
        preedit(&mut state, "nihao");
        ctx.input_mut(|i| i.events = vec![egui::Event::Text("Pass!9".into())]);
        assert!(edit_physical(&mut state, &mut password, &ctx, true, false, false));
        assert_eq!(password, "Pass!9");
        assert!(!state.composing() && !state.pinyin_enabled && !state.chinese_layout);
        // Layout switching on a locked secret field never re-enables Pinyin; raw ASCII passes through.
        for _ in 0..3 {
            let mut actions = Vec::new();
            for ch in "lv'9".chars() {
                compose(&mut state, OverlayAction::Char(ch), &mut actions);
            }
            assert_eq!(actions, "lv'9".chars().map(OverlayAction::Char).collect::<Vec<_>>());
            assert!(!state.composing() && !state.pinyin_enabled);
            state.switch_layout();
        }

        // Steam Guard token field (guard_code = true) locks out Pinyin and uppercases raw ASCII up to 5 chars.
        let mut state = OskState::default();
        let mut token = String::new();
        state.sync_target(Id::unique("steam-guard"), &token);
        preedit(&mut state, "chuansong");
        ctx.input_mut(|i| i.events = vec![egui::Event::Text("ab3cd9".into())]);
        assert!(edit_physical(&mut state, &mut token, &ctx, true, true, true));
        assert_eq!(token, "AB3CD");
        assert!(!state.composing() && !state.pinyin_enabled && !state.chinese_layout);

        // Repeated allow_pinyin(false) on login screens keeps Cyrillic toggle usable while blocking Pinyin.
        let mut state = OskState::default();
        state.allow_pinyin(false);
        state.switch_layout();
        assert!(state.cyrillic && !state.pinyin_enabled);
        state.allow_pinyin(false);
        assert!(state.cyrillic && !state.pinyin_enabled && !state.composing());
    }

    #[test]
    fn physical_arrows_during_pinyin_composition_never_dismiss_or_leak() {
        use egui::{Event, Key, Modifiers};
        let key_event = |key, modifiers| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };

        // 1. With OSK open (arrows_navigate = true) and active Pinyin composition:
        //    - Unmodified arrow stays for OSK navigation and blocks same-frame candidate commit.
        //    - Modified arrow is consumed so it never leaks to background widgets.
        let ctx = egui::Context::default();
        let mut state = OskState::default();
        let mut text = String::new();
        preedit(&mut state, "shi");
        ctx.input_mut(|i| {
            i.events.extend([
                key_event(Key::ArrowRight, Modifiers::NONE),
                key_event(Key::Num2, Modifiers::NONE),
                Event::Text("2".into()),
            ]);
        });
        assert!(!edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert!(state.composing());
        assert_eq!(state.pinyin.preedit(), "shi");
        assert!(text.is_empty());
        assert!(ctx.input(|i| i.key_pressed(Key::ArrowRight)));

        ctx.input_mut(|i| {
            i.events.clear();
            i.events.push(key_event(Key::ArrowUp, Modifiers::SHIFT));
            i.events.push(key_event(Key::ArrowLeft, Modifiers::CTRL));
        });
        assert!(!edit_physical(&mut state, &mut text, &ctx, true, false, true));
        assert!(state.composing());
        assert!(ctx.input(|i| i.events.is_empty()));

        // 2. With arrows_navigate = false and active Pinyin composition:
        //    - Left/Right page candidates without cancelling composition or moving caret.
        //    - Up/Down are consumed so they never leak to background screen navigation.
        let mut text = String::from("甲乙");
        state.caret = 1;
        assert_eq!(state.pinyin.page(), 1);
        ctx.input_mut(|i| {
            i.events.clear();
            i.events.push(key_event(Key::ArrowRight, Modifiers::NONE));
        });
        assert!(!edit_physical(&mut state, &mut text, &ctx, false, false, true));
        assert!(state.composing());
        assert_eq!(state.pinyin.page(), 2);
        assert_eq!(state.caret, 1);

        ctx.input_mut(|i| {
            i.events.clear();
            i.events.push(key_event(Key::ArrowLeft, Modifiers::NONE));
        });
        assert!(!edit_physical(&mut state, &mut text, &ctx, false, false, true));
        assert!(state.composing());
        assert_eq!(state.pinyin.page(), 1);
        assert_eq!(state.caret, 1);

        ctx.input_mut(|i| {
            i.events.clear();
            i.events.push(key_event(Key::ArrowUp, Modifiers::NONE));
            i.events.push(key_event(Key::ArrowDown, Modifiers::NONE));
        });
        assert!(!edit_physical(&mut state, &mut text, &ctx, false, false, true));
        assert!(state.composing());
        assert!(ctx.input(|i| i.events.is_empty()));

        // 3. draw_overlay consumes lingering physical arrow keys, navigates OSK focus,
        //    keeps Pinyin composition active, and never emits Hide/Escape.
        let ctx = m5_steam_context();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        preedit(&mut state, "shi");
        let run = |state: &mut OskState, events: Vec<Event>, now: f64| {
            let mut out = Vec::new();
            let mut pending = Some(OskInput::default());
            let mut rendered = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                |ui| {
                    if let Some(input) = pending.take() {
                        out = draw_overlay(state, ui, &Theme::default(), 0.72, screen, now, "Search", input);
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            out
        };
        w112_settle_overlay(&ctx, &mut state, &Theme::default(), screen, 0.72, 0.7, "Search");
        assert!(run(&mut state, Vec::new(), 1.0).is_empty());
        let before = state.focus.current;
        let actions = run(&mut state, vec![key_event(Key::ArrowRight, Modifiers::NONE)], 1.1);
        assert!(actions.is_empty());
        assert!(state.composing());
        assert_ne!(state.focus.current, before);
        assert!(ctx.input(|i| i.events.is_empty()));
    }

    #[test]
    fn ingame_osk_pinyin_submit_and_cancel_preserve_utf8_and_original_text() {
        use client::ingame::{TextInputRequest, TextInputSession, copy_utf8_cstr};

        // 1. Submit Pinyin-composed Chinese text -> emitted UTF-8 text + submitted = true.
        let mut state = OskState::game_draft();
        let mut session = TextInputSession::begin(TextInputRequest {
            app_id: 730,
            floating: false,
            password: false,
            multiline: false,
            description: "输入昵称".into(),
            max_chars: Some(8),
            original_text: "旧名".into(),
        });
        state.sync_target(Id::unique("ingame-name"), session.draft());
        state.allow_pinyin(true);

        // Select all & replace with Pinyin-composed "你好游戏".
        let max_chars = session.max_chars();
        let mut actions = Vec::new();
        apply_overlay_action(&mut state, session.draft_mut(), OverlayAction::SelectAll, max_chars, false);
        for ch in "nihao".chars() {
            compose(&mut state, OverlayAction::Char(ch), &mut actions);
        }
        assert!(actions.is_empty());
        compose(&mut state, OverlayAction::Char(' '), &mut actions);
        for ch in "youxi".chars() {
            compose(&mut state, OverlayAction::Char(ch), &mut actions);
        }
        compose(&mut state, OverlayAction::Submit, &mut actions);
        compose(&mut state, OverlayAction::Submit, &mut actions);

        let mut submitted_flag = false;
        for action in actions.drain(..) {
            let outcome = apply_overlay_action(&mut state, session.draft_mut(), action, max_chars, false);
            submitted_flag |= outcome.submitted;
        }
        assert!(submitted_flag);
        assert!(!state.composing());
        let result = session.submit();
        assert!(result.submitted);
        assert_eq!(result.text, "你好游戏");
        assert_eq!(result.utf8_len_with_nul(), 13);

        // Multi-byte UTF-8 buffer boundary copy never splits Hanzi or panics.
        let mut small = [0u8; 7];
        let written = copy_utf8_cstr(&result.text, &mut small);
        assert_eq!(written, 7);
        assert_eq!(std::str::from_utf8(&small[..written - 1]).unwrap(), "你好");

        // 2. Cancelling OSK (Esc / B / Hide) clears Pinyin and preserves the game's original text.
        let mut state = OskState::game_draft();
        let mut cancel_session = TextInputSession::begin(TextInputRequest {
            app_id: 730,
            floating: true,
            password: false,
            multiline: false,
            description: "聊天".into(),
            max_chars: Some(16),
            original_text: "原始玩家".into(),
        });
        let cancel_max_chars = cancel_session.max_chars();
        state.sync_target(Id::unique("ingame-chat"), cancel_session.draft());
        state.allow_pinyin(true);
        preedit(&mut state, "nihao");
        let outcome = apply_overlay_action(
            &mut state,
            cancel_session.draft_mut(),
            OverlayAction::Escape,
            cancel_max_chars,
            false,
        );
        assert!(outcome.hide && !outcome.submitted);
        assert_no_pending_input(&state);
        let cancelled = cancel_session.cancel();
        assert!(!cancelled.submitted);
        assert_eq!(cancelled.text, "原始玩家");
        assert_eq!(cancelled.utf8_len_with_nul(), 0);
    }

    #[test]
    fn external_cancel_beats_a_selected_word_and_rebinding_retires_done() {
        let mut state = OskState::game_draft();
        state.sync_target(Id::unique("name"), "名");
        preedit(&mut state, "shi");
        let mut actions = vec![OverlayAction::Char('字'), OverlayAction::Submit];
        compose(&mut state, OverlayAction::Escape, &mut actions);
        assert_eq!(actions, [OverlayAction::Escape]);
        assert!(!state.composing());
        state.focus.current = Some(submit_key_id());
        state.set_confirm_down(true);
        state.sync_target(Id::unique("chat"), "新");
        assert!(state.focus.current.is_none() && !state.confirm_down);
    }

    #[test]
    fn target_switch_and_osk_close_unconditionally_clear_pinyin_page_and_prevent_leak() {
        let ctx = m5_steam_context();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        let field_a = String::from("栏一");
        let mut field_b = String::from("栏二");

        // 1. Compose multi-page Pinyin ("shi"), turn to page 2, then switch bound target_id.
        state.sync_target(Id::unique("c08-field-a"), &field_a);
        preedit(&mut state, "shi");
        assert!(state.pinyin.page_count() >= 2);
        assert!(state.pinyin.next_page());
        assert_eq!(state.pinyin.page(), 2);

        state.sync_target(Id::unique("c08-field-b"), &field_b);
        assert_no_pending_input(&state);
        assert_eq!(state.pinyin.preedit(), "");
        assert_eq!(state.pinyin.page(), 0);
        assert_eq!(state.pinyin.page_count(), 0);
        assert!(state.pinyin.candidates().is_empty());

        // Subsequent input in field_b starts fresh without leaking anything from field_a.
        let mut actions = Vec::new();
        compose(&mut state, OverlayAction::Char(' '), &mut actions);
        for action in actions.drain(..) {
            apply_overlay_action(&mut state, &mut field_b, action, None, false);
        }
        assert_eq!(field_b, "栏二 ");

        // 2. Closing OSK via ToggleOsk while on candidate page 2 unconditionally clears composition.
        preedit(&mut state, "shi");
        assert!(state.pinyin.next_page());
        assert_eq!(state.pinyin.page(), 2);
        w112_settle_overlay(&ctx, &mut state, &Theme::default(), screen, 0.72, 0.7, "Search");
        let mut out = Vec::new();
        let mut pending = Some(OskInput { toggle: true, ..Default::default() });
        let mut rendered = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                if let Some(input) = pending.take() {
                    out = draw_overlay(&mut state, ui, &Theme::default(), 0.72, screen, 1.0, "Search", input);
                }
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_eq!(out, vec![OverlayAction::Hide]);
        assert_no_pending_input(&state);

        // 3. Explicit clear_composition() and reset_focus() clear paged composition state.
        preedit(&mut state, "shi");
        assert!(state.pinyin.next_page());
        assert_eq!(state.pinyin.page(), 2);
        state.clear_composition();
        assert_no_pending_input(&state);

        preedit(&mut state, "shi");
        assert!(state.pinyin.next_page());
        assert_eq!(state.pinyin.page(), 2);
        state.reset_focus();
        assert_no_pending_input(&state);
    }

    #[test]
    fn dpad_wraps_smoothly_across_rows_and_candidate_bar_at_odin3_1080p_150() {
        let ctx = w112_aurora_default_context();
        let theme = Theme::default();
        // Odin 3 1080p@150% logical viewport is 1280x720.
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let s = 0.72;
        let mut state = OskState::default();
        preedit(&mut state, "he");
        assert_eq!((state.pinyin.page(), state.pinyin.page_count()), (1, 9));

        // Verify comfortable keycap & candidate bar hit targets within 55% screen height.
        let (total_h, key_h, master_h, _, _) = overlay_metrics(screen, s, &state);
        assert!(key_h >= 46.0, "key_h={key_h}");
        assert!(master_h >= 40.0, "master_h={master_h}");
        assert!(total_h <= screen.height() * 0.55 + 0.5, "total_h={total_h}");

        let step = |state: &mut OskState, dir: Option<Dir>, now: f64| {
            let mut pending = Some(OskInput { dir, ..Default::default() });
            let mut rendered = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    if let Some(input) = pending.take() {
                        draw_overlay(state, ui, &theme, s, screen, now, "Search", input);
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut rendered);
        };

        // Prime the explicit legacy-layout geometry after the real slide.
        w112_settle_overlay(&ctx, &mut state, &theme, screen, s, 0.7, "Search");
        step(&mut state, None, 1.0);
        assert!(!state.last_caps.is_empty());

        // Horizontal wrap on Row 0: rightmost Delete (0, 13) + Right -> leftmost ` (0, 0), and Left wraps back.
        let row0_left = Id::unique(("bp-osk-k", 0usize, 0usize));
        let row0_right = Id::unique(("bp-osk-k", 0usize, 13usize));
        state.focus.current = Some(row0_right);
        step(&mut state, Some(Dir::Right), 1.1);
        assert_eq!(state.focus.current, Some(row0_left));
        step(&mut state, Some(Dir::Left), 1.2);
        assert_eq!(state.focus.current, Some(row0_right));

        // Vertical wrap: Spacebar (Row 4) + Down -> top visible row (Pinyin candidate bar).
        let space = Id::unique(("bp-osk-k", 4usize, 2usize));
        state.focus.current = Some(space);
        step(&mut state, Some(Dir::Down), 1.3);
        let in_candidates = (1usize..=7).any(|i| state.focus.current == Some(Id::unique(("bp-osk-pinyin", i))));
        assert!(in_candidates, "expected focus to wrap into candidate bar");

        // Horizontal wrap inside candidate bar: first candidate (slot 2 on page 1) + Left -> › RB (slot 7).
        state.focus.current = Some(Id::unique(("bp-osk-pinyin", 2usize)));
        step(&mut state, Some(Dir::Left), 1.4);
        assert_eq!(state.focus.current, Some(Id::unique(("bp-osk-pinyin", 7usize))));

        // Vertical wrap from candidate bar + Up -> Row 4.
        step(&mut state, Some(Dir::Up), 1.5);
        let in_row4 = (0usize..=6).any(|c| state.focus.current == Some(Id::unique(("bp-osk-k", 4usize, c))));
        assert!(in_row4, "expected focus to wrap from candidate bar to bottom row");
    }

    #[test]
    fn close_reopen_clears_preedit_and_sensitive_fields_stay_pinyin_locked() {
        let ctx = m5_steam_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut state = OskState::default();
        let search = String::new();
        state.sync_target(Id::unique("search-field"), &search);
        preedit(&mut state, "he");
        assert!(state.pinyin.next_page());
        assert_eq!(state.pinyin.page(), 2);

        // C08.11: Closing a visible OSK via ToggleOsk and reopening must start with zero preedit or page state.
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.72, 0.7, "Search");
        let mut actions = Vec::new();
        let mut pending = Some(OskInput { toggle: true, ..Default::default() });
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            if let Some(input) = pending.take() {
                actions = draw_overlay(&mut state, ui, &theme, 0.72, screen, 1.0, "Search", input);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_eq!(actions, [OverlayAction::Hide]);
        assert_no_pending_input(&state);
        assert!(state.last_caps.is_empty());

        // Reopen frame must not resurrect any composition.
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let reopen_actions = draw_overlay(&mut state, ui, &theme, 0.72, screen, 1.2, "Search", OskInput::default());
            assert!(reopen_actions.is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_no_pending_input(&state);
        assert!(search.is_empty());

        // C08.12/13: Switching to password/account field clears any preedit and keeps Pinyin disabled.
        preedit(&mut state, "nihao");
        let mut account = String::new();
        state.sync_target(Id::unique("account-field"), &account);
        state.allow_pinyin(false);
        assert_no_pending_input(&state);
        assert!(!state.pinyin_enabled && !state.chinese_layout);
        for _ in 0..3 {
            let mut out = Vec::new();
            compose(&mut state, OverlayAction::Char('h'), &mut out);
            compose(&mut state, OverlayAction::Char('e'), &mut out);
            assert_eq!(out, [OverlayAction::Char('h'), OverlayAction::Char('e')]);
            for a in out {
                apply_overlay_action(&mut state, &mut account, a, None, false);
            }
            state.switch_layout();
            assert!(!state.pinyin_enabled && !state.composing());
        }
        assert_eq!(account, "hehehe");
    }

    #[test]
    fn extended_keys_long_press_popup_open_step_select_and_cancel_state_machine() {
        let mut state = OskState::default();
        let anchor_id = Id::unique(("bp-osk-k", 2usize, 1usize)); // 'a'
        let anchor_rect = Rect::from_min_size(pos2(120.0, 560.0), vec2(60.0, 50.0));

        // Non-accented base key never opens the popup.
        assert!(!state.open_extended_popup(anchor_id, anchor_rect, 'q'));
        assert!(state.extended_popup().is_none());

        // Accented base key 'a' opens the popup with selection at index 0 ('à').
        assert!(state.open_extended_popup(anchor_id, anchor_rect, 'a'));
        let popup = state.extended_popup().expect("popup should be open");
        assert_eq!(popup.base_char, 'a');
        assert_eq!(popup.selected, 0);
        assert_eq!(popup.variants[0], 'à');

        // Step Right -> index 1 ('á'), Step Left -> wraps back to 0 -> Step Left wraps to last.
        assert!(state.extended_popup_step(Dir::Right));
        assert_eq!(state.extended_popup().unwrap().selected, 1);
        assert!(state.extended_popup_step(Dir::Left));
        assert_eq!(state.extended_popup().unwrap().selected, 0);
        assert!(state.extended_popup_step(Dir::Left));
        let last_idx = state.extended_popup().unwrap().variants.len() - 1;
        assert_eq!(state.extended_popup().unwrap().selected, last_idx);

        // Confirm emits the selected accented char and closes the popup.
        let expected_last = state.extended_popup().unwrap().variants[last_idx];
        assert_eq!(state.extended_popup_confirm(), Some(expected_last));
        assert!(state.extended_popup().is_none());

        // Cancel dismisses without emitting any character.
        assert!(state.open_extended_popup(anchor_id, anchor_rect, 'E'));
        assert!(state.extended_popup_cancel());
        assert!(state.extended_popup().is_none());
        assert!(!state.extended_popup_cancel());
    }

    #[test]
    fn hold_a_over_420ms_opens_extended_strip_and_b_dismisses_without_hiding_osk() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        let key_a = Id::unique(("bp-osk-k", 2usize, 1usize)); // 'a'

        // Prime the real opening, restored Focus registration, and a visible
        // settled 'a'. Keep the original press time and 420 ms threshold.
        for now in [0.80, 1.12] {
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                assert!(draw_overlay(&mut state, ui, &theme, 0.85, screen, now, "Search", OskInput::default()).is_empty());
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
        }
        state.focus.current = Some(key_a);
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.17), ..Default::default() }, |ui| {
            assert!(draw_overlay(&mut state, ui, &theme, 0.85, screen, 1.17, "Search", OskInput::default()).is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_eq!(state.focus.current, Some(key_a));
        assert!(state.last_caps.iter().any(|&(id, rect)| id == key_a && screen.contains_rect(rect)));

        // Press and hold A on 'a' at t=1.2.
        state.set_confirm_down(true);
        let mut initial = Vec::new();
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            initial = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.2,
                "Search",
                OskInput { confirm: true, ..Default::default() },
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert!(initial.is_empty());
        assert!(state.extended_popup().is_none());

        // Advance past 420ms while still holding A -> popup opens.
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.2 + EXTENDED_KEY_LONG_PRESS_SECS + 0.02,
                "Search",
                OskInput::default(),
            );
            assert!(actions.is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert!(state.extended_popup().is_some());
        assert_eq!(state.extended_popup().unwrap().base_char, 'a');

        // Release A (long_fired was true, so base 'a' is not emitted) and step Right + confirm A -> 'á'.
        state.set_confirm_down(false);
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.7,
                "Search",
                OskInput { dir: Some(Dir::Right), ..Default::default() },
            );
            assert!(actions.is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_eq!(state.extended_popup().unwrap().selected, 1);

        let mut selected_actions = Vec::new();
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            selected_actions = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.8,
                "Search",
                OskInput { confirm: true, ..Default::default() },
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_eq!(selected_actions, [OverlayAction::Char('á')]);
        assert!(state.extended_popup().is_none());

        // Re-open popup and press B -> dismisses popup cleanly without emitting Hide.
        assert!(state.open_extended_popup(key_a, Rect::from_min_size(pos2(100.0, 560.0), vec2(50.0, 48.0)), 'e'));
        let mut cancel_actions = Vec::new();
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            cancel_actions = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.9,
                "Search",
                OskInput { back: true, ..Default::default() },
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert!(cancel_actions.is_empty());
        assert!(state.extended_popup().is_none());
    }

    #[test]
    fn steam_default_shifted_symbol_is_one_shot() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, ..Default::default() };
        let mut text = String::new();
        let confirm = || OskInput { confirm: true, ..Default::default() };
        let render = |state: &mut OskState, now, input| m5_run_real_overlay(&ctx, state, now, input, true);

        assert!(render(&mut state, 1.0, OskInput::default()).is_empty());
        held_keys(&mut state);
        assert!(render(&mut state, 1.1, OskInput { lt: true, ..Default::default() }).is_empty());
        assert_no_pending_input(&state);
        assert!(state.shift);
        let number_one = Id::unique(("bp-osk-k", 0usize, 1usize));
        state.focus.current = Some(number_one);
        let shifted = render(&mut state, 1.2, confirm());
        assert_eq!(shifted, [OverlayAction::Char('!')]);
        assert!(apply_overlay_action(&mut state, &mut text, shifted[0], None, false).changed);
        assert!(!state.shift);
        let normal = render(&mut state, 1.3, confirm());
        assert_eq!(normal, [OverlayAction::Char('1')]);
        assert!(apply_overlay_action(&mut state, &mut text, normal[0], None, false).changed);
        assert_eq!(text, "!1");
    }

    #[test]
    fn w34_osk_text_symbols_emit_the_same_plain_unicode_item() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, ..Default::default() };
        let mut text = String::from("ab");
        let owner = Id::unique("w34-text-symbols-owner");
        state.sync_target(owner, &text);
        state.caret = 1;
        let render = |state: &mut OskState, now, input| m5_run_real_overlay(&ctx, state, now, input, true);
        let confirm = OskInput { confirm: true, ..Default::default() };

        assert!(render(&mut state, 1.0, OskInput::default()).is_empty());
        state.focus.current = Some(SteamExtraPage::Emoji.entry_id());
        assert!(render(&mut state, 1.1, confirm).is_empty());
        assert!(render(&mut state, 1.2, OskInput::default()).is_empty());
        state.focus.current = Some(emoji_category_id(EmojiPanelLayout::TEXT_SYMBOL_CATEGORY));
        // Category selection is navigation only, even with a competing Submit.
        assert!(render(&mut state, 1.3, OskInput { rt: true, ..confirm }).is_empty());
        assert_eq!(state.steam_emoji_category, EmojiPanelLayout::TEXT_SYMBOL_CATEGORY);
        assert!(render(&mut state, 1.4, OskInput::default()).is_empty());
        let item = *state.emoji_items().last().unwrap();
        assert_eq!(item, EMOJI_HEART);
        assert!(state.last_caps.iter().any(|(id, _)| *id == item.id()));
        state.focus.current = Some(item.id());
        let actions = render(&mut state, 1.5, confirm);
        let expected: Vec<_> = item.0.chars().map(OverlayAction::Char).collect();
        assert_eq!(actions, expected);
        let mut edits = 0;
        for action in actions {
            if apply_overlay_action(&mut state, &mut text, action, None, false).changed {
                edits += 1;
            }
        }
        assert_eq!((text.as_str(), edits), ("a\u{2764}\u{fe0f}b", 1));
        assert_eq!(state.active_target, Some(owner));
        assert!(state.pending_emoji_edit.is_none());
        assert!(render(&mut state, 1.6, OskInput::default()).is_empty());
    }

    #[test]
    fn w34_osk_pass_reuses_capacity_without_retaining_hit_targets() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, ..Default::default() };
        let render = |state: &mut OskState, now, dir, enabled| {
            m5_run_real_overlay(&ctx, state, now, OskInput { dir, ..Default::default() }, enabled)
        };
        assert!(render(&mut state, 1.0, None, true).is_empty());
        assert!(!state.last_caps.is_empty());
        assert!(render(&mut state, 1.1, Some(Dir::Right), true).is_empty());
        let buffers = |state: &OskState| {
            let scratch = &state.pass_scratch;
            assert!(scratch.caps.is_empty() && scratch.navigation_caps.is_empty());
            assert!(scratch.caps.capacity() >= 80 && scratch.navigation_caps.capacity() > 0);
            (scratch.caps.as_ptr(), scratch.navigation_caps.as_ptr())
        };
        let warmed = buffers(&state);
        assert!(render(&mut state, 1.2, Some(Dir::Left), true).is_empty());
        assert!(!state.last_caps.is_empty());
        assert_eq!(buffers(&state), warmed);
        // Back returns before the nested panel is entered. The outer pass
        // must still return the warmed scratch and retire the old hit targets.
        assert_eq!(m5_run_real_overlay(&ctx, &mut state, 1.3,
            OskInput { back: true, ..Default::default() }, true), vec![OverlayAction::Hide]);
        assert!(state.last_caps.is_empty());
        assert_eq!(buffers(&state), warmed);
        // Reopen the actual keyboard with the same pass-owned buffers.
        assert!(render(&mut state, 1.4, None, true).is_empty());
        assert!(!state.last_caps.is_empty());
        assert_eq!(buffers(&state), warmed);
        // An unarmed pass may paint, but it never lends its hit targets to
        // the next owner/pass. Its scratch capacities are still reusable.
        assert!(render(&mut state, 1.5, None, false).is_empty());
        assert!(state.last_caps.is_empty());
        assert_eq!(buffers(&state), warmed);
    }

    #[test]
    fn steam_default_emoji_symbols_emit_real_chars_and_back_keeps_draft() {
        use SteamExtraPage::{Emoji, Keyboard, Symbols};

        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, ..Default::default() };
        let mut text = String::from("a尾");
        let owner = Id::unique("steam-extra-page-draft");
        state.sync_target(owner, &text);
        state.caret = 1;
        let confirm = || OskInput { confirm: true, ..Default::default() };
        let render = |state: &mut OskState, now, input| m5_run_real_overlay(&ctx, state, now, input, true);

        assert!(render(&mut state, 1.0, OskInput::default()).is_empty());
        state.focus.current = Some(Id::unique("bp-osk-emoji-tab"));
        held_keys(&mut state);
        // The page switch wins over an old character release and over Submit.
        assert!(render(&mut state, 1.1, OskInput { confirm: true, rt: true, ..Default::default() }).is_empty());
        assert_eq!(state.steam_extra_page, Emoji);
        assert_no_pending_input(&state);
        assert_eq!(state.active_target, Some(owner));
        assert_eq!(state.caret, 1);

        assert!(render(&mut state, 1.2, OskInput::default()).is_empty());
        assert!(!state.focus.exists(EMOJI_FACES[0].id()));
        state.focus.current = Some(emoji_category_id(5));
        assert!(render(&mut state, 1.21, confirm()).is_empty());
        assert!(render(&mut state, 1.22, OskInput::default()).is_empty());
        let smile = EMOJI_FACES[0].id();
        let rect = state.last_caps.iter().find(|(id, _)| *id == smile).expect("real Emoji hit target").1;
        assert!(rect.height() >= paint::MIN_HIT_TARGET_PX && rect.width() >= paint::MIN_HIT_TARGET_PX);
        state.focus.current = Some(smile);
        let actions = render(&mut state, 1.3, confirm());
        assert_eq!(actions, [OverlayAction::Char('😀')]);
        assert!(apply_overlay_action(&mut state, &mut text, actions[0], Some(4), false).changed);

        state.focus.current = Some(Symbols.tab_id());
        assert!(render(&mut state, 1.4, confirm()).is_empty());
        assert_eq!(state.steam_extra_page, Symbols);
        assert!(render(&mut state, 1.5, OskInput::default()).is_empty());
        assert!(!state.focus.exists(smile));
        state.focus.current = Some(Symbols.key_id(0, 0));
        let actions = render(&mut state, 1.6, confirm());
        assert_eq!(actions, [OverlayAction::Char('7')]);
        assert!(apply_overlay_action(&mut state, &mut text, actions[0], Some(4), false).changed);
        assert_eq!(text, "a😀7尾");

        let back = || OskInput { back: true, ..Default::default() };
        assert!(render(&mut state, 1.7, back()).is_empty());
        assert_eq!(state.steam_extra_page, Keyboard);
        assert_eq!(state.active_target, Some(owner));
        assert_eq!(state.caret, 3);
        assert_eq!(render(&mut state, 1.8, back()), [OverlayAction::Hide]);
    }

    #[test]
    fn tc7_all_steam_extra_caps_emit_original_scalars_into_same_owner() {
        use SteamExtraPage::{Emoji, Keyboard, Symbols};
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, ..OskState::local_draft() };
        let owner = Id::unique("tc7-synthetic-draft");
        let mut text = "start".to_owned();
        let mut expected = text.clone();
        state.sync_target(owner, &text);
        let confirm = || OskInput { confirm: true, ..Default::default() };
        let render = |state: &mut OskState, now, input| m5_run_real_overlay(&ctx, state, now, input, true);
        let mut now = 1.0;
        assert!(render(&mut state, now, OskInput::default()).is_empty());
        state.focus.current = Some(Emoji.entry_id());
        now += 0.1;
        assert!(render(&mut state, now, confirm()).is_empty());
        assert_eq!(state.steam_extra_page, Emoji);
        now += 0.1;
        assert!(render(&mut state, now, OskInput::default()).is_empty());
        state.focus.current = Some(emoji_category_id(5));
        now += 0.1;
        assert!(render(&mut state, now, confirm()).is_empty());
        for page in [Emoji, Symbols] {
            if page == Symbols {
                state.focus.current = Some(Symbols.tab_id());
                now += 0.1;
                assert!(render(&mut state, now, confirm()).is_empty());
                assert_eq!(state.steam_extra_page, Symbols);
            }
            now += 0.1;
            assert!(render(&mut state, now, OskInput::default()).is_empty());
            for row in 0..3 {
                for col in 0..8 {
                    let (id, ch) = if page == Emoji {
                        let item = EMOJI_FACES[row * EMOJI_COLS + col];
                        (item.id(), item.0.chars().next().unwrap())
                    } else {
                        (page.key_id(row, col), STEAM_SYMBOL_KEYS[row][col])
                    };
                    assert!(state.focus.exists(id));
                    state.focus.current = Some(id);
                    now += 0.1;
                    let actions = render(&mut state, now, confirm());
                    assert_eq!(actions, [OverlayAction::Char(ch)], "{page:?} {row}:{col}");
                    assert!(apply_overlay_action(&mut state, &mut text, actions[0], None, false).changed);
                    expected.push(ch);
                    assert_eq!(state.active_target, Some(owner));
                }
            }
        }
        assert_eq!(text, expected);
        assert_eq!(state.caret, 5 + 48);
        now += 0.1;
        assert!(render(&mut state, now, OskInput { back: true, ..Default::default() }).is_empty());
        assert_eq!(state.steam_extra_page, Keyboard);
        assert_eq!(state.active_target, Some(owner));
        assert_eq!(text, expected);
    }

    #[test]
    fn w52ac_steam_extra_pages_return_to_the_entry_not_to_done() {
        use SteamExtraPage::{Emoji, Keyboard, Symbols};

        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, ..OskState::local_draft() };
        let owner = Id::unique("extra-page-entry-owner");
        state.sync_target(owner, "draft");
        let render = |state: &mut OskState, now, input| m5_run_real_overlay(&ctx, state, now, input, true);
        let confirm = || OskInput { confirm: true, ..Default::default() };
        assert!(render(&mut state, 1.0, OskInput::default()).is_empty());

        let hit = |id| state.last_caps.iter().find(|(cap, _)| *cap == id).unwrap().1;
        let space = hit(Id::unique(("bp-osk-k", 4usize, 2usize)));
        assert!(hit(Emoji.entry_id()).right() < space.left());
        assert!(space.width() >= paint::MIN_HIT_TARGET_PX);
        assert!(!state.focus.exists(Symbols.entry_id()));
        state.focus.current = Some(Emoji.entry_id());
        assert!(render(&mut state, 1.1, OskInput { confirm: true, rt: true, ..Default::default() }).is_empty());
        assert_eq!((state.steam_extra_page, state.focus.current), (Emoji, Some(Emoji.tab_id())));
        assert!(state.last_caps.is_empty());
        assert_no_pending_input(&state);

        assert!(render(&mut state, 1.2, OskInput::default()).is_empty());
        state.focus.current = Some(Symbols.tab_id());
        assert!(render(&mut state, 1.3, confirm()).is_empty());
        assert_eq!((state.steam_extra_page, state.focus.current), (Symbols, Some(Symbols.tab_id())));
        assert!(render(&mut state, 1.4, OskInput::default()).is_empty());
        assert!(state.focus.exists(Symbols.done_id()));
        assert!(!state.focus.exists(Emoji.done_id()));
        state.focus.current = Some(Symbols.done_id());
        assert!(render(&mut state, 1.5, OskInput { back: true, rt: true, ..Default::default() }).is_empty());
        assert_eq!((state.steam_extra_page, state.focus.current), (Keyboard, Some(Emoji.entry_id())));
        assert!(render(&mut state, 1.6, OskInput::default()).is_empty());
        assert_eq!(state.focus.current, Some(Emoji.entry_id()));
        assert_eq!((state.active_target, state.caret), (Some(owner), 5));
    }

    #[test]
    fn g11_steamworks_extra_pages_cancel_but_abc_keeps_the_draft() {
        use SteamExtraPage::{Emoji, Keyboard, Symbols};

        for page in [Emoji, Symbols] {
            let ctx = m5_steam_context();
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
                theme: OskThemePreset::SteamDeckDefault,
                enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                key_hover_haptics: false,
                ..Default::default()
            }));
            let mut state = OskState {
                instant_menus: true, nav_sounds: false, hover_haptics: false, ..OskState::owned_game_layer_draft()
            };
            let owner = Id::unique("steamworks-extra-page-owner");
            state.sync_target(owner, "original");
            state.set_steam_extra_page(page);
            let render = |state: &mut OskState, now, input| m5_run_real_overlay(&ctx, state, now, input, true);
            let a_with_rt = OskInput { confirm: true, rt: true, ..Default::default() };
            assert!(render(&mut state, 1.0, OskInput::default()).is_empty());
            // ABC changes pages but cannot accept or cancel the field.
            state.focus.current = Some(Emoji.entry_id());
            assert!(render(&mut state, 1.2, a_with_rt).is_empty());
            assert_eq!(state.steam_extra_page, Keyboard);
            assert_eq!((state.active_target, state.caret), (Some(owner), 8));

            state.set_steam_extra_page(page);
            assert!(render(&mut state, 1.4, OskInput::default()).is_empty());
            // Activating the painted B/Cancel cap agrees with hardware Back.
            state.focus.current = Some(Id::unique(("bp-osk-k", 4usize, 6usize)));
            assert_eq!(render(&mut state, 1.6, a_with_rt), [OverlayAction::Hide]);
            state.set_steam_extra_page(page);
            assert_eq!(render(&mut state, 1.8, OskInput { back: true, rt: true, ..Default::default() }),
                [OverlayAction::Hide]);
        }
    }

    #[test]
    fn w52ac_steam_extra_page_touch_edit_precedes_one_shot_done() {
        use SteamExtraPage::{Emoji, Symbols};

        for (page, ch, key_id) in [
            (Symbols, STEAM_SYMBOL_KEYS[0][0], Symbols.key_id(0, 0)),
            (Emoji, '😀', EMOJI_FACES[0].id()),
        ] {
            let ctx = m5_steam_context();
            let mut state = OskState { instant_menus: true, nav_sounds: false, ..Default::default() };
            state.set_steam_extra_page(page);
            if page == Emoji {
                state.select_emoji_category(5);
            }
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let mut frame = |at, events, input| {
                let mut actions = Vec::new();
                let mut pending = Some(input);
                let mut rendered = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(at), events, ..Default::default() },
                    |ui| {
                        if let Some(input) = pending.take() {
                            actions = draw_overlay(&mut state, ui, &Theme::default(), 1.0, screen, at, "Done", input);
                        }
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut rendered);
                actions
            };
            let rt = || OskInput { rt: true, ..Default::default() };
            assert!(frame(1.0, vec![], OskInput::default()).is_empty());
            assert_eq!(frame(1.1, vec![], OskInput { x: true, rt: true, ..Default::default() }), [OverlayAction::Backspace]);

            let key = ctx.read_response(key_id).expect("visible symbol/emoji").rect.center();
            let done = ctx.read_response(page.done_id()).expect("visible Done").rect.center();
            let touch = |pos, pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }];
            assert!(frame(1.2, touch(key, true), rt()).is_empty());
            assert_eq!(frame(1.3, touch(key, false), rt()), [OverlayAction::Char(ch)]);
            assert!(frame(1.4, touch(done, true), OskInput::default()).is_empty());
            assert_eq!(frame(1.5, touch(done, false), rt()), [OverlayAction::Submit]);
            assert!(frame(1.6, vec![], OskInput::default()).is_empty());
            assert!(frame(1.7, touch(done, true), OskInput::default()).is_empty());
            assert_eq!(frame(1.8, touch(done, false), OskInput::default()), [OverlayAction::Submit]);
        }
    }

    #[test]
    fn re5_steam_bottom_row_respects_touch_floor_and_legacy_skin() {
        use SteamExtraPage::{Emoji, Symbols};
        let floor = paint::MIN_HIT_TARGET_PX;
        for (width, n, space_idx, multi_ime) in [
            (1276.0, 7usize, 2usize, true),
            (1276.0, 6usize, 1usize, false),
        ] {
            let fixed = steam_bottom_fixed_columns(width, 2.0, multi_ime);
            let caps = steam_osk_cells(10.0, 25.0, width, floor, 2.0, &vec![1.0;n], &fixed);
            assert_eq!(caps.len(), n);
            assert!(caps.iter().all(|r| r.width() >= floor));
            assert!(caps.windows(2).all(|w| (w[1].left() - w[0].right() - 2.0).abs() < 0.01));
            assert!(caps[space_idx].width() > caps[0].width());
        }
        let ctx = egui::Context::default();
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault,
        );
        let mut legacy = OskState { instant_menus: true, ..Default::default() };
        assert!(m5_run_real_overlay(&ctx, &mut legacy, 1.0, OskInput::default(), true).is_empty());
        assert!(!legacy.focus.exists(Symbols.entry_id()));
        legacy.focus.current = Some(Emoji.entry_id());
        assert!(m5_run_real_overlay(&ctx, &mut legacy, 1.1, OskInput { confirm: true, ..Default::default() }, true).is_empty());
        assert!(legacy.emoji_mode);
        assert!(m5_run_real_overlay(&ctx, &mut legacy, 1.2, OskInput::default(), true).is_empty());
        assert!(legacy.focus.exists(Id::unique(("bp-osk-emoji", 0usize, 0usize))));
        assert!(!legacy.focus.exists(Emoji.done_id()));
    }

    #[test]
    fn w103_steam_real_bottom_row_space_edge_matches_reference_1080p() {
        let ctx = m5_steam_context();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(12.0).family, w::font_semibold(12.0).family, w::font_bold(12.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut state = OskState::local_draft();
        state.apply_preferences(OskPreferences::default());
        state.instant_menus = true;
        state.nav_sounds = false;
        state.allow_pinyin(true);
        for (i, (language, tag, composing)) in [
            (OskInputLanguage::EnUsQwerty, "EnUsQwerty", false),
            (OskInputLanguage::ZhCnPinyin, "ZhCnPinyin", false),
            (OskInputLanguage::ZhCnPinyin, "ZhCnPinyin", true),
        ].into_iter().enumerate() {
            state.set_active_layout(language);
            if composing { preedit(&mut state, "da"); }
            let t = 1.0 + i as f64;
            let mut frame = |now| {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), ..Default::default()
                }, |ui| { assert!(draw_overlay(&mut state, ui, &Theme::default(), 1.42, screen, now, "Search", OskInput::default()).is_empty()); });
                crate::test_textures::finish_frame(&ctx, &mut out);
                out
            };
            frame(t);
            let rendered = frame(t + 0.25);
            assert_eq!(state.qa_language(), tag);
            assert_eq!(state.qa_preedit_len(), if composing { 2 } else { 0 });
            let candidate = state.last_caps.iter().find(|(id, _)| *id == Id::unique(("bp-osk-pinyin", 2usize)));
            assert_eq!(candidate.is_some(), composing);
            if let Some((_, hit)) = candidate {
                let ink = rendered.shapes.iter().find(|s| matches!(&s.shape, egui::Shape::Text(text) if text.galley.job.text == "打"))
                    .expect("first real da candidate paints in the 1080p overlay");
                assert!((ink.clip_rect.height() - 28.0 * 1.42).abs() < 0.10);
                assert!(hit.contains_rect(ink.clip_rect));
            }
            let space = state.last_caps.iter().find(|(id, _)| *id == Id::unique(("bp-osk-k", 4usize, 2usize))).unwrap().1;
            let dismiss = state.last_caps.iter().find(|(id, _)| *id == Id::unique(("bp-osk-k", 4usize, 6usize))).unwrap().1;
            eprintln!("w103 {language:?} production Space right={:.2}px, dismiss right={:.2}px", space.right(), dismiss.right());
            assert!((space.right() - 883.0 * 1.42).abs() < 3.0, "actual 1080p Space: {space:?}");
            assert!(space.width() > 4.0 * dismiss.width());
            assert!(state.focus.exists(Id::unique(("bp-osk-k", 4usize, 1usize))));
        }
    }

    #[test]
    fn m25a_live_footer_glyphs_stay_on_their_hit_caps_at_narrow_zoom_and_both_docks() {
        let keys = [
            (SteamExtraPage::Emoji.entry_id(), "Emoji"),
            (Id::unique(("bp-osk-k", 4usize, 1usize)), "Globe"),
            (Id::unique(("bp-osk-k", 4usize, 6usize)), "DismissKeyboard"),
        ];
        for (position, scale, scale_pct) in [
            (OskPositionMode::DockBottom, 1.0, 75),
            (OskPositionMode::DockTop, 1.5, 125),
        ] {
            let ctx = m5_steam_context();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(17.25, 22.5), vec2(590.0, 453.0));
            let mut state = OskState::local_draft();
            state.apply_preferences(OskPreferences {
                position, scale_pct,
                current_layout: Some(OskInputLanguage::EnUsQwerty),
                enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                ..Default::default()
            });
            state.instant_menus = true;
            state.nav_sounds = false;
            state.allow_pinyin(true);
            for now in [1.0, 1.3, 1.6] {
                state.focus.current = Some(keys[0].0);
                let geometry = SteamOskGeometry::measure(
                    effective_steam_osk_scale(&ctx, screen, scale, &state), &state);
                let mut frame = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), ..Default::default()
                }, |ui| {
                    assert!(draw_overlay(&mut state, ui, &Theme::default(), scale, screen, now,
                        "Done", OskInput::default()).is_empty());
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                if now < 1.6 { continue; } // retained Area is live after a neutral frame
                for (id, name) in keys {
                    let hit = w41_cap_rect(&state, id);
                    assert!(screen.contains_rect(hit));
                    assert_eq!(ctx.read_response(id).unwrap().rect, hit);
                    let tex = ctx.data(|d| d.get_temp::<egui::TextureHandle>(
                        Id::unique(("steam-osk-official-svg", name)))).unwrap();
                    let mesh = frame.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Mesh(mesh) if mesh.texture_id == tex.id() => Some(mesh.calc_bounds()),
                        _ => None,
                    }).expect("real footer vector mesh");
                    let expected = (24.0 * geometry.scale.clamp(0.5, 3.0)).min(hit.width()).min(hit.height());
                    assert!(hit.expand(0.001).contains_rect(mesh));
                    assert!(mesh.center().distance(hit.center()) < 0.002);
                    assert!((mesh.width() - expected).abs() < 0.002);
                }
            }
        }
    }

    fn w112_tail_state(position: OskPositionMode, instant: bool) -> OskState {
        let mut state = OskState::default();
        state.apply_preferences(OskPreferences {
            position, theme: OskThemePreset::SteamDeckDefault, ..Default::default()
        });
        state.allow_pinyin(false);
        state.nav_sounds = false;
        state.hover_haptics = false;
        state.instant_menus = instant;
        state
    }

    fn w112_tail_frame(
        ctx: &egui::Context, state: &mut OskState, now: f64, input: OskInput,
        events: Vec<egui::Event>, enabled: bool,
    ) -> Vec<OverlayAction> {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut pending = Some(input);
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(now), events, ..Default::default()
        }, |ui| {
            if !enabled { ui.disable(); }
            if let Some(input) = pending.take() {
                actions = draw_overlay(state, ui, &Theme::default(), 1.0, screen, now, "Search", input);
            }
        });
        crate::test_textures::finish_frame(ctx, &mut out);
        actions
    }

    fn w112_pad_tap(state: &mut OskState, pad: usize, x: f32, y: f32) {
        let mut fingers = [client::TouchpadFinger::default(); 2];
        fingers[pad] = client::TouchpadFinger { x, y, down: true, click: true };
        state.update_touchpads(fingers, true);
        state.update_touchpads(Default::default(), true);
    }

    #[test]
    fn w120_default_launcher_shine_begins_on_pointer_press_and_never_restarts_on_release() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, false);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let step = |state: &mut OskState, now, events| {
            let mut pending = Some(OskInput::default());
            let mut actions = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), events, ..Default::default()
            }, |ui| {
                if let Some(input) = pending.take() {
                    actions = draw_overlay(state, ui, &Theme::default(), 1.0, screen, now, "Search", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            (actions, output.shapes)
        };
        let _ = step(&mut state, 1.0, vec![]);
        let _ = step(&mut state, 1.4, vec![]);
        let key = Id::unique(("bp-osk-k", 0usize, 0usize));
        let cap = state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1;
        let pointer = |pressed| egui::Event::PointerButton {
            pos: cap.center(), button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let has_shine = |shapes: &[egui::epaint::ClippedShape], alpha| {
            shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.fill == Color32::from_white_alpha(alpha) && r.rect.contains(cap.center())))
        };
        let (actions, pressed) = step(&mut state, 1.5, vec![egui::Event::PointerMoved(cap.center()), pointer(true)]);
        assert!(actions.is_empty(), "down still must not type");
        assert_eq!(state.launcher_key_shine, Some((key, 1.5)));
        assert!(has_shine(&pressed, 204), "pressed frame paints the MT-29 shine");
        let (_, held) = step(&mut state, 1.65, vec![]);
        assert_eq!(state.launcher_key_shine, Some((key, 1.5)));
        assert!(has_shine(&held, 40), "held frame advances, not restarts, the CSS ease");
        let (actions, released) = step(&mut state, 1.85, vec![pointer(false)]);
        assert_eq!(actions, [OverlayAction::Char('`')]);
        assert!(state.launcher_key_shine.is_none());
        assert!(!has_shine(&released, 204), "long-held release does not trigger a new shine");
    }

    #[test]
    fn w120_default_launcher_trackpad_shine_obeys_new_press_and_reduced_motion() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockTop, false);
        let step = |state: &mut OskState, t| w112_tail_frame(
            &ctx, state, t, OskInput::default(), vec![], true);
        let first = Id::unique(("bp-osk-k", 0usize, 0usize));
        assert!(step(&mut state, 1.0).is_empty());
        assert!(step(&mut state, 1.4).is_empty());
        w112_pad_tap(&mut state, 0, 0.0, 0.0);
        assert_eq!(step(&mut state, 1.5), [OverlayAction::Char('`')]);
        assert_eq!(state.launcher_key_shine, Some((first, 1.5)));
        assert!(step(&mut state, 1.6).is_empty());
        assert_eq!(state.launcher_key_shine, Some((first, 1.5)));

        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_reduced_motion"), true));
        w112_pad_tap(&mut state, 0, 0.0, 0.0);
        assert_eq!(step(&mut state, 1.7), [OverlayAction::Char('`')]);
        assert!(state.launcher_key_shine.is_none());
        ctx.data_mut(|d| d.remove::<bool>(Id::unique("aurora_reduced_motion")));
        assert!(step(&mut state, 1.72).is_empty());
        assert!(state.launcher_key_shine.is_none(), "re-enabling motion cannot replay a retired press");
    }

    #[test]
    fn w112_launcher_tail_edge_taps_match_stationary_real_caps_on_both_docks() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let first = Id::unique(("bp-osk-k", 0usize, 0usize));
        let erase = Id::unique(("bp-osk-k", 0usize, 13usize));
        let dismiss = Id::unique(("bp-osk-k", 4usize, 6usize));
        let emoji = SteamExtraPage::Emoji.entry_id();
        for (position, pad, x, y, id, expected, page) in [
            (OskPositionMode::DockTop, 0, 0.0, 0.0, first, vec![OverlayAction::Char('`')], SteamExtraPage::Keyboard),
            (OskPositionMode::DockTop, 1, 1.0, 0.0, erase, vec![OverlayAction::Backspace], SteamExtraPage::Keyboard),
            (OskPositionMode::DockBottom, 0, 0.0, 1.0, emoji, vec![], SteamExtraPage::Emoji),
            (OskPositionMode::DockBottom, 1, 1.0, 1.0, dismiss, vec![OverlayAction::Hide], SteamExtraPage::Keyboard),
        ] {
            let ctx = m5_steam_context();
            let mut state = w112_tail_state(position, false);
            let frame = |state: &mut OskState, t| w112_tail_frame(&ctx, state, t, OskInput::default(), vec![], true);
            assert!(frame(&mut state, 1.0).is_empty());
            // A real pre-gate tap must be discarded and never cause a settle or replay.
            w112_pad_tap(&mut state, pad, x, y);
            assert!(frame(&mut state, 1.08).is_empty());
            assert!(!state.launcher_motion_settled && state.pad_clicks.is_empty());
            assert!(state.last_caps.is_empty());
            // With no fresh interaction the actual cap geometry should still
            // be moving beyond the viewport edge at 170 ms (not already snapped).
            assert!(frame(&mut state, 1.17).is_empty());
            assert!(!state.launcher_motion_settled);
            let moving = state.last_caps.iter().find(|(cap, _)| *cap == id).expect("moving cap").1;
            if y == 0.0 {
                assert!(moving.top() < screen.top(), "{position:?}: {moving:?}");
            } else {
                assert!(moving.bottom() > screen.bottom(), "{position:?}: {moving:?}");
            }
            w112_pad_tap(&mut state, pad, x, y);
            let actions = frame(&mut state, 1.18);
            assert_eq!(actions, expected, "same-frame real edge action: {position:?}");
            assert!(state.launcher_motion_settled);
            assert_eq!(state.steam_extra_page, page);

            // Independent no-input 300 ms baseline, through the same painter
            // and same pad projection. No synthetic cap rectangles.
            let steady_ctx = m5_steam_context();
            let mut steady = w112_tail_state(position, false);
            let frame_steady = |state: &mut OskState, t| w112_tail_frame(
                &steady_ctx, state, t, OskInput::default(), vec![], true);
            assert!(frame_steady(&mut steady, 1.0).is_empty());
            assert!(frame_steady(&mut steady, 1.31).is_empty());
            let settled = steady.last_caps.iter().find(|(cap, _)| *cap == id).expect("resting cap").1;
            assert!(screen.contains_rect(settled), "{position:?}: {settled:?}");
            w112_pad_tap(&mut steady, pad, x, y);
            assert_eq!(frame_steady(&mut steady, 1.32), actions);
            assert_eq!(steady.steam_extra_page, state.steam_extra_page);
            // The latch must not resume the old tail at the next idle frame.
            assert!(frame(&mut state, 1.20).is_empty());
            assert!(frame_steady(&mut steady, 1.34).is_empty());
            assert_eq!(state.last_caps, steady.last_caps, "post-input geometry must stay settled");
        }
    }

    #[test]
    fn w112_launcher_tail_hold_confirm_backspace_and_reduced_motion_keep_original_gate() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockTop, false);
        let step = |state: &mut OskState, t, input| w112_tail_frame(&ctx, state, t, input, vec![], true);
        assert!(step(&mut state, 1.0, OskInput::default()).is_empty());
        let mut contact = [client::TouchpadFinger::default(); 2];
        contact[0] = client::TouchpadFinger { x: 0.0, y: 0.0, down: true, click: true };
        state.update_touchpads(contact, true);
        assert!(step(&mut state, 1.18, OskInput::default()).is_empty());
        assert!(state.launcher_motion_settled && state.pad_holds[0].is_some());
        assert_eq!(step(&mut state, 1.18 + LONG_PRESS_SECS + 0.05, OskInput::default()),
            [OverlayAction::Char('~')]);
        state.update_touchpads(Default::default(), true);
        assert!(step(&mut state, 2.0, OskInput::default()).is_empty());
        assert!(state.pad_holds[0].is_none());

        // Reopen must not carry the settle latch or permit an early X/B/RT
        // action. Then A and X dispatch against the same real stationary cap grid.
        state.reset_focus();
        assert!(!state.launcher_motion_settled);
        assert!(step(&mut state, 3.0, OskInput { x: true, rt: true, ..Default::default() }).is_empty());
        assert!(step(&mut state, 3.17, OskInput::default()).is_empty());
        state.focus.current = Some(Id::unique(("bp-osk-k", 0usize, 13usize)));
        assert_eq!(step(&mut state, 3.18, OskInput { confirm: true, ..Default::default() }), [OverlayAction::Backspace]);
        assert!(state.launcher_motion_settled);
        assert_eq!(step(&mut state, 3.20, OskInput { x: true, ..Default::default() }), [OverlayAction::Backspace]);

        let reduced_ctx = m5_steam_context();
        let mut reduced = w112_tail_state(OskPositionMode::DockTop, true);
        w112_pad_tap(&mut reduced, 0, 0.0, 0.0);
        assert_eq!(w112_tail_frame(&reduced_ctx, &mut reduced, 1.0, OskInput::default(), vec![], true),
            [OverlayAction::Char('`')]);
        assert!(!reduced.launcher_motion_settled, "instant preference needs no tail latch");
    }

    #[test]
    fn w52_cold_instant_completed_pad_tap_is_single_and_cannot_cross_owner_or_clip() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockTop, true);
        // The original first cold-frame contract, not a manually injected
        // key or synthetic target. The input actor observed both pad edges.
        w112_pad_tap(&mut state, 0, 0.0, 0.0);
        assert_eq!(w112_tail_frame(&ctx, &mut state, 1.0, OskInput::default(), vec![], true),
            [OverlayAction::Char('`')]);
        assert!(state.pad_clicks.is_empty() && state.pad_holds.iter().all(Option::is_none));
        assert!(!state.launcher_motion_settled);
        assert!(w112_tail_frame(&ctx, &mut state, 1.1, OskInput::default(), vec![], true).is_empty());

        for invalid in 0..4 {
            let ctx = m5_steam_context();
            let mut state = w112_tail_state(OskPositionMode::DockTop, invalid != 0);
            if invalid == 2 {
                state.update_touchpads([client::TouchpadFinger { down: false, click: true,
                    x: 0.0, y: 0.0 }, client::TouchpadFinger::default()], true);
                state.update_touchpads(Default::default(), true);
            } else {
                w112_pad_tap(&mut state, 0, 0.0, 0.0);
            }
            if invalid == 3 {
                // A new editor discards the former owner's completed tap.
                state.sync_target(Id::unique("w52-cold-replacement-owner"), "");
            }
            assert!(w112_tail_frame(&ctx, &mut state, 2.0, OskInput::default(), vec![], invalid != 1).is_empty());
            assert!(w112_tail_frame(&ctx, &mut state, 2.31, OskInput::default(), vec![], true).is_empty());
            assert!(state.pad_clicks.is_empty() && state.pad_holds.iter().all(Option::is_none));
            w112_pad_tap(&mut state, 0, 0.0, 0.0);
            assert_eq!(w112_tail_frame(&ctx, &mut state, 2.32, OskInput::default(), vec![], true),
                [OverlayAction::Char('`')], "a fresh currently visible tap still works");
        }

        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockTop, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        w112_pad_tap(&mut state, 0, 0.0, 0.0);
        let mut pending = true;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(3.0),
            ..Default::default() }, |ui| {
            if std::mem::take(&mut pending) {
                // Exclude the real top dock rather than fabricating a cap.
                ui.set_clip_rect(Rect::from_min_max(pos2(0.0, 500.0), screen.max));
                assert!(draw_overlay(&mut state, ui, &Theme::default(), 1.0, screen,
                    3.0, "Search", OskInput::default()).is_empty());
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(w112_tail_frame(&ctx, &mut state, 3.1, OskInput::default(), vec![], true).is_empty());
        assert!(state.pad_clicks.is_empty());
    }

    #[test]
    fn w38_backspace_confirm_repeats_on_current_cap_and_releases_without_extra_delete() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        let mut text = String::from("abcdef");
        state.sync_target(Id::unique("w38-backspace-confirm"), &text);
        let frame = |state: &mut OskState, now, input, events| {
            w112_tail_frame(&ctx, state, now, input, events, true)
        };
        assert!(frame(&mut state, 1.0, OskInput::default(), vec![]).is_empty());
        assert!(frame(&mut state, 1.1, OskInput::default(), vec![]).is_empty());
        let backspace = Id::unique(("bp-osk-k", 0usize, 13usize));
        assert!(state.last_caps.iter().any(|(id, _)| *id == backspace));
        state.focus.current = Some(backspace);
        state.set_confirm_down(true);
        for (time, fresh, expected, remaining) in [
            (2.0, true, true, "abcde"),
            (2.449, false, false, "abcde"),
            (2.45, false, true, "abcd"),
            (2.649, false, false, "abcd"),
            (2.65, false, true, "abc"),
            (2.85, false, true, "ab"),
        ] {
            let actions = frame(&mut state, time, OskInput { confirm: fresh, ..Default::default() }, vec![]);
            assert_eq!(actions, if expected { vec![OverlayAction::Backspace] } else { vec![] });
            for action in actions { apply_overlay_action(&mut state, &mut text, action, None, false); }
            assert_eq!(text, remaining);
        }
        state.set_confirm_down(false);
        assert!(frame(&mut state, 3.05, OskInput::default(), vec![]).is_empty());
        assert!(state.backspace_repeat.is_none());
        // A press across a blur+refocus must not resume in a new frame.
        state.focus.current = Some(backspace);
        state.set_confirm_down(true);
        assert_eq!(frame(&mut state, 3.1, OskInput { confirm: true, ..Default::default() }, vec![]),
            [OverlayAction::Backspace]);
        assert!(frame(&mut state, 3.55, OskInput::default(),
            vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true)]).is_empty());
        assert!(state.backspace_repeat.is_none());
        assert!(frame(&mut state, 3.75, OskInput::default(), vec![]).is_empty());
    }

    #[test]
    fn w38_launcher_x_hold_needs_its_edge_and_stops_on_release_focus_or_target_change() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        state.sync_target(Id::unique("w38-launcher-x"), "abcdef");
        let frame = |state: &mut OskState, now, x, events| {
            w112_tail_frame(&ctx, state, now, OskInput { x, ..Default::default() }, events, true)
        };
        assert!(frame(&mut state, 1.0, false, vec![]).is_empty());
        assert!(frame(&mut state, 1.1, false, vec![]).is_empty());
        let backspace = [OverlayAction::Backspace];
        assert_eq!(frame(&mut state, 2.0, true, vec![]), backspace);
        assert!(frame(&mut state, 2.6, false, vec![]).is_empty(), "unpaired X stays a short action");

        state.set_launcher_osk_x_down(true);
        assert_eq!(frame(&mut state, 3.0, true, vec![]), backspace);
        assert!(frame(&mut state, 3.449, false, vec![]).is_empty());
        assert_eq!(frame(&mut state, 3.45, false, vec![]), backspace);
        assert!(frame(&mut state, 3.649, false, vec![]).is_empty());
        assert_eq!(frame(&mut state, 3.65, false, vec![]), backspace);
        assert_eq!(frame(&mut state, 4.3, false, vec![]), backspace, "no catch-up on a stalled frame");
        state.set_launcher_osk_x_down(false);
        assert!(frame(&mut state, 4.7, false, vec![]).is_empty());

        state.set_launcher_osk_x_down(true);
        assert_eq!(frame(&mut state, 5.0, true, vec![]), backspace);
        assert!(frame(&mut state, 5.45, false,
            vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true)]).is_empty());
        assert!(!state.launcher_x_down && state.backspace_repeat.is_none());

        state.set_launcher_osk_x_down(true);
        assert_eq!(frame(&mut state, 6.0, true, vec![]), backspace);
        state.sync_target(Id::unique("w38-other-target"), "private");
        assert!(frame(&mut state, 6.5, false, vec![]).is_empty());
        assert!(!state.launcher_x_down && state.backspace_repeat.is_none());
    }

    #[test]
    fn w38_launcher_x_repeat_cannot_cross_from_pinyin_into_the_committed_draft() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        state.sync_target(Id::unique("w38-x-with-pinyin"), "keep suffix");
        state.allow_pinyin(true);
        let mut composed = Vec::new();
        compose(&mut state, OverlayAction::Char('d'), &mut composed);
        compose(&mut state, OverlayAction::Char('a'), &mut composed);
        assert!(composed.is_empty() && state.composing());
        let frame = |state: &mut OskState, now, x| {
            w112_tail_frame(&ctx, state, now, OskInput { x, ..Default::default() }, vec![], true)
        };
        assert!(frame(&mut state, 1.0, false).is_empty());
        assert!(frame(&mut state, 1.1, false).is_empty());
        state.set_launcher_osk_x_down(true);
        assert!(frame(&mut state, 2.0, true).is_empty(), "the first delete did not reach the draft");
        assert!(state.composing());
        assert!(frame(&mut state, 2.45, false).is_empty(), "the repeat only deletes the last preedit letter");
        assert!(!state.composing());
        assert!(frame(&mut state, 2.65, false).is_empty(), "preedit end must retire the hold");
        assert!(state.backspace_repeat.is_none());
    }

    #[test]
    fn w38_backspace_pointer_repeats_only_in_captured_rectangle_and_never_on_release() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        state.sync_target(Id::unique("w38-backspace-pointer"), "abcdef");
        let frame = |state: &mut OskState, now, events| {
            w112_tail_frame(&ctx, state, now, OskInput::default(), events, true)
        };
        assert!(frame(&mut state, 1.0, vec![]).is_empty());
        assert!(frame(&mut state, 1.1, vec![]).is_empty());
        let id = Id::unique(("bp-osk-k", 0usize, 13usize));
        let rect = state.last_caps.iter().find(|(key, _)| *key == id).unwrap().1;
        let center = rect.center();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&mut state, 2.0, vec![egui::Event::PointerMoved(center), button(center, true)]),
            [OverlayAction::Backspace]);
        assert!(frame(&mut state, 2.449, vec![]).is_empty());
        assert_eq!(frame(&mut state, 2.45, vec![]), [OverlayAction::Backspace]);
        assert_eq!(frame(&mut state, 2.65, vec![]), [OverlayAction::Backspace]);
        let outside = pos2(rect.left() - 2.0, center.y);
        assert!(frame(&mut state, 2.85, vec![egui::Event::PointerMoved(outside)]).is_empty());
        assert!(state.backspace_repeat.is_none());
        assert!(frame(&mut state, 3.05, vec![egui::Event::PointerMoved(center)]).is_empty());
        assert!(frame(&mut state, 3.06, vec![button(center, false)]).is_empty());
        assert_eq!(frame(&mut state, 3.2, vec![button(center, true)]), [OverlayAction::Backspace]);
        assert!(frame(&mut state, 3.3, vec![button(center, false)]).is_empty());
    }

    #[test]
    fn w52_backspace_repeat_retires_when_another_stream_captures_a_key() {
        #[derive(Clone, Copy)]
        enum Capture { Pad, Pointer, Arrow }
        for capture in [Capture::Pad, Capture::Pointer, Capture::Arrow] {
            let ctx = m5_steam_context();
            let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
            let mut text = String::from("safe\u{4F60}\u{1F469}\u{200D}\u{1F4BB}e\u{301}");
            state.sync_target(Id::unique("w52-backspace-owner"), &text);
            let frame = |state: &mut OskState, now, events| {
                w112_tail_frame(&ctx, state, now, OskInput::default(), events, true)
            };
            let idle = client::TouchpadFinger::default();
            assert!(frame(&mut state, 1.0, vec![]).is_empty());
            assert!(frame(&mut state, 1.1, vec![]).is_empty());
            let right = client::TouchpadFinger { down: true, click: false, x: 0.9, y: 0.08 };
            let right_held = client::TouchpadFinger { click: true, ..right };
            state.update_touchpads([idle, right], true);
            assert!(frame(&mut state, 1.2, vec![]).is_empty());
            assert_eq!(state.last_hovered_key[1], Some(Id::unique(("bp-osk-k", 0usize, 13usize))));

            state.update_touchpads([idle, right_held], true);
            let actions = frame(&mut state, 2.0, vec![]);
            assert_eq!(actions, [OverlayAction::Backspace]);
            apply_overlay_action(&mut state, &mut text, actions[0], None, false);
            assert_eq!(text, "safe\u{4F60}\u{1F469}\u{200D}\u{1F4BB}");

            assert!(frame(&mut state, 2.449, vec![]).is_empty());
            let actions = frame(&mut state, 2.45, vec![]);
            assert_eq!(actions, [OverlayAction::Backspace]);
            apply_overlay_action(&mut state, &mut text, actions[0], None, false);
            assert_eq!(text, "safe\u{4F60}");

            let one = Id::unique(("bp-osk-k", 0usize, 1usize));
            let pos = state.last_caps.iter().find(|(id, _)| *id == one).unwrap().1.center();
            let button = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            let arrow = |pressed| egui::Event::Key {
                key: egui::Key::ArrowLeft, physical_key: None, pressed, repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let press = match capture {
                Capture::Pointer => vec![egui::Event::PointerMoved(pos), button(true)],
                Capture::Arrow => vec![arrow(true)],
                Capture::Pad => {
                    let left = client::TouchpadFinger { down: true, click: true, x: 0.16, y: 0.08 };
                    state.update_touchpads([left, right_held], true);
                    vec![]
                }
            };
            let before = state.focus.current;
            assert!(frame(&mut state, 2.66, press).is_empty(),
                "the competing press has not committed yet; the old repeat must not tick");
            assert!(state.backspace_repeat.is_none());

            let release = match capture {
                Capture::Pointer => vec![button(false)],
                Capture::Arrow => {
                    assert_ne!(state.focus.current, before, "physical arrow moves OSK focus");
                    vec![arrow(false)]
                }
                Capture::Pad => {
                    state.update_touchpads([idle, right_held], true);
                    vec![]
                }
            };
            let actions = frame(&mut state, 2.7, release);
            if matches!(capture, Capture::Arrow) {
                assert!(actions.is_empty(), "navigation is not a text edit");
            } else {
                assert!(matches!(actions.as_slice(), [OverlayAction::Char(_)]),
                    "the new short press should type exactly once");
            }
            assert!(frame(&mut state, 3.2, vec![]).is_empty(), "held Backspace must not resume");
        }
    }

    #[test]
    fn w52_pinyin_back_retires_same_batch_pad_click_and_release() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        state.sync_target(Id::unique("w52-pinyin-cancel"), "safe\u{4F60}");
        state.allow_pinyin(true);
        let mut composed = Vec::new();
        compose(&mut state, OverlayAction::Char('d'), &mut composed);
        compose(&mut state, OverlayAction::Char('a'), &mut composed);
        assert!(composed.is_empty() && state.composing());
        let frame = |state: &mut OskState, now, input| {
            w112_tail_frame(&ctx, state, now, input, vec![], true)
        };
        assert!(frame(&mut state, 1.0, OskInput::default()).is_empty());
        assert!(frame(&mut state, 1.1, OskInput::default()).is_empty());
        let left = client::TouchpadFinger { down: true, click: true, x: 0.16, y: 0.08 };
        state.update_touchpads([left, Default::default()], true);
        assert_eq!(state.pad_clicks.len(), 1);
        let mut back = OskInput::default();
        back.handle_press(super::super::input::Press::Rt, false);
        back.back = true;
        assert!(frame(&mut state, 1.2, back).is_empty());
        assert!(!state.composing());
        assert!(state.pad_clicks.is_empty());

        state.update_touchpads(Default::default(), true);
        assert!(frame(&mut state, 1.3, OskInput::default()).is_empty(), "retired click must not replay");
        w112_pad_tap(&mut state, 0, 0.16, 0.08);
        assert!(matches!(frame(&mut state, 1.4, OskInput::default()).as_slice(), [OverlayAction::Char(_)]));
        assert!(frame(&mut state, 1.5, OskInput::default()).is_empty());
    }

    #[test]
    fn w38_first_emoji_selection_from_chinese_candidates_opens_real_rail_without_edit() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        state.sync_target(Id::unique("w38-emoji-from-pinyin"), "fixed suffix");
        state.allow_pinyin(true);
        let mut composed = Vec::new();
        compose(&mut state, OverlayAction::Char('d'), &mut composed);
        compose(&mut state, OverlayAction::Char('a'), &mut composed);
        assert!(composed.is_empty() && state.composing());
        let frame = |state: &mut OskState, now, input|
            w112_tail_frame(&ctx, state, now, input, vec![], true);
        assert!(frame(&mut state, 1.0, OskInput::default()).is_empty());
        assert!(frame(&mut state, 1.1, OskInput::default()).is_empty());
        assert!((1usize..=7).any(|i| state.focus.exists(Id::unique(("bp-osk-pinyin", i)))));
        let emoji = SteamExtraPage::Emoji.entry_id();
        assert!(state.focus.exists(emoji));
        state.focus.current = Some(emoji);
        state.set_confirm_down(true);
        assert!(frame(&mut state, 1.2, OskInput { confirm: true, rt: true, ..Default::default() }).is_empty());
        assert_eq!(state.steam_extra_page, SteamExtraPage::Emoji);
        assert!(!state.composing() && !state.emoji_mode);
        state.set_confirm_down(false);
        assert!(frame(&mut state, 1.3, OskInput::default()).is_empty());
        assert!(state.focus.exists(emoji_category_id(0)));
        assert_eq!(state.focus.current, Some(emoji_category_id(0)));
        assert!(state.focus.exists(emoji_layout_key_id()), "the live rail has an explicit layout cap");
        let layout = state.current_language();
        assert_eq!(frame(&mut state, 1.35, OskInput { y: true, ..Default::default() }),
            [OverlayAction::Char(' ')], "Y is still a direct Space shortcut");
        assert_eq!(state.current_language(), layout);
        assert!(frame(&mut state, 1.4, OskInput { back: true, ..Default::default() }).is_empty());
        assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
        assert!(frame(&mut state, 1.5, OskInput::default()).is_empty());
        assert_eq!(state.focus.current, Some(emoji));
        assert_eq!(state.pinyin.preedit(), "da");
        assert!(state.composing() && state.extra_spelling.is_none());
    }

    #[test]
    fn m26a_pinyin_extra_rail_roundtrip_reversed_selection_zwj_and_fresh_word() {
        use SteamExtraPage::{Emoji, Keyboard, Symbols};
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, true);
        let mut text = "AabcdZ".to_owned();
        let owner = Id::unique("m26a-extra-synthetic");
        state.sync_target(owner, &text);
        state.allow_pinyin(true);
        state.set_emoji_learning(true);
        state.caret = 1;
        state.chat_selection = Some(ChatSelection { anchor:5, active:1, revision:Id::new(&text) });
        let mut out = Vec::new();
        for ch in "he".chars() { compose(&mut state, OverlayAction::Char(ch), &mut out); }
        assert!(out.is_empty() && state.pinyin.next_page());
        let page = state.pinyin.page();
        let candidates = state.pinyin.candidates().to_vec();
        assert!(!candidates.is_empty());
        let frame = |state:&mut OskState, t, input| w112_tail_frame(&ctx, state, t, input, vec![], true);
        let confirm = OskInput { confirm:true, ..Default::default() };
        assert!(frame(&mut state,1.0,OskInput::default()).is_empty());
        assert!(frame(&mut state,1.1,OskInput::default()).is_empty());
        state.focus.current=Some(Emoji.entry_id());
        assert!(frame(&mut state,1.2,OskInput { confirm:true,rt:true,..Default::default() }).is_empty());
        assert_eq!(state.steam_extra_page,Emoji);
        assert!(state.extra_spelling.is_some() && !state.composing());
        assert_eq!(state.chat_selection_range(&text),Some(1..5));
        assert!(frame(&mut state,1.3,OskInput::default()).is_empty());
        state.focus.current=Some(emoji_category_id(12));
        assert!(frame(&mut state,1.4,confirm).is_empty());
        assert!(frame(&mut state,1.5,OskInput::default()).is_empty());
        assert!(state.focus.exists(EMOJI_RAINBOW.id()));
        state.focus.current=Some(EMOJI_RAINBOW.id());
        let edits = frame(&mut state,1.6,OskInput {confirm:true,rt:true,..Default::default()});
        assert_eq!(edits,EMOJI_RAINBOW.0.chars().map(OverlayAction::Char).collect::<Vec<_>>());
        for action in edits { apply_overlay_action(&mut state,&mut text,action,Some(6),false); }
        assert_eq!(text,format!("A{}Z",EMOJI_RAINBOW.0));
        assert_eq!(state.caret,1+EMOJI_RAINBOW.0.chars().count());
        assert!(state.extra_spelling.is_some());
        assert_eq!(state.chat_selection_range(&text),None);
        assert!(frame(&mut state,1.7,OskInput::default()).is_empty());
        state.focus.current=Some(Symbols.tab_id());
        assert!(frame(&mut state,1.8,confirm).is_empty());
        assert!(frame(&mut state,1.9,OskInput::default()).is_empty());
        assert_eq!(state.steam_extra_page,Symbols);
        state.focus.current=Some(Symbols.key_id(0,0));
        let edits=frame(&mut state,2.0,confirm);
        assert_eq!(edits,[OverlayAction::Char('7')]);
        for action in edits { apply_overlay_action(&mut state,&mut text,action,None,false); }
        let before=text.clone();
        assert!(frame(&mut state,2.1,OskInput {back:true,rt:true,..Default::default()}).is_empty());
        assert_eq!(state.steam_extra_page,Keyboard);
        assert_eq!((state.pinyin.preedit(),state.pinyin.page()),("he",page));
        assert_eq!(state.pinyin.candidates(),candidates.as_slice());
        assert!(state.extra_spelling.is_none());
        assert!(frame(&mut state,2.2,OskInput::default()).is_empty());
        assert_eq!(state.focus.current,Some(Emoji.entry_id()));
        assert_eq!(text,before);
        let edits=frame(&mut state,2.3,OskInput {rt:true,..Default::default()});
        assert_eq!(edits,candidates[0].chars().map(OverlayAction::Char).collect::<Vec<_>>());
        assert!(!state.composing());
        assert!(frame(&mut state,2.4,OskInput::default()).is_empty());
    }

    #[test]
    fn m26d_extra_page_retires_physical_undo_without_losing_live_spelling() {
        use SteamExtraPage::{Emoji, Keyboard};
        let mut state = OskState::default();
        let mut text = String::from("fixture");
        let owner = Id::unique("m26d-extra-undo-owner");
        state.sync_target(owner, &text);
        state.allow_pinyin(true);
        let scope = CandidateUndoScope { target: owner, viewport: egui::ViewportId::ROOT,
            activity: true, layout: state.native_layout_revision };
        assert!(insert_physical_candidate(&mut state,&mut text,"字",None,Some(scope)));
        assert!(state.candidate_undo.is_some());
        let mut out=Vec::new();
        compose(&mut state,OverlayAction::Char('n'),&mut out);
        assert!(out.is_empty() && state.composing());
        state.set_steam_extra_page(Emoji);
        assert!(state.candidate_undo.is_none() && state.extra_spelling.is_some());
        let committed = text.clone();
        assert!(!restore_physical_candidate(&mut state,&mut text,Some(scope)));
        state.set_steam_extra_page(Keyboard);
        assert_eq!(state.pinyin.preedit(),"n");
        assert_eq!(text,committed);
        assert!(!restore_physical_candidate(&mut state,&mut text,Some(scope)));
    }

    #[test]
    fn m26a_parked_spelling_is_owner_local_done_returns_and_rejected_cluster_is_atomic() {
        use SteamExtraPage::{Emoji, Keyboard, Symbols};
        let mut state=OskState::default();
        let mut text="AabcdZ".to_owned();
        let owner=Id::unique("m26a-owner-local");
        state.sync_target(owner,&text);
        state.allow_pinyin(true);
        state.set_emoji_learning(true);
        state.caret=1;
        state.chat_selection=Some(ChatSelection {anchor:5,active:1,revision:Id::new(&text)});
        let mut out=Vec::new();
        for ch in "ni".chars() { compose(&mut state,OverlayAction::Char(ch),&mut out); }
        state.set_steam_extra_page(Emoji);
        emit_emoji_choice(&mut state,EMOJI_RAINBOW.id(),EMOJI_RAINBOW,1.0,&mut out);
        for action in out.drain(..) { assert!(!apply_overlay_action(&mut state,&mut text,action,Some(5),false).changed); }
        assert_eq!(text,"AabcdZ");
        assert_eq!(state.chat_selection_range(&text),Some(1..5));
        assert!(state.steam_emoji_recent.is_empty());
        state.set_steam_extra_page(Symbols);
        compose(&mut state,OverlayAction::Submit,&mut out);
        assert!(out.is_empty() && state.extra_spelling.is_none());
        assert_eq!(state.steam_extra_page,Keyboard);
        assert_eq!(state.pinyin.preedit(),"ni");
        state.set_steam_extra_page(Emoji);
        state.sync_target(Id::unique("m26a-new-owner"),"");
        assert!(state.extra_spelling.is_none() && !state.composing());
        state.set_steam_extra_page(Emoji);
        state.allow_pinyin(false); // Protected input does not keep the word or history.
        assert!(state.extra_spelling.is_none() && state.steam_emoji_recent.is_empty());
        assert!(!state.pinyin_enabled);
        state.set_steam_extra_page(Keyboard);
        assert!(!state.composing());

        state.allow_pinyin(true);
        compose(&mut state,OverlayAction::Char('n'),&mut out);
        state.set_steam_extra_page(Emoji);
        assert!(state.extra_spelling.is_some());
        state.allow_pinyin(false);
        assert!(state.extra_spelling.is_none() && !state.composing());
        state.set_steam_extra_page(Keyboard);
        assert!(!state.composing());
    }

    #[test]
    fn w112_launcher_tail_physical_navigation_and_pointer_contact_settle_only_when_armed() {
        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, false);
        let frame = |state: &mut OskState, t, events, enabled| w112_tail_frame(
            &ctx, state, t, OskInput::default(), events, enabled);
        let arrow = egui::Event::Key {
            key: egui::Key::ArrowRight, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(frame(&mut state, 1.0, vec![], true).is_empty());
        assert!(frame(&mut state, 1.17, vec![arrow.clone()], false).is_empty());
        assert!(!state.launcher_motion_settled && state.last_caps.is_empty());
        // A press under a disabled owner remains a held key until its
        // actual up. A later raw down without that up is not a fresh edge.
        let release = egui::Event::Key {
            key: egui::Key::ArrowRight, physical_key: None, pressed: false, repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(frame(&mut state, 1.175, vec![release], false).is_empty());
        assert!(!state.launcher_motion_settled && state.last_caps.is_empty());
        assert!(frame(&mut state, 1.18, vec![], true).is_empty());
        // First return chooses a real visible opener; the following neutral
        // registration witnesses it before a fresh directional edge.
        assert!(frame(&mut state, 1.185, vec![], true).is_empty());
        assert!(!state.launcher_motion_settled);
        assert!(state.focus.current.is_some_and(|id| state.focus.exists(id)));
        let before = state.focus.current;
        assert!(frame(&mut state, 1.19, vec![arrow], true).is_empty());
        assert!(state.launcher_motion_settled);
        assert_ne!(state.focus.current, before);

        let ctx = m5_steam_context();
        let mut state = w112_tail_state(OskPositionMode::DockBottom, false);
        assert!(w112_tail_frame(&ctx, &mut state, 1.0, OskInput::default(), vec![], true).is_empty());
        assert!(w112_tail_frame(&ctx, &mut state, 1.17, OskInput::default(), vec![], true).is_empty());
        let key = Id::unique(("bp-osk-k", 2usize, 5usize));
        let contact = state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1.center();
        assert!(w112_tail_frame(&ctx, &mut state, 1.18, OskInput::default(),
            vec![egui::Event::PointerMoved(contact)], true).is_empty());
        assert!(state.launcher_motion_settled);
        let target = state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1;
        assert_ne!(target.center(), contact, "real pointer contact settles moving geometry, without injecting a click");
        assert!(w112_tail_frame(&ctx, &mut state, 1.20, OskInput::default(), vec![], true).is_empty());
        assert_eq!(state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1, target);
    }

    #[test]
    fn w112_steam_osk_default_motion_quarantines_opening_arrows_then_wraps_live_rows() {
        let ctx = m5_steam_context();
        let mut state = OskState::default();
        state.nav_sounds = false;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let theme = Theme::default();
        preedit(&mut state, "he");
        let step = |state: &mut OskState, now, input| {
            let mut pending = Some(input);
            let mut actions = Vec::new();
            let mut frame = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                if let Some(input) = pending.take() {
                    actions = draw_overlay(state, ui, &theme, 0.72, screen, now, "Search", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            actions
        };
        // The first frame and in-flight frame must not accept navigation,
        // editing or submit. No synthetic geometry or instant-menu bypass.
        for now in [1.0, 1.08] {
            assert!(step(&mut state, now, OskInput {
                dir: Some(Dir::Right), x: true, rt: true, ..Default::default()
            }).is_empty());
            assert_eq!(state.pinyin.preedit(), "he");
            assert!(state.last_caps.is_empty());
        }
        assert!(step(&mut state, 1.24, OskInput::default()).is_empty());
        let row0_left = Id::unique(("bp-osk-k", 0usize, 0usize));
        let row0_right = Id::unique(("bp-osk-k", 0usize, 13usize));
        let first_word = Id::unique(("bp-osk-pinyin", 2usize));
        let next_page = Id::unique(("bp-osk-pinyin", 7usize));
        // At 240ms input is live while the 300ms launcher slide is finishing.
        // Verify the real translated key and then navigate the settled grid.
        let cap_top = |state: &OskState| state.last_caps.iter()
            .find(|(id, _)| *id == row0_left).expect("live number row").1.top();
        let moving = cap_top(&state);
        assert!(step(&mut state, 1.32, OskInput::default()).is_empty());
        assert!(moving > cap_top(&state), "bottom dock must finish sliding up");
        for id in [row0_left, row0_right, first_word, next_page] {
            assert!(state.focus.exists(id), "settled real Steam cap must be focusable: {id:?}");
            assert!(state.last_caps.iter().any(|(cap, rect)| *cap == id && rect.intersect(screen).is_positive()));
        }
        state.focus.current = Some(row0_right);
        assert!(step(&mut state, 1.34, OskInput { dir: Some(Dir::Right), ..Default::default() }).is_empty());
        assert_eq!(state.focus.current, Some(row0_left));
        assert!(step(&mut state, 1.36, OskInput { dir: Some(Dir::Right), ..Default::default() }).is_empty());
        assert_eq!(state.focus.current, Some(Id::unique(("bp-osk-k", 0usize, 1usize))));
        assert!(step(&mut state, 1.38, OskInput { dir: Some(Dir::Left), ..Default::default() }).is_empty());
        assert_eq!(state.focus.current, Some(row0_left));
        assert!(step(&mut state, 1.40, OskInput { dir: Some(Dir::Left), ..Default::default() }).is_empty());
        assert_eq!(state.focus.current, Some(row0_right));
        state.focus.current = Some(first_word);
        assert!(step(&mut state, 1.44, OskInput { dir: Some(Dir::Left), ..Default::default() }).is_empty());
        assert_eq!(state.focus.current, Some(next_page));
        assert_eq!(state.pinyin.preedit(), "he");
        assert_eq!(state.pinyin.page(), 1);
    }

    #[test]
    fn w112_steam_default_motion_emoji_entry_emits_real_scalar_and_back_preserves_owner() {
        use SteamExtraPage::{Emoji, Keyboard};
        let ctx = m5_steam_context();
        let mut state = OskState::default();
        let owner = Id::unique("w112-steam-emoji-owner");
        let mut text = String::from("甲乙");
        state.sync_target(owner, &text);
        state.caret = 1;
        let confirm = OskInput { confirm: true, ..Default::default() };
        let back = OskInput { back: true, ..Default::default() };

        // Real animated default, not reduced motion. Opening A/RT cannot act
        // on the hidden keyboard or its stale focus.
        state.focus.current = Some(Emoji.entry_id());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput {
            confirm: true, rt: true, ..Default::default()
        }, true).is_empty());
        assert_eq!(state.steam_extra_page, Keyboard);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.24, OskInput::default(), true).is_empty());
        assert!(state.focus.exists(Emoji.entry_id()));
        state.focus.current = Some(Emoji.entry_id());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.34, confirm, true).is_empty());
        assert_eq!(state.steam_extra_page, Emoji);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.44, OskInput::default(), true).is_empty());
        state.focus.current = Some(emoji_category_id(5));
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.46, confirm, true).is_empty());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.48, OskInput::default(), true).is_empty());
        let key = EMOJI_FACES[0].id();
        let rect = state.last_caps.iter().find(|(id, _)| *id == key).expect("real Steam emoji hit target").1;
        assert!(rect.height() >= paint::MIN_HIT_TARGET_PX && rect.width() >= paint::MIN_HIT_TARGET_PX);
        state.focus.current = Some(key);
        let actions = m5_run_real_overlay(&ctx, &mut state, 1.54, confirm, true);
        assert_eq!(actions, [OverlayAction::Char('😀')]);
        assert!(apply_overlay_action(&mut state, &mut text, actions[0], None, false).changed);
        assert_eq!((text.as_str(), state.caret), ("甲😀乙", 2));
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.64, back, true).is_empty());
        assert_eq!(state.steam_extra_page, Keyboard);
        assert_eq!(state.active_target, Some(owner));
        assert_eq!((text.as_str(), state.caret), ("甲😀乙", 2));
        assert_eq!(m5_run_real_overlay(&ctx, &mut state, 1.74, back, true), [OverlayAction::Hide]);
    }

    #[test]
    fn steam_extra_pages_do_not_replace_aurora_or_pinyin_and_retire_on_new_owner() {
        use SteamExtraPage::{Emoji, Keyboard};
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, ..Default::default() };
        assert!(state.steam_extra_pages(&ctx));
        assert!(!state.steam_extra_pages(&w112_aurora_default_context()));

        state.set_steam_extra_page(Emoji);
        state.sync_target(Id::unique("new-owner"), "");
        assert_eq!(state.steam_extra_page, Keyboard);
        state.allow_pinyin(true);
        let mut out = Vec::new();
        compose(&mut state, OverlayAction::Char('n'), &mut out);
        assert!(out.is_empty() && state.composing());
        assert!(!state.steam_extra_pages(&ctx));
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true).is_empty());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.1, OskInput::default(), true).is_empty());
        assert!((1usize..=7).any(|i| state.focus.exists(Id::unique(("bp-osk-pinyin", i)))),
            "pinyin candidate row must be the focusable surface after pinyin wins");
        assert!(!state.focus.exists(Emoji.tab_id()));
        assert!(!state.focus.exists(Emoji.done_id()));
        assert!(!state.focus.exists(SteamExtraPage::Symbols.entry_id()));
    }

    #[test]
    fn w11_osk_composed_clusters_and_multiline_share_scalar_owner_contract() {
        use OverlayAction::{Backspace, CaretLeft, CaretRight, ForwardDelete};
        for cluster in ["e\u{301}", "\u{2764}\u{fe0f}", "\u{1f44b}\u{1f3fd}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "\u{1f1fa}\u{1f1f8}", "\r\n", "1\u{fe0f}\u{20e3}"] {
            let mut state = OskState::default();
            let mut text = format!("a{cluster}b");
            state.caret = 1;
            apply_overlay_action(&mut state, &mut text, CaretRight, None, false);
            assert_eq!(state.caret, 1 + cluster.chars().count(), "{cluster:?}");
            apply_overlay_action(&mut state, &mut text, CaretLeft, None, false);
            assert_eq!(state.caret, 1);
            apply_overlay_action(&mut state, &mut text, ForwardDelete, None, false);
            assert_eq!(text, "ab");
            text = format!("a{cluster}b");
            state.caret = 1 + cluster.chars().count();
            apply_overlay_action(&mut state, &mut text, Backspace, None, false);
            assert_eq!((text.as_str(), state.caret), ("ab", 1));
        }
        let mut state = OskState::default();
        let mut text = "old".to_owned();
        state.selected_all = true;
        assert!(!insert_text_at_caret(&mut state, &mut text, "e\u{301}", Some(1), false));
        assert_eq!(text, "old");
        assert!(state.selected_all);
        assert!(insert_text_at_caret(&mut state, &mut text, "e\u{301}", Some(2), false));
        state.caret = 1;
        assert!(insert_text_at_caret_with_linebreaks(&mut state, &mut text, "\n", Some(3), false, true));
        assert_eq!(text, "e\u{301}\n");
        assert!(!insert_text_at_caret(&mut state, &mut text, "\n", None, false));
    }

    #[test]
    fn w25_head_shake_zwj_editing_uses_one_whole_scalar_cluster() {
        use OverlayAction::{Backspace, CaretLeft, CaretRight, ForwardDelete};
        let cases = [
            "\u{1f642}\u{200d}\u{2194}\u{fe0f}",
            "\u{1f642}\u{200d}\u{2195}\u{fe0f}",
            // Existing independent examples also exercise an Extend* prefix,
            // regional pairing, and CRLF after tightening the ZWJ context.
            "\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}",
            "\u{1f44b}\u{1f3fd}", "\u{1f1fa}\u{1f1f8}", "\r\n",
        ];
        for cluster in cases {
            let whole = format!("甲{cluster}乙");
            let end = 1 + cluster.chars().count();
            assert_eq!(osk_cluster_spans(&whole), [(0, 1), (1, end), (end, end + 1)]);
            let mut state = OskState::default();
            // Every scalar index inside an existing cluster, not merely its
            // usual end, resolves to the same whole left/right/delete span.
            for caret in 1..end {
                let mut text = whole.clone();
                state.caret = caret;
                apply_overlay_action(&mut state, &mut text, CaretRight, None, false);
                assert_eq!((text.as_str(), state.caret), (whole.as_str(), end));
                apply_overlay_action(&mut state, &mut text, CaretLeft, None, false);
                assert_eq!(state.caret, 1);
                state.caret = caret;
                assert!(apply_overlay_action(&mut state, &mut text, ForwardDelete, None, false).changed);
                assert_eq!((text.as_str(), state.caret), ("甲乙", 1));
                assert!(!text.contains('\u{200d}'));
            }
            for caret in 2..=end {
                let mut text = whole.clone();
                state.caret = caret;
                apply_overlay_action(&mut state, &mut text, CaretLeft, None, false);
                assert_eq!(state.caret, 1);
                state.caret = caret;
                assert!(apply_overlay_action(&mut state, &mut text, Backspace, None, false).changed);
                assert_eq!((text.as_str(), state.caret), ("甲乙", 1));
                assert!(!text.contains('\u{200d}'));
            }
        }
    }

    #[test]
    fn w25_head_shake_paste_limit_atomic_and_nonpictographic_zwj_boundary() {
        use OverlayAction::{Backspace, CaretLeft, CaretRight, ForwardDelete};
        for cluster in ["\u{1f642}\u{200d}\u{2194}\u{fe0f}", "\u{1f642}\u{200d}\u{2195}\u{fe0f}"] {
            let mut state = OskState::default();
            let mut text = "旧".into();
            state.selected_all = true;
            state.caret = 1;
            assert!(!insert_text_at_caret(&mut state, &mut text, cluster, Some(3), false));
            assert_eq!((text.as_str(), state.caret, state.selected_all), ("旧", 1, true));
            assert!(insert_text_at_caret(&mut state, &mut text, cluster, Some(4), false));
            assert_eq!((text.as_str(), state.caret, state.selected_all), (cluster, 4, false));
            assert!(apply_overlay_action(&mut state, &mut text, Backspace, None, false).changed);
            assert_eq!((text.as_str(), state.caret), ("", 0));
        }
        let mut state = OskState::default();
        let mut text = "甲\u{2194}\u{2195}\u{fe0f}乙".to_owned();
        assert_eq!(osk_cluster_spans(&text), [(0, 1), (1, 2), (2, 4), (4, 5)]);
        state.caret = 1;
        apply_overlay_action(&mut state, &mut text, CaretRight, None, false);
        assert_eq!(state.caret, 2); // independent horizontal arrow
        apply_overlay_action(&mut state, &mut text, CaretRight, None, false);
        assert_eq!(state.caret, 4); // independent vertical arrow plus VS16
        apply_overlay_action(&mut state, &mut text, CaretLeft, None, false);
        assert_eq!(state.caret, 2);
        assert!(apply_overlay_action(&mut state, &mut text, ForwardDelete, None, false).changed);
        assert_eq!(text, "甲\u{2194}乙");
        assert!(apply_overlay_action(&mut state, &mut text, Backspace, None, false).changed);
        assert_eq!(text, "甲乙");

        // UAX GB11 requires a pictographic prefix before ZWJ: the ordinary
        // A and its trailing joiner are not the laptop or arrow cluster.
        for suffix in ["\u{1f4bb}", "\u{2194}\u{fe0f}", "\u{2195}\u{fe0f}"] {
            text = format!("A\u{200d}{suffix}");
            assert_eq!(osk_cluster_spans(&text), [(0, 2), (2, text.chars().count())]);
            state.caret = text.chars().count();
            assert!(apply_overlay_action(&mut state, &mut text, Backspace, None, false).changed);
            assert_eq!((text.as_str(), state.caret), ("A\u{200d}", 2));
            assert!(apply_overlay_action(&mut state, &mut text, Backspace, None, false).changed);
            assert!(text.is_empty());
            assert_eq!(state.caret, 0);
        }
        text = "甲A乙".into();
        state.caret = 0;
        for expected in 1..=3 {
            apply_overlay_action(&mut state, &mut text, CaretRight, None, false);
            assert_eq!(state.caret, expected);
        }
        assert_eq!(text, "甲A乙");
    }

    #[test]
    fn w11_osk_direct_symbol_entry_tracks_real_shoulder_category_and_never_submits() {
        use super::super::input::Press;
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() };
        state.set_steam_extra_page(SteamExtraPage::Symbols);
        assert_eq!(state.steam_emoji_category, EMOJI_SYMBOL_CATEGORY);
        let run = |state: &mut OskState, now, presses: &[Press]| {
            let mut input = OskInput::default();
            for &press in presses { input.handle_press(press, false); }
            m5_run_real_overlay(&ctx, state, now, input, true)
        };
        assert!(run(&mut state, 1.0, &[]).is_empty());
        assert!(run(&mut state, 1.1, &[Press::Rb, Press::Rt]).is_empty());
        assert_eq!((state.steam_extra_page, state.steam_emoji_category),
            (SteamExtraPage::Emoji, 12));
        assert!(run(&mut state, 1.2, &[]).is_empty());
        assert!(state.focus.exists(EMOJI_CN.id()));
        assert!(run(&mut state, 1.3, &[Press::Lb, Press::Rt]).is_empty());
        assert_eq!((state.steam_extra_page, state.steam_emoji_category),
            (SteamExtraPage::Symbols, EMOJI_SYMBOL_CATEGORY));
        assert!(run(&mut state, 1.4, &[]).is_empty());
        assert!(run(&mut state, 1.5, &[Press::Lb, Press::Rb, Press::Rt]).is_empty());
        assert_eq!(state.steam_emoji_category, EMOJI_SYMBOL_CATEGORY);
    }

    #[test]
    fn w11_osk_real_scaled_caps_and_controller_submit_respect_parent_clip() {
        use super::super::input::Press;
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = m5_steam_context();
            let mut state = OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() };
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let frame = |state: &mut OskState, now, clip: Rect, presses: &[Press]| {
                let mut pending = Some(presses);
                let mut result = Vec::new();
                let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                    ui.set_clip_rect(clip);
                    if let Some(presses) = pending.take() {
                        let mut input = OskInput::default();
                        for &press in presses { input.handle_press(press, false); }
                        result = draw_overlay(state, ui, &Theme::default(), scale, screen, now, "Done", input);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut rendered);
                result
            };
            assert!(frame(&mut state, 1.0, screen, &[]).is_empty());
            let done = state.last_caps.iter().find(|(id, _)| *id == submit_key_id()).unwrap().1;
            let clip = Rect::from_min_max(screen.min, pos2(done.center().x, screen.bottom()));
            state.focus.current = Some(submit_key_id());
            assert!(frame(&mut state, 1.1, clip, &[Press::Rt, Press::A]).is_empty());
            assert!(!state.last_caps.iter().any(|(id, _)| *id == submit_key_id()));
            assert!(state.last_caps.iter().all(|(_, r)| complete_cap(*r, clip)));
            assert!(frame(&mut state, 1.2, screen, &[]).is_empty());
            assert_eq!(frame(&mut state, 1.3, screen, &[Press::Rt]), [OverlayAction::Submit]);
        }
    }

    #[test]
    fn w09_osk_popup_owns_rt_and_swallows_old_release_without_submit() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() };
        state.sync_target(Id::unique("w09-accents-owner"), "draft");
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut run = |state: &mut OskState, time, events, input| {
            let mut events = Some(events);
            let mut actions = Vec::new();
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), events: events.take().unwrap(), ..Default::default() }, |ui| {
                actions = draw_overlay(state, ui, &Theme::default(), 1.0, screen, time, "Done", input);
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            actions
        };
        let idle = OskInput::default;
        assert!(run(&mut state, 1.0, vec![], idle()).is_empty());
        let key = Id::unique(("bp-osk-k", 2usize, 1usize));
        let key_rect = state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1;
        state.focus.current = Some(key);
        state.set_confirm_down(true);
        assert!(run(&mut state, 1.1, vec![], OskInput { confirm: true, ..idle() }).is_empty());
        assert!(run(&mut state, 1.7, vec![], OskInput { rt: true, ..idle() }).is_empty());
        assert!(state.extended_popup.is_some());
        state.set_confirm_down(false);
        assert!(run(&mut state, 1.8, vec![], OskInput { rt: true, x: true, lt: true, l3: true, ..idle() }).is_empty());
        assert!(!state.shift && !state.caps);
        assert!(state.extended_popup.is_some());
        let pos = key_rect.center();
        let edge = |pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        assert!(run(&mut state, 1.9, edge(true), idle()).is_empty());
        assert!(run(&mut state, 2.0, vec![], OskInput { back: true, ..idle() }).is_empty());
        assert!(state.extended_popup.is_none());
        assert!(run(&mut state, 2.1, edge(false), OskInput { rt: true, ..idle() }).is_empty());
        assert_eq!(run(&mut state, 2.2, vec![], OskInput { rt: true, ..idle() }), [OverlayAction::Submit]);
    }


    fn w18_osk_accent_frame(
        ctx: &egui::Context,
        state: &mut OskState,
        scale: f32,
        now: f64,
        presses: &[super::super::input::Press],
        events: Vec<egui::Event>,
    ) -> Vec<OverlayAction> {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut input = OskInput::default();
        for &press in presses {
            input.handle_press(press, false);
        }
        let mut pending = Some(input);
        let mut actions = Vec::new();
        let mut rendered = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen),
            time: Some(now),
            events,
            ..Default::default()
        }, |ui| {
            if let Some(input) = pending.take() {
                actions = draw_overlay(state, ui, &Theme::default(), scale, screen, now, "Done", input);
            }
        });
        crate::test_textures::finish_frame(ctx, &mut rendered);
        actions
    }

    fn w18_osk_open_accent(
        ctx: &egui::Context,
        dock: OskPositionMode,
        scale: f32,
        base: char,
        game_draft: bool,
    ) -> OskState {
        use super::super::input::Press;
        let mut state = if game_draft { OskState::game_draft() } else { OskState::local_draft() };
        state.apply_preferences(OskPreferences {
            position: dock,
            scale_pct: (scale * 100.0) as u8,
            enabled_languages: vec![OskInputLanguage::EnUsQwerty],
            ..Default::default()
        });
        state.allow_pinyin(false);
        state.instant_menus = true;
        state.nav_sounds = false;
        state.sync_target(Id::unique("w18-accent-first-field"), "sample");
        let key = match base {
            'a' => Id::unique(("bp-osk-k", 2usize, 1usize)),
            'e' => Id::unique(("bp-osk-k", 1usize, 3usize)),
            _ => panic!("test only opens real a/e caps"),
        };
        assert!(w18_osk_accent_frame(ctx, &mut state, scale, 1.0, &[], vec![]).is_empty());
        let anchor = state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1;
        assert_eq!(anchor.center().y < 540.0, dock == OskPositionMode::DockTop);
        state.focus.current = Some(key);
        state.set_confirm_down(true);
        assert!(w18_osk_accent_frame(ctx, &mut state, scale, 1.1, &[Press::A], vec![]).is_empty());
        assert!(state.extended_popup().is_none(), "a tap is not a long press");
        assert!(w18_osk_accent_frame(
            ctx, &mut state, scale, 1.1 + EXTENDED_KEY_LONG_PRESS_SECS + 0.01, &[], vec![],
        ).is_empty());
        assert_eq!(state.extended_popup().unwrap().base_char, base);
        state.set_confirm_down(false);
        assert!(w18_osk_accent_frame(ctx, &mut state, scale, 1.7, &[], vec![]).is_empty());
        state
    }

    fn w18_osk_pill_point(ctx: &egui::Context, state: &OskState, scale: f32, index: usize) -> Pos2 {
        // Use the production painter's full pill geometry at the real cap;
        // a guessed point might be a key or the gutter and never arm a release.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let popup = state.extended_popup().unwrap();
        let anchor = state.last_caps.iter().find(|(id, _)| *id == popup.anchor_id).unwrap().1;
        let effective_scale = effective_steam_osk_scale(ctx, screen, scale, state);
        let (_, pills) = steam_osk::paint_extended_row(
            &ctx.debug_painter(), screen, anchor, popup.variants, popup.selected, effective_scale,
            false, &OskSkinColors::for_preset(active_osk_theme(ctx, state)),
        );
        assert!(complete_cap(pills[index], screen));
        pills[index].center()
    }

    pub(super) fn w18_osk_pointer_edge(pos: Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    #[test]
    fn w18_osk_accent_navigation_owns_mixed_controller_batch() {
        use super::super::input::Press;
        use OskPositionMode::{DockBottom, DockTop};

        for (scale, dock) in [(1.0, DockTop), (1.0, DockBottom), (1.5, DockTop), (1.5, DockBottom)] {
            for base in ['a', 'e'] {
                for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
                    for reverse in [false, true] {
                        let ctx = m5_steam_context();
                        let mut state = w18_osk_open_accent(&ctx, dock, scale, base, false);
                        let mut draft = "sample".to_owned();
                        state.caret = 3;
                        state.selected_all = true;
                        let batch = if reverse {
                            [Press::A, Press::Move(dir), Press::Rt]
                        } else {
                            [Press::Move(dir), Press::A, Press::Rt]
                        };
                        let actions = w18_osk_accent_frame(&ctx, &mut state, scale, 1.8, &batch, vec![]);
                        assert!(actions.is_empty(), "{base} {dock:?} {scale} {dir:?} reverse={reverse}");
                        assert_eq!((draft.as_str(), state.caret, state.selected_all), ("sample", 3, true));
                        let popup = state.extended_popup().expect("nav previews without closing");
                        let index = match dir {
                            Dir::Left => popup.variants.len() - 1,
                            Dir::Right => 1,
                            Dir::Up | Dir::Down => 0,
                        };
                        assert_eq!(popup.selected, index);
                        let chosen = popup.variants[index];
                        let actions = w18_osk_accent_frame(&ctx, &mut state, scale, 1.9, &[Press::A], vec![]);
                        assert_eq!(actions, [OverlayAction::Char(chosen)]);
                        let _ = apply_overlay_action(&mut state, &mut draft, actions[0], None, false);
                        assert_eq!(draft, chosen.to_string());
                        assert!(!state.selected_all && state.extended_popup().is_none());
                        assert!(w18_osk_accent_frame(&ctx, &mut state, scale, 2.0, &[], vec![]).is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn w18_osk_accent_retires_armed_touch_then_allows_a_fresh_pill() {
        use super::super::input::Press;
        use OskPositionMode::{DockBottom, DockTop};

        for (scale, dock) in [(1.0, DockTop), (1.0, DockBottom), (1.5, DockTop), (1.5, DockBottom)] {
            for base in ['a', 'e'] {
                for release_same_batch in [true, false] {
                    let ctx = m5_steam_context();
                    let mut state = w18_osk_open_accent(&ctx, dock, scale, base, false);
                    let mut draft = "sample".to_owned();
                    state.caret = 3;
                    state.selected_all = true;
                    let pos = w18_osk_pill_point(&ctx, &state, scale, 1);
                    assert!(w18_osk_accent_frame(
                        &ctx, &mut state, scale, 1.8, &[], w18_osk_pointer_edge(pos, true),
                    ).is_empty());
                    assert_eq!(state.extended_popup().unwrap().pointer_capture.as_ref().map(|capture| capture.origin), Some(pos));

                    let mixed = [Press::Move(Dir::Right), Press::A, Press::Rt];
                    let ev = if release_same_batch { w18_osk_pointer_edge(pos, false) } else { vec![] };
                    assert!(w18_osk_accent_frame(&ctx, &mut state, scale, 1.9, &mixed, ev).is_empty());
                    assert!(state.extended_popup().unwrap().pointer_capture.is_none());
                    if !release_same_batch {
                        assert!(w18_osk_accent_frame(
                            &ctx, &mut state, scale, 2.0, &[], w18_osk_pointer_edge(pos, false),
                        ).is_empty(), "a retired touch stays retired after navigation");
                    }
                    assert_eq!((draft.as_str(), state.caret, state.selected_all), ("sample", 3, true));
                    let chosen = state.extended_popup().unwrap().variants[1];
                    assert!(w18_osk_accent_frame(
                        &ctx, &mut state, scale, 2.1, &[], w18_osk_pointer_edge(pos, true),
                    ).is_empty());
                    let actions = w18_osk_accent_frame(
                        &ctx, &mut state, scale, 2.2, &[], w18_osk_pointer_edge(pos, false),
                    );
                    assert_eq!(actions, [OverlayAction::Char(chosen)]);
                    let _ = apply_overlay_action(&mut state, &mut draft, actions[0], None, false);
                    assert_eq!(draft, chosen.to_string());
                    assert!(state.extended_popup().is_none());
                    assert!(w18_osk_accent_frame(&ctx, &mut state, scale, 2.3, &[], vec![]).is_empty());
                }
            }
        }
    }

    #[test]
    fn w51_osk_real_accent_release_after_scale_reflow_needs_fresh_touch() {
        let ctx = m5_steam_context();
        let mut state = w18_osk_open_accent(&ctx, OskPositionMode::DockBottom, 1.5, 'e', false);
        let old = w18_osk_pill_point(&ctx, &state, 1.5, 1);
        let mut draft = "sample".to_owned();
        state.caret = 3;
        state.selected_all = true;
        assert!(w18_osk_accent_frame(&ctx, &mut state, 1.5, 1.8, &[],
            w18_osk_pointer_edge(old, true)).is_empty());
        assert!(state.extended_popup().unwrap().pointer_capture.is_some());
        // The host scale can reflow without changing persisted OSK preferences.
        assert!(w18_osk_accent_frame(&ctx, &mut state, 1.0, 1.9, &[],
            w18_osk_pointer_edge(old, false)).is_empty());
        assert_eq!((draft.as_str(), state.caret, state.selected_all), ("sample", 3, true));
        assert!(state.extended_popup().unwrap().pointer_capture.is_none());
        let pos = w18_osk_pill_point(&ctx, &state, 1.0, 1);
        let chosen = state.extended_popup().unwrap().variants[1];
        assert!(w18_osk_accent_frame(&ctx, &mut state, 1.0, 2.0, &[],
            w18_osk_pointer_edge(pos, true)).is_empty());
        let actions = w18_osk_accent_frame(&ctx, &mut state, 1.0, 2.1, &[],
            w18_osk_pointer_edge(pos, false));
        assert_eq!(actions, [OverlayAction::Char(chosen)]);
        assert!(apply_overlay_action(&mut state, &mut draft, actions[0], None, false).changed);
        assert_eq!(draft, chosen.to_string());
        assert!(state.extended_popup().is_none());
    }

    #[test]
    fn w51_osk_accent_reflow_retires_original_pill_or_outside_press() {
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 140.0));
        let strip = Rect::from_min_size(pos2(20.0, 30.0), vec2(100.0, 36.0));
        let pills = [
            Rect::from_min_size(strip.min, vec2(50.0, 36.0)),
            Rect::from_min_size(pos2(70.0, 30.0), vec2(50.0, 36.0)),
        ];
        let p = pos2(80.0, 48.0);
        let capture = ExtendedPointerCapture::begin(p, strip, clip, &pills).unwrap();
        assert_eq!(capture.clone().finish(p, strip, clip, &pills), Some(ExtendedPointerRelease::Variant(1)));
        // With a wider 150%-style row, the same point is now inside pill 0;
        // the old origin+release-only hit calculation would choose that pill.
        let reflow = Rect::from_min_size(strip.min, vec2(150.0, 54.0));
        let wider = [
            Rect::from_min_size(reflow.min, vec2(75.0, 54.0)),
            Rect::from_min_size(pos2(95.0, 30.0), vec2(75.0, 54.0)),
        ];
        assert!(wider[0].contains(p));
        assert_eq!(capture.clone().finish(p, reflow, clip, &wider), None);
        let smaller_clip = Rect::from_min_size(Pos2::ZERO, vec2(250.0, 140.0));
        assert_eq!(capture.finish(p, strip, smaller_clip, &pills), None);
        let fresh = ExtendedPointerCapture::begin(p, reflow, clip, &wider).unwrap();
        assert_eq!(fresh.finish(p, reflow, clip, &wider), Some(ExtendedPointerRelease::Variant(0)));
        let outside = pos2(200.0, 48.0);
        let capture = ExtendedPointerCapture::begin(outside, strip, clip, &pills).unwrap();
        assert_eq!(capture.clone().finish(outside, strip, clip, &pills), Some(ExtendedPointerRelease::Dismiss));
        assert_eq!(capture.finish(outside, reflow, clip, &wider), None);
    }

    #[test]
    fn w18_osk_accent_cancel_blur_or_owner_change_revokes_old_contact() {
        use super::super::input::Press;
        use OskPositionMode::{DockBottom, DockTop};

        for (scale, dock) in [(1.0, DockTop), (1.5, DockBottom)] {
            for revoke in 0..4 {
                let ctx = m5_steam_context();
                let mut state = w18_osk_open_accent(&ctx, dock, scale, 'e', revoke == 1);
                let pos = w18_osk_pill_point(&ctx, &state, scale, 0);
                assert!(w18_osk_accent_frame(
                    &ctx, &mut state, scale, 1.8, &[], w18_osk_pointer_edge(pos, true),
                ).is_empty());
                assert_eq!(state.extended_popup().unwrap().pointer_capture.as_ref().map(|capture| capture.origin), Some(pos));
                let mixed = [Press::Move(Dir::Left), Press::A, Press::Rt];
                match revoke {
                    0 => assert!(w18_osk_accent_frame(
                        &ctx, &mut state, scale, 1.9, &[Press::B, mixed[0], mixed[1], mixed[2]], vec![],
                    ).is_empty()),
                    1 => assert_eq!(w18_osk_accent_frame(
                        &ctx, &mut state, scale, 1.9, &mixed,
                        vec![egui::Event::Key {
                            key: egui::Key::Escape,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        }],
                    ), [OverlayAction::Hide]),
                    2 => assert!(w18_osk_accent_frame(
                        &ctx, &mut state, scale, 1.9, &mixed,
                        vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true)],
                    ).is_empty()),
                    _ => state.sync_target(Id::unique("w18-accent-other-field"), "other"),
                }
                assert!(state.extended_popup().is_none());
                assert!(w18_osk_accent_frame(
                    &ctx, &mut state, scale, 2.0, &[Press::Rt], w18_osk_pointer_edge(pos, false),
                ).is_empty(), "an old contact or RT must not escape into the current owner");
                assert!(w18_osk_accent_frame(&ctx, &mut state, scale, 2.1, &[], vec![]).is_empty());
            }
        }
    }

    #[test]
    fn w09_osk_modifier_changes_retire_held_character_before_release() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() };
        let run = |state: &mut OskState, at, input| m5_run_real_overlay(&ctx, state, at, input, true);
        assert!(run(&mut state, 1.0, OskInput::default()).is_empty());
        let key = Id::unique(("bp-osk-k", 2usize, 1usize));
        for (i, lt) in [true, false].into_iter().enumerate() {
            let t = 1.1 + i as f64 * 0.8;
            state.focus.current = Some(key);
            state.set_confirm_down(true);
            assert!(run(&mut state, t, OskInput { confirm: true, ..OskInput::default() }).is_empty());
            assert!(state.confirm_hold.is_some());
            assert!(run(&mut state, t+0.1, OskInput { lt, l3: !lt, rt: true, ..OskInput::default() }).is_empty());
            assert!(state.confirm_hold.is_none());
            state.set_confirm_down(false);
            assert!(run(&mut state, t+0.6, OskInput::default()).is_empty());
            assert!(state.extended_popup.is_none());
        }
        assert!(state.shift && state.caps);
    }

    #[test]
    fn w09_emoji_production_category_pages_recents_and_owner() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() };
        let owner = Id::unique("w09-emoji-owner");
        state.set_emoji_learning(true);
        let mut text = "甲乙".to_owned();
        state.sync_target(owner, &text);
        state.caret = 1;
        let render = |state: &mut OskState, at, input| m5_run_real_overlay(&ctx, state, at, input, true);
        let idle = OskInput::default;
        let a = || OskInput { confirm: true, ..idle() };
        state.set_steam_extra_page(SteamExtraPage::Emoji);
        assert!(render(&mut state, 1.0, idle()).is_empty());
        assert!(!state.focus.exists(EMOJI_FACES[0].id()));
        assert!(!state.focus.exists(emoji_page_id(true)));
        assert!(render(&mut state, 1.1, OskInput { lb: true, rt: true, ..idle() }).is_empty());
        assert_eq!(state.steam_emoji_category, 12);
        assert!(render(&mut state, 1.2, idle()).is_empty());
        assert!(state.focus.exists(EMOJI_CN.id()));
        assert!(render(&mut state, 1.3, OskInput { rb: true, ..idle() }).is_empty());
        assert_eq!(state.steam_emoji_category, 0);
        assert!(render(&mut state, 1.4, idle()).is_empty());
        state.focus.current = Some(emoji_category_id(5));
        assert!(render(&mut state, 1.5, a()).is_empty());
        assert!(render(&mut state, 1.6, idle()).is_empty());
        assert!(state.focus.exists(EMOJI_FACES[0].id()));
        assert!(!state.focus.exists(EMOJI_DEV.id()));
        state.focus.current = Some(emoji_page_id(true));
        assert!(render(&mut state, 1.7, a()).is_empty());
        assert!(render(&mut state, 1.8, idle()).is_empty());
        assert!(!state.focus.exists(EMOJI_FACES[0].id()));
        assert!(state.focus.exists(EMOJI_DEV.id()));
        assert!(!state.focus.exists(emoji_page_id(true)));
        assert!(state.focus.exists(emoji_page_id(false)));
        state.focus.current = Some(EMOJI_DEV.id());
        let seq = render(&mut state, 1.9, OskInput { confirm: true, rt: true, ..idle() });
        assert_eq!(seq, EMOJI_DEV.0.chars().map(OverlayAction::Char).collect::<Vec<_>>());
        assert!(state.steam_emoji_recent.is_empty(), "render is not an insert receipt");
        for action in seq {
            apply_overlay_action(&mut state, &mut text, action, Some(5), false);
        }
        assert_eq!(text, "甲👩‍💻乙");
        assert_eq!(state.steam_emoji_recent, vec![EMOJI_DEV]);
        assert_eq!((state.active_target, state.caret), (Some(owner), 4));

        assert!(render(&mut state, 2.0, OskInput { back: true, rt: true, ..idle() }).is_empty());
        assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
        assert_eq!(state.focus.current, Some(SteamExtraPage::Emoji.entry_id()));
        assert_eq!(text, "甲👩‍💻乙");
        assert!(render(&mut state, 2.1, a()).is_empty());
        assert!(render(&mut state, 2.2, idle()).is_empty());
        assert_eq!(state.steam_emoji_category, 0);
        assert!(state.focus.exists(EMOJI_DEV.id()));
    }

    #[test]
    fn w09_emoji_touch_tabs_and_pages_do_not_replay_old_cell_or_rt() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() };
        state.set_steam_extra_page(SteamExtraPage::Emoji);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let run = |state: &mut OskState, at, events, input| {
            let mut outer = Some(input);
            let mut result = Vec::new();
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(at), events, ..Default::default() }, |ui| {
                if let Some(input) = outer.take() {
                    result = draw_overlay(state, ui, &Theme::default(), 1.0, screen, at, "Done", input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            result
        };
        let edge = |pos, pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        let idle = OskInput::default;
        // Area's first frame establishes its size and interaction layer.
        // A response from that sizing pass is not proof of a live hit target.
        // Drive another genuine neutral frame, as in the existing real-touch
        // regression; no synthetic focus, pointer hover or gate override.
        assert!(run(&mut state, 0.9, vec![], idle()).is_empty());
        assert!(run(&mut state, 1.0, vec![], idle()).is_empty());
        assert_eq!(state.steam_emoji_category, 0);
        let faces = ctx.read_response(emoji_category_id(5)).expect("current visible tab").interact_rect.center();
        assert!(run(&mut state, 1.1, edge(faces, true), idle()).is_empty());
        assert_eq!(state.emoji_pointer_nav.map(|(id, _)| id), Some(emoji_category_id(5)),
            "a fresh primary press owns the current actual tab without selecting it");
        assert_eq!(state.steam_emoji_category, 0);
        assert!(run(&mut state, 1.2, edge(faces, false), idle()).is_empty());
        assert_eq!(state.steam_emoji_category, 5);
        assert!(state.emoji_pointer_nav.is_none(), "release consumes the exact navigation owner");
        assert!(run(&mut state, 1.3, vec![], idle()).is_empty());
        let next = ctx.read_response(emoji_page_id(true)).expect("current visible page arrow").interact_rect.center();
        assert!(run(&mut state, 1.4, edge(next, true), idle()).is_empty());
        assert_eq!(state.emoji_pointer_nav.map(|(id, _)| id), Some(emoji_page_id(true)));
        assert_eq!(state.steam_emoji_page, 0);
        assert!(run(&mut state, 1.5, edge(next, false), idle()).is_empty());
        assert_eq!(state.steam_emoji_page, 1);
        assert!(state.emoji_pointer_nav.is_none());
        assert!(run(&mut state, 1.6, vec![], idle()).is_empty());
        let old = ctx.read_response(EMOJI_DEV.id()).unwrap().rect.center();
        assert!(run(&mut state, 1.7, edge(old, true), idle()).is_empty());
        assert!(run(&mut state, 1.8, vec![], OskInput { rb: true, ..idle() }).is_empty());
        assert_eq!((state.steam_emoji_category, state.steam_emoji_page), (6, 0));
        assert!(run(&mut state, 1.9, edge(old, false), OskInput { rt: true, ..idle() }).is_empty());
        assert!(state.steam_emoji_recent.is_empty());
    }

    #[test]
    fn w52_emoji_nav_relayout_and_drag_retire_release_before_rt() {
        let ctx=m5_steam_context();
        let mut state=OskState {instant_menus:true,nav_sounds:false,..OskState::local_draft()};
        state.set_steam_extra_page(SteamExtraPage::Emoji);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,720.0));
        let narrow=Rect::from_min_size(pos2(18.0,14.0),vec2(940.0,540.0));
        let run=|state:&mut OskState, at:f64, view:Rect, scale:f32, events:Vec<egui::Event>, input:OskInput| {
            let mut outer=Some(input);
            let mut result=Vec::new();
            let mut rendered=ctx.run_ui(egui::RawInput{screen_rect:Some(view),time:Some(at),events,..Default::default()},|ui|{
                if let Some(input)=outer.take() {
                    result=draw_overlay(state,ui,&Theme::default(),scale,view,at,"Done",input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            result
        };
        let edge=|pos,pressed| vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
            pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE,
        }];
        let idle=OskInput::default;
        let rt=|| OskInput{rt:true,..idle()};
        assert!(run(&mut state,1.0,screen,1.0,vec![],idle()).is_empty());
        assert!(run(&mut state,1.1,screen,1.0,vec![],idle()).is_empty());
        let original=ctx.read_response(emoji_category_id(5)).unwrap().interact_rect;
        let pos=original.center();
        assert!(run(&mut state,1.2,screen,1.0,edge(pos,true),idle()).is_empty());
        assert!(state.emoji_pointer_nav.is_some());
        assert!(run(&mut state,1.3,narrow,1.5,vec![],idle()).is_empty());
        assert!(state.emoji_pointer_nav.is_none());
        assert!(run(&mut state,1.4,narrow,1.5,edge(pos,false),rt()).is_empty());
        assert_eq!(state.steam_emoji_category,0);
        assert!(run(&mut state,1.5,narrow,1.5,vec![],idle()).is_empty());
        let actual=ctx.read_response(emoji_category_id(5)).unwrap().interact_rect;
        assert_ne!(original,actual);
        let pos=actual.center();
        assert!(run(&mut state,1.6,narrow,1.5,edge(pos,true),idle()).is_empty());
        let mut events=vec![egui::Event::PointerMoved(pos2(narrow.left(),narrow.top()))];
        events.extend(edge(pos,false));
        assert!(run(&mut state,1.7,narrow,1.5,events,rt()).is_empty());
        assert_eq!(state.steam_emoji_category,0);
        assert!(run(&mut state,1.8,narrow,1.5,vec![],idle()).is_empty());
        let pos=ctx.read_response(emoji_category_id(5)).unwrap().interact_rect.center();
        assert!(run(&mut state,1.9,narrow,1.5,edge(pos,true),idle()).is_empty());
        let mut release=edge(pos,false);
        release.push(egui::Event::PointerGone); // ordinary touch ends after its release
        assert!(run(&mut state,2.0,narrow,1.5,release,idle()).is_empty());
        assert_eq!(state.steam_emoji_category,5);
    }

    #[test]
    fn w52_wave_long_press_is_single_atomic_variant_for_controller_and_touch() {
        let plain=EMOJI_FACES.iter().copied().find(|item| item.0=="\u{1f44b}").unwrap();
        assert_eq!(plain.tint_variants().unwrap()[3],EMOJI_WAVE);
        let tones:Vec<_>=EMOJI_FACES.iter().copied().filter(|item| {
            let mut chars=item.0.chars();
            chars.next()==Some('\u{1f44b}') && chars.next().is_some_and(|ch| ('\u{1f3fb}'..='\u{1f3ff}').contains(&ch))
                && chars.next().is_none()
        }).collect();
        assert_eq!(tones.len(),5);
        assert_eq!(tones.iter().map(|item|item.id()).collect::<std::collections::HashSet<_>>().len(),5);
        for item in tones {
            let mut state=OskState::default();
            let mut text=String::new();
            state.set_emoji_learning(true);
            state.sync_target(Id::unique("w52-emoji-synthetic-tone"), &text);
            state.pending_emoji_edit=Some(PendingEmojiEdit{item,offset:0});
            for ch in item.0.chars() {
                apply_overlay_action(&mut state,&mut text,OverlayAction::Char(ch),Some(1),false);
            }
            assert!(text.is_empty() && state.steam_emoji_recent.is_empty());
            state.pending_emoji_edit=Some(PendingEmojiEdit{item,offset:0});
            for ch in item.0.chars() {
                apply_overlay_action(&mut state,&mut text,OverlayAction::Char(ch),Some(2),false);
            }
            assert_eq!(text,item.0);
            assert_eq!(state.steam_emoji_recent,[item]);
            apply_overlay_action(&mut state,&mut text,OverlayAction::Backspace,None,false);
            assert!(text.is_empty());
        }
        let ctx=m5_steam_context();
        let mut state=OskState {instant_menus:true,nav_sounds:false,..OskState::local_draft()};
        state.select_emoji_category(5);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,720.0));
        let run=|state:&mut OskState, at:f64, events:Vec<egui::Event>, input:OskInput| {
            let mut outer=Some(input);
            let mut result=Vec::new();
            let mut rendered=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(at),events,..Default::default()},|ui|{
                if let Some(input)=outer.take() {
                    result=draw_overlay(state,ui,&Theme::default(),1.0,screen,at,"Done",input);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            result
        };
        let edge=|pos,pressed| vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
            pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE,
        }];
        let idle=OskInput::default;
        let expected:Vec<_>=EMOJI_WAVE.0.chars().map(OverlayAction::Char).collect();
        assert!(run(&mut state,1.0,vec![],idle()).is_empty());
        assert!(run(&mut state,1.1,vec![],idle()).is_empty());
        assert!(state.focus.exists(plain.id()));
        state.focus.current=Some(plain.id());
        state.set_confirm_down(true);
        assert!(run(&mut state,1.2,vec![],OskInput{confirm:true,..idle()}).is_empty());
        assert!(run(&mut state,1.7,vec![],idle()).is_empty());
        assert!(state.emoji_tint_popup.is_some());
        state.set_confirm_down(false);
        assert!(run(&mut state,1.8,vec![],idle()).is_empty());
        for at in [1.9,2.0,2.1] {
            assert!(run(&mut state,at,vec![],OskInput{dir:Some(Dir::Right),..idle()}).is_empty());
        }
        assert_eq!(state.emoji_tint_popup.as_ref().unwrap().selected,3);
        state.set_confirm_down(true);
        assert_eq!(run(&mut state,2.2,vec![],OskInput{confirm:true,..idle()}),expected);
        state.set_confirm_down(false);
        assert!(run(&mut state,2.3,vec![],idle()).is_empty());
        assert!(state.emoji_tint_popup.is_none());
        let pos=ctx.read_response(plain.id()).unwrap().interact_rect.center();
        assert!(run(&mut state,2.4,edge(pos,true),idle()).is_empty());
        assert!(run(&mut state,2.9,vec![],idle()).is_empty());
        assert!(state.emoji_tint_popup.is_some());
        assert!(run(&mut state,3.0,edge(pos,false),idle()).is_empty());
        let tint=state.emoji_tint_popup.as_ref().unwrap();
        let actual_scale=effective_steam_osk_scale(&ctx,screen,1.0,&state);
        let layout=steam_osk::layout_emoji_tint_popup(tint.anchor_rect,screen,actual_scale).unwrap();
        let choice=layout.pills[3].center();
        assert!(run(&mut state,3.1,edge(choice,true),idle()).is_empty());
        assert_eq!(run(&mut state,3.2,edge(choice,false),idle()),expected);
        assert!(run(&mut state,3.3,vec![],idle()).is_empty());
        let pos=ctx.read_response(plain.id()).unwrap().interact_rect.center();
        assert!(run(&mut state,3.4,edge(pos,true),idle()).is_empty());
        assert!(run(&mut state,3.9,vec![egui::Event::PointerMoved(screen.left_top()),
            egui::Event::PointerMoved(pos)],idle()).is_empty());
        assert!(run(&mut state,4.0,edge(pos,false),OskInput{rt:true,..idle()}).is_empty());
    }

    #[test]
    fn w52_tint_catalog_is_exact_single_cluster_with_modifier_before_joiner() {
        for variants in [&TINT_WAVE,&TINT_LIKE,&TINT_DISLIKE,&TINT_CLAP,&TINT_THANKS,&TINT_DEVELOPER] {
            assert_eq!(variants[0].tint_variants(),Some(variants));
            let mut base=variants[0].0.chars();
            let first=base.next().unwrap();
            let suffix=base.as_str();
            for (i,item) in variants.iter().enumerate() {
                let expected=if i==0 {variants[0].0.to_owned()} else {
                    format!("{first}{}{suffix}",char::from_u32(0x1f3fa+i as u32).unwrap())
                };
                assert_eq!(item.0,expected);
                assert_eq!(item.tint_variants(),Some(variants));
                assert_eq!(osk_cluster_spans(item.0),[(0,item.0.chars().count())]);
            }
            assert_eq!(variants.iter().map(|i|i.id()).collect::<std::collections::HashSet<_>>().len(),6);
        }
        for item in [EMOJI_HEART,EMOJI_CN,EMOJI_RAINBOW] {assert!(item.tint_variants().is_none());}
        let mut state=OskState::default();
        let mut value=String::new();
        state.set_emoji_learning(true);
        state.sync_target(Id::unique("w52-tint-dev-synthetic"),&value);
        let item=TINT_DEVELOPER[5];
        for limit in [3,4] {
            state.pending_emoji_edit=Some(PendingEmojiEdit{item,offset:0});
            for ch in item.0.chars() {
                apply_overlay_action(&mut state,&mut value,OverlayAction::Char(ch),Some(limit),false);
            }
            if limit==3 {assert!(value.is_empty() && state.steam_emoji_recent.is_empty());}
        }
        assert_eq!(value,item.0);
        assert_eq!(state.steam_emoji_recent,[item]);
        apply_overlay_action(&mut state,&mut value,OverlayAction::Backspace,None,false);
        assert!(value.is_empty());
    }

    #[test]
    fn w09_emoji_full_cluster_fits_or_refuses_and_caret_does_not_split_it() {
        let mut state = OskState::default();
        let mut value = "xy".to_string();
        state.set_emoji_learning(true);
        state.sync_target(Id::unique("w09-emoji-cluster-owner"), &value);
        state.caret = 1;
        for max in [4, 5] {
            state.pending_emoji_edit = Some(PendingEmojiEdit { item: EMOJI_DEV, offset: 0 });
            for ch in EMOJI_DEV.0.chars() {
                apply_overlay_action(&mut state, &mut value, OverlayAction::Char(ch), Some(max), false);
            }
            if max == 4 {
                assert_eq!(value, "xy");
                assert!(state.steam_emoji_recent.is_empty());
            }
        }
        assert_eq!(value, "x👩‍💻y");
        assert_eq!(state.steam_emoji_recent, [EMOJI_DEV]);
        apply_overlay_action(&mut state, &mut value, OverlayAction::CaretLeft, None, false);
        assert_eq!(state.caret, 1);
        apply_overlay_action(&mut state, &mut value, OverlayAction::CaretRight, None, false);
        assert_eq!(state.caret, 4);
        apply_overlay_action(&mut state, &mut value, OverlayAction::Backspace, None, false);
        assert_eq!(value, "xy");
        assert_eq!(state.caret, 1);
    }

    #[test]
    fn w50_contextual_emoji_suffix_cannot_be_truncated_to_a_dangling_joiner() {
        let mut state = OskState::default();
        let mut text = String::from("x\u{1f469}");
        state.caret = 2;
        let suffix = "\u{200d}\u{1f4bb}";
        // In isolation, a leading joiner is an independent first cluster;
        // in this draft it is a continuation of the previous pictograph.
        assert_eq!(osk_cluster_spans(suffix), [(0, 1), (1, 2)]);
        assert_eq!(osk_cluster_spans(&format!("{text}{suffix}")), [(0, 1), (1, 4)]);
        assert!(!insert_text_at_caret(&mut state, &mut text, suffix, Some(3), false));
        assert_eq!((text.as_str(), state.caret), ("x\u{1f469}", 2));
        assert!(insert_text_at_caret(&mut state, &mut text, suffix, Some(4), false));
        assert_eq!((text.as_str(), state.caret), ("x\u{1f469}\u{200d}\u{1f4bb}", 4));
        assert!(delete_before_caret(&mut state, &mut text, false));
        assert_eq!((text.as_str(), state.caret), ("x", 1));

        // Ordinary literal prefix truncation still works, and a complete
        // incoming isolated cluster is never cut merely to fit a limit.
        assert!(insert_text_at_caret(&mut state, &mut text, "ABC", Some(3), false));
        assert_eq!(text, "xAB");
        state.selected_all = true;
        assert!(!insert_text_at_caret(&mut state, &mut text, "\u{1f469}\u{200d}\u{1f4bb}", Some(2), false));
        assert!(state.selected_all);
        assert_eq!(text, "xAB");

        // The preceding regional scalar can also change the join boundary.
        state.selected_all = false;
        text = "x\u{1f1fa}".into();
        state.caret = 2;
        assert!(!insert_text_at_caret(&mut state, &mut text, "\u{1f1f8}\u{1f1ec}", Some(3), false));
        assert_eq!((text.as_str(), state.caret), ("x\u{1f1fa}", 2));
    }

    #[test]
    fn w40_deleted_separator_resnaps_caret_after_joined_emoji() {
        for (action, caret) in [(OverlayAction::Backspace, 4), (OverlayAction::ForwardDelete, 3)] {
            let mut state = OskState::default();
            let mut value = "甲\u{1f469}\u{200d}x\u{1f4bb}乙".to_owned();
            assert_eq!(osk_cluster_spans(&value), [(0, 1), (1, 3), (3, 4), (4, 5), (5, 6)]);
            state.caret = caret;
            assert!(apply_overlay_action(&mut state, &mut value, action, None, false).changed);
            assert_eq!(value, "甲\u{1f469}\u{200d}\u{1f4bb}乙");
            assert_eq!(state.caret, 4);
            apply_overlay_action(&mut state, &mut value, OverlayAction::CaretLeft, None, false);
            assert_eq!(state.caret, 1);
            apply_overlay_action(&mut state, &mut value, OverlayAction::CaretRight, None, false);
            assert_eq!(state.caret, 4);
            assert!(apply_overlay_action(&mut state, &mut value, OverlayAction::Backspace, None, false).changed);
            assert_eq!((value.as_str(), state.caret), ("甲乙", 1));
        }
    }

    #[test]
    fn w12_emoji_recent_never_crosses_field_owner_or_private_domain() {
        let mut state = OskState::default();
        let first = Id::unique("w12-recent-first");
        let second = Id::unique("w12-recent-second");
        state.sync_target(first, "");
        state.remember_emoji(EMOJI_DEV);
        assert!(state.emoji_items().is_empty());

        state.set_emoji_learning(true);
        state.remember_emoji(EMOJI_DEV);
        state.sync_target(first, "local");
        assert_eq!(state.emoji_items(), [EMOJI_DEV]);
        state.sync_target(second, "another");
        assert!(state.steam_emoji_recent.is_empty());
        state.remember_emoji(EMOJI_DEV);
        state.set_emoji_learning(false);
        state.remember_emoji(EMOJI_DEV);
        assert!(state.steam_emoji_recent.is_empty());

        state.set_emoji_learning(true);
        state.remember_emoji(EMOJI_DEV);
        state.reset_focus();
        assert!(state.steam_emoji_recent.is_empty());
    }

    #[test]
    fn w09_emoji_idle_pinyin_can_open_picker_without_replacing_active_candidates() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() };
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            ..OskPreferences::default()
        }));
        state.allow_pinyin(true);
        state.sync_prefs(&ctx);
        let mut actions = Vec::new();
        compose(&mut state, OverlayAction::Char('n'), &mut actions);
        assert!(state.composing());
        assert!(!state.steam_extra_pages(&ctx));
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true).is_empty());
        assert!(!state.focus.exists(emoji_category_id(5)));
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.1, OskInput { back: true, ..OskInput::default() }, true).is_empty());
        assert!(!state.composing());
        assert!(state.steam_extra_pages(&ctx));
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.2, OskInput::default(), true).is_empty());
        state.focus.current = Some(SteamExtraPage::Emoji.entry_id());
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.3, OskInput { confirm: true, ..OskInput::default() }, true).is_empty());
        assert_eq!(state.steam_extra_page, SteamExtraPage::Emoji);
        assert!(state.pinyin_enabled);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.4, OskInput { back: true, ..OskInput::default() }, true).is_empty());
        state.switch_layout();
        assert!(!state.pinyin_enabled);
        assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
        assert!(state.steam_extra_pages(&ctx));
    }

    #[test]
    fn emoji_tab_toggle_inserts_emoticon_and_exits_cleanly_on_back() {
        let ctx = w112_aurora_default_context();
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        state.theme_preset = OskThemePreset::OdinDark;

        // Prime the explicit legacy Emoji layout, then focus its text-label tab.
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.85, 0.7, "Search");
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = draw_overlay(&mut state, ui, &theme, 0.85, screen, 1.0, "Search", OskInput::default());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        state.focus.current = Some(Id::unique("bp-osk-emoji-tab"));
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let actions = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.1,
                "Search",
                OskInput { confirm: true, ..Default::default() },
            );
            assert!(actions.is_empty());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert!(state.emoji_mode);

        // Render Emoji grid frame and verify cell height >= 44px on 1280x800.
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = draw_overlay(&mut state, ui, &theme, 0.85, screen, 1.2, "Search", OskInput::default());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        let first_emoji_id = Id::unique(("bp-osk-emoji", 0usize, 0usize));
        let first_rect = state
            .last_caps
            .iter()
            .find(|(id, _)| *id == first_emoji_id)
            .map(|(_, r)| *r)
            .expect("emoji cell (0, 0) must be rendered");
        assert!(first_rect.height() >= 44.0, "emoji cell height {} < 44px", first_rect.height());

        // Confirm first emoji cell ":)" -> emits ':' and ')'.
        state.focus.current = Some(first_emoji_id);
        let mut emitted = Vec::new();
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            emitted = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.3,
                "Search",
                OskInput { confirm: true, ..Default::default() },
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert_eq!(emitted, [OverlayAction::Char(':'), OverlayAction::Char(')')]);

        // Pressing B in emoji mode returns to alpha keyboard instead of hiding OSK.
        let mut back_actions = Vec::new();
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            back_actions = draw_overlay(
                &mut state,
                ui,
                &theme,
                0.85,
                screen,
                1.4,
                "Search",
                OskInput { back: true, ..Default::default() },
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert!(back_actions.is_empty());
        assert!(!state.emoji_mode);
    }

    #[test]
    fn tc7_live_osk_dock_change_retires_old_release_but_opacity_does_not() {
        let key = Id::unique(("bp-osk-k", 0usize, 0usize));
        let owner = Id::unique("tc7-live-osk-prefs-owner");
        for move_dock in [false, true] {
            let ctx = m5_steam_context();
            let mut state = OskState { instant_menus: true, ..OskState::local_draft() };
            state.sync_target(owner, "draft");
            let mut prefs = OskPreferences {
                position: OskPositionMode::DockBottom,
                enabled_languages: vec![OskInputLanguage::EnUsQwerty],
                ..Default::default()
            };
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));
            let draw = |state: &mut OskState, time, input| {
                m5_run_real_overlay(&ctx, state, time, input, true)
            };

            assert!(draw(&mut state, 1.0, OskInput::default()).is_empty());
            let old_top = state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1.top();
            state.focus.current = Some(key);
            state.set_confirm_down(true);
            assert!(draw(&mut state, 1.1, OskInput { confirm: true, ..Default::default() }).is_empty());
            assert!(state.confirm_hold.is_some());

            if move_dock {
                prefs.position = OskPositionMode::DockTop;
            } else {
                prefs.opacity_pct = 70;
            }
            ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs));
            state.set_confirm_down(false);
            let actions = draw(&mut state, 1.2, OskInput::default());
            let new_top = state.last_caps.iter().find(|(id, _)| *id == key).unwrap().1.top();
            assert_eq!((state.active_target, state.caret), (Some(owner), 5));
            assert!(state.confirm_hold.is_none());

            if move_dock {
                assert!(new_top < old_top);
                assert!(actions.is_empty(), "a held key cannot type after its dock moves");
                state.focus.current = Some(key);
                assert_eq!(draw(&mut state, 1.3, OskInput { confirm: true, ..Default::default() }),
                    [OverlayAction::Char('`')]);
                assert_eq!(draw(&mut state, 1.4, OskInput { back: true, ..Default::default() }),
                    [OverlayAction::Hide]);
            } else {
                assert_eq!(new_top, old_top);
                assert_eq!(actions, [OverlayAction::Char('`')]);
            }
        }
    }

    #[test]
    fn startup_load_and_all_six_osk_preferences_take_effect_live() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("aurora-osk-wire-test-{unique}"));
        let path = dir.join(super::super::osk_prefs::OSK_PREFS_FILENAME);

        let mut persisted = OskPreferences::default();
        persisted.theme = OskThemePreset::HighContrast;
        persisted.position = OskPositionMode::DockTop;
        persisted.set_scale_pct(120);
        persisted.set_opacity_pct(70);
        persisted.set_trackpad_sensitivity_pct(180);
        persisted.key_hover_haptics = false;
        persisted.enabled_languages = vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::RuRu];
        persisted.save_to_path(&path).expect("save osk_prefs.json");

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut state = OskState::default();
        state.load_preferences_from_path(&path);
        let _ = std::fs::remove_dir_all(&dir);

        // 1. Startup load applied theme + position (DockTop vs DockBottom vs AutoAvoidFocus).
        assert_eq!(state.theme_preset, OskThemePreset::HighContrast);
        assert!(dock_at_top(&state, screen));

        let ctx = m5_steam_context();
        let theme = Theme::default();
        w112_settle_overlay(&ctx, &mut state, &theme, screen, 0.85, 0.7, "Search");
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = draw_overlay(&mut state, ui, &theme, 0.85, screen, 1.0, "Search", OskInput::default());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        let top_cap_y = state
            .last_caps
            .iter()
            .map(|(_, r)| r.top())
            .fold(f32::INFINITY, f32::min);
        assert!(
            top_cap_y < screen.center().y,
            "DockTop should render keys in the top half, got y={top_cap_y}"
        );

        // 2. Scale percentage updates overlay height monotonically (75 < 100 < 125).
        let mut scaled = OskState::default();
        scaled.apply_preferences(OskPreferences { scale_pct: 75, ..Default::default() });
        let h_small = overlay_height(screen, 0.85, &scaled);
        scaled.apply_preferences(OskPreferences { scale_pct: 100, ..Default::default() });
        let h_default = overlay_height(screen, 0.85, &scaled);
        scaled.apply_preferences(OskPreferences { scale_pct: 125, ..Default::default() });
        let h_large = overlay_height(screen, 0.85, &scaled);
        assert!(h_small < h_default && h_default < h_large);

        // 3. Opacity percentage modulates backdrop/panel alpha cleanly.
        let base_col = Color32::from_rgb(0x23, 0x26, 0x2e);
        scaled.apply_preferences(OskPreferences { opacity_pct: 60, ..Default::default() });
        let alpha_60 = apply_panel_opacity(base_col, &scaled).a();
        scaled.apply_preferences(OskPreferences { opacity_pct: 100, ..Default::default() });
        let alpha_100 = apply_panel_opacity(base_col, &scaled).a();
        assert!(alpha_60 < alpha_100 && alpha_100 == 255);

        // 4. Trackpad sensitivity scales movement gain away from center (0.5, 0.5).
        let grid = Rect::from_min_size(pos2(0.0, 400.0), vec2(1000.0, 300.0));
        let low = project_trackpad_pos_with_sensitivity(grid, 0, 0.75, 0.75, 0.5);
        let mid = project_trackpad_pos_with_sensitivity(grid, 0, 0.75, 0.75, 1.0);
        let high = project_trackpad_pos_with_sensitivity(grid, 0, 0.75, 0.75, 2.0);
        assert!(low.x < mid.x && mid.x < high.x);
        assert!(low.y < mid.y && mid.y < high.y);

        // 5. Key hover haptics combines persisted preference with app.prefs.osk_touchpad_haptics.
        assert!(!state.effective_hover_haptics());
        state.hover_haptics = true; // simulated frame sync from app.prefs.osk_touchpad_haptics = true
        assert!(!state.effective_hover_haptics(), "disabled key_hover_haptics must still suppress hover ticks");

        // Live refresh via ctx temp "aurora_osk_prefs" from Settings -> Keyboard.
        let mut live = OskPreferences::default();
        live.position = OskPositionMode::AutoAvoidFocus;
        live.key_hover_haptics = true;
        live.enabled_languages = vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty];
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), live));
        state.field_rect = Some(Rect::from_min_size(pos2(100.0, 620.0), vec2(300.0, 40.0)));
        let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = draw_overlay(&mut state, ui, &theme, 0.85, screen, 1.2, "Search", OskInput::default());
        });
        crate::test_textures::finish_frame(&ctx, &mut rendered);
        assert!(state.effective_hover_haptics());
        assert!(dock_at_top(&state, screen), "AutoAvoidFocus must dock top when field is in bottom half");
        state.field_rect = Some(Rect::from_min_size(pos2(100.0, 120.0), vec2(300.0, 40.0)));
        assert!(!dock_at_top(&state, screen), "AutoAvoidFocus must dock bottom when field is in top half");

        // 6. Enabled languages restrict switch_layout() rotation and preserve sensitive-field Pinyin block.
        state.allow_pinyin(true);
        assert!(state.pinyin_enabled && !state.cyrillic);
        state.switch_layout();
        assert!(!state.pinyin_enabled && !state.cyrillic, "should rotate to EN");
        state.switch_layout();
        assert!(state.pinyin_enabled && !state.cyrillic, "disabled RU must be skipped");

        // Even if only ZhCnPinyin is enabled, sensitive fields (allow_pinyin(false)) force ASCII EN.
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin],
            ..Default::default()
        });
        state.allow_pinyin(false);
        assert!(!state.pinyin_enabled && !state.cyrillic);
        state.switch_layout();
        assert!(!state.pinyin_enabled && !state.cyrillic, "sensitive field must never enable Pinyin");
    }

    #[test]
    fn keyboard_feedback_gates_every_event_and_preserves_the_selected_side() {
        use client::{HapticSide, TouchpadHaptic};
        use client::pads::haptics::HapticUiStrength;
        let events = [
            (HapticSide::Left, TouchpadHaptic::KeyCross),
            (HapticSide::Right, TouchpadHaptic::KeyCross),
            (HapticSide::Left, TouchpadHaptic::PressClick),
            (HapticSide::Right, TouchpadHaptic::PressClick),
            (HapticSide::Both, TouchpadHaptic::LongPress),
            (HapticSide::Right, TouchpadHaptic::LongPress),
        ];
        let mut state = OskState::default();
        state.hover_haptics = false;
        for strength in HapticUiStrength::ALL {
            let mut prefs = OskPreferences::default();
            prefs.set_haptic_strength(strength);
            state.apply_preferences(prefs);
            assert!(!state.effective_hover_haptics(), "legacy touchpad hover switch remains independent");
            for (side, kind) in events {
                let mut seen = Vec::new();
                for live in [true, false, false] {
                    dispatch_osk_feedback(live, state.prefs.haptic_strength(), side, kind, |s, k, v| {
                        seen.push((s, k, v));
                    });
                }
                let expected = if strength == HapticUiStrength::Off { vec![] } else { vec![(side, kind, strength)] };
                assert_eq!(seen, expected);
            }
        }
    }

    #[test]
    fn m5_desktop_login_osk_accent_caps_paint_readable_ink() {
        use crate::bigpicture::steam_skin::wcag_contrast_ratio;

        // This is the same label supplied by the desktop sign-in screen in
        // English; no setting, locale, credentials, or device input is used.
        const ACTION: &str = "Continue";
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();

        fn context(steam: bool) -> egui::Context {
            let ctx = if steam {
                m5_steam_context()
            } else {
                w112_aurora_default_context()
            };
            // Named production font families, using bundled egui fonts only;
            // this test concerns the actual painter colors, not font metrics.
            let mut fonts = egui::FontDefinitions::default();
            let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
            for family in [
                w::font_medium(12.0).family,
                w::font_semibold(12.0).family,
                w::font_bold(12.0).family,
            ] {
                fonts.families.insert(family, proportional.clone());
            }
            ctx.set_fonts(fonts);
            ctx
        }

        fn painted_shapes(frame: &egui::FullOutput) -> Vec<(Rect, &egui::Shape)> {
            fn flatten<'a>(
                clip: Rect,
                shape: &'a egui::Shape,
                out: &mut Vec<(Rect, &'a egui::Shape)>,
            ) {
                if let egui::Shape::Vec(children) = shape {
                    for child in children {
                        flatten(clip, child, out);
                    }
                } else {
                    out.push((clip, shape));
                }
            }

            let mut shapes = Vec::new();
            for shape in &frame.shapes {
                flatten(shape.clip_rect, &shape.shape, &mut shapes);
            }
            shapes
        }

        fn shown_key(
            frame: &egui::FullOutput,
            label: &str,
            stage: &str,
        ) -> (Pos2, Color32, Color32) {
            let shapes = painted_shapes(frame);
            let (index, center, ink) = shapes
                .iter()
                .enumerate()
                .find_map(|(index, (clip, shape))| {
                    let egui::Shape::Text(text) = shape else {
                        return None;
                    };
                    if text.galley.job.text != label || text.galley.elided {
                        return None;
                    }
                    let center = text.pos + text.galley.size() * 0.5;
                    if !clip.contains(center) {
                        return None;
                    }
                    let color = text.override_text_color.unwrap_or_else(|| {
                        let color = text.galley.job.sections[0].format.color;
                        if color == Color32::PLACEHOLDER {
                            text.fallback_color
                        } else {
                            color
                        }
                    });
                    Some((index, center, color))
                })
                .unwrap_or_else(|| {
                    let mut labels = Vec::new();
                    let mut matches = Vec::new();
                    for (clip, shape) in &shapes {
                        if let egui::Shape::Text(text) = shape {
                            let center = text.pos + text.galley.size() * 0.5;
                            labels.push(text.galley.job.text.as_str());
                            if text.galley.job.text == label {
                                matches.push((text.galley.elided, center, *clip));
                            }
                        }
                    }
                    panic!(
                        "{stage}: {label:?} must be painted and on-screen; matches (elided, center, clip)={matches:?}; surviving labels={labels:?}"
                    );
                });
            let fill = shapes[..index]
                .iter()
                .rev()
                .find_map(|(clip, shape)| match shape {
                    egui::Shape::Rect(rect)
                        if clip.contains(center)
                            && rect.rect.contains(center)
                            && rect.fill.a() == 255 =>
                    {
                        Some(rect.fill)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| {
                    panic!("{stage}: {label:?} at {center:?} needs an opaque painted backing")
                });
            (center, fill, ink)
        }

        // Inspect draw_overlay's actual Shift/Enter caps. A fallback polygon,
        // a text label or an unrelated X/Y badge cannot satisfy these checks.
        fn shown_reference_triggers(frame: &egui::FullOutput, state: &OskState) {
            let shapes = painted_shapes(frame);
            for (id, glyph, letter_left) in [
                (Id::unique(("bp-osk-k", 3usize, 0usize)), "L2", 8.28857),
                (Id::unique(("bp-osk-k", 3usize, 11usize)), "L2", 8.28857),
                (submit_key_id(), "R2", 6.19995),
            ] {
                let cap = state.last_caps.iter().find(|(key, _)| *key == id).unwrap().1;
                let meshes: Vec<_> = shapes.iter().filter_map(|(clip, shape)| match shape {
                    egui::Shape::Mesh(m) if cap.contains_rect(m.calc_bounds())
                        && clip.contains_rect(m.calc_bounds()) => Some(m),
                    _ => None,
                }).collect();
                assert_eq!(meshes.len(), 2, "{glyph} must paint the official base and letters");
                let (base, letters) = (meshes[0], meshes[1]);
                let dark = Color32::from_rgb(0x0e, 0x14, 0x1b);
                let inks = if state.focus.current == Some(id) { [dark, Color32::WHITE] }
                           else { [Color32::WHITE, dark] };
                for (mesh, ink) in [base, letters].into_iter().zip(inks) {
                    assert!(mesh.vertices.iter().any(|v| v.color == ink), "{glyph} lacks solid {ink:?}");
                    assert!(mesh.vertices.iter().all(|v| v.color.a() != 255 || v.color == ink));
                    assert!(mesh.vertices.iter().any(|v| (1..255).contains(&v.color.a())));
                }
                let silhouette = base.calc_bounds();
                let lettering = letters.calc_bounds();
                assert!(silhouette.contains_rect(lettering));
                // First letter's left edge, in each original 32-unit SVG;
                // the 96px AA mask can cover up to one third of a unit extra.
                let left = (lettering.left() - silhouette.left()) * 32.0 / silhouette.width();
                assert!((left - letter_left).abs() < 0.35, "{glyph} used the wrong mask: {left}");
                assert!(!shapes.iter().any(|(_, shape)| matches!(shape,
                    egui::Shape::Text(t) if matches!(t.galley.job.text.as_str(), "LT" | "RT" | "L2" | "R2")
                        && cap.contains(t.pos + t.galley.size() * 0.5))));
            }
        }

        let frame = |ctx: &egui::Context, state: &mut OskState, time, events| {
            let mut frame = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| assert!(draw_desktop(ui, state, &theme, ACTION).is_none()),
            );
            crate::test_textures::finish_frame(ctx, &mut frame);
            frame
        };
        let presets = [
            OskThemePreset::SteamDeckDefault,
            OskThemePreset::NightShift,
            OskThemePreset::HighContrast,
            OskThemePreset::OdinDark,
        ];
        for preset in presets {
            let ctx = context(true);
            let mut state = OskState::default();
            state.apply_preferences(OskPreferences {
                theme: preset,
                ..Default::default()
            });
            state.nav_sounds = false;
            state.shift = true;
            let colors = OskSkinColors::for_preset(preset);
            let idle = frame(&ctx, &mut state, 0.0, vec![]);
            let idle_stage = format!("{preset:?} Steam inline idle");
            let (action_pos, _, _) = shown_key(&idle, ACTION, &idle_stage);
            for label in [ACTION, "SHIFT"] {
                let (_, fill, ink) = shown_key(&idle, label, &idle_stage);
                assert_eq!(fill, colors.key_accent, "{preset:?}/{label}");
                let ratio = wcag_contrast_ratio(ink, fill);
                assert!(
                    ratio >= 4.5,
                    "{preset:?}/{label} actual contrast {ratio:.2}:1"
                );
                assert_eq!(ink, SpOskPalette::DARK_TEXT, "{preset:?}/{label}");
            }
            let (_, fill, ink) = shown_key(&idle, "Q", &idle_stage);
            assert_eq!((fill, ink), (colors.key_idle, colors.key_text));

            // Warm pointer hit testing, then advance the real hover animation
            // at 60 Hz without pressing or submitting.
            let mut hovered = frame(
                &ctx,
                &mut state,
                1.0 / 60.0,
                vec![egui::Event::PointerMoved(action_pos)],
            );
            for step in 2..=12 {
                hovered = frame(&ctx, &mut state, f64::from(step) / 60.0, vec![]);
            }
            let (_, fill, ink) =
                shown_key(&hovered, ACTION, &format!("{preset:?} Steam inline hover"));
            assert_eq!(fill, w::mix(colors.key_accent, colors.key_focused, 0.14));
            assert_eq!(ink, SpOskPalette::DARK_TEXT);
            assert!(wcag_contrast_ratio(ink, fill) >= 4.5);

            let pressed = frame(
                &ctx,
                &mut state,
                13.0 / 60.0,
                vec![egui::Event::PointerButton {
                    pos: action_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            let (_, fill, ink) =
                shown_key(&pressed, ACTION, &format!("{preset:?} Steam inline press"));
            assert_eq!((fill, ink), (colors.key_focused, colors.key_focus_text));
        }

        let ctx = context(false);
        let mut state = OskState::default();
        state.apply_preferences(OskPreferences::default());
        state.nav_sounds = false;
        state.shift = true;
        let aurora = frame(&ctx, &mut state, 0.0, vec![]);
        let (_, fill, ink) = shown_key(&aurora, ACTION, "AuroraDefault inline idle");
        assert_eq!((fill, ink), (theme.accent, theme.on_accent));
        let (_, fill, ink) = shown_key(&aurora, "SHIFT", "AuroraDefault inline idle");
        assert_eq!(
            (fill, ink),
            (w::mix(theme.raised, theme.accent, 0.28), theme.text)
        );

        // Search uses the overlay painter, separate from inline Continue.
        let ctx = context(true);
        let steam_enter = i18n::steam_loc_or("#Key_Enter", "Enter");
        let mut state = OskState::local_draft();
        state.apply_preferences(OskPreferences::default());
        state.instant_menus = true;
        state.nav_sounds = false;
        state.allow_pinyin(false);
        let search_frame = |state: &mut OskState, now, mut input, expected: &[OverlayAction]| {
            let mut actions = Vec::new();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    actions.extend(draw_overlay(
                        state, ui, &theme, 1.0, screen, now, "Search",
                        std::mem::take(&mut input),
                    ));
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert_eq!(actions.as_slice(), expected);
            output
        };

        // An egui Area with no recorded size first measures invisibly;
        // unlike the root inline painter, that frame cannot provide ink.
        let area_id = Id::unique("bp-osk-overlay");
        assert!(egui::AreaState::load(&ctx, area_id).is_none());
        let sizing = search_frame(&mut state, 1.0, OskInput::default(), &[]);
        let measured = egui::AreaState::load(&ctx, area_id)
            .expect("Search overlay must have measured its Area");
        assert!(
            measured
                .size
                .is_some_and(|size| size.x > 0.0 && size.y > 0.0)
        );
        assert!(
            !measured.interactable,
            "Search sizing frame must be inert: {measured:?}"
        );
        assert!(
            !painted_shapes(&sizing).iter().any(|(_, shape)|
                matches!(shape, egui::Shape::Text(text) if text.galley.job.text == steam_enter)
            ),
            "Enter must not paint a key label during the sizing frame"
        );
        let overlay = search_frame(&mut state, 1.25, OskInput::default(), &[]);
        let visible =
            egui::AreaState::load(&ctx, area_id).expect("Search overlay must retain its Area");
        assert!(
            visible.interactable,
            "Search sample must be the first visible frame: {visible:?}"
        );
        let (_, fill, ink) = shown_key(
            &overlay,
            &steam_enter,
            "Steam Search overlay first visible frame",
        );
        assert_ne!(state.focus.current, Some(submit_key_id()));
        assert_eq!((fill, ink), (Color32::BLACK, Color32::WHITE));
        shown_reference_triggers(&overlay, &state);
        assert!(!painted_shapes(&overlay).iter().any(|(_, shape)|
            matches!(shape, egui::Shape::Text(text) if matches!(text.galley.job.text.as_str(), "RT" | "LT" | "Search"))));

        // Use the real overlay's preceding key and D-pad navigation, not a
        // palette helper or a frame with a manually focused submit button.
        let preceding = Id::unique(("bp-osk-k", 2usize, 11usize));
        assert!(state.focus.exists(preceding));
        state.focus.current = Some(preceding);
        let focused = search_frame(
            &mut state, 1.30, OskInput { dir: Some(Dir::Right), ..Default::default() }, &[],
        );
        assert_eq!(state.focus.current, Some(submit_key_id()));
        shown_reference_triggers(&focused, &state);
        let (_, fill, ink) = shown_key(&focused, &steam_enter, "Steam Search overlay focused");
        assert_eq!((fill, ink), (Color32::WHITE, SpOskPalette::DARK_TEXT));
        search_frame(
            &mut state, 1.35, OskInput { rt: true, ..Default::default() }, &[OverlayAction::Submit],
        );

        for (index, preset) in [
            OskThemePreset::NightShift, OskThemePreset::HighContrast, OskThemePreset::OdinDark,
        ].into_iter().enumerate() {
            state.apply_preferences(OskPreferences { theme: preset, ..Default::default() });
            state.focus.current = Some(preceding);
            let idle = search_frame(&mut state, 1.4 + 0.05 * index as f64, OskInput::default(), &[]);
            shown_key(&idle, "R2", "custom Enter keeps the fixed vector label");
            shown_key(&idle, "L2", "custom Shift keeps the fixed vector label");
            let (_, fill, ink) = shown_key(&idle, &steam_enter, &format!("{preset:?} overlay idle"));
            assert_eq!((fill, ink), (OskSkinColors::for_preset(preset).key_accent, SpOskPalette::DARK_TEXT));
        }

        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
            ..Default::default()
        });
        preedit(&mut state, "ni");
        assert!(!state.pinyin.candidates().is_empty());
        state.focus.current = Some(preceding);
        let composing = search_frame(&mut state, 1.6, OskInput::default(), &[]);
        let (_, fill, ink) = shown_key(&composing, &steam_enter, "Steam overlay composing");
        assert_eq!((fill, ink), (OskSkinColors::default().key_accent, SpOskPalette::DARK_TEXT));
        shown_reference_triggers(&composing, &state);

        // Owner captions are retained only in AuroraDefault. The same real
        // painting path must label Steam Enter regardless of its destination.
        for steam in [true, false] {
            let ctx = context(steam);
            let mut state = OskState::local_draft();
            state.apply_preferences(OskPreferences::default());
            state.instant_menus = true;
            state.nav_sounds = false;
            state.allow_pinyin(false);
            for (i, owner) in ["Send", "Save", "Search"].into_iter().enumerate() {
                let mut frame = |now| {
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(now), ..Default::default()
                    }, |ui| { assert!(draw_overlay(&mut state, ui, &theme, 1.0, screen, now, owner, OskInput::default()).is_empty()); });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    out
                };
                let t = 2.0 + i as f64;
                let _ = frame(t);
                let visible = frame(t + 0.25);
                let expected = if steam { steam_enter.as_str() } else { owner };
                shown_key(&visible, expected, "owner-independent Steam / legacy Aurora caption");
                if steam {
                    shown_reference_triggers(&visible, &state);
                }
            }
        }
    }

    #[test]
    fn osk_active_key_and_pinyin_candidate_one_meet_wcag_aa_contrast() {
        use crate::bigpicture::steam_skin::wcag_contrast_ratio;

        for preset in [
            OskThemePreset::SteamDeckDefault,
            OskThemePreset::NightShift,
            OskThemePreset::HighContrast,
            OskThemePreset::OdinDark,
        ] {
            let colors = OskSkinColors::for_preset(preset);
            for style in [CapStyle::ActiveModifier, CapStyle::Accent] {
                let ink = steam_key_cap_text_color(false, style, &colors);
                assert_eq!(ink, SpOskPalette::DARK_TEXT);
                let ratio = wcag_contrast_ratio(ink, colors.key_accent);
                assert!(
                    ratio >= 4.5,
                    "preset {preset:?} accent text contrast must be >= 4.5:1, got {ratio:.2}:1"
                );
            }
        }
        let default_colors = OskSkinColors::default();
        assert!(
            wcag_contrast_ratio(
                steam_key_cap_text_color(false, CapStyle::ActiveModifier, &default_colors),
                default_colors.key_accent
            ) >= 6.5
        );
    }

    #[test]
    fn w108_osk_pinyin_slash_cap_taps_emit_slash_then_shifted_fullwidth_question() {
        let ctx = m5_steam_context();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(12.0).family, w::font_semibold(12.0).family, w::font_bold(12.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let mut state = OskState::local_draft();
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
            ..Default::default()
        });
        state.instant_menus = true;
        state.nav_sounds = false;
        state.allow_pinyin(true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let mut text = String::new();
        let mut frame = |state: &mut OskState, at, events, mut input| {
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(at), events, ..Default::default()
            }, |ui| actions.extend(draw_overlay(state, ui, &Theme::default(), 1.0, screen, at,
                "Search", std::mem::take(&mut input))));
            crate::test_textures::finish_frame(&ctx, &mut out);
            for a in actions {
                assert!(matches!(a, OverlayAction::Char('/' | '？')));
                apply_overlay_action(state, &mut text, a, None, false);
            }
        };
        frame(&mut state, 1.0, vec![], OskInput::default());
        state.allow_pinyin(true);
        frame(&mut state, 1.25, vec![], OskInput::default());
        for (step, shifted) in [(0.0, false), (0.4, true)] {
            if shifted {
                frame(&mut state, 1.3 + step, vec![], OskInput { lt: true, ..Default::default() });
            }
            assert_eq!(state.shift, shifted);
            assert!(state.pinyin_enabled);
            let pos = state.last_caps.iter().find(|(id, _)|
                *id == Id::unique(("bp-osk-k", 3usize, 10usize))).unwrap().1.center();
            for (delta, pressed) in [(0.0, true), (0.05, false)] {
                let events = vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }];
                frame(&mut state, 1.34 + step + delta, events, OskInput::default());
            }
        }
        assert_eq!(text, "/？");
    }

    #[test]
    fn w06_steam_osk_inset_uses_only_visible_preedit_and_keeps_targets_disjoint() {
        let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(1280.0, 720.0));
        let mut state = OskState::default();
        state.apply_preferences(OskPreferences::default());
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
            super::super::steam_skin_switch::ActiveSkin::SteamGameMode));
        let en = SteamOskGeometry::measure(1.0, &state);
        assert!((en.total - 239.0).abs() < 0.001);
        assert!((en.key - 44.0).abs() < 0.001 && (en.row_gap - 3.0).abs() < 0.001);
        assert!((en.top - 4.0).abs() < 0.001 && (en.bottom - 3.0).abs() < 0.001);
        let weights = [1.0; 14];
        let first = steam_osk_cells(0.0, 0.0, 1276.0, en.key, 3.0,
            &weights, &[(0, 0.033), (13, 0.117)]);
        assert_eq!(first.len(), 14);
        assert!(first[0].width() >= 44.0 && first[0].width() < first[1].width());
        assert!(first[13].width() > first[1].width());
        assert!(first.windows(2).all(|pair| pair[0].right() <= pair[1].left()));
        assert_eq!(overlay_height_for_ctx(&ctx, screen, 1.0, &state), en.total);
        state.pinyin_enabled = true;
        assert_eq!(SteamOskGeometry::measure(1.0, &state).candidate_hit, 0.0);
        assert_eq!(SteamOskGeometry::measure(1.0, &state).total, en.total);
        state.pinyin.push('n');
        let zh = SteamOskGeometry::measure(1.0, &state);
        assert!((zh.total - 283.0).abs() < 0.001);
        assert_eq!((zh.candidate_ink, zh.candidate_hit, zh.key), (28.0, 44.0, 44.0));
        for top in [true, false] {
            let panel = zh.panel(screen, top);
            let y = panel.top() + zh.top;
            let cells = steam_osk_cells(panel.left(), y, panel.width(), zh.candidate_hit, 3.0,
                &[2.2, 0.76, 1.35, 1.35, 1.35, 1.35, 1.35, 0.76], &[(0, 0.24), (1, 0.05), (7, 0.05)]);
            let first_key_y = y + zh.candidate_hit;
            for hit in cells.iter().copied() {
                let face = zh.candidate_face(hit);
                assert!(hit.width() >= 44.0 && hit.height() == 44.0 && face.height() == 28.0);
                assert_eq!((face.left(), face.right()), (hit.left(), hit.right()));
                assert!(hit.contains_rect(face), "candidate face {face:?} escapes {hit:?}");
                assert!(hit.bottom() <= first_key_y, "candidate hit {hit:?} overlaps first key row at {first_key_y}");
            }
            assert!(cells.windows(2).all(|v| v[0].right() < v[1].left()));
            assert!((first_key_y + 5.0 * zh.key + 4.0 * zh.row_gap
                + zh.bottom - panel.bottom()).abs() < 0.001);
        }
        state.pinyin.clear();
        assert_eq!(SteamOskGeometry::measure(1.0, &state).total, en.total);
        let legacy = egui::Context::default();
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &legacy, crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault,
        );
        assert_eq!(overlay_height_for_ctx(&legacy, screen, 0.9, &state),
                   overlay_metrics(screen, 0.9, &state).0);
    }

    #[test]
    fn d03_launcher_backdrop_gutters_are_paint_only_and_track_either_dock() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(12.0, 20.0), vec2(1354.0, 762.0));
        for dock_top in [false, true] {
            let y = if dock_top { screen.top() - 25.0 } else { screen.bottom() - 214.0 };
            let panel = Rect::from_min_size(pos2(47.0, y), vec2(1284.0, 239.0));
            let visible = panel.intersect(screen);
            let left = Rect::from_min_max(pos2(screen.left(), visible.top()), pos2(visible.left(), visible.bottom()));
            let right = Rect::from_min_max(pos2(visible.right(), visible.top()), pos2(screen.right(), visible.bottom()));
            let clip = Rect::from_min_max(screen.min, pos2(screen.right() - 8.0, screen.bottom()));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_steam_launcher_osk_gutters(&p, screen, panel);
                // At a width with no exposed sides, there is nothing to tint.
                paint_steam_launcher_osk_gutters(&p, screen, screen);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let gutters: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == Color32::from_black_alpha(179) => {
                    Some((r.rect, s.clip_rect))
                }
                _ => None,
            }).collect();
            assert_eq!(gutters, vec![(left, clip), (right, clip)]);
        }
    }

    #[test]
    fn w08_steam_ime_paints_words_in_their_fixed_face_and_no_empty_hint() {
        fn labels(shape: &egui::Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Vec(children) => {
                    for child in children { labels(child, clip, out); }
                }
                egui::Shape::Text(text) if clip.contains(text.pos + 0.5 * text.galley.size()) => {
                    out.push((text.galley.job.text.clone(), clip));
                }
                _ => {}
            }
        }

        let ctx = m5_steam_context();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(12.0).family, w::font_semibold(12.0).family, w::font_bold(12.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
            ..Default::default()
        }));
        let mut state = OskState::local_draft();
        state.nav_sounds = false;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let sample = |state: &mut OskState, at: f64| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(at), ..Default::default() }, |ui| {
                let actions = draw_overlay(state, ui, &Theme::default(), 1.0, screen, at, "Done", OskInput::default());
                assert!(actions.is_empty());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let mut painted = Vec::new();
            for c in &out.shapes { labels(&c.shape, c.clip_rect, &mut painted); }
            painted
        };
        let first = Id::unique(("bp-osk-pinyin", 2usize));
        let _ = sample(&mut state, 1.0);
        state.allow_pinyin(true);
        let guide = aurora_default_pinyin_hint(true, "Done", super::super::input::swapped_ab());
        let empty = sample(&mut state, 1.25);
        assert!(empty.iter().any(|(s, _)| s == &i18n::steam_loc_or("#Key_Enter", "Enter")), "require a visible keyboard");
        assert!(!empty.iter().any(|(s, _)| s == t!("Pinyin · v = ü") || s == &guide));
        assert!(!state.last_caps.iter().any(|(id, _)| *id == first));

        preedit(&mut state, "nihao");
        let expected = state.pinyin.candidates()[0].to_owned();
        let _ = sample(&mut state, 1.4);
        state.focus.current = Some(first);
        // Sample the middle of a normal key pop. The word and its clip may
        // not shrink into the 28pt face or bleed into its extra touch margin.
        state.key_pop = Some((first, 1.5));
        let live = sample(&mut state, 1.57);
        let hit = state.last_caps.iter().find(|(id, _)| *id == first).unwrap().1;
        let clip = live.iter().find(|(s, _)| s == &expected).expect("engine candidate painted").1;
        let face = SteamOskGeometry::measure(1.0, &state).candidate_face(hit);
        assert_eq!((clip.right(), clip.top(), clip.bottom()), (face.right(), face.top(), face.bottom()));
        // The number has its own leading ink gutter inside that exact 28pt face.
        assert!(clip.left() > face.left() && clip.width() >= face.width() * 0.69);
        assert_eq!((clip.height(), hit.height()), (28.0, 44.0));

        state.cancel_preedit();
        preedit(&mut state, "fps"); // nonempty spelling, no dictionary result
        let unmatched = sample(&mut state, 1.8);
        assert!(unmatched.iter().any(|(s, _)| s == "fps"));
        assert!(!state.last_caps.iter().any(|(id, _)| *id == first));
        state.cancel_preedit();
        let empty_again = sample(&mut state, 2.0);
        assert!(!empty_again.iter().any(|(s, _)| s == &expected || s == "fps" || s == &guide || s == t!("Pinyin · v = ü")));
    }

    #[test]
    fn w29_search_field_uses_current_real_shell_in_top_bottom_auto_and_pinyin_scales() {
        let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(1920.0, 1080.0));
        let anchor = Rect::from_min_size(screen.min, vec2(1120.0, 58.0));
        for scale_pct in [100, 125, 150] {
            for position in [OskPositionMode::DockTop, OskPositionMode::DockBottom, OskPositionMode::AutoAvoidFocus] {
                for composing in [false, true] {
                    let ctx = m5_steam_context();
                    let prefs = OskPreferences { position, scale_pct, enabled_languages: vec![
                        OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin,
                    ], ..Default::default() };
                    ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));
                    let mut state = OskState::default();
                    state.apply_preferences(prefs);
                    state.prepare_overlay_preferences(&ctx);
                    state.allow_pinyin(composing);
                    // A foreign/stale underlying owner rectangle cannot change the live Search dock.
                    state.avoid_rect = Some(Rect::from_min_size(pos2(20.0, 900.0), vec2(200.0, 45.0)));
                    if composing { state.pinyin.push('n'); }
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let header=Rect::from_min_max(screen.min,pos2(screen.right(),anchor.bottom()));
                        let prior_field=state.field_rect;
                        let body=state.search_results_band(ui.ctx(),screen,1.42,header)
                            .expect("current Search body reserve");
                        assert_eq!(state.field_rect,prior_field,"body never owns the Search editor");
                        assert!(state.search_dock_frame.is_none(),"body never issues a dock receipt");
                        let field = state.prepare_search_field(ui.ctx(), screen, 1.42, anchor).expect("safe Search field");
                        let plan = state.search_dock_frame.expect("current frame dock");
                        let metrics = SteamOskGeometry::measure(
                            effective_steam_osk_scale(ui.ctx(), screen, 1.42, &state), &state);
                        assert_eq!(metrics.candidate_hit > 0.0, composing);
                        let shell = metrics.panel(screen, plan.top);
                        assert!(screen.contains_rect(field) && !field.intersect(shell).is_positive());
                        assert_eq!(state.field_rect, Some(field));
                        assert_eq!(plan.top, position == OskPositionMode::DockTop);
                        if plan.top {
                            assert_eq!(field.top(), shell.bottom());
                            assert_eq!(body.top(),field.bottom());
                        }else{
                            assert_eq!(field, anchor);
                            assert_eq!(body.bottom(),shell.top());
                        }
                        let visible=body.intersect(Rect::from_min_max(
                            pos2(screen.left(),header.bottom()),pos2(screen.right(),screen.bottom()-40.0)));
                        assert!(!visible.intersect(shell).is_positive()&&!visible.intersect(field).is_positive());
                        assert_eq!(state.take_current_search_dock(ui.ctx(), screen), Some(plan.top));
                        assert_eq!(state.take_current_search_dock(ui.ctx(), screen), None);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                }
            }
        }
    }

    #[test]
    fn w45_bottom_osk_150_percent_with_large_preference_keeps_live_candidate_and_keyboard_visible() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(720.0,480.0));
        let ctx=m5_steam_context();
        let prefs=OskPreferences {scale_pct:125,position:OskPositionMode::DockBottom,
            enabled_languages:vec![OskInputLanguage::ZhCnPinyin,OskInputLanguage::EnUsQwerty],
            ..Default::default()};
        ctx.data_mut(|data|data.insert_temp(Id::unique(OSK_PREFS_CTX_KEY),prefs.clone()));
        let mut state=w41_steam_fixture();
        state.apply_preferences(prefs);
        state.allow_pinyin(true);
        preedit(&mut state,"ni");
        assert!(state.composing());
        assert!(!state.pinyin.candidates().is_empty());
        assert!(SteamOskGeometry::measure(1.5,&state).total>screen.height());
        let mut fitted_panel=None;
        for now in [1.0,1.3] {
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(now),focused:true,..Default::default()},|ui|{
                let fit=effective_steam_osk_scale(ui.ctx(),screen,1.5,&state);
                let g=SteamOskGeometry::measure(fit,&state);
                let panel=g.panel(screen,false);
                assert!(screen.expand(0.05).contains_rect(panel));
                assert!(g.key>=paint::MIN_HIT_TARGET_PX && g.candidate_hit>=paint::MIN_HIT_TARGET_PX);
                assert!(panel.top()>=paint::MIN_HIT_TARGET_PX-0.05);
                assert_eq!(overlay_height_for_ctx(ui.ctx(),screen,1.5,&state),g.total);
                assert!(draw_overlay(&mut state,ui,&Theme::default(),1.5,screen,now,"Done",OskInput::default()).is_empty());
                fitted_panel=Some(panel);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        let panel=fitted_panel.unwrap();
        let first=state.last_caps.iter().find(|(id,_)|*id==Id::unique(("bp-osk-pinyin",2usize))).expect("visible real candidate").1;
        let bottom=state.last_caps.iter().find(|(id,_)|*id==Id::unique(("bp-osk-k",4usize,6usize))).expect("visible bottom Back").1;
        assert!(panel.expand(0.05).contains_rect(first) && panel.expand(0.05).contains_rect(bottom));
        assert!(first.bottom()<=bottom.top() && !first.intersect(bottom).is_positive());
        assert_eq!(state.prefs.scale_pct,125); // fitting is not a settings write
        let wide=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        assert_eq!(fit_steam_osk_height(wide,1.5,&state),1.5);
    }

    #[test]
    fn w29_search_dock_stamp_retires_and_tiny_shell_never_overlaps() {
        let ctx = m5_steam_context();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0));
        let anchor = Rect::from_min_size(screen.min, vec2(650.0, 40.0));
        let mut state = OskState::default();
        let prefs = OskPreferences { position: OskPositionMode::DockTop, ..Default::default() };
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));
        state.apply_preferences(prefs);
        let mut first = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(state.prepare_search_field(ui.ctx(), screen, 1.0, anchor).is_some());
        });
        crate::test_textures::finish_frame(&ctx, &mut first);
        let mut next = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert_eq!(state.take_current_search_dock(ui.ctx(), screen), None);
        });
        crate::test_textures::finish_frame(&ctx, &mut next);
        assert_eq!(search_field_outside_shell(screen, anchor, screen, true), None);
        let remainder = Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom()-10.0));
        let field = search_field_outside_shell(screen, anchor, remainder, true).unwrap();
        assert_eq!(field.height(), 10.0);
        assert!(!field.intersect(remainder).is_positive());
    }

    #[test]
    fn zoomed_steam_osk_avoids_field_and_sensitive_owner_suppresses_candidate_strip() {
        let screen = Rect::from_min_size(pos2(10.0, 20.0), vec2(1134.0, 720.0));
        let mut state = OskState::default();
        state.apply_preferences(OskPreferences { position: OskPositionMode::AutoAvoidFocus,
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin], ..Default::default() });
        state.allow_pinyin(true);
        state.pinyin.push('n');
        let g = SteamOskGeometry::measure(1.5, &state);
        assert_eq!(g.candidate_ink, 42.0);
        for (y, top) in [(48.0, false), (650.0, true)] {
            let field = Rect::from_min_size(pos2(100.0, y), vec2(220.0, 45.0));
            state.field_rect = Some(field);
            assert_eq!(g.dock_top(screen, &state), top);
            assert!(!g.panel(screen, top).intersects(field));
        }
        state.allow_pinyin(false);
        assert_eq!(state.allowed_layout_cycle(), vec![OskInputLanguage::EnUsQwerty]);
        assert_eq!(SteamOskGeometry::measure(1.5, &state).candidate_hit, 0.0);
        assert!(!state.composing());
    }

    #[test]
    fn m4_steam_osk_host_prediction_uses_same_live_state_geometry_as_paint() {
        let ctx = egui::Context::default();
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
        );
        let mut state = OskState::default();
        for pct in [75, 100, 125] {
            state.apply_preferences(OskPreferences {
                scale_pct: pct, position: OskPositionMode::AutoAvoidFocus,
                enabled_languages: vec![OskInputLanguage::ZhCnPinyin], ..Default::default()
            });
            for (width, height, zoom) in [(1353.0, 761.0, 1.42), (1134.0, 720.0, 1.5)] {
                let screen = Rect::from_min_size(pos2(10.0, 20.0), vec2(width, height));
                for preedit in [false, true] {
                    state.allow_pinyin(true);
                    state.pinyin.clear();
                    if preedit { state.pinyin.push('n'); }
                    for y in [screen.top() + 30.0, screen.bottom() - 75.0] {
                        state.field_rect = Some(Rect::from_min_size(pos2(100.0, y), vec2(220.0, 45.0)));
                        // Same state-aware geometry as draw_overlay, including
                        // the live preference scale and visible candidates.
                        let expected = SteamOskGeometry::measure(
                            effective_steam_osk_scale(&ctx, screen, zoom, &state), &state);
                        assert_eq!(overlay_dock_at_top_for_ctx(&ctx, screen, zoom, &state),
                            expected.dock_top(screen, &state));
                        assert_eq!(overlay_height_for_ctx(&ctx, screen, zoom, &state), expected.total);
                    }
                }
                // A protected owner clears composition; do not reserve the
                // now-invisible candidate geometry or take stale focus.
                state.allow_pinyin(false);
                let expected = SteamOskGeometry::measure(
                    effective_steam_osk_scale(&ctx, screen, zoom, &state), &state);
                assert_eq!(expected.candidate_hit, 0.0);
                assert_eq!(overlay_dock_at_top_for_ctx(&ctx, screen, zoom, &state),
                    expected.dock_top(screen, &state));
                assert_eq!(overlay_height_for_ctx(&ctx, screen, zoom, &state), expected.total);
            }
        }
    }

    #[test]
    fn w06_steam_osk_scale_master_modifier_width_and_wide_centering() {
        let mut state = OskState::default();
        let mut prev = 0.0;
        let screen = Rect::from_min_size(pos2(17.0, 7.0), vec2(1920.0, 1080.0));
        for pct in [75, 100, 125] {
            state.apply_preferences(OskPreferences { scale_pct: pct, ..Default::default() });
            state.master_bar = true;
            let g = SteamOskGeometry::measure(1.0, &state);
            assert!(g.total > prev && g.key >= 44.0 && g.utility == 0.0);
            prev = g.total;
            let p = g.panel(screen, false);
            assert_eq!(p.center().x, screen.center().x);
            assert_eq!(p.bottom(), screen.bottom());
        }
        let row = steam_osk_cells(0.0, 0.0, 1276.0, 44.0, 3.0,
            &[1.0; 13], &[(0, 0.094), (12, 0.117)]);
        assert!((row[0].width() - 1276.0 * 0.094).abs() < 0.001);
        assert!((row[12].width() - 1276.0 * 0.117).abs() < 0.001);
        assert_eq!(row[12].right(), 1276.0);
    }

    fn w41_steam_synthetic_frame(
        ctx: &egui::Context,
        state: &mut OskState,
        scale: f32,
        now: f64,
        events: Vec<egui::Event>,
        input: OskInput,
    ) -> (Vec<OverlayAction>, Vec<egui::epaint::ClippedShape>) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut input = Some(input);
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(now), events, ..Default::default() },
            |ui| {
                if let Some(input) = input.take() {
                    actions = draw_overlay(state, ui, &Theme::default(), scale, screen, now, "Done", input);
                }
            },
        );
        crate::test_textures::finish_frame(ctx, &mut out);
        (actions, out.shapes)
    }

    pub(super) fn w41_steam_fixture() -> OskState {
        OskState { instant_menus: true, nav_sounds: false, ..OskState::local_draft() }
    }

    pub(super) fn w41_cap_rect(state: &OskState, id: Id) -> Rect {
        state.last_caps.iter().find(|&&(key, _)| key == id).expect("published cap").1
    }

    fn w52_native_extended_edge(pos: Pos2, finger: u64, phase: egui::TouchPhase) -> Vec<egui::Event> {
        let mut events = match phase {
            egui::TouchPhase::Start => w18_osk_pointer_edge(pos, true),
            egui::TouchPhase::End => w18_osk_pointer_edge(pos, false),
            _ => vec![egui::Event::PointerMoved(pos)],
        };
        events.push(egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(finger), phase, pos, force: None,
        });
        events
    }

    fn w52_native_extended_fixture(ctx: &egui::Context, scale: f32, dock: OskPositionMode) -> OskState {
        let mut state = w41_steam_fixture();
        state.apply_preferences(OskPreferences { position: dock, scale_pct: (scale * 100.0) as u8,
            enabled_languages: vec![OskInputLanguage::EnUsQwerty], ..Default::default() });
        state.allow_pinyin(false);
        state.sync_target(Id::unique("w52-extended-owner"), "");
        let frame = |state: &mut OskState, time, events| {
            w41_steam_synthetic_frame(ctx, state, scale, time, events, OskInput::default()).0
        };
        assert!(frame(&mut state, 1.0, vec![]).is_empty());
        assert!(frame(&mut state, 1.1, vec![]).is_empty());
        let anchor = w41_cap_rect(&state, Id::unique(("bp-osk-k", 2usize, 1usize))).center();
        assert!(frame(&mut state, 1.2,
            w52_native_extended_edge(anchor, 7, egui::TouchPhase::Start)).is_empty());
        assert!(state.native_extended_touch.is_some(), "actual registered extended cap captures the original touch");
        assert!(frame(&mut state, 1.2 + EXTENDED_KEY_LONG_PRESS_SECS + 0.02, vec![]).is_empty());
        assert_eq!(state.extended_popup().unwrap().base_char, 'a');
        assert!(state.native_extended_touch.as_ref().unwrap().strip.is_some());
        state
    }

    #[test]
    fn w52_native_catalog_real_overlay_and_compact_faces_emit_the_visible_scalar() {
        use OskInputLanguage::*;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let id = |row, col| Id::unique(("bp-osk-k", row, col));
        for (lang, row, compact_col, overlay_col, plain, shifted) in [
            (DeDeQwertz, 1usize, 5usize, 6usize, 'z', 'Z'),
            (DeDeQwertz, 2, 9, 10, 'ö', 'Ö'),
            (FrFrAzerty, 0, 2, 2, 'é', '2'),
            (FrFrAzerty, 1, 0, 1, 'a', 'A'),
            (EsEsQwerty, 2, 9, 10, 'ñ', 'Ñ'),
            (EsEsQwerty, 0, 12, 12, '¡', '¿'),
            (DaDkQwerty, 2, 9, 10, 'æ', 'Æ'),
            (DaDkQwerty, 2, 10, 11, 'ø', 'Ø'),
            (NbNoQwerty, 2, 9, 10, 'ø', 'Ø'),
            (NbNoQwerty, 2, 10, 11, 'æ', 'Æ'),
            (SvSeQwerty, 2, 9, 10, 'ö', 'Ö'),
            (FiFiQwerty, 2, 10, 11, 'ä', 'Ä'),
            (DaDkQwerty, 1, 10, 11, 'å', 'Å'),
            (FiFiQwerty, 0, 4, 4, '4', '¤'),
            (EnUsDvorak, 1, 0, 1, '\'', '"'),
            (EnUsDvorak, 2, 1, 2, 'o', 'O'),
            (EnUsColemak, 1, 2, 3, 'f', 'F'),
            (EnUsColemak, 2, 7, 8, 'e', 'E'),
            (UkUa, 1, 11, 12, 'ї', 'Ї'),
            (UkUa, 1, 12, 13, 'ґ', 'Ґ'),
            (UkUa, 2, 1, 2, 'і', 'І'),
            (UkUa, 2, 10, 11, 'є', 'Є'),
            (ElGr, 1, 1, 2, 'ς', 'Σ'),
            (ElGr, 2, 1, 2, 'σ', 'Σ'),
            (ElGr, 2, 9, 10, '΄', '¨'),
        ] {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for (shift, expected) in [(false, plain), (true, shifted)] {
                    let prefs = OskPreferences { enabled_languages: vec![lang], current_layout: Some(lang), ..Default::default() };
                    let ctx = m5_steam_context();
                    let mut state = w41_steam_fixture();
                    state.allow_pinyin(false);
                    state.apply_preferences(prefs.clone());
                    state.sync_target(Id::unique("native-catalog-anonymous"), "");
                    let frame = |state: &mut OskState, at, events| {
                        w41_steam_synthetic_frame(&ctx, state, scale, at, events, OskInput::default())
                    };
                    frame(&mut state, 1.0, vec![]);
                    frame(&mut state, 1.1, vec![]);
                    if shift {
                        let cap = w41_cap_rect(&state, id(3usize, 0usize)).center();
                        assert!(frame(&mut state, 1.2, w18_osk_pointer_edge(cap, true)).0.is_empty());
                        assert!(frame(&mut state, 1.3, w18_osk_pointer_edge(cap, false)).0.is_empty());
                        assert!(state.shift);
                    }
                    let (_, shapes) = frame(&mut state, 1.4, vec![]);
                    assert_eq!(state.rows()[row].chars().nth(compact_col), Some(expected));
                    let hit = w41_cap_rect(&state, id(row, overlay_col));
                    assert!(screen.contains_rect(hit) && hit.is_positive());
                    assert!(state.last_caps.iter().all(|(_, r)| screen.contains_rect(*r) && r.is_positive()));
                    assert!(shapes.iter().any(|painted| matches!(&painted.shape,
                        egui::Shape::Text(text) if text.galley.job.text == expected.to_string()
                            && hit.contains(text.pos + text.galley.size() * 0.5))),
                        "{lang:?} {scale} real key {expected} must paint inside its hit");
                    assert!(frame(&mut state, 1.5, w18_osk_pointer_edge(hit.center(), true)).0.is_empty());
                    assert_eq!(frame(&mut state, 1.6, w18_osk_pointer_edge(hit.center(), false)).0,
                        [OverlayAction::Char(expected)]);
                    assert!(!state.composing());
                    assert!(frame(&mut state, 1.7, vec![]).0.is_empty());

                    // Actual compact native cap uses the same face matrix and
                    // click identity; the legacy sign-in style is unchanged.
                    let compact_ctx = egui::Context::default();
                    let mut compact = OskState::default();
                    compact.apply_preferences(prefs);
                    compact.shift = shift;
                    compact.nav_sounds = false;
                    let compact_screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 260.0));
                    let cap_id = compact.compact_cap_id(row, compact_col);
                    let mut draw = |at, events| {
                        let mut key = None;
                        let mut output = compact_ctx.run_ui(egui::RawInput {
                            screen_rect: Some(compact_screen), time: Some(at), events, ..Default::default()
                        }, |ui| key = draw_desktop(ui, &mut compact, &Theme::default(), "Done"));
                        crate::test_textures::finish_frame(&compact_ctx, &mut output);
                        key
                    };
                    assert!(draw(2.0, vec![]).is_none());
                    let rect = compact_ctx.read_response(cap_id).unwrap().rect;
                    assert!(compact_screen.contains_rect(rect) && rect.is_positive());
                    assert!(draw(2.1, w18_osk_pointer_edge(rect.center(), true)).is_none());
                    assert_eq!(draw(2.2, w18_osk_pointer_edge(rect.center(), false)), Some(Key::Char(expected)));
                }
            }
        }
    }

    #[test]
    fn w52_native_catalog_symbol_page_emits_shared_bracket_and_currency() {
        use OskInputLanguage::*;
        for lang in [DeDeQwertz, FrFrAzerty, EsEsQwerty, DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty] {
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            state.apply_preferences(OskPreferences {
                enabled_languages: vec![lang], current_layout: Some(lang), ..Default::default()
            });
            state.symbols = true;
            assert!(state.rows().iter().any(|row| row.contains('[')));
            assert!(state.rows().iter().any(|row| row.contains('€')));
            let nordic = matches!(lang, DaDkQwerty | NbNoQwerty | SvSeQwerty | FiFiQwerty);
            if nordic { assert!(state.rows().iter().any(|row| row.contains('$'))); }
            state.symbols = false;
            state.set_steam_extra_page(SteamExtraPage::Symbols);
            let frame = |state: &mut OskState, at, events| {
                w41_steam_synthetic_frame(&ctx, state, 1.42, at, events, OskInput::default()).0
            };
            frame(&mut state, 1.0, vec![]);
            frame(&mut state, 1.1, vec![]);
            let mut cases = vec![(0, 6, '['), (2, 6, '€')];
            if nordic { cases.push((2, 3, '$')); }
            for (i, (row, col, expected)) in cases.into_iter().enumerate() {
                let at = 1.2 + i as f64 * 0.2;
                let hit = w41_cap_rect(&state, SteamExtraPage::Symbols.key_id(row, col)).center();
                assert!(frame(&mut state, at, w18_osk_pointer_edge(hit, true)).is_empty());
                assert_eq!(frame(&mut state, at + 0.1, w18_osk_pointer_edge(hit, false)), [OverlayAction::Char(expected)]);
            }
        }
    }

    #[test]
    fn w52_alt_direct_symbol_pages_emit_visible_precomposed_and_punctuation() {
        use OskInputLanguage::*;
        for (lang, row, col, expected) in [
            (UkUa, 2usize, 0usize, 'ʼ'),
            (UkUa, 0, 3, '/'),
            (ElGr, 0, 0, 'ά'),
            (ElGr, 1, 3, 'Ί'),
            (ElGr, 2, 3, 'ΰ'),
            (ElGr, 2, 4, ';'),
            (ElGr, 2, 5, '·'),
        ] {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let prefs = OskPreferences { enabled_languages: vec![lang], current_layout: Some(lang), ..Default::default() };
                let ctx = m5_steam_context();
                // The strict extra-character painter requires a real glyph
                // cmap and ink. Bare egui's 0.37 default fonts omit U+037E
                // and U+0387, while the app's bundled Inter contains both
                // (and every tested scalar). Pin that production asset in
                // this fixture, never the machine's fonts or user theme.
                let mut fonts = egui::FontDefinitions::default();
                let default_fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                let faces: [(&str, &[u8], egui::FontFamily); 4] = [
                    ("alt-direct-regular", include_bytes!("../../../../crates/ui/assets/fonts/Inter-Regular.ttf"), egui::FontFamily::Proportional),
                    ("alt-direct-medium", include_bytes!("../../../../crates/ui/assets/fonts/Inter-Medium.ttf"), egui::FontFamily::Name("medium".into())),
                    ("alt-direct-semibold", include_bytes!("../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf"), egui::FontFamily::Name("semibold".into())),
                    ("alt-direct-bold", include_bytes!("../../../../crates/ui/assets/fonts/Inter-Bold.ttf"), egui::FontFamily::Name("bold".into())),
                ];
                for (name, bytes, family) in faces {
                    fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(bytes)));
                    fonts.families.entry(family).or_insert_with(|| default_fallback.clone()).insert(0, name.into());
                }
                fonts.families.entry(egui::FontFamily::Name("regular".into()))
                    .or_insert_with(|| default_fallback.clone()).insert(0, "alt-direct-regular".into());
                ctx.set_fonts(fonts.clone());
                let mut state = w41_steam_fixture();
                state.apply_preferences(prefs.clone());
                state.sync_target(Id::unique("alt-direct-symbol-anonymous"), "");
                state.set_steam_extra_page(SteamExtraPage::Symbols);
                let frame = |state: &mut OskState, at, events| {
                    w41_steam_synthetic_frame(&ctx, state, scale, at, events, OskInput::default())
                };
                frame(&mut state, 1.0, vec![]);
                let (_, shapes) = frame(&mut state, 1.1, vec![]);
                let id = SteamExtraPage::Symbols.key_id(row,col);
                let hit = w41_cap_rect(&state,id);
                assert!(hit.is_positive());
                assert!(shapes.iter().any(|painted| {
                    let egui::Shape::Text(t) = &painted.shape else { return false };
                    let ink = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                    t.galley.job.text == expected.to_string() && !t.galley.elided
                        && hit.contains(t.pos+t.galley.size()*0.5)
                        && ink.is_positive() && ink.is_finite()
                        && hit.contains_rect(ink) && painted.clip_rect.contains_rect(ink)
                }), "{lang:?} at {scale}: exact U+{:04X} visible inside its real cap", expected as u32);
                assert!(frame(&mut state,1.2,w18_osk_pointer_edge(hit.center(),true)).0.is_empty());
                assert_eq!(frame(&mut state,1.3,w18_osk_pointer_edge(hit.center(),false)).0,[OverlayAction::Char(expected)]);
                assert!(!state.composing());
                assert!(frame(&mut state,1.4,vec![]).0.is_empty());
                // The same flat 24 scalars occupy 4 compact rows of six.
                let mut compact = OskState::default();
                compact.apply_preferences(prefs);
                compact.symbols = true;
                compact.nav_sounds = false;
                let i = row*8+col;
                assert_eq!(compact.rows()[i/6].chars().nth(i%6),Some(expected));
                let cctx=egui::Context::default();
                cctx.set_fonts(fonts);
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(720.0,260.0));
                let cap=compact.compact_cap_id(i/6,i%6);
                let mut draw=|at,events|{
                    let mut result=None;
                    let mut output=cctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(at),events,..Default::default()},
                        |ui|result=draw_desktop(ui,&mut compact,&Theme::default(),"Done"));
                    crate::test_textures::finish_frame(&cctx, &mut output);
                    result
                };
                assert!(draw(2.0,vec![]).is_none());
                let rect=cctx.read_response(cap).unwrap().rect;
                assert!(screen.contains_rect(rect)&&rect.is_positive());
                assert!(draw(2.1,w18_osk_pointer_edge(rect.center(),true)).is_none());
                assert_eq!(draw(2.2,w18_osk_pointer_edge(rect.center(),false)),Some(Key::Char(expected)));
            }
        }
    }

    #[test]
    fn w52_alt_direct_missing_default_greek_glyph_has_honest_visible_codepoint_and_exact_action() {
        // Pinned epaint 0.37 default proportional/fallback cmap has neither
        // Greek punctuation scalar. Don't pretend its lookalike is the glyph.
        for (col, expected, label) in [(4usize, '\u{037e}', "U+037E"), (5, '\u{0387}', "U+0387")] {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let ctx = m5_steam_context();
                let mut state = w41_steam_fixture();
                state.apply_preferences(OskPreferences {
                    enabled_languages: vec![OskInputLanguage::ElGr],
                    current_layout: Some(OskInputLanguage::ElGr), ..Default::default()
                });
                state.sync_target(Id::unique("alt-direct-missing-symbol-anonymous"), "");
                state.set_steam_extra_page(SteamExtraPage::Symbols);
                let frame = |state: &mut OskState, at, events| {
                    w41_steam_synthetic_frame(&ctx, state, scale, at, events, OskInput::default())
                };
                assert!(frame(&mut state, 1.0, vec![]).0.is_empty());
                let (_, shapes) = frame(&mut state, 1.1, vec![]);
                let hit = w41_cap_rect(&state, SteamExtraPage::Symbols.key_id(2, col));
                assert!(hit.is_positive());
                assert!(shapes.iter().any(|painted| {
                    let egui::Shape::Text(t) = &painted.shape else { return false };
                    let ink = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                    t.galley.job.text == label && !t.galley.elided && ink.is_positive()
                        && hit.contains_rect(ink) && painted.clip_rect.contains_rect(ink)
                }), "exact fallback {label} at {scale}");
                assert!(!shapes.iter().any(|painted| matches!(&painted.shape,
                    egui::Shape::Text(t) if t.galley.job.text == expected.to_string()
                        && hit.contains(t.pos + t.galley.size() * 0.5))));
                assert!(frame(&mut state, 1.2, w18_osk_pointer_edge(hit.center(), true)).0.is_empty());
                assert_eq!(frame(&mut state, 1.3, w18_osk_pointer_edge(hit.center(), false)).0,
                    [OverlayAction::Char(expected)]);
                assert!(!state.composing());
                assert!(frame(&mut state, 1.4, vec![]).0.is_empty());
            }
        }
    }

    #[test]
    fn w52_native_catalog_layout_change_retires_old_touch_and_reopens_saved_default() {
        use OskInputLanguage::*;
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        let prefs = OskPreferences {
            enabled_languages: vec![DeDeQwertz, FrFrAzerty, EsEsQwerty],
            current_layout: Some(DeDeQwertz), ..Default::default()
        };
        state.apply_preferences(prefs.clone());
        state.sync_target(Id::unique("native-catalog-original-owner"), "");
        let frame = |state: &mut OskState, time, events| {
            w41_steam_synthetic_frame(&ctx, state, 1.42, time, events, OskInput::default()).0
        };
        frame(&mut state, 1.0, vec![]);
        frame(&mut state, 1.1, vec![]);
        let id = Id::unique(("bp-osk-k", 1usize, 1usize));
        let old = w41_cap_rect(&state, id);
        assert!(frame(&mut state, 1.2, w18_osk_pointer_edge(old.center(), true)).is_empty());
        state.switch_layout();
        assert_eq!(state.current_language(), FrFrAzerty);
        frame(&mut state, 1.3, vec![]);
        assert_eq!(old, w41_cap_rect(&state, id));
        assert!(frame(&mut state, 1.4, w18_osk_pointer_edge(old.center(), false)).is_empty());
        assert!(frame(&mut state, 1.5, w18_osk_pointer_edge(old.center(), true)).is_empty());
        assert_eq!(frame(&mut state, 1.6, w18_osk_pointer_edge(old.center(), false)), [OverlayAction::Char('a')]);
        state.switch_layout();
        assert_eq!(state.current_language(), EsEsQwerty);
        state.apply_preferences(prefs.clone());
        assert_eq!(state.current_language(), EsEsQwerty);
        state.reset_focus();
        state.sync_target(Id::unique("native-catalog-replacement-owner"), "");
        assert_eq!(state.current_language(), DeDeQwertz);
        assert_eq!(state.prefs.current_layout, Some(DeDeQwertz));
    }

    #[test]
    fn w52_alt_direct_layout_retires_old_held_touch_and_real_controller_writes_current_key_only() {
        use OskInputLanguage::*;
        let ctx=m5_steam_context();
        let mut state=w41_steam_fixture();
        let prefs=OskPreferences {
            enabled_languages:vec![EnUsDvorak,EnUsColemak,UkUa,ElGr],
            current_layout:Some(EnUsDvorak),..Default::default()
        };
        state.apply_preferences(prefs.clone());
        state.sync_target(Id::unique("alt-direct-original-owner"),"");
        let frame=|state:&mut OskState,at,events,input|w41_steam_synthetic_frame(&ctx,state,1.42,at,events,input).0;
        assert!(frame(&mut state,1.0,vec![],OskInput::default()).is_empty());
        assert!(frame(&mut state,1.1,vec![],OskInput::default()).is_empty());
        let id=Id::unique(("bp-osk-k",1usize,2usize)); // Dvorak comma/Colemak w/Ukrainian ц/Greek ς.
        for (i,(to,expected)) in [(EnUsColemak,'w'),(UkUa,'ц'),(ElGr,'ς'),(EnUsDvorak,',')].into_iter().enumerate(){
            let at=2.0+i as f64;
            let old=w41_cap_rect(&state,id);
            assert!(frame(&mut state,at,w18_osk_pointer_edge(old.center(),true),OskInput::default()).is_empty());
            let rev=state.native_layout_revision;
            state.switch_layout();
            assert_eq!(state.current_language(),to);
            assert_ne!(state.native_layout_revision,rev);
            assert!(frame(&mut state,at+0.1,vec![],OskInput::default()).is_empty());
            assert_eq!(old,w41_cap_rect(&state,id));
            assert!(frame(&mut state,at+0.2,w18_osk_pointer_edge(old.center(),false),OskInput::default()).is_empty());
            assert!(frame(&mut state,at+0.3,vec![],OskInput::default()).is_empty());
            state.focus.current=Some(id);
            state.set_confirm_down(true);
            // Secondary-face capable real controller keys deliver their primary
            // on the short A release, never both at press and release.
            assert!(frame(&mut state,at+0.4,vec![],OskInput{confirm:true,..Default::default()}).is_empty());
            state.set_confirm_down(false);
            assert_eq!(frame(&mut state,at+0.5,vec![],OskInput::default()),[OverlayAction::Char(expected)]);
            assert!(frame(&mut state,at+0.6,vec![],OskInput::default()).is_empty());
            assert_eq!(frame(&mut state,at+0.7,vec![],OskInput{x:true,..Default::default()}),[OverlayAction::Backspace]);
            assert!(frame(&mut state,at+0.8,vec![],OskInput::default()).is_empty());
            assert!(!state.composing());
        }
        state.reset_focus();
        state.sync_target(Id::unique("alt-new-owner"),"");
        assert_eq!(state.current_language(),EnUsDvorak);
        assert_eq!(state.prefs,prefs);
    }

    #[test]
    fn w52_nordic_layout_retires_touch_across_different_and_shared_matrices() {
        use OskInputLanguage::*;
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        let prefs = OskPreferences {
            enabled_languages: vec![DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty],
            current_layout: Some(DaDkQwerty), ..Default::default()
        };
        state.apply_preferences(prefs.clone());
        state.sync_target(Id::unique("nordic-original-owner"), "");
        let frame = |state: &mut OskState, time, events| {
            w41_steam_synthetic_frame(&ctx, state, 1.5, time, events, OskInput::default()).0
        };
        frame(&mut state, 1.0, vec![]);
        frame(&mut state, 1.1, vec![]);
        let id = Id::unique(("bp-osk-k", 2usize, 10usize));
        for (i, (to, expected)) in [(NbNoQwerty, 'ø'), (SvSeQwerty, 'ö'), (FiFiQwerty, 'ö'), (DaDkQwerty, 'æ')].into_iter().enumerate() {
            let at = 2.0+i as f64;
            let old = w41_cap_rect(&state, id);
            assert!(frame(&mut state, at, w18_osk_pointer_edge(old.center(), true)).is_empty());
            let revision = state.native_layout_revision;
            state.switch_layout();
            assert_eq!(state.current_language(), to);
            assert_ne!(state.native_layout_revision, revision);
            frame(&mut state, at+0.1, vec![]);
            assert_eq!(old, w41_cap_rect(&state, id));
            assert!(frame(&mut state, at+0.2, w18_osk_pointer_edge(old.center(), false)).is_empty());
            assert!(frame(&mut state, at+0.3, w18_osk_pointer_edge(old.center(), true)).is_empty());
            assert_eq!(frame(&mut state, at+0.4, w18_osk_pointer_edge(old.center(), false)), [OverlayAction::Char(expected)]);
            assert!(!state.composing());
        }
        state.reset_focus();
        state.sync_target(Id::unique("nordic-replacement-owner"), "");
        assert_eq!(state.current_language(), DaDkQwerty);
        assert_eq!(state.prefs,prefs);
    }

    #[test]
    fn w52_original_extended_touch_selects_a_real_visible_pill_once() {
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for dock in [OskPositionMode::DockTop, OskPositionMode::DockBottom] {
                let ctx = m5_steam_context();
                let mut state = w52_native_extended_fixture(&ctx, scale, dock);
                let strip = state.native_extended_touch.as_ref().unwrap().strip.as_ref().unwrap();
                let pos = strip.pills[1].center();
                assert_eq!(strip.variant(pos), Some(1));
                let chosen = state.extended_popup().unwrap().variants[1];
                let frame = |state: &mut OskState, time, events| {
                    w41_steam_synthetic_frame(&ctx, state, scale, time, events, OskInput::default()).0
                };
                assert!(frame(&mut state, 1.7,
                    w52_native_extended_edge(pos, 7, egui::TouchPhase::Move)).is_empty());
                assert_eq!(state.extended_popup().unwrap().selected, 1);
                assert_eq!(frame(&mut state, 1.8,
                    w52_native_extended_edge(pos, 7, egui::TouchPhase::End)), [OverlayAction::Char(chosen)]);
                assert!(state.extended_popup().is_none() && state.native_extended_touch.is_none());
                assert!(frame(&mut state, 1.9, vec![]).is_empty());
            }
        }
    }

    #[test]
    fn w52_extended_touch_revocation_keeps_original_release_inert() {
        for revoke in 0..6 {
            let ctx = m5_steam_context();
            let mut state = w52_native_extended_fixture(&ctx, 1.0, OskPositionMode::DockBottom);
            let pos = state.native_extended_touch.as_ref().unwrap().strip.as_ref().unwrap().pills[1].center();
            let mut events = vec![];
            let mut input = OskInput::default();
            match revoke {
                0 => events = w52_native_extended_edge(pos, 8, egui::TouchPhase::Start),
                1 => events.push(egui::Event::WindowFocused(false)),
                2 => { input.confirm = true; input.rt = true; }
                3 => { state.sync_target(Id::unique("w52-other-extended-owner"), ""); }
                4 => { input.back = true; }
                _ => { input.lt = true; input.rt = true; input.physical_triggers = [true, true]; }
            }
            assert!(w41_steam_synthetic_frame(&ctx, &mut state, 1.0, 1.7, events, input).0.is_empty());
            assert!(state.native_extended_touch.is_none());
            assert!(w41_steam_synthetic_frame(&ctx, &mut state, 1.0, 1.8,
                w52_native_extended_edge(pos, 7, egui::TouchPhase::End), OskInput::default()).0.is_empty());
        }
        let a = Rect::from_min_size(pos2(10.0, 10.0), vec2(20.0, 20.0));
        let b = a.translate(vec2(30.0, 0.0));
        let strip = NativeExtendedStrip::new(a.union(b),
            Rect::from_min_max(Pos2::ZERO, pos2(50.0, 40.0)), &[a, b]).unwrap();
        assert_eq!(strip.variant(a.center()), Some(0));
        assert_eq!(strip.variant(b.center()), None, "a partly clipped pill is not a live choice");
    }

    #[test]
    fn w53_steam_symbol_touch_late_release_matches_retained_threshold_frame() {
        use OskInputLanguage::EnUsQwerty;
        use egui::TouchPhase;
        let number = Id::unique(("bp-osk-k", 0usize, 1usize));
        let shift = Id::unique(("bp-osk-k", 3usize, 0usize));
        for scale in [1.0_f32, 1.42, 1.5] {
            for shift_taps in 0..=2 {
                // 0: short; 1: release at boundary; 2: late release; 3: retained threshold.
                for mode in 0..=3 {
                    let ctx = m5_steam_context();
                    let mut state = w41_steam_fixture();
                    state.apply_preferences(OskPreferences {
                        enabled_languages: vec![EnUsQwerty],
                        scale_pct: (scale * 100.0).round() as u8,
                        ..Default::default()
                    });
                    state.allow_pinyin(false);
                    state.sync_target(Id::unique("symbol-late-owner"), "");
                    let frame = |state: &mut OskState, now, events| {
                        w41_steam_synthetic_frame(&ctx, state, scale, now, events, OskInput::default()).0
                    };
                    assert!(frame(&mut state, 1.0, vec![]).is_empty());
                    assert!(frame(&mut state, 1.1, vec![]).is_empty());
                    let mut at = 1.2;
                    for _ in 0..shift_taps {
                        let pos = w41_cap_rect(&state, shift).center();
                        assert!(frame(&mut state, at, w18_osk_pointer_edge(pos, true)).is_empty());
                        assert!(frame(&mut state, at+0.08, w18_osk_pointer_edge(pos, false)).is_empty());
                        assert!(frame(&mut state, at+0.15, vec![]).is_empty());
                        at += 0.25;
                    }
                    assert_eq!(state.steam_shift_visual(), match shift_taps {
                        0 => SteamOskShiftVisual::Idle,
                        1 => SteamOskShiftVisual::OneShot,
                        _ => SteamOskShiftVisual::Locked,
                    });
                    let pos = w41_cap_rect(&state, number).center();
                    assert!(frame(&mut state, at, w52_native_extended_edge(pos, 7, TouchPhase::Start)).is_empty());
                    assert!(state.pointer_hold.is_some_and(|hold| hold.symbol_pointer.is_some()),
                        "actual painter must capture the dual-character press");
                    let mut actions = Vec::new();
                    let mut draft = String::new();
                    let mut emit = |state: &mut OskState, batch: Vec<OverlayAction>| {
                        for action in batch {
                            actions.push(action);
                            apply_overlay_action(state, &mut draft, action, None, false);
                        }
                    };
                    if mode == 3 {
                        let batch = frame(&mut state, at + LONG_PRESS_SECS, vec![]);
                        assert_eq!(batch.len(), 1, "retained threshold frame must fire once");
                        emit(&mut state, batch);
                        assert!(frame(&mut state, at + 0.6, vec![]).is_empty(), "never repeat");
                    }
                    let release_at = match mode { 0 => at+0.15, 1 => at+LONG_PRESS_SECS, _ => at+0.8 };
                    let batch = frame(&mut state, release_at, w52_native_extended_edge(pos, 7, TouchPhase::End));
                    if mode == 3 { assert!(batch.is_empty(), "release cannot replay the fired secondary"); }
                    emit(&mut state, batch);
                    let expected = if (mode == 0) == (shift_taps == 0) { '1' } else { '!' };
                    assert_eq!(actions, [OverlayAction::Char(expected)],
                        "mode={mode} Shift={shift_taps} scale={scale}");
                    assert_eq!(draft, expected.to_string());
                    assert_eq!(state.steam_shift_visual(), if shift_taps == 2 {
                        SteamOskShiftVisual::Locked
                    } else { SteamOskShiftVisual::Idle });
                    assert!(frame(&mut state, release_at+0.1, vec![]).is_empty());
                }
            }
        }
    }

    #[test]
    fn w53_steam_symbol_touch_late_release_rejects_retired_contact_and_face() {
        use OskInputLanguage::{EnUsQwerty as En, FrFrAzerty as Fr};
        use egui::{Event, TouchPhase};
        let number = Id::unique(("bp-osk-k", 0usize, 1usize));
        for retirement in 0..=10 {
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            state.apply_preferences(OskPreferences { enabled_languages: vec![En, Fr],
                current_layout: Some(En), ..Default::default() });
            state.allow_pinyin(false);
            state.sync_target(Id::unique("symbol-original-owner"), "");
            let frame = |state: &mut OskState, scale, now, events, input| {
                w41_steam_synthetic_frame(&ctx, state, scale, now, events, input).0
            };
            let idle = OskInput::default();
            assert!(frame(&mut state, 1.0, 1.0, vec![], idle).is_empty());
            assert!(frame(&mut state, 1.0, 1.1, vec![], idle).is_empty());
            let pos = w41_cap_rect(&state, number).center();
            assert!(frame(&mut state, 1.0, 1.2, w52_native_extended_edge(pos, 7, TouchPhase::Start), idle).is_empty());
            assert!(state.pointer_hold.is_some_and(|hold| hold.symbol_pointer.is_some()));
            let mut scale = 1.0;
            let mut release_finger = 7;
            match retirement {
                0 => {
                    assert_eq!(frame(&mut state, scale, 1.3, vec![], OskInput {back:true,..idle}),
                        [OverlayAction::Hide]);
                }
                1 => {
                    state.focus.current = Some(SteamExtraPage::Symbols.entry_id());
                    assert!(frame(&mut state, scale, 1.3, vec![], OskInput {confirm:true,..idle}).is_empty());
                    assert_eq!(state.steam_extra_page, SteamExtraPage::Symbols);
                }
                2 => {
                    state.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 0usize)));
                    assert!(frame(&mut state, scale, 1.3, vec![], OskInput {confirm:true,..idle}).is_empty());
                    assert_ne!(state.current_language(), En);
                }
                3 => {
                    state.sync_target(Id::unique("symbol-other-owner"), "");
                    assert!(frame(&mut state, scale, 1.3, vec![], idle).is_empty());
                }
                4 => {
                    let previous = w41_cap_rect(&state, number);
                    scale = 1.5;
                    state.apply_preferences(OskPreferences { enabled_languages: vec![En, Fr],
                        current_layout: Some(En), scale_pct: 150, ..Default::default() });
                    assert!(frame(&mut state, scale, 1.3, vec![], idle).is_empty());
                    assert_ne!(w41_cap_rect(&state, number), previous, "real geometry changed");
                }
                5 => {
                    assert!(frame(&mut state, scale, 1.3, vec![Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 12.0),
                        phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                        modifiers: egui::Modifiers::NONE,
                    }], idle).is_empty());
                }
                6 => {
                    let mut out = ctx.run_ui(egui::RawInput{time:Some(1.3),..Default::default()}, |_|{});
                    crate::test_textures::finish_frame(&ctx,&mut out);
                }
                7 => { release_finger = 8; }
                8 => {
                    assert!(frame(&mut state, scale, 1.3, vec![
                        Event::PointerMoved(pos2(0.0,0.0)), Event::PointerMoved(pos),
                    ], idle).is_empty());
                }
                9 => {
                    // The actual overlay is covered/disabled while the finger is still held.
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
                    let mut actions = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),
                        time:Some(1.3),..Default::default()}, |ui| {
                        ui.disable();
                        actions.extend(draw_overlay(&mut state, ui, &Theme::default(),
                            scale, screen, 1.3, "Done", idle));
                    });
                    crate::test_textures::finish_frame(&ctx,&mut out);
                    assert!(actions.is_empty());
                }
                _ => {
                    assert!(frame(&mut state, scale, 1.3, w52_native_extended_edge(pos, 7,
                        TouchPhase::Cancel), idle).is_empty());
                }
            }
            let released = frame(&mut state, scale, 2.0,
                w52_native_extended_edge(pos, release_finger, TouchPhase::End), idle);
            assert!(released.is_empty(), "retirement {retirement} cannot type: {released:?}");
            assert!(frame(&mut state, scale, 2.1, vec![], idle).is_empty());
        }
    }

    #[test]
    fn w52_screen_shift_cycles_independently_of_caps_on_real_keyboard() {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        state.apply_preferences(OskPreferences { enabled_languages: vec![OskInputLanguage::EnUsQwerty],
            ..Default::default() });
        state.allow_pinyin(false);
        state.sync_target(Id::unique("w52-shift-owner"), "");
        let mut now = 1.0;
        let frame = |state: &mut OskState, now: f64, events, input|
            w41_steam_synthetic_frame(&ctx, state, 1.0, now, events, input).0;
        assert!(frame(&mut state, now, vec![], OskInput::default()).is_empty());
        let mut tap = |state: &mut OskState, id| {
            now += 0.1;
            assert!(frame(state, now, vec![], OskInput::default()).is_empty());
            let pos = w41_cap_rect(state, id).center();
            now += 0.1;
            assert!(frame(state, now, w18_osk_pointer_edge(pos, true), OskInput::default()).is_empty());
            now += 0.1;
            frame(state, now, w18_osk_pointer_edge(pos, false), OskInput::default())
        };
        let shift = Id::unique(("bp-osk-k", 3usize, 0usize));
        let number = Id::unique(("bp-osk-k", 0usize, 1usize));
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Idle);
        assert!(tap(&mut state, shift).is_empty());
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::OneShot);
        assert!(tap(&mut state, shift).is_empty());
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Locked);
        let mut draft = String::new();
        for expected in ["!", "!!"] {
            let actions = tap(&mut state, number);
            assert_eq!(actions, [OverlayAction::Char('!')]);
            // Apply the emitted action through the existing editor, as a
            // launcher field does; it must not consume sticky Shift.
            apply_overlay_action(&mut state, &mut draft, actions[0], None, false);
            assert_eq!(draft, expected);
            assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Locked);
        }
        assert!(tap(&mut state, shift).is_empty());
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Idle);
        assert_eq!(tap(&mut state, number), [OverlayAction::Char('1')]);
        assert!(tap(&mut state, shift).is_empty());
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::OneShot);
        let actions = tap(&mut state, number);
        assert_eq!(actions, [OverlayAction::Char('!')]);
        apply_overlay_action(&mut state, &mut draft, actions[0], None, false);
        assert_eq!(draft, "!!!");
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Idle);
        assert!(tap(&mut state, shift).is_empty());
        assert!(tap(&mut state, shift).is_empty());
        let caps = state.caps;
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Locked);
        now += 0.1;
        assert!(frame(&mut state, now, vec![], OskInput { l3: true, ..Default::default() }).is_empty());
        assert_ne!(state.caps, caps);
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Locked);
        state.sync_target(Id::unique("w52-next-shift-owner"), "");
        assert_eq!(state.steam_shift_visual(), SteamOskShiftVisual::Idle);
        let mut protected = OskState::game_draft();
        assert!(!protected.steam_shift_cycle(&ctx));
        protected.toggle_screen_shift(false);
        protected.toggle_screen_shift(false);
        assert_eq!(protected.steam_shift_visual(), SteamOskShiftVisual::Idle);
    }

    fn w41_focus_fill(shape: &egui::Shape, rect: Rect) -> bool {
        match shape {
            egui::Shape::Rect(r) => r.fill == Color32::WHITE
                && r.rect.min.distance_sq(rect.min) < 0.01 && r.rect.max.distance_sq(rect.max) < 0.01,
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| w41_focus_fill(s, rect)),
            _ => false,
        }
    }

    #[test]
    fn w41_steam_pinyin_page_arrows_and_short_final_word_share_painted_focus() {
        let candidate = |slot: usize| Id::unique(("bp-osk-pinyin", slot));
        let a = OskInput { confirm: true, ..Default::default() };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            let mut time = 0.0;
            let mut frame = |state: &mut OskState, input| {
                time += 0.08;
                w41_steam_synthetic_frame(&ctx, state, scale, time, vec![], input)
            };
            frame(&mut state, OskInput::default());
            frame(&mut state, OskInput::default());
            preedit(&mut state, "a");
            assert!(state.pinyin.page_count() > 1);
            let next = candidate(7);
            state.focus.current = Some(next);
            let (out, shapes) = frame(&mut state, OskInput::default());
            assert!(out.is_empty());
            let g = SteamOskGeometry::measure(effective_steam_osk_scale(&ctx, screen, scale, &state), &state);
            let arrow = g.candidate_face(w41_cap_rect(&state, next));
            assert!(shapes.iter().any(|s| w41_focus_fill(&s.shape, arrow)), "next arrow at {scale}");

            while state.pinyin.page() < state.pinyin.page_count() {
                let old = state.pinyin.page();
                state.focus.current = Some(next);
                assert!(frame(&mut state, a).0.is_empty(), "paging is not text or Done");
                assert_eq!(state.pinyin.page(), old + 1);
            }
            let (out, shapes) = frame(&mut state, OskInput::default());
            assert!(out.is_empty());
            let words = state.pinyin.candidates();
            assert!(!words.is_empty());
            let last = candidate(words.len() + 1);
            assert_eq!(state.focus.current, Some(last));
            assert!(!state.focus.exists(next));
            let rect = g.candidate_face(w41_cap_rect(&state, last));
            assert!(shapes.iter().any(|s| w41_focus_fill(&s.shape, rect)), "final word at {scale}");
            let expected: Vec<_> = words.last().unwrap().chars().map(OverlayAction::Char).collect();
            assert_eq!(frame(&mut state, a).0, expected);
        }
    }

    #[test]
    fn w41_candidate_move_and_confirm_never_select_the_retargeted_word() {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        let frame = |state: &mut OskState, at, input| {
            w41_steam_synthetic_frame(&ctx, state, 1.42, at, vec![], input).0
        };
        frame(&mut state, 1.0, OskInput::default());
        frame(&mut state, 1.1, OskInput::default());
        preedit(&mut state, "a");
        let first = Id::unique(("bp-osk-pinyin", 2usize));
        let next = Id::unique(("bp-osk-pinyin", 3usize));
        state.focus.current = Some(first);
        assert!(frame(&mut state, 1.2, OskInput::default()).is_empty());
        assert_eq!(state.focus.current, Some(first));
        assert!(state.last_caps.iter().any(|&(id, _)| id == next), "next candidate was presented");
        assert!(frame(&mut state, 1.3, OskInput {
            dir: Some(Dir::Right), confirm: true, rt: true, ..Default::default()
        }).is_empty());
        assert!(state.composing());
        assert_ne!(state.focus.current, Some(first));
        assert_eq!(state.focus.current, Some(next));
        let word: Vec<_> = state.pinyin.candidates()[1].chars().map(OverlayAction::Char).collect();
        assert_eq!(frame(&mut state, 1.4, OskInput { confirm: true, ..Default::default() }), word);
    }

    #[test]
    fn w48_candidate_horizontal_prefers_visible_rail_over_touching_key_row() {
        let id = |slot: usize| Id::unique(("bp-osk-pinyin", slot));
        let band = Rect::from_min_size(pos2(60.0, 400.0), vec2(1200.0, 44.0));
        let layout = layout_candidate_bar(band, 3, 1.42);
        let first = id(2);
        let second = id(3);
        let last = id(4);
        let next = id(7);
        let key = Id::unique(("bp-osk-k", 0usize, 5usize));
        let key_rect = Rect::from_min_size(
            pos2(layout.candidate_rects[0].right(), band.bottom()), vec2(44.0, 44.0),
        );
        let caps = [
            (first, layout.candidate_rects[0]),
            (second, layout.candidate_rects[1]),
            (last, layout.candidate_rects[2]),
            (next, layout.next_btn),
            (key, key_rect),
        ];
        assert_eq!(keyboard_neighbor(&caps, Some(first), Dir::Right, Some(key)), Some(second));
        assert_eq!(keyboard_neighbor(&caps, Some(second), Dir::Left, Some(key)), Some(first));
        assert_eq!(keyboard_neighbor(&caps, Some(first), Dir::Left, Some(key)), Some(next));
        assert_eq!(keyboard_neighbor(&caps, Some(next), Dir::Right, Some(key)), Some(first));
        assert_eq!(keyboard_neighbor(&caps[1..], Some(second), Dir::Left, Some(key)), Some(next));
        assert_eq!(keyboard_neighbor(&caps[3..], Some(next), Dir::Right, Some(key)), Some(next));
        assert_eq!(keyboard_neighbor(&caps, Some(first), Dir::Down, Some(key)), Some(key));
    }

    #[test]
    fn w41_candidate_primary_release_needs_the_same_visible_hit_after_zoom() {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        let cap = Id::unique(("bp-osk-pinyin", 2usize));
        let frame = |state: &mut OskState, scale, at, events| {
            w41_steam_synthetic_frame(&ctx, state, scale, at, events, OskInput::default()).0
        };
        let edge = |pos, pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }];
        frame(&mut state, 1.25, 1.0, vec![]);
        frame(&mut state, 1.25, 1.1, vec![]);
        preedit(&mut state, "nihao");
        frame(&mut state, 1.25, 1.2, vec![]);
        let old = w41_cap_rect(&state, cap);
        assert!(frame(&mut state, 1.25, 1.3, edge(old.center(), true)).is_empty());
        frame(&mut state, 1.26, 1.4, vec![]);
        let current = w41_cap_rect(&state, cap);
        assert_ne!(old, current);
        assert!(current.contains(old.center()), "only layout continuity was lost");
        assert!(frame(&mut state, 1.26, 1.5, edge(old.center(), false)).is_empty());
        assert!(state.composing());
        let word: Vec<_> = state.pinyin.candidates()[0].chars().map(OverlayAction::Char).collect();
        assert!(frame(&mut state, 1.26, 1.6, edge(current.center(), true)).is_empty());
        assert_eq!(frame(&mut state, 1.26, 1.7, edge(current.center(), false)), word);
    }

    #[test]
    fn w52_candidate_same_geometry_spelling_aba_retires_old_mouse_release() {
        let ctx=m5_steam_context();
        let mut state=w41_steam_fixture();
        let cap=Id::unique(("bp-osk-pinyin",2usize));
        let frame=|state:&mut OskState,at,events|{
            w41_steam_synthetic_frame(&ctx,state,1.25,at,events,OskInput::default()).0
        };
        let edge=|pos,pressed|vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
            pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        frame(&mut state,1.0,vec![]);
        frame(&mut state,1.1,vec![]);
        preedit(&mut state,"shi");
        frame(&mut state,1.2,vec![]);
        let old=w41_cap_rect(&state,cap);
        let prior=state.pinyin.revision();
        assert!(frame(&mut state,1.3,edge(old.center(),true)).is_empty());
        assert!(state.pinyin.next_page()&&state.pinyin.prev_page());
        assert_eq!(state.pinyin.preedit(),"shi");
        assert_ne!(state.pinyin.revision(),prior);
        frame(&mut state,1.4,vec![]);
        assert_eq!(old,w41_cap_rect(&state,cap));
        assert!(frame(&mut state,1.5,edge(old.center(),false)).is_empty());
        assert_eq!(state.pinyin.preedit(),"shi");
        let expected:Vec<_>=state.pinyin.candidates()[0].chars().map(OverlayAction::Char).collect();
        assert!(frame(&mut state,1.6,edge(old.center(),true)).is_empty());
        assert_eq!(frame(&mut state,1.7,edge(old.center(),false)),expected);
    }

    #[test]
    fn w52_candidate_native_touch_requires_original_finger_and_fresh_pick() {
        use egui::{Event, TouchPhase};
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        let cap = Id::unique(("bp-osk-pinyin", 2usize));
        let frame = |state: &mut OskState, at, events, input| {
            w41_steam_synthetic_frame(&ctx, state, 1.25, at, events, input).0
        };
        let touch = |finger, phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(finger),
            phase, pos, force: None,
        };
        let edge = |pos, pressed| Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        frame(&mut state, 1.0, vec![], OskInput::default());
        frame(&mut state, 1.1, vec![], OskInput::default());
        preedit(&mut state, "nihao");
        frame(&mut state, 1.2, vec![], OskInput::default());
        let point = w41_cap_rect(&state, cap).center();
        let begin = |id| vec![touch(id, TouchPhase::Start, point), Event::PointerMoved(point), edge(point, true)];
        let end = |id| vec![touch(id, TouchPhase::End, point), edge(point, false)];
        assert!(frame(&mut state, 1.3, begin(7), OskInput::default()).is_empty());
        assert!(state.native_candidate_press.is_some(), "native candidate is captured");
        assert!(frame(&mut state, 1.4, end(8), OskInput { rt: true, ..Default::default() }).is_empty());
        assert_eq!(state.pinyin.preedit(), "nihao");
        assert!(state.native_candidate_press.is_none());

        assert!(frame(&mut state, 1.5, vec![touch(7, TouchPhase::End, point)], OskInput::default()).is_empty());
        assert!(frame(&mut state, 1.6, begin(9), OskInput::default()).is_empty());
        let outside = w41_cap_rect(&state, cap).right_bottom() + vec2(4.0, 4.0);
        assert!(frame(&mut state, 1.7, vec![
            touch(9, TouchPhase::Move, outside), touch(9, TouchPhase::Move, point),
        ], OskInput::default()).is_empty());
        assert!(frame(&mut state, 1.8, end(9), OskInput::default()).is_empty());
        assert_eq!(state.pinyin.preedit(), "nihao");

        let expected: Vec<_> = state.pinyin.candidates()[0].chars().map(OverlayAction::Char).collect();
        frame(&mut state, 1.9, vec![], OskInput::default());
        assert!(frame(&mut state, 2.0, begin(10), OskInput::default()).is_empty());
        assert_eq!(frame(&mut state, 2.1, end(10), OskInput::default()), expected);
    }

    #[test]
    fn w52_candidate_native_gate_rejects_changed_scope_without_projecting_a_word() {
        let view = Id::new(("synthetic-field", "ni", 1usize));
        let cap_id = Id::unique(("bp-osk-pinyin", 2usize));
        let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(100.0, 44.0));
        let clip = rect.expand(10.0);
        let scope = CapScope { eligible: true, clip, surface_clip: clip, passive_offset: None };
        let caps = [RenderedCap { id: cap_id, rect, op: KeyOp::Candidate(0),
            secondary_op: None, secondary_label: None, extended_base: None }];
        let at = rect.center();
        let event = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(3),
            id: egui::TouchId(4), phase, pos: at, force: None };
        let mut held = None;
        assert!(!guard_native_candidate_touch(&mut held, 1, view, &caps, scope, true,
            &[event(egui::TouchPhase::Start)], true, true, false, Some(cap_id), None));
        assert!(held.is_some());
        assert!(guard_native_candidate_touch(&mut held, 2, view.with("page changed"), &caps, scope, true,
            &[event(egui::TouchPhase::End)], false, false, true, None, Some(cap_id)));
        assert!(held.is_none());
        // No native touch is not an extra requirement on an ordinary mouse
        // click; the original projected geometry gate still decides it.
        assert!(!guard_native_candidate_touch(&mut held, 3, view, &caps, scope, true,
            &[], false, false, true, None, Some(cap_id)));
    }

    #[test]
    fn w41_emoji_last_page_has_only_current_clusters_and_no_gap_snap() {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        state.select_emoji_category(5);
        let frame = |state: &mut OskState, at, input| {
            w41_steam_synthetic_frame(&ctx, state, 1.5, at, vec![], input).0
        };
        for time in [1.0, 1.1] {
            frame(&mut state, time, OskInput::default());
        }
        let a = OskInput { confirm: true, ..Default::default() };
        state.focus.current = Some(emoji_page_id(true));
        assert!(frame(&mut state, 1.2, a).is_empty());
        assert_eq!(state.steam_emoji_page, 1);
        assert!(frame(&mut state, 1.3, OskInput::default()).is_empty());
        assert!(!state.focus.exists(emoji_page_id(true)));
        assert_eq!(state.focus.current, Some(emoji_page_id(false)));
        assert!(w41_cap_rect(&state, emoji_page_id(false)).is_positive());
        assert!(!state.focus.exists(EMOJI_FACES[0].id()));
        let id = EMOJI_DEV.id();
        let rect = w41_cap_rect(&state, id);
        let caps = [RenderedCap { id, rect, op: KeyOp::EmojiItem(EMOJI_DEV), secondary_op: None,
            secondary_label: None, extended_base: None }];
        let gap = pos2(rect.right() + 1.0, rect.center().y);
        assert!(find_key_at(&caps, gap, false).is_some(), "old proximity would pick a key");
        assert!(find_key_at(&caps, gap, true).is_none());
        assert_eq!(find_key_at(&caps, rect.center(), true).map(|cap| cap.id), Some(id));

        state.focus.current = Some(id);
        let cluster: Vec<_> = EMOJI_DEV.0.chars().map(OverlayAction::Char).collect();
        assert!(cluster.len() > 1);
        assert_eq!(frame(&mut state, 1.4, a), cluster);
        assert!(frame(&mut state, 1.5, OskInput { lb: true, rt: true, ..Default::default() }).is_empty());
        assert!(frame(&mut state, 1.6, OskInput { back: true, confirm: true, rt: true,
            ..Default::default() }).is_empty());
        assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
        assert_eq!(frame(&mut state, 1.7, OskInput { rt: true, ..Default::default() }),
            [OverlayAction::Submit], "an independent fresh Done still edits the actual owner");
    }

    #[test]
    fn w53_emoji_page_button_focus_stays_in_live_footer_after_touch_or_a() {
        let prev = emoji_page_id(false);
        let next = emoji_page_id(true);
        let done = SteamExtraPage::Emoji.done_id();
        let delete = Id::unique(("bp-osk-k", 0usize, 13usize));
        for touch in [false, true] {
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            state.select_emoji_category(5); // Faces has exactly two pages.
            let mut now = 1.0;
            let mut frame = |state: &mut OskState, scale, events, input| {
                now += 0.1;
                assert!(w41_steam_synthetic_frame(&ctx, state, scale, now, events, input).0.is_empty());
            };
            frame(&mut state, 1.0, vec![], OskInput::default());
            frame(&mut state, 1.0, vec![], OskInput::default());
            let old_next = w41_cap_rect(&state, next);
            let a = OskInput { confirm: true, ..Default::default() };
            if touch {
                let edge = |phase| w52_native_extended_edge(old_next.center(), 53, phase);
                frame(&mut state, 1.0, edge(egui::TouchPhase::Start), OskInput::default());
                assert_eq!(state.steam_emoji_page, 0, "touch down may not turn");
                frame(&mut state, 1.0, edge(egui::TouchPhase::End), OskInput::default());
            } else {
                state.focus.current = Some(next);
                frame(&mut state, 1.0, vec![], a);
            }
            assert_eq!(state.steam_emoji_page, 1);
            assert!(state.last_caps.is_empty(), "no old map at the turn");
            assert!(state.emoji_pointer_nav.is_none());
            frame(&mut state, 1.0, vec![], OskInput::default());
            assert_eq!(state.focus.current, Some(prev));
            assert!(!state.focus.exists(next));
            assert!(!state.last_caps.iter().any(|&(id, _)| id == next));
            let old_prev = w41_cap_rect(&state, prev);

            // Consecutive direction repeat ticks walk the live footer.
            for (dir, expected) in [
                (Dir::Left, done), (Dir::Left, delete),
                (Dir::Right, done), (Dir::Right, prev),
            ] {
                frame(&mut state, 1.0, vec![], OskInput { dir: Some(dir), ..Default::default() });
                assert_eq!(state.focus.current, Some(expected));
                assert_eq!(w41_cap_rect(&state, expected).center().y, old_prev.center().y);
                assert_eq!(state.steam_emoji_page, 1);
            }

            // Retain the same viewport and texture consumer across real re-layout.
            frame(&mut state, 1.5, vec![], OskInput::default());
            let new_prev = w41_cap_rect(&state, prev);
            assert_ne!(new_prev, old_prev);
            assert_eq!(state.focus.current, Some(prev));
            assert!(!state.focus.exists(next));
            if touch {
                // A late release over a real arrow is not a fresh press on it.
                let late = w52_native_extended_edge(new_prev.center(), 53, egui::TouchPhase::End);
                frame(&mut state, 1.5, late, OskInput::default());
                assert_eq!(state.steam_emoji_page, 1);
                assert!(state.emoji_pointer_nav.is_none());
            }
            assert_eq!(state.focus.current, Some(prev));
            frame(&mut state, 1.5, vec![], a);
            assert_eq!(state.steam_emoji_page, 0, "fresh A turns only the painted Prev");
            frame(&mut state, 1.5, vec![], OskInput::default());
            assert_eq!(state.focus.current, Some(next));
            assert!(w41_cap_rect(&state, next).is_positive());
            assert!(!state.focus.exists(prev));
        }
    }

    #[test]
    fn w52_global_osk_back_does_not_replay_after_closing_a_sublayer() {
        for scale in [0.85, 1.0, 1.25, 1.42, 1.5] {
            for emoji in [false, true] {
                let ctx = m5_steam_context();
                let mut state = w41_steam_fixture();
                let target = super::super::ChatTarget::Friend(42);
                state.sync_target(Id::unique(("bp-osk-chat", target)), "draft");
                if emoji {
                    state.select_emoji_category(EMOJI_OWNED_EMOTICONS);
                } else {
                    preedit(&mut state, "nihao");
                    state.focus.current = Some(Id::unique(("bp-osk-pinyin", 2usize)));
                }
                w41_steam_synthetic_frame(&ctx, &mut state, scale, 1.0, vec![], OskInput::default());

                let screen = Rect::from_min_size(pos2(23.0, 17.0), vec2(940.0, 610.0));
                let back = OskInput {
                    back: true,
                    confirm: true,
                    rt: true,
                    ..Default::default()
                };
                let assets = emoji.then_some(ChatOskAssets {
                    scope: Id::unique("synthetic-emoji-owner"),
                    inventory: Some((&[], &[])),
                });
                let mut passes = 0;
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(1.2), ..Default::default() },
                    |ui| {
                        let (actions, picked) = draw_overlay_for_chat(
                            &mut state, ui, &Theme::default(), scale, screen, 1.2, "Send", back, assets,
                        );
                        assert!(actions.is_empty(), "sublayer Back must consume the batch: {actions:?}");
                        assert!(picked.is_none());
                        if passes == 0 {
                            ui.ctx().request_discard("synthetic OSK re-layout after Back");
                        }
                        passes += 1;
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut output);
                assert!(passes >= 2, "the input was actually replayed");
                assert!(!state.composing());
                assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
                assert_ne!(state.focus.current, Some(submit_key_id()));
                if emoji {
                    assert!(state.owned_asset_view.is_none());
                    assert_eq!(state.focus.current, Some(SteamExtraPage::Emoji.entry_id()));
                }
                assert_eq!(
                    w41_steam_synthetic_frame(
                        &ctx, &mut state, scale, 1.3, vec![],
                        OskInput { back: true, ..Default::default() },
                    ).0,
                    [OverlayAction::Hide],
                    "a fresh Back may close the keyboard",
                );
            }
        }
    }

    #[test]
    fn w52_chat_back_owns_the_candidate_when_physical_editing_runs_first() {
        for escape in [false, true] {
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            let target = super::super::ChatTarget::Friend(42);
            let mut draft = "draft".to_owned();
            state.sync_target(Id::unique(("bp-osk-chat", target)), &draft);
            preedit(&mut state, "n");
            w41_steam_synthetic_frame(&ctx, &mut state, 1.5, 1.0, vec![], OskInput::default());
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(940.0, 610.0));
            let mut events = vec![egui::Event::Key {
                key: if escape { egui::Key::Escape } else { egui::Key::Backspace },
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }];
            if escape {
                events.push(egui::Event::Paste("must not enter the draft".to_owned()));
            }
            let mut ran = false;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.2), events, ..Default::default() },
                |ui| {
                    if std::mem::replace(&mut ran, true) {
                        return;
                    }
                    edit_chat_physical(&mut state, &mut draft, ui.ctx(), true, target);
                    let back = if escape {
                        ui.ctx().input(|i| i.events.iter().any(draft_escape_edge))
                    } else {
                        assert!(!state.composing(), "physical Backspace cleared the last syllable");
                        true
                    };
                    assert!(back);
                    let actions = draw_overlay(&mut state, ui, &Theme::default(), 1.5, screen, 1.2, "Send",
                        OskInput { back, rt: true, ..Default::default() });
                    assert!(actions.is_empty(), "Back is neither Send nor Hide: {actions:?}");
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert_eq!(draft, "draft");
            assert!(!state.composing());
        }
    }

    #[test]
    fn w52_chat_undo_retires_only_the_word_and_paste_is_never_overlay_submit() {
        use egui::{Event, Key, Modifiers, RawInput};
        use super::super::ChatTarget;
        for target in [ChatTarget::Friend(2), ChatTarget::Group(3, 4)] {
            let ctx = m5_steam_context();
            let mut state = OskState { instant_menus: true, nav_sounds: false, ..Default::default() };
            let mut draft = "甲e\u{301}👩‍💻\n乙".to_owned();
            let old = draft.clone();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            // Match the real launcher order: admit Pinyin for this owner
            // before binding/selecting. A policy change intentionally retires
            // older field selection; it is not a same-owner composition undo.
            state.configure_launcher_pinyin(false, false, true);
            state.sync_target(Id::unique(("bp-osk-chat", target)), &draft);
            let mut selected = None;
            let mut rendered = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(0.8),
                events: vec![Event::Key { key: Key::A, physical_key: None, pressed: true,
                    repeat: false, modifiers: Modifiers::COMMAND }],
                ..Default::default()
            }, |ui| {
                if selected.is_some() { return; }
                selected = Some(edit_chat_physical(&mut state, &mut draft, ui.ctx(), true, target));
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            assert_eq!(selected, Some((true, 0)));
            assert!(state.selected_all && state.pinyin_enabled);
            assert_eq!(draft, old);
            preedit(&mut state, "ni");
            assert!(state.selected_all && state.composing());
            assert!(w41_steam_synthetic_frame(&ctx, &mut state, 1.42, 1.0, vec![], OskInput::default()).0.is_empty());
            assert_eq!(state.pinyin.preedit(), "ni", "the visible word must exist before Undo");
            assert!(state.selected_all, "selection survived the same-owner opening frame");
            let selected_caret = state.caret;
            let mut undo = None;
            let mut rendered = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(1.2),
                events: vec![Event::Key { key: Key::Z, physical_key: None, pressed: true,
                    repeat: false, modifiers: Modifiers::COMMAND }],
                ..Default::default()
            }, |ui| {
                if undo.is_some() { return; }
                state.configure_launcher_pinyin(false, false, true);
                state.sync_target(Id::unique(("bp-osk-chat", target)), &draft);
                assert!(state.selected_all && state.composing());
                assert_eq!(edit_chat_physical(&mut state, &mut draft, ui.ctx(), true, target), (false, 0));
                assert!(!state.composing() && state.selected_all);
                assert_eq!(state.caret, selected_caret);
                assert!(ui.ctx().input(|i| i.events.is_empty()));
                undo = Some(draw_overlay(&mut state, ui, &Theme::default(), 1.42, screen, 1.2, "Send",
                    OskInput { rt: true, ..Default::default() }));
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            assert_eq!(undo, Some(vec![]));
            assert_eq!(draft, old);
            assert!(!state.composing());
            assert!(state.selected_all);
            assert_eq!(state.caret, selected_caret);

            let mut pasted = None;
            let mut rendered = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(1.4),
                events: vec![
                    Event::Paste("👩‍💻\r\n2\nSend\t\u{1b}".into()),
                    Event::Key { key: Key::Enter, physical_key: None, pressed: true,
                        repeat: false, modifiers: Modifiers::NONE },
                ],
                ..Default::default()
            }, |ui| {
                if pasted.is_some() { return; }
                let result = edit_chat_physical(&mut state, &mut draft, ui.ctx(), true, target);
                let actions = draw_overlay(&mut state, ui, &Theme::default(), 1.42, screen, 1.4, "Send",
                    OskInput { confirm: true, rt: true, ..Default::default() });
                pasted = Some((result, actions, ui.ctx().input(|i| i.events.is_empty())));
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            assert_eq!(pasted, Some(((true, 0), vec![], true)));
            assert_eq!(draft, "👩‍💻\n2\nSend");
            assert_eq!(state.caret, draft.chars().count());
            assert!(!state.selected_all);
        }
    }

    #[test]
    fn w52_chat_policy_transition_retires_old_selection_not_same_owner_word() {
        use super::super::ChatTarget;
        for target in [ChatTarget::Friend(2), ChatTarget::Group(3, 4)] {
            let mut state = OskState::default();
            let mut draft = "synthetic draft".to_owned();
            let original = draft.clone();
            let id = Id::unique(("bp-osk-chat", target));
            state.sync_target(id, &draft);
            apply_overlay_action(&mut state, &mut draft, OverlayAction::SelectAll, None, false);
            assert!(state.selected_all && !state.chinese_layout);

            // An actual change of policy invalidates the previous selection.
            state.configure_launcher_pinyin(false, false, true);
            assert!(!state.selected_all && state.pinyin_enabled);
            assert_eq!(draft, original);

            // A fresh selection after admission survives repeated same-owner
            // policy, binding, and preedit, until a real owner change.
            apply_overlay_action(&mut state, &mut draft, OverlayAction::SelectAll, None, false);
            preedit(&mut state, "ni");
            state.configure_launcher_pinyin(false, false, true);
            state.sync_target(id, &draft);
            assert!(state.selected_all && state.composing());
            assert_eq!(state.pinyin.preedit(), "ni");
            assert_eq!(state.caret, draft.chars().count());
            state.sync_target(Id::unique("different synthetic field"), &draft);
            assert!(!state.selected_all && !state.composing());
            assert_eq!(draft, original);
        }
    }

    #[test]
    fn w43_retired_osk_sublayer_cannot_hide_or_submit_the_replacement_editor() {
        let idle = OskInput::default;
        let confirm = OskInput { confirm: true, ..idle() };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (kind, scale) in [(0, 1.0), (1, 1.25), (2, 1.42), (0, 1.5), (1, 1.5), (2, 1.5)] {
            let ctx = m5_steam_context();
            let mut state = w41_steam_fixture();
            let frame = |state: &mut OskState, at, events, input| {
                w41_steam_synthetic_frame(&ctx, state, scale, at, events, input).0
            };
            let previous = String::from("fixture old");
            let replacement = String::from("fixture current");
            let field = |y| Rect::from_min_size(pos2(600.0, y), vec2(320.0, 44.0));
            state.apply_preferences(OskPreferences {
                position: OskPositionMode::AutoAvoidFocus,
                enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
                ..Default::default()
            });
            state.sync_target(Id::unique("w43-old-editor"), &previous);
            state.field_rect = Some(field(875.0));
            frame(&mut state, 1.0, vec![], idle());
            frame(&mut state, 1.1, vec![], idle());

            let mut contact = None;
            if kind == 1 {
                // A synthetic held controller A drives the production accent route.
                state.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 1usize)));
                state.set_confirm_down(true);
                assert!(frame(&mut state, 1.2, vec![], confirm).is_empty());
                assert!(frame(&mut state, 1.8, vec![], idle()).is_empty());
                assert!(state.extended_popup.is_some());
            } else {
                preedit(&mut state, "nihao");
                frame(&mut state, 1.2, vec![], idle());
                if kind == 2 {
                    // Select Emoji from the live Pinyin keyboard, not legacy emoji_mode.
                    state.focus.current = Some(SteamExtraPage::Emoji.entry_id());
                    assert!(frame(&mut state, 1.3, vec![], confirm).is_empty());
                    assert_eq!(state.steam_extra_page, SteamExtraPage::Emoji);
                    assert!(!state.composing());
                    // This host destroys its field before binding the replacement.
                    state.reset_focus();
                } else {
                    let cap = Id::unique(("bp-osk-pinyin", 2usize));
                    let pos = w41_cap_rect(&state, cap).center();
                    contact = Some(pos);
                    assert!(frame(&mut state, 1.3, vec![egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                            pressed: true, modifiers: egui::Modifiers::NONE }], idle()).is_empty());
                    assert!(state.composing());
                }
            }

            let next = Id::unique("w43-current-editor");
            state.sync_target(next, &replacement);
            state.field_rect = Some(field(75.0));
            let mut release = Vec::new();
            if let Some(pos) = contact {
                release.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed: false, modifiers: egui::Modifiers::NONE });
            }
            let stale = match kind {
                0 => OskInput { back: true, rt: true, confirm: true, ..idle() },
                1 => OskInput { rt: true, ..idle() },
                _ => OskInput { back: true, ..idle() },
            };
            assert!(frame(&mut state, 1.9, release, stale).is_empty(), "kind={kind} scale={scale}");
            assert_eq!(state.active_target, Some(next));
            assert_eq!(state.steam_extra_page, SteamExtraPage::Keyboard);
            assert!(!state.composing() && state.extended_popup.is_none());
            assert_eq!(state.caret, replacement.chars().count());
            assert_eq!((previous.as_str(), replacement.as_str()), ("fixture old", "fixture current"));

            // A fresh edge still reaches the new owner; the 150% shell stays
            // outside its newly published input rect rather than the old rect.
            assert!(frame(&mut state, 2.0, vec![], idle()).is_empty());
            let g = SteamOskGeometry::measure(effective_steam_osk_scale(&ctx, screen, scale, &state), &state);
            let panel = g.panel(screen, g.dock_top(screen, &state));
            assert!(!panel.intersect(field(75.0)).is_positive());
            let expected = if kind == 0 { OverlayAction::Submit } else { OverlayAction::Hide };
            let fresh = if kind == 0 { OskInput { rt: true, ..idle() } }
                else { OskInput { back: true, ..idle() } };
            assert_eq!(frame(&mut state, 2.1, vec![], fresh), [expected]);
        }
    }

    #[test]
    fn w43_native_exclusive_editor_keeps_its_original_b_cancel_on_rebind() {
        let ctx = m5_steam_context();
        let mut state = OskState { instant_menus: true, nav_sounds: false,
            ..OskState::owned_game_layer_draft() };
        state.sync_target(Id::unique("w43-native-fixture-a"), "fixture");
        preedit(&mut state, "nihao");
        w41_steam_synthetic_frame(&ctx, &mut state, 1.5, 1.0, vec![], OskInput::default());
        state.sync_target(Id::unique("w43-native-fixture-b"), "fixture");
        let actions = w41_steam_synthetic_frame(&ctx, &mut state, 1.5, 1.1, vec![],
            OskInput { back: true, rt: true, ..Default::default() }).0;
        assert_eq!(actions, [OverlayAction::Hide]);
    }

    #[test]
    fn w41_long_hold_on_reflowed_cap_retires_before_accent_and_b_still_cancels() {
        let ctx = m5_steam_context();
        let mut state = w41_steam_fixture();
        let frame = |state: &mut OskState, scale, at, input| {
            w41_steam_synthetic_frame(&ctx, state, scale, at, vec![], input).0
        };
        frame(&mut state, 1.0, 1.0, OskInput::default());
        frame(&mut state, 1.0, 1.1, OskInput::default());
        let id = Id::unique(("bp-osk-k", 2usize, 1usize));
        let old = w41_cap_rect(&state, id);
        state.focus.current = Some(id);
        state.set_confirm_down(true);
        assert!(frame(&mut state, 1.0, 1.2, OskInput { confirm: true, ..Default::default() }).is_empty());
        assert!(state.confirm_hold.is_some());
        assert!(frame(&mut state, 1.5, 1.8, OskInput::default()).is_empty());
        assert_ne!(w41_cap_rect(&state, id), old);
        assert!(state.confirm_hold.is_none() && !state.has_extended_popup());
        state.set_confirm_down(false);
        assert!(frame(&mut state, 1.5, 1.9, OskInput::default()).is_empty());

        let ctx = m5_steam_context();
        let mut owned = OskState { instant_menus: true, nav_sounds: false, ..OskState::owned_game_layer_draft() };
        w41_steam_synthetic_frame(&ctx, &mut owned, 1.5, 2.0, vec![], OskInput::default());
        preedit(&mut owned, "nihao");
        let b = OskInput { back: true, confirm: true, rt: true, ..Default::default() };
        assert_eq!(w41_steam_synthetic_frame(&ctx, &mut owned, 1.5, 2.1, vec![], b).0,
            [OverlayAction::Hide]);
        assert!(!owned.composing());
    }

    #[test]
    fn w06_steam_osk_candidate_click_outside_the_28_point_face_commits_once() {
        let ctx = m5_steam_context();
        let mut state = OskState::local_draft();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let cap = Id::unique(("bp-osk-pinyin", 2usize));
        for t in [1.0, 1.2] {
            m5_run_real_overlay(&ctx, &mut state, t, OskInput::default(), true);
        }
        assert!(!state.last_caps.iter().any(|(id, _)| *id == cap));
        preedit(&mut state, "nihao");
        let expected = state.pinyin.candidates()[0].to_string();
        m5_run_real_overlay(&ctx, &mut state, 1.24, OskInput::default(), true);
        let hit = state.last_caps.iter().find(|(id, _)| *id == cap).unwrap().1;
        let pos = pos2(hit.center().x, hit.top() + 3.0);
        assert!(hit.contains(pos) && !SteamOskGeometry::measure(1.0, &state).candidate_face(hit).contains(pos));
        let mut text = String::new();
        for (at, pressed) in [(1.30, true), (1.36, false)] {
            let mut actions = Vec::new();
            let events = vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }];
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(at), events,
                ..Default::default() }, |ui| {
                actions.extend(draw_overlay(&mut state, ui, &Theme::default(), 1.0, screen, at, "Done", OskInput::default()));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            for action in actions {
                assert_ne!(action, OverlayAction::Submit);
                let _ = apply_overlay_action(&mut state, &mut text, action, None, false);
            }
        }
        assert_eq!(text, expected);
        assert!(!state.composing());
    }

    #[test]
    fn osk_pinyin_bar_enforces_44px_touch_floor_at_1280x720() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for (s, master_bar) in [(0.67_f32, false), (1.0_f32, false), (0.67_f32, true), (1.0_f32, true)] {
            let mut state = OskState::default();
            state.pinyin_enabled = true;
            state.master_bar = master_bar;
            let (total_h, key_h, master_h, _, _) = overlay_metrics(screen, s, &state);
            assert!(
                master_h >= paint::MIN_HIT_TARGET_PX - 1e-3,
                "s={s} master_bar={master_bar}: master_h={master_h:.2} < 44px"
            );
            assert!(
                key_h >= paint::MIN_HIT_TARGET_PX - 1e-3,
                "s={s} master_bar={master_bar}: key_h={key_h:.2} < 44px"
            );
            assert!(
                total_h <= screen.height() * 0.55 + 0.5,
                "s={s} master_bar={master_bar}: total_h={total_h:.2} exceeded 55% screen height"
            );
        }
    }

    #[test]
    fn g11_owned_steam_panel_matches_dock_geometry_and_opacity_at_150_percent() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        for (opacity_pct, alpha) in [(92, 0.92), (100, 1.0)] {
            for top in [false, true] {
                let ctx = m5_steam_context();
                let prefs = OskPreferences { opacity_pct, ..Default::default() };
                ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));
                let mut state = OskState::owned_game_layer_draft();
                state.apply_preferences(prefs);
                let field = Rect::from_min_size(pos2(240.0, if top { 652.0 } else { 60.0 }), vec2(160.0, 28.0));
                state.avoid_rect = Some(field);
                let mut draw = |now| {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
                    };
                    let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
                    viewport.native_pixels_per_point = Some(1.5);
                    viewport.focused = Some(true);
                    let mut out = ctx.run_ui(raw, |ui| {
                        assert!(draw_overlay(&mut state, ui, &Theme::default(), 0.72, screen,
                            now, "Done", OskInput::default()).is_empty());
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    out
                };
                let _ = draw(1.0);
                let shown = draw(2.0);
                assert_eq!(shown.pixels_per_point, 1.5);
                assert_eq!(dock_at_top(&state, screen), top);
                let h = overlay_height_for_ctx(&ctx, screen, 0.72, &state);
                let width = OSK_PANEL_WIDTH_CSS * 0.72;
                let expected = Rect::from_min_size(
                    pos2(screen.center().x - width * 0.5, if top { 0.0 } else { screen.bottom() - h }),
                    vec2(width, h),
                );
                let fill = OskSkinColors::for_preset(state.theme_preset).shell_bg.gamma_multiply(alpha);
                let panels: Vec<_> = shown.shapes.iter().filter_map(|shape| {
                    let egui::Shape::Rect(r) = &shape.shape else { return None };
                    (r.rect.width() > width * 0.9 && r.rect.height() > h * 0.9).then_some((r.rect, r.fill))
                }).collect();
                assert!(panels.iter().any(|(rect, color)| *color == fill
                    && rect.min.distance(expected.min) < 0.05 && rect.max.distance(expected.max) < 0.05
                    && !rect.intersect(field).is_positive()
                ), "wanted {expected:?} {fill:?}, painted {panels:?}");
            }
        }
    }

    #[test]
    fn switch_layout_into_pinyin_clears_modifiers_and_composes_ceshi() {
        let mut state = OskState::owned_game_layer_draft();
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::EnUsQwerty, OskInputLanguage::ZhCnPinyin],
            ..Default::default()
        });
        state.allow_pinyin(true);
        // Switch to English, arm Shift + Caps + Ctrl + Alt, then switch back to Pinyin.
        state.switch_layout();
        assert!(!state.pinyin_enabled);
        state.shift = true;
        state.caps = true;
        state.ctrl = true;
        state.alt = true;

        state.switch_layout();
        assert!(state.pinyin_enabled);
        assert!(!state.shift && !state.caps && !state.ctrl && !state.alt);

        let mut out = Vec::new();
        for ch in "ceshi".chars() {
            compose(&mut state, OverlayAction::Char(ch), &mut out);
        }
        assert!(out.is_empty());
        assert_eq!(state.pinyin.preedit(), "ceshi");
        assert_eq!(state.pinyin.candidates().first().copied(), Some("测试"));

        compose(&mut state, OverlayAction::Submit, &mut out);
        let committed: String = out
            .into_iter()
            .filter_map(|a| match a {
                OverlayAction::Char(ch) => Some(ch),
                _ => None,
            })
            .collect();
        assert_eq!(committed, "测试");
        assert!(!state.composing());
    }

    #[test]
    fn owned_game_layer_b_cancels_during_pinyin_preedit_and_extended_popup() {
        let ctx = m5_steam_context();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut state = OskState::owned_game_layer_draft();
        state.instant_menus = true;
        state.nav_sounds = false;
        state.allow_pinyin(true);
        m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true);
        preedit(&mut state, "ceshi");
        assert!(state.composing());
        let actions = m5_run_real_overlay(&ctx, &mut state, 1.1, OskInput { back: true, rt: true, ..Default::default() }, true);
        assert_eq!(actions, vec![OverlayAction::Hide]);
        assert!(!state.composing());
        assert!(state.focus.current.is_none());

        // B also closes immediately while an extended accented-character popup is open.
        let mut state = OskState::owned_game_layer_draft();
        state.instant_menus = true;
        state.nav_sounds = false;
        state.allow_pinyin(false);
        m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true);
        let anchor = Id::unique(("bp-osk-k", 2usize, 1usize));
        assert!(state.open_extended_popup(anchor, Rect::from_min_size(pos2(100.0, 520.0), vec2(60.0, 44.0)), 'a'));
        assert!(state.extended_popup().is_some());
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.2), focused: true, ..Default::default() }, |ui| {
            actions = draw_overlay(&mut state, ui, &Theme::default(), 1.0, screen, 1.2, "Insert text", OskInput { back: true, ..Default::default() });
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(actions, vec![OverlayAction::Hide]);
        assert!(state.extended_popup().is_none());
    }

    #[test]
    fn w40_scaled_owned_draft_cancel_and_same_label_reopen() {
        use OverlayAction::{Backspace, CaretLeft, CaretRight, Char, Hide};

        for ppp in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = m5_steam_context();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
            let theme = Theme::default();
            let mut state = OskState::owned_game_layer_draft();
            state.nav_sounds = false;
            let label = "名字";
            let first = Id::unique(("w40-draft", 1, label));
            let second = Id::unique(("w40-draft", 2, label));
            assert_ne!(first, second);

            let draw = |state: &mut OskState, now, input| {
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
                };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                let mut input = Some(input);
                let mut actions = Vec::new();
                let mut frame = ctx.run_ui(raw, |ui| {
                    if let Some(input) = input.take() {
                        actions = draw_overlay(state, ui, &theme, 1.0, screen, now, label, input);
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                actions
            };

            let mut first_draft = "原名".to_owned();
            state.sync_target(first, &first_draft);
            assert!(draw(&mut state, 1.0, OskInput::default()).is_empty());
            assert!(draw(&mut state, 1.3, OskInput::default()).is_empty());
            preedit(&mut state, "nihao");
            assert!(state.composing());
            assert!(draw(&mut state, 1.4, OskInput::default()).is_empty());
            let back = OskInput { back: true, rt: true, confirm: true, ..Default::default() };
            let cancelled = draw(&mut state, 1.5, back);
            assert_eq!(cancelled, [Hide], "scale {ppp}: B must beat word selection and RT");
            let result = apply_overlay_action(&mut state, &mut first_draft, cancelled[0], None, false);
            assert!(result.hide && !result.submitted && !result.changed);
            assert_no_pending_input(&state);
            assert_eq!(first_draft, "原名");

            // Another owner with the same label starts from its own text.
            // The synthetic fixture puts the caret through both observable clusters.
            let mut second_draft = "甲\u{1f469}\u{200d}\u{1f4bb}e\u{301}乙".to_owned();
            state.sync_target(second, &second_draft);
            assert_eq!(state.active_target, Some(second));
            assert_eq!(state.caret, 7);
            assert!(draw(&mut state, 2.0, OskInput::default()).is_empty());
            assert!(draw(&mut state, 2.3, OskInput::default()).is_empty());
            assert!(!state.last_caps.is_empty(), "scale {ppp}: use visible production caps");
            let left = OskInput { lb: true, ..Default::default() };
            let right = OskInput { rb: true, ..Default::default() };
            let erase = OskInput { x: true, rt: true, ..Default::default() };
            let space = OskInput { y: true, ..Default::default() };
            for (i, (input, expected, caret)) in [
                (left, CaretLeft, 6), (left, CaretLeft, 4), (erase, Backspace, 1),
                (right, CaretRight, 3), (erase, Backspace, 1), (space, Char(' '), 2),
            ].into_iter().enumerate() {
                let actions = draw(&mut state, 2.4 + i as f64 * 0.1, input);
                assert_eq!(actions, [expected], "scale {ppp}, input {i}");
                let result = apply_overlay_action(&mut state, &mut second_draft, actions[0], None, false);
                assert!(!result.submitted && !result.hide);
                assert_eq!(state.caret, caret, "scale {ppp}, input {i}");
            }
            assert_eq!((first_draft.as_str(), second_draft.as_str()), ("原名", "甲 乙"));
        }
    }

    #[test]
    fn g11_draft_roi_height_matches_drawn_panel_on_1080p_scaled_and_720p_with_pinyin() {
        // Verify overlay_height_for_ctx (which anchors game_keyboard's draft_roi /
        // draft_band) matches the exact painted OSK panel height in draw_overlay
        // across Odin 3 1080p @ 1.3x scale (s = 1.7665, ppp = 1.0) and 720p @ 1.5x,
        // both idle and with active Pinyin preedit ("da").
        let cases = [
            (Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)), 1.7665_f32, 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), 1.0_f32, 1.5_f32),
        ];
        for (screen, s, ppp) in cases {
            let ctx = m5_steam_context();
            let mut state = OskState::owned_game_layer_draft();
            state.instant_menus = true;
            state.nav_sounds = false;
            state.apply_preferences(OskPreferences {
                enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                scale_pct: 100,
                opacity_pct: 100,
                ..Default::default()
            });
            state.allow_pinyin(true);

            let run_and_panel_h = |st: &mut OskState, now: f64| -> (f32, Option<f32>) {
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    focused: true,
                    ..Default::default()
                };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                let mut reported = 0.0;
                let mut out = ctx.run_ui(raw, |ui| {
                    reported = overlay_height_for_ctx(ui.ctx(), screen, s, st);
                    let _ = draw_overlay(st, ui, &Theme::default(), s, screen, now, "Insert text", OskInput::default());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                fn find_shell_h(shape: &egui::Shape, min_w: f32) -> Option<f32> {
                    match shape {
                        egui::Shape::Rect(r) if r.fill == SpOskPalette::SHELL && r.rect.width() > min_w => {
                            Some(r.rect.height())
                        }
                        egui::Shape::Vec(children) => children.iter().find_map(|c| find_shell_h(c, min_w)),
                        _ => None,
                    }
                }
                let painted_h = out.shapes.iter().find_map(|item| find_shell_h(&item.shape, screen.width() * 0.6));
                (reported, painted_h)
            };

            // Warmup sizing pass (egui::Area sizes itself invisibly on frame 1), then settled idle frame
            let _ = run_and_panel_h(&mut state, 1.0);
            let (idle_reported, idle_painted) = run_and_panel_h(&mut state, 1.1);
            let idle_painted = idle_painted.expect("painted Steam OSK shell backdrop on settled idle frame");
            assert!(
                (idle_reported - idle_painted).abs() < 0.05,
                "idle draft_roi inset ({idle_reported}) must match painted OSK height ({idle_painted}) at {screen:?} s={s}"
            );

            // Active Pinyin preedit ("da") expands candidate strip deterministically
            preedit(&mut state, "da");
            let (zh_reported, zh_painted) = run_and_panel_h(&mut state, 1.2);
            let zh_painted = zh_painted.expect("painted Steam OSK shell backdrop with Pinyin candidate bar");
            assert!(zh_reported > idle_reported);
            assert!(
                (zh_reported - zh_painted).abs() < 0.05,
                "composing draft_roi inset ({zh_reported}) must match painted OSK height ({zh_painted}) at {screen:?} s={s}"
            );

            // Clearing preedit returns flush to idle height
            state.cancel_preedit();
            let (after_reported, after_painted) = run_and_panel_h(&mut state, 1.3);
            let after_painted = after_painted.expect("painted Steam OSK shell backdrop after clearing preedit");
            assert!((after_reported - idle_reported).abs() < 0.05);
            assert!((after_reported - after_painted).abs() < 0.05);
        }
    }

    #[test]
    fn g11_en_pinyin_rapid_toggle_is_atomic_and_beats_competing_shortcuts() {
        let ctx = m5_steam_context();
        let mut state = OskState::owned_game_layer_draft();
        state.instant_menus = true;
        state.nav_sounds = false;
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            ..Default::default()
        });
        state.allow_pinyin(true);
        let lang_id = Id::unique(("bp-osk-k", 4usize, 1usize));
        assert!(state.pinyin_enabled);

        // Settle initial frame
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true).is_empty());

        // Rapidly toggle Pinyin -> EN -> Pinyin -> EN -> Pinyin across consecutive frames
        // while injecting competing same-frame shortcuts (X/Y/RT/LB) and held confirm state.
        let mut t = 1.05;
        let expected_seq = [false, true, false, true];
        for &expect_pinyin in &expected_seq {
            if state.pinyin_enabled {
                preedit(&mut state, "da");
                assert!(state.composing());
            }
            state.focus.current = Some(lang_id);
            state.set_confirm_down(true);
            let actions = m5_run_real_overlay(
                &ctx,
                &mut state,
                t,
                OskInput { confirm: true, x: true, y: true, rt: true, lb: true, ..Default::default() },
                true,
            );
            assert!(actions.is_empty(), "rapid ToggleLang must not leak actions: {actions:?}");
            assert_eq!(state.pinyin_enabled, expect_pinyin);
            assert!(!state.composing());
            assert!(!state.confirm_down);
            assert!(state.confirm_hold.is_none());
            assert!(!state.shift && !state.ctrl && !state.alt);
            t += 0.02;
            // Render a settle frame to rebuild caps under the new layout
            assert!(m5_run_real_overlay(&ctx, &mut state, t, OskInput::default(), true).is_empty());
            t += 0.02;
        }

        // Verify EN mode emits literal ASCII immediately after switching from Pinyin
        state.focus.current = Some(lang_id);
        assert!(m5_run_real_overlay(&ctx, &mut state, t, OskInput { confirm: true, ..Default::default() }, true).is_empty());
        assert!(!state.pinyin_enabled);
        t += 0.02;
        assert!(m5_run_real_overlay(&ctx, &mut state, t, OskInput::default(), true).is_empty());
        t += 0.02;
        state.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 3usize))); // 'd'
        let en_actions = m5_run_real_overlay(&ctx, &mut state, t, OskInput { confirm: true, ..Default::default() }, true);
        assert_eq!(en_actions, vec![OverlayAction::Char('d')]);
        assert!(!state.composing());
    }

    #[test]
    fn g11_pinyin_da_candidate_commit_and_rapid_confirm_tap_produce_da_hanzi() {
        let ctx = m5_steam_context();
        let mut state = OskState::owned_game_layer_draft();
        state.instant_menus = true;
        state.nav_sounds = false;
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            ..Default::default()
        });
        state.allow_pinyin(true);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput::default(), true).is_empty());

        let key_d = Id::unique(("bp-osk-k", 2usize, 3usize));
        let key_a = Id::unique(("bp-osk-k", 2usize, 1usize));
        // Rapid confirm_down taps on 'd' then 'a' (before a release frame is polled)
        // must never drop 'd' when confirm_hold transitions to 'a'.
        state.focus.current = Some(key_d);
        state.set_confirm_down(true);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.10, OskInput { confirm: true, ..Default::default() }, true).is_empty());
        state.focus.current = Some(key_a);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.14, OskInput { confirm: true, ..Default::default() }, true).is_empty());
        // Release confirm_down to commit 'a'
        state.set_confirm_down(false);
        assert!(m5_run_real_overlay(&ctx, &mut state, 1.18, OskInput::default(), true).is_empty());
        assert_eq!(state.demo_composition(), Some(("da", 1)));
        assert_eq!(state.pinyin.candidates().first().copied(), Some("打"));

        // Commit candidate #1 ("打") via RT (Pick 1st) without prematurely submitting the draft
        let committed = m5_run_real_overlay(&ctx, &mut state, 1.24, OskInput { rt: true, ..Default::default() }, true);
        let text: String = committed
            .iter()
            .filter_map(|a| match a {
                OverlayAction::Char(ch) => Some(*ch),
                _ => None,
            })
            .collect();
        assert_eq!(text, "打");
        assert!(!committed.contains(&OverlayAction::Submit));
        assert!(!state.composing());

        // Subsequent RT on empty preedit submits cleanly
        let submit = m5_run_real_overlay(&ctx, &mut state, 1.30, OskInput { rt: true, ..Default::default() }, true);
        assert_eq!(submit, vec![OverlayAction::Submit]);
    }

    #[test]
    fn g11_ingame_b_cancel_dismisses_during_preedit_slidein_and_returns_clean_focus() {
        let ctx = m5_steam_context();
        let mut state = OskState::owned_game_layer_draft();
        state.instant_menus = false; // exercise real 160ms slide-in animation
        state.nav_sounds = false;
        state.apply_preferences(OskPreferences {
            enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
            ..Default::default()
        });
        state.allow_pinyin(true);

        // During slide-in animation (now = 1.0, progress = 0.0 -> !armed), single B
        // on an owned game-layer draft must still dismiss immediately and return focus.
        let actions = m5_run_real_overlay(&ctx, &mut state, 1.0, OskInput { back: true, rt: true, ..Default::default() }, true);
        assert_eq!(actions, vec![OverlayAction::Hide]);
        assert!(state.focus.current.is_none());
        assert!(!state.composing());

        // Reopen, settle animation, type "da" preedit, then single B cancels everything
        // and resets focus so reopening starts cleanly on home key 'g'.
        assert!(m5_run_real_overlay(&ctx, &mut state, 2.0, OskInput::default(), true).is_empty());
        assert!(m5_run_real_overlay(&ctx, &mut state, 2.2, OskInput::default(), true).is_empty());
        preedit(&mut state, "da");
        assert!(state.composing());
        let cancel = m5_run_real_overlay(&ctx, &mut state, 2.25, OskInput { back: true, ..Default::default() }, true);
        assert_eq!(cancel, vec![OverlayAction::Hide]);
        assert!(!state.composing());
        assert!(state.focus.current.is_none());
        assert!(state.opened_at.is_none());

        // Reopen starts cleanly at home key 'g' (row 2, col 5)
        assert!(m5_run_real_overlay(&ctx, &mut state, 3.0, OskInput::default(), true).is_empty());
        assert!(m5_run_real_overlay(&ctx, &mut state, 3.2, OskInput::default(), true).is_empty());
        assert_eq!(state.focus.current, Some(Id::unique(("bp-osk-k", 2usize, 5usize))));
    }
}

#[cfg(test)]
#[test]
fn w19_nav_policy_osk_same_frame_and_local_silence() {
    use super::nav_sound::{self, Cue, PlaybackPolicy};
    let ctx = egui::Context::default();
    super::steam_skin_switch::publish_active_skin(
        &ctx, super::steam_skin_switch::ActiveSkin::SteamGameMode,
    );
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
    let allowed = PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
        system_muted: false, volume_percent: Some(60) };
    let mut all_cues = Vec::new();
    for (case, (enabled, policy)) in [(false, allowed), (true, PlaybackPolicy::SILENT), (true, allowed)].into_iter().enumerate() {
        let mut state = OskState::default();
        state.nav_sounds = enabled;
        state.apply_preferences(OskPreferences { position: OskPositionMode::DockBottom,
            key_hover_haptics: false, ..Default::default() });
        let mut back = OskInput::default();
        back.handle_press(super::input::Press::B, false);
        let start = 2.0 + case as f64;
        let (_, cues) = nav_sound::record_test_cues(|| {
            let frame = |state: &mut OskState, now: f64, input: OskInput,
                         disabled: bool, clipped: bool, duplicate: bool| {
                let mut pending = Some(input);
                let mut outcome = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
                }, |ui| {
                    let _frame = nav_sound::input_frame(ui.ctx());
                    nav_sound::set_input_policy(ui.ctx(), policy);
                    egui::CentralPanel::default().show(ui, |ui| {
                        if disabled { ui.disable(); }
                        if clipped {
                            ui.set_clip_rect(Rect::from_min_size(screen.min, vec2(screen.width(), 65.0)));
                        }
                        if let Some(input) = pending.take() {
                            let actions = draw_overlay(state, ui, &Theme::default(), 1.0,
                                screen, now, "Done", input);
                            if duplicate {
                                assert_eq!(actions, vec![OverlayAction::Hide]);
                                // The actual Hide must already have claimed Back
                                // when allowed; a manual cue cannot make the test pass.
                                assert!(!nav_sound::play_input_cue(ui.ctx(), Cue::Back,
                                    state.nav_sounds && ui.is_enabled() && ui.is_visible()),
                                    "a second Back cue in this input pass must not play");
                            }
                            outcome = Some(actions);
                        }
                    });
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                outcome.expect("real OSK frame must run")
            };

            // A fresh launcher keyboard may not accept B before its original
            // 160 ms input gate. Only the owned game layer has immediate cancel.
            assert!(frame(&mut state, start, back, false, false, false).is_empty());
            assert_eq!(state.opened_at, Some(start));
            assert!(state.last_caps.is_empty());
            assert!(frame(&mut state, start + 0.32, OskInput::default(), false, false, false).is_empty());
            assert!(!state.last_caps.is_empty(), "settled keyboard must own visible caps");
            assert!(frame(&mut state, start + 0.36, back, true, false, false).is_empty());
            assert!(frame(&mut state, start + 0.40, back, false, true, false).is_empty());

            // A new B on the same live, visible keyboard must really dismiss
            // it. This is the frame that owns both the policy and the cue.
            let actions = frame(&mut state, start + 0.44, back, false, false, true);
            assert_eq!(actions, vec![OverlayAction::Hide]);
            assert!(state.focus.current.is_none() && state.opened_at.is_none() && state.last_caps.is_empty());
        });
        let expected = if enabled && policy == allowed { vec![Cue::Back] } else { Vec::new() };
        assert_eq!(cues, expected, "case {case}: local/global silence or owned Back cue");
        all_cues.extend(cues);
    }
    assert_eq!(all_cues, vec![Cue::Back]);
}


#[cfg(test)]
mod w52_osk_position_visit_tests {
    use super::*;
    use super::tests::{m5_steam_context, preedit, w18_osk_pointer_edge, w41_cap_rect, w41_steam_fixture};

    fn w52_globe_receipt_frame(ctx: &egui::Context, state: &mut OskState, now: f64,
        input: OskInput, events: Vec<egui::Event>, replace_target: bool) -> (Vec<OverlayAction>, Option<GlobeLayoutSwitch>) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut input = Some(input);
        let mut actions = Vec::new();
        let mut receipt = None;
        let mut second = false;
        let mut output = ctx.run_ui(egui::RawInput {screen_rect: Some(screen), time: Some(now),
            events, ..Default::default()}, |ui| {
            if let Some(input) = input.take() {
                actions = draw_overlay(state, ui, &Theme::default(), 1.0, screen, now, "Done", input);
                if replace_target { state.sync_target(Id::unique("different-ordinary-owner"), ""); }
                receipt = state.take_globe_switch(ui.ctx());
                second = state.take_globe_switch(ui.ctx()).is_some();
            }
        });
        crate::test_textures::finish_frame(ctx, &mut output);
        assert!(!second);
        (actions, receipt)
    }

    #[test]
    fn w52_actual_globe_cap_emits_once_and_only_confirmed_default_reaches_next_field() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, ZhCnPinyin as Zh};
        let ctx = m5_steam_context();
        let saved = OskPreferences { enabled_languages: vec![Ru, Zh, En], current_layout: Some(Ru),
            ..Default::default() };
        let mut state = w41_steam_fixture();
        state.allow_pinyin(true);
        state.apply_preferences(saved.clone());
        state.sync_target(Id::unique("first-ordinary-globe"), "");
        assert!(w52_globe_receipt_frame(&ctx, &mut state, 1.0, OskInput::default(), vec![], false).1.is_none());
        let globe = Id::unique(("bp-osk-k", 4usize, 1usize));
        assert!(state.last_caps.iter().any(|(id, rect)| *id == globe && rect.is_positive()));
        state.focus.current = Some(globe);
        state.set_confirm_down(true);
        let (actions, receipt) = w52_globe_receipt_frame(&ctx, &mut state, 1.1,
            OskInput { confirm: true, ..Default::default() }, vec![], false);
        assert!(actions.is_empty());
        let receipt = receipt.expect("actual retained Globe activation");
        assert_eq!((receipt.from, receipt.to), (Ru, Zh));
        assert_eq!(receipt.before, saved);
        assert_eq!(state.current_language(), Zh);
        assert_eq!(state.prefs.current_layout, Some(Ru)); // not durable yet
        assert!(w52_globe_receipt_frame(&ctx, &mut state, 1.2, OskInput::default(), vec![], false).1.is_none());
        let mut confirmed = saved;
        assert!(confirmed.select_layout(receipt.to));
        ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), confirmed.clone()));
        state.accept_globe_confirmation(confirmed);
        state.sync_target(Id::unique("next-ordinary-globe"), "");
        assert_eq!(state.current_language(), Zh);
        assert_eq!(state.prefs.current_layout, Some(Zh));
        assert!(w52_globe_receipt_frame(&ctx,&mut state,1.3,OskInput::default(),vec![],false).1.is_none());
        state.focus.current = Some(Id::unique(("bp-osk-k", 2usize, 3usize)));
        let (actions, receipt) = w52_globe_receipt_frame(&ctx,&mut state,1.4,
            OskInput {confirm:true,..Default::default()},vec![],false);
        assert!(actions.is_empty() && receipt.is_none() && state.composing());
    }

    #[test]
    fn w52_globe_real_touch_click_uses_same_receipt() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru};
        let ctx = m5_steam_context();
        let saved=OskPreferences {enabled_languages:vec![Ru,En],current_layout:Some(Ru),..Default::default()};
        let mut state=w41_steam_fixture();
        state.apply_preferences(saved.clone());
        state.sync_target(Id::unique("touch-globe"),"");
        let globe=Id::unique(("bp-osk-k",4usize,1usize));
        let frame=|state: &mut OskState, now, events| {
            w52_globe_receipt_frame(&ctx,state,now,OskInput::default(),events,false)
        };
        assert!(frame(&mut state,1.0,vec![]).1.is_none());
        assert!(w41_cap_rect(&state,globe).is_positive());
        // Egui resolves a down against the previous pass's real widgets.
        // A cold Area sizing pass reports logical caps before its live
        // pointer registration. Settle one more actual neutral frame,
        // just as the real multi-language touch cycle does.
        assert!(frame(&mut state,1.05,vec![]).1.is_none());
        let settled=w41_cap_rect(&state,globe);
        assert!(settled.is_positive());
        let pos=settled.center();
        // A release alone is never a fresh visible-selection press witness.
        let (actions, receipt)=frame(&mut state,1.1,w18_osk_pointer_edge(pos,false));
        assert!(actions.is_empty() && receipt.is_none());
        assert_eq!(state.current_language(),Ru);
        assert_eq!(w41_cap_rect(&state,globe),settled, "fresh down follows the same live painted cap");
        assert!(frame(&mut state,1.2,w18_osk_pointer_edge(pos,true)).1.is_none());
        let (actions, receipt)=frame(&mut state,1.3,w18_osk_pointer_edge(pos,false));
        assert!(actions.is_empty());
        let receipt=receipt.expect("current real globe touch release");
        assert_eq!((receipt.from,receipt.to),(Ru,En));
        assert_eq!(receipt.before,saved);
        assert_eq!(state.current_language(),En);
        assert_eq!(state.prefs,saved);
        let (actions, receipt)=frame(&mut state,1.4,vec![]);
        assert!(actions.is_empty() && receipt.is_none());
    }

    #[test]
    fn w52_nordic_globe_touch_receipts_keep_four_independent_layout_identities() {
        use OskInputLanguage::*;
        let ctx = m5_steam_context();
        let mut saved = OskPreferences {
            enabled_languages: vec![DaDkQwerty, NbNoQwerty, SvSeQwerty, FiFiQwerty],
            current_layout: Some(DaDkQwerty), ..Default::default()
        };
        let mut state = w41_steam_fixture();
        state.apply_preferences(saved.clone());
        state.sync_target(Id::unique("nordic-globe"), "");
        let frame = |state: &mut OskState, now, events| {
            w52_globe_receipt_frame(&ctx,state,now,OskInput::default(),events,false)
        };
        assert!(frame(&mut state,1.0,vec![]).1.is_none());
        for (i,to) in [NbNoQwerty,SvSeQwerty,FiFiQwerty,DaDkQwerty].into_iter().enumerate() {
            let at=2.0+i as f64;
            assert!(frame(&mut state,at,vec![]).1.is_none());
            let pos=w41_cap_rect(&state,Id::unique(("bp-osk-k",4usize,1usize))).center();
            assert!(frame(&mut state,at+0.1,w18_osk_pointer_edge(pos,true)).1.is_none());
            let (actions,receipt)=frame(&mut state,at+0.2,w18_osk_pointer_edge(pos,false));
            assert!(actions.is_empty());
            let receipt=receipt.expect("actual Nordic Globe touch");
            assert_eq!((receipt.from,receipt.to),(saved.current_layout.unwrap(),to));
            assert_eq!(receipt.before,saved);
            assert_eq!(state.prefs,saved);
            assert_eq!(state.current_language(),to);
            assert!(saved.select_layout(to));
            ctx.data_mut(|d|d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY),saved.clone()));
            state.accept_globe_confirmation(saved.clone());
            state.sync_target(Id::unique(("next-nordic-globe",i)),"");
            assert_eq!(state.current_language(),to);
            assert_eq!(state.prefs,saved);
            assert!(frame(&mut state,at+0.3,vec![]).1.is_none());
        }
    }

    #[test]
    fn w52_alt_direct_globe_real_touch_and_special_field_never_saves_filtered_choice() {
        use OskInputLanguage::*;
        let ctx=m5_steam_context();
        let mut saved=OskPreferences{enabled_languages:vec![EnUsDvorak,EnUsColemak,UkUa,ElGr],
            current_layout:Some(EnUsDvorak),..Default::default()};
        let mut state=w41_steam_fixture();
        state.apply_preferences(saved.clone());
        state.sync_target(Id::unique("alt-globe-ordinary"),"");
        let frame=|state:&mut OskState,at,events|w52_globe_receipt_frame(&ctx,state,at,OskInput::default(),events,false);
        assert!(frame(&mut state,1.0,vec![]).1.is_none());
        for (i,to) in [EnUsColemak,UkUa,ElGr,EnUsDvorak].into_iter().enumerate(){
            let at=2.0+i as f64;
            assert!(frame(&mut state,at,vec![]).1.is_none());
            let pos=w41_cap_rect(&state,Id::unique(("bp-osk-k",4usize,1usize))).center();
            assert!(frame(&mut state,at+0.1,w18_osk_pointer_edge(pos,true)).1.is_none());
            let(actions,receipt)=frame(&mut state,at+0.2,w18_osk_pointer_edge(pos,false));
            assert!(actions.is_empty());
            let receipt=receipt.expect("actual alternative Globe");
            assert_eq!((receipt.from,receipt.to),(saved.current_layout.unwrap(),to));
            assert_eq!(state.prefs,saved);
            assert!(saved.select_layout(to));
            ctx.data_mut(|d|d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY),saved.clone()));
            state.accept_globe_confirmation(saved.clone());
            state.sync_target(Id::unique(("alt-globe-next",i)),"");
            assert_eq!(state.current_language(),to);
            assert!(frame(&mut state,at+0.3,vec![]).1.is_none());
        }
        let special=OskPreferences{enabled_languages:vec![ZhCnPinyin,UkUa,ElGr],
            current_layout:Some(ZhCnPinyin),..Default::default()};
        let ctx=m5_steam_context();
        let mut protected=w41_steam_fixture();
        protected.allow_pinyin(false);
        protected.apply_preferences(special.clone());
        protected.sync_target(Id::unique("alt-globe-sensitive"),"");
        assert_eq!(protected.current_language(),UkUa);
        assert!(w52_globe_receipt_frame(&ctx,&mut protected,1.0,OskInput::default(),vec![],false).1.is_none());
        protected.focus.current=Some(Id::unique(("bp-osk-k",4usize,1usize)));
        let (actions,receipt)=w52_globe_receipt_frame(&ctx,&mut protected,1.1,
            OskInput{confirm:true,..Default::default()},vec![],false);
        assert!(actions.is_empty()&&receipt.is_none());
        assert_eq!(protected.current_language(),ElGr);
        assert_eq!(protected.prefs,special);
        assert!(!protected.composing());
    }

    #[test]
    fn w52_globe_filtered_preedit_and_retarget_are_never_durable() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, ZhCnPinyin as Zh};
        let globe = Id::unique(("bp-osk-k", 4usize, 1usize));
        for mode in 0..3 {
            let ctx = m5_steam_context();
            let saved = OskPreferences { enabled_languages: vec![Ru, Zh, En],
                current_layout: Some(if mode == 1 { Zh } else { Ru }), ..Default::default() };
            let mut state = w41_steam_fixture();
            state.allow_pinyin(mode != 0);
            state.apply_preferences(saved.clone());
            state.sync_target(Id::unique("unconfirmed-globe"), "");
            assert!(w52_globe_receipt_frame(&ctx, &mut state, 1.0, OskInput::default(), vec![], false).1.is_none());
            if mode == 1 { preedit(&mut state, "ni"); assert!(state.composing()); }
            state.focus.current = Some(globe);
            let (actions, receipt) = w52_globe_receipt_frame(&ctx, &mut state, 1.1,
                OskInput { confirm: true, ..Default::default() }, vec![], mode == 2);
            assert!(actions.is_empty() && receipt.is_none());
            assert_eq!(state.prefs, saved);
            assert!(!state.composing());
            if mode == 0 { assert_eq!(state.current_language(), En); }
            if mode == 1 { assert_eq!(state.current_language(), En); }
            if mode == 2 { assert_eq!(state.current_language(), Ru); }
        }
    }

    #[test]
    fn w52_saved_layout_is_each_new_owner_default_not_a_per_frame_override() {
        use OskInputLanguage::{EnUsQwerty as En, RuRu as Ru, ZhCnPinyin as Zh};
        let saved = OskPreferences { enabled_languages: vec![Ru, Zh, En], current_layout: Some(Ru), ..Default::default() };
        let mut osk = OskState::default();
        osk.allow_pinyin(true);
        osk.apply_preferences(saved.clone());
        let first = Id::unique("w52-synthetic-first-owner");
        osk.sync_target(first, "");
        assert_eq!(osk.current_language(), Ru);
        osk.switch_layout();
        assert_eq!(osk.current_language(), Zh);
        osk.apply_preferences(saved.clone());
        osk.sync_target(first, "");
        assert_eq!(osk.current_language(), Zh);
        osk.sync_target(Id::unique("w52-synthetic-replacement-owner"), "");
        assert_eq!(osk.current_language(), Ru);
        osk.switch_layout();
        osk.reset_focus();
        assert_eq!(osk.current_language(), Ru);
        let mut protected = OskState::local_draft();
        protected.allow_pinyin(false);
        let protected_prefs = OskPreferences { current_layout: Some(Zh), ..saved };
        protected.apply_preferences(protected_prefs.clone());
        assert_eq!(protected.current_language(), Ru);
        assert!(!protected.composing());
        assert_eq!(protected_prefs.current_layout, Some(Zh));
    }

    #[test]
    fn w52_desktop_and_game_positions_remain_distinct_at_high_scale_unless_field_avoidance_owns() {
        use OskPositionMode::{DockBottom, DockTop};
        let prefs = OskPreferences {
            position: DockTop, overlay_position: Some(DockBottom), ..Default::default()
        };
        let mut desktop = OskState::default();
        let mut overlay = OskState::owned_game_layer_draft();
        desktop.apply_preferences(prefs.clone());
        overlay.apply_preferences(prefs);
        for (width, height) in [(1920.0, 1080.0), (1280.0, 800.0), (1024.0, 720.0)] {
            let bounds = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            for scale in [1.0, 1.25, 1.5] {
                overlay.avoid_rect = None;
                assert!(SteamOskGeometry::measure(scale, &desktop).dock_top(bounds, &desktop));
                assert!(!SteamOskGeometry::measure(scale, &overlay).dock_top(bounds, &overlay));
                overlay.avoid_rect = Some(Rect::from_min_size(pos2(width / 3.0, height - 50.0), vec2(width / 3.0, 24.0)));
                assert!(SteamOskGeometry::measure(scale, &overlay).dock_top(bounds, &overlay));
                assert_eq!(overlay.position_mode(), DockBottom);
            }
        }
    }
}

#[cfg(test)]
mod w53_m29s_osk_language_anchored_tests {
    use super::*;
    use super::super::steam_skin_switch::{ActiveSkin, publish_active_skin};
    use super::tests::{m5_steam_context, preedit, w41_cap_rect, w41_steam_fixture};

    fn aurora_context() -> egui::Context {
        let ctx = egui::Context::default();
        publish_active_skin(&ctx, ActiveSkin::AuroraDefault);
        ctx
    }

    fn run_overlay_frame(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        state: &mut OskState,
        screen: Rect,
        scale: f32,
        now: f64,
        input: OskInput,
        clip: Option<Rect>,
    ) -> (Vec<OverlayAction>, Option<Rect>) {
        let mut input = input;
        let mut actions = Vec::new();
        let mut reserved = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                ..Default::default()
            },
            |ui| {
                if let Some(clip_rect) = clip {
                    ui.set_clip_rect(clip_rect);
                }
                // A sizing re-pass must neither replay the controller edge nor erase its actions.
                actions.extend(draw_overlay(state, ui, &Theme::default(), scale, screen, now, "Done",
                    std::mem::take(&mut input)));
                reserved = painted_keyboard_rect(ui.ctx());
            },
        );
        textures.finish(&mut out);
        (actions, reserved)
    }

    #[test]
    fn w53_m29s_single_layout_omits_fake_toggle_and_preserves_composition_shift_and_edit() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let lang_id = Id::unique(("bp-osk-k", 4usize, 1usize));
        let space_id = Id::unique(("bp-osk-k", 4usize, 2usize));
        let key_h = Id::unique(("bp-osk-k", 2usize, 6usize));

        for steam in [false, true] {
            // Case 1: Single Pinyin layout -> no fake ToggleLang cap, Pinyin draft + Shift survive, same-frame edit works.
            let ctx = if steam { m5_steam_context() } else { aurora_context() };
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut state = w41_steam_fixture();
            state.allow_pinyin(true);
            state.apply_preferences(OskPreferences {
                enabled_languages: vec![Zh],
                current_layout: Some(Zh),
                ..Default::default()
            });
            state.sync_target(Id::unique(("m29s-single-pinyin", steam)), "");
            assert_eq!(state.current_language(), Zh);
            assert_eq!(state.next_layout(), None);
            assert_eq!(state.next_layout_short_label(), None);

            run_overlay_frame(&ctx, &mut textures, &mut state, screen, 1.0, 1.0, OskInput::default(), None);
            run_overlay_frame(&ctx, &mut textures, &mut state, screen, 1.0, 1.3, OskInput::default(), None);
            assert!(!state.last_caps.iter().any(|&(id, _)| id == lang_id), "single Pinyin must not publish ToggleLang");
            let space = w41_cap_rect(&state, space_id);
            assert!(space.is_positive() && screen.contains_rect(space));

            preedit(&mut state, "ni");
            state.shift = true;
            assert!(!state.switch_layout());
            assert_eq!(state.current_language(), Zh);
            assert!(state.composing() && state.pinyin.preedit() == "ni");
            assert!(state.shift);

            // A shifted H is literal: commit the pending word, then deliver H to the editor.
            state.focus.current = Some(key_h);
            let (actions, _) = run_overlay_frame(
                &ctx, &mut textures, &mut state, screen, 1.0, 1.5,
                OskInput { confirm: true, ..Default::default() }, None,
            );
            assert_eq!(actions, [OverlayAction::Char('你'), OverlayAction::Char('H')]);
            assert!(!state.composing());
            let mut text = String::new();
            for action in actions {
                apply_overlay_action(&mut state, &mut text, action, None, false);
            }
            assert_eq!(text, "你H");
            assert!(!state.shift);

            // The same cap without Shift extends the preedit and emits no editor action.
            preedit(&mut state, "ni");
            assert!(!state.switch_layout());
            state.focus.current = Some(key_h);
            let (actions, _) = run_overlay_frame(
                &ctx, &mut textures, &mut state, screen, 1.0, 1.7,
                OskInput { confirm: true, ..Default::default() }, None,
            );
            assert!(actions.is_empty());
            assert_eq!(state.pinyin.preedit(), "nih");

            // Case 2: Sensitive field filters [Zh, En] down to [En] -> no fake ToggleLang, Shift + edit preserved.
            let ctx = if steam { m5_steam_context() } else { aurora_context() };
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut sensitive = w41_steam_fixture();
            sensitive.allow_pinyin(false);
            sensitive.apply_preferences(OskPreferences {
                enabled_languages: vec![Zh, En],
                current_layout: Some(Zh),
                ..Default::default()
            });
            sensitive.sync_target(Id::unique(("m29s-sensitive-single", steam)), "");
            assert_eq!(sensitive.current_language(), En);
            assert_eq!(sensitive.next_layout(), None);
            assert_eq!(sensitive.next_layout_short_label(), None);

            run_overlay_frame(&ctx, &mut textures, &mut sensitive, screen, 1.0, 1.0, OskInput::default(), None);
            run_overlay_frame(&ctx, &mut textures, &mut sensitive, screen, 1.0, 1.3, OskInput::default(), None);
            assert!(!sensitive.last_caps.iter().any(|&(id, _)| id == lang_id), "sensitive single layout must not publish ToggleLang");
            let space = w41_cap_rect(&sensitive, space_id);
            assert!(space.is_positive() && screen.contains_rect(space));

            sensitive.shift = true;
            assert!(!sensitive.switch_layout());
            assert!(sensitive.shift);

            sensitive.focus.current = Some(key_h);
            let (actions, _) = run_overlay_frame(
                &ctx, &mut textures, &mut sensitive, screen, 1.0, 1.5,
                OskInput { confirm: true, ..Default::default() }, None,
            );
            assert_eq!(actions, vec![OverlayAction::Char('H')]);
        }
    }

    #[test]
    fn w53_m29s_two_layout_switch_retires_composition_and_shift_only_on_real_change() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let lang_id = Id::unique(("bp-osk-k", 4usize, 1usize));

        for steam in [false, true] {
            let ctx = if steam { m5_steam_context() } else { aurora_context() };
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut state = w41_steam_fixture();
            state.allow_pinyin(true);
            state.apply_preferences(OskPreferences {
                enabled_languages: vec![Zh, En],
                current_layout: Some(Zh),
                ..Default::default()
            });
            state.sync_target(Id::unique(("m29s-two-layout", steam)), "");
            assert_eq!(state.current_language(), Zh);
            assert_eq!(state.next_layout(), Some(En));

            run_overlay_frame(&ctx, &mut textures, &mut state, screen, 1.0, 1.0, OskInput::default(), None);
            run_overlay_frame(&ctx, &mut textures, &mut state, screen, 1.0, 1.3, OskInput::default(), None);
            assert!(state.last_caps.iter().any(|&(id, _)| id == lang_id));

            preedit(&mut state, "ni");
            assert!(state.composing());
            state.focus.current = Some(lang_id);
            let (actions, _) = run_overlay_frame(
                &ctx, &mut textures, &mut state, screen, 1.0, 1.5,
                OskInput { confirm: true, ..Default::default() }, None,
            );
            assert!(actions.is_empty());
            assert_eq!(state.current_language(), En);
            assert!(!state.composing() && state.pinyin.preedit().is_empty());

            state.shift = true;
            state.focus.current = Some(lang_id);
            let (actions, _) = run_overlay_frame(
                &ctx, &mut textures, &mut state, screen, 1.0, 1.7,
                OskInput { confirm: true, ..Default::default() }, None,
            );
            assert!(actions.is_empty());
            assert_eq!(state.current_language(), Zh);
            assert!(!state.shift);
        }
    }

    #[test]
    fn w53_m29s_accent_popup_notice_avoidance_tracks_dock_scale_clip_and_dismiss() {
        use OskPositionMode::{DockBottom, DockTop};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let top_row_key = Id::unique(("bp-osk-k", 0usize, 2usize));

        for steam in [false, true] {
            for position in [DockBottom, DockTop] {
                for scale in [1.0_f32, 1.5_f32] {
                    let ctx = if steam { m5_steam_context() } else { aurora_context() };
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut state = w41_steam_fixture();
                    state.apply_preferences(OskPreferences {
                        position,
                        overlay_position: Some(position),
                        scale_pct: 100,
                        ..Default::default()
                    });
                    state.sync_target(Id::unique(("m29s-accent-notice", steam, position == DockTop, scale.to_bits())), "");

                    run_overlay_frame(&ctx, &mut textures, &mut state, screen, scale, 1.0, OskInput::default(), None);
                    let (_, panel_rect) = run_overlay_frame(&ctx, &mut textures, &mut state, screen, scale, 1.3, OskInput::default(), None);
                    let panel_rect = panel_rect.expect("live panel must reserve keyboard rect");
                    let anchor_rect = w41_cap_rect(&state, top_row_key);

                    assert!(state.open_extended_popup(top_row_key, anchor_rect, 'e'));
                    let (_, with_popup) = run_overlay_frame(&ctx, &mut textures, &mut state, screen, scale, 1.5, OskInput::default(), None);
                    let with_popup = with_popup.expect("panel with open accent popup must reserve keyboard rect");

                    if !steam {
                        let (expected_popup, pills) =
                            steam_skin_osk::compute_extended_keys_popup_layout(screen, anchor_rect, 6, scale, true);
                        assert!(!pills.is_empty());
                        let visible_expected = expected_popup.intersect(screen);
                        assert!(
                            with_popup.contains_rect(visible_expected),
                            "reserved rect {with_popup:?} must cover visible accent popup {visible_expected:?} (pos={position:?}, scale={scale})"
                        );
                        if position == DockBottom {
                            assert!(expected_popup.top() < panel_rect.top(), "bottom-docked top-row accent popup must protrude above panel");
                            assert!(with_popup.top() - 8.0 < expected_popup.top(), "notice bottom bound must clear accent pills");
                        } else {
                            assert!(with_popup.bottom() + 8.0 > visible_expected.bottom(), "notice top bound must clear accent pills");
                        }
                    } else {
                        assert!(with_popup.contains_rect(panel_rect));
                    }

                    // Clipped to panel_rect: protruding portion outside clip must not be reserved.
                    let (_, clipped) = run_overlay_frame(
                        &ctx, &mut textures, &mut state, screen, scale, 1.7, OskInput::default(), Some(panel_rect),
                    );
                    let clipped = clipped.expect("clipped panel must still reserve its visible region");
                    assert!(clipped.top() >= panel_rect.top() - 0.01 && clipped.bottom() <= panel_rect.bottom() + 0.01);

                    // Dismiss popup: next pass leaves no stale popup reservation.
                    assert!(state.extended_popup_cancel());
                    let (_, after_dismiss) = run_overlay_frame(&ctx, &mut textures, &mut state, screen, scale, 1.9, OskInput::default(), None);
                    assert_eq!(after_dismiss, Some(panel_rect));
                }
            }
        }
    }
}

#[cfg(test)]
mod w53_m30zd_keyboard_layers_tests {
    use super::*;
    use super::super::steam_skin_switch::{ActiveSkin, publish_active_skin};
    use super::tests::{m5_steam_context, preedit, w18_osk_pointer_edge, w41_cap_rect, w41_steam_fixture};

    #[test]
    fn w53_non_default_theme_emoji_toggle_fences_rt_and_blocks_mixed_candidate_bar() {
        use OskInputLanguage::{EnUsQwerty as En, ZhCnPinyin as Zh};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let emoji_btn_id = SteamExtraPage::Emoji.entry_id();
        let key_q = Id::unique(("bp-osk-k", 1usize, 1usize));
        let first_emoji = Id::unique(("bp-osk-emoji", 0usize, 0usize));
        let mut now = 1.0_f64;

        let mut step = |state: &mut OskState, scale: f32, events: Vec<egui::Event>, input: OskInput, discard_once: bool| {
            now += 0.1;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                events,
                ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let mut passes = 0usize;
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(raw, |ui| {
                let frame_actions = draw_overlay(state, ui, &theme, scale, screen, now, "Done", input);
                if passes == 0 {
                    actions = frame_actions;
                    if discard_once {
                        ui.ctx().request_discard("w53 emoji toggle replay check");
                    }
                } else {
                    assert!(
                        frame_actions.is_empty(),
                        "replayed pass after ToggleEmoji must stay inert: {frame_actions:?}"
                    );
                }
                passes += 1;
            });
            textures.finish(&mut out);
            (actions, out, passes)
        };

        for (case_idx, (skin, preset)) in [
            (ActiveSkin::SteamGameMode, OskThemePreset::NightShift),
            (ActiveSkin::AuroraDefault, OskThemePreset::default()),
        ]
        .into_iter()
        .enumerate()
        {
            for scale in [1.0_f32, 1.5_f32] {
                publish_active_skin(&ctx, skin);
                let prefs = OskPreferences {
                    theme: preset,
                    position: OskPositionMode::DockBottom,
                    overlay_position: Some(OskPositionMode::DockBottom),
                    scale_pct: 100,
                    current_layout: Some(Zh),
                    enabled_languages: vec![Zh, En],
                    ..Default::default()
                };
                ctx.data_mut(|d| d.insert_temp(Id::unique(OSK_PREFS_CTX_KEY), prefs.clone()));

                let mut state = w41_steam_fixture();
                state.allow_pinyin(true);
                state.apply_preferences(prefs);
                state.sync_target(
                    Id::unique(("w53-emoji-pinyin-iso", case_idx, scale.to_bits())),
                    "",
                );
                assert!(!state.steam_extra_layout(&ctx));
                assert!(state.pinyin_enabled && !state.emoji_mode);

                // Warm up live layout.
                assert!(step(&mut state, scale, vec![], OskInput::default(), false).0.is_empty());
                assert!(step(&mut state, scale, vec![], OskInput::default(), false).0.is_empty());

                // Part 1: Compose Pinyin, hold a pointer on 'q', then toggle Emoji with same-frame A+RT
                // and a same-frame egui re-pass. RT must not submit, old holds/releases must be fenced.
                preedit(&mut state, "ni");
                assert!(step(&mut state, scale, vec![], OskInput::default(), false).0.is_empty());
                assert!(state.last_caps.iter().any(|&(id, _)| id == Id::unique(("bp-osk-pinyin", 2usize))));
                let q_pos = w41_cap_rect(&state, key_q).center();
                assert!(step(&mut state, scale, w18_osk_pointer_edge(q_pos, true), OskInput::default(), false).0.is_empty());
                assert!(state.pointer_hold.is_some());

                state.focus.current = Some(emoji_btn_id);
                let (toggle_actions, _, passes) = step(
                    &mut state,
                    scale,
                    vec![],
                    OskInput { confirm: true, rt: true, ..Default::default() },
                    true,
                );
                assert!(passes >= 2, "re-pass must execute to prove layer_transition_on fence");
                assert!(toggle_actions.is_empty(), "same-frame RT+Emoji must not submit: {toggle_actions:?}");
                assert!(state.emoji_mode && !state.composing() && state.pinyin.is_empty());
                assert!(state.last_caps.is_empty(), "ToggleEmoji must reanchor navigation");
                assert!(state.pointer_hold.is_none() && state.confirm_hold.is_none() && !state.confirm_down);
                assert!(state.ignore_pointer_release, "ToggleEmoji must arm stale release fence");
                assert!(state.layer_transition_on.is_some());

                // Releasing the old held pointer over the newly opened 4x8 emoji grid must not click a cell.
                let (stale_actions, _, _) =
                    step(&mut state, scale, w18_osk_pointer_edge(q_pos, false), OskInput::default(), false);
                assert!(stale_actions.is_empty(), "stale release after ToggleEmoji must not emit: {stale_actions:?}");
                assert!(!state.ignore_pointer_release);

                // Part 2: In emoji_mode with pinyin_enabled, compose() must not enter Pinyin preedit,
                // and draw_panel/geometry must never mix candidate bar with the 4x8 EMOJI_GRID.
                let mut composed = Vec::new();
                compose(&mut state, OverlayAction::Char('n'), &mut composed);
                compose(&mut state, OverlayAction::Char('i'), &mut composed);
                assert_eq!(composed, [OverlayAction::Char('n'), OverlayAction::Char('i')]);
                assert!(!state.composing() && state.pinyin.is_empty());

                // Even if preedit were forced directly, emoji_mode isolates candidate bar geometry and paint.
                state.pinyin.push('n');
                state.pinyin.push('i');
                assert_eq!(SteamOskGeometry::measure(scale, &state).candidate_hit, 0.0);
                let (iso_actions, emoji_out, _) = step(&mut state, scale, vec![], OskInput::default(), false);
                assert!(iso_actions.is_empty());
                assert!(
                    state.last_caps.iter().any(|&(id, _)| id == first_emoji),
                    "4x8 emoji grid must remain painted in emoji_mode"
                );
                assert!(
                    !(1usize..=7).any(|slot| state.last_caps.iter().any(|&(id, _)| id == Id::unique(("bp-osk-pinyin", slot)))),
                    "candidate bar caps must not register in emoji_mode"
                );
                assert!(
                    emoji_out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text) if text.galley.job.text == ":)")),
                    "emoji grid face must paint in emoji_mode"
                );
                assert!(
                    !emoji_out.shapes.iter().any(|s| matches!(
                        &s.shape,
                        egui::Shape::Text(text)
                            if text.galley.job.text == "你"
                                || text.galley.job.text.starts_with("ni")
                                || text.galley.job.text.contains("v = ü")
                    )),
                    "candidate bar must never mix with the 4x8 emoji grid"
                );
                composed.clear();
                compose(&mut state, OverlayAction::Char('a'), &mut composed);
                assert_eq!(composed, [OverlayAction::Char('a')]);
                assert!(!state.composing() && state.pinyin.is_empty());

                // Part 3: Exit emoji_mode, re-enter Pinyin composition, and test pointer-release
                // smiley tap + simultaneous RT (where draw_overlay_pass shortcut == Submit is live).
                state.focus.current = Some(emoji_btn_id);
                let (exit_actions, _, _) = step(
                    &mut state,
                    scale,
                    vec![],
                    OskInput { confirm: true, rt: true, ..Default::default() },
                    true,
                );
                assert!(exit_actions.is_empty() && !state.emoji_mode);
                assert!(step(&mut state, scale, vec![], OskInput::default(), false).0.is_empty());

                preedit(&mut state, "ni");
                assert!(step(&mut state, scale, vec![], OskInput::default(), false).0.is_empty());
                assert!(!state.ignore_pointer_release);
                let emoji_pos = w41_cap_rect(&state, emoji_btn_id).center();
                assert!(step(&mut state, scale, w18_osk_pointer_edge(emoji_pos, true), OskInput::default(), false).0.is_empty());
                assert!(state.composing() && !state.emoji_mode);

                let (ptr_rt_actions, _, ptr_passes) = step(
                    &mut state,
                    scale,
                    w18_osk_pointer_edge(emoji_pos, false),
                    OskInput { rt: true, ..Default::default() },
                    true,
                );
                assert!(ptr_passes >= 2);
                assert!(ptr_rt_actions.is_empty(), "pointer ToggleEmoji + RT must not commit candidate: {ptr_rt_actions:?}");
                assert!(state.emoji_mode && !state.composing() && state.pinyin.is_empty());
                assert!(state.last_caps.is_empty());
                assert!(state.layer_transition_on.is_some());
            }
        }
    }

    #[test]
    fn w53_emoji_tint_popup_layers_above_foreground_dialog_and_clears_on_close() {
        let plain = EMOJI_FACES.iter().copied().find(|item| item.0 == "\u{1f44b}").unwrap();
        let ctx = m5_steam_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let cover_fill = Color32::from_rgb(0x1b, 0x22, 0x2c);
        let mut now = 1.0_f64;

        let mut run = |state: &mut OskState, scale: f32, dt: f64, input: OskInput, cover: Option<Rect>| {
            now += dt;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let mut pending = Some(input);
            let mut actions = Vec::new();
            let mut reserved = None;
            let mut out = ctx.run_ui(raw, |ui| {
                if let Some(input) = pending.take() {
                    actions = draw_overlay(state, ui, &theme, scale, screen, now, "Done", input);
                    reserved = painted_keyboard_rect(ui.ctx());
                }
                if let Some(rect) = cover {
                    let layer = egui::LayerId::new(
                        egui::Order::Foreground,
                        Id::unique("w53-emoji-tint-foreground-dialog"),
                    );
                    ui.ctx().layer_painter(layer).rect_filled(rect, 0.0, cover_fill);
                }
            });
            textures.finish(&mut out);
            (actions, out, reserved)
        };

        for scale in [1.0_f32, 1.5_f32] {
            let mut state = w41_steam_fixture();
            state.select_emoji_category(5);
            assert!(run(&mut state, scale, 0.1, OskInput::default(), None).0.is_empty());
            assert!(run(&mut state, scale, 0.1, OskInput::default(), None).0.is_empty());
            assert!(state.focus.exists(plain.id()));

            // Open emoji_tint_popup via controller long-press.
            state.focus.current = Some(plain.id());
            state.set_confirm_down(true);
            assert!(run(&mut state, scale, 0.1, OskInput { confirm: true, ..Default::default() }, None).0.is_empty());
            assert!(run(&mut state, scale, 0.5, OskInput::default(), None).0.is_empty());
            assert!(state.emoji_tint_popup.is_some());
            state.set_confirm_down(false);

            let anchor_rect = state.emoji_tint_popup.as_ref().unwrap().anchor_rect;
            let actual_scale = effective_steam_osk_scale(&ctx, screen, scale, &state);
            let layout = steam_osk::layout_emoji_tint_popup(anchor_rect, screen, actual_scale)
                .expect("emoji tint popup must lay out inside screen");

            let (actions, open_out, reserved) = run(&mut state, scale, 0.1, OskInput::default(), Some(layout.panel));
            assert!(actions.is_empty() && state.emoji_tint_popup.is_some());
            assert!(
                reserved.is_some_and(|r| r.contains_rect(layout.panel)),
                "open emoji_tint_popup must reserve its visible bounds"
            );

            let cover_idx = open_out.shapes.iter().enumerate()
                .filter_map(|(i, s)| match &s.shape {
                    egui::Shape::Rect(r) if r.rect == layout.panel && r.fill == cover_fill => Some(i),
                    _ => None,
                })
                .max()
                .expect("competing Foreground dialog must paint");
            let tint_panel_idx = open_out.shapes.iter().enumerate()
                .filter_map(|(i, s)| match &s.shape {
                    egui::Shape::Rect(r) if r.rect == layout.panel && r.fill == SpOskPalette::SHELL => Some(i),
                    _ => None,
                })
                .max()
                .expect("emoji_tint_popup panel must paint");
            let tint_pill_idx = open_out.shapes.iter().enumerate()
                .filter_map(|(i, s)| match &s.shape {
                    egui::Shape::Rect(r) if r.rect == layout.pills[0] && r.fill == Color32::WHITE => Some(i),
                    _ => None,
                })
                .max()
                .expect("emoji_tint_popup selected pill must paint");
            assert!(
                tint_panel_idx > cover_idx && tint_pill_idx > cover_idx,
                "emoji_tint_popup ({tint_panel_idx}, {tint_pill_idx}) must layer above Foreground dialog ({cover_idx}) at scale={scale}"
            );

            // Dismissing emoji_tint_popup clears the Tooltip popup shapes on the next pass.
            assert!(run(&mut state, scale, 0.1, OskInput { back: true, ..Default::default() }, None).0.is_empty());
            assert!(state.emoji_tint_popup.is_none());
            let (_, closed_out, _) = run(&mut state, scale, 0.1, OskInput::default(), None);
            assert!(
                !closed_out.shapes.iter().any(|s| matches!(
                    &s.shape,
                    egui::Shape::Rect(r) if r.rect == layout.panel && r.fill == SpOskPalette::SHELL
                )),
                "closed emoji_tint_popup must not leave Tooltip shapes behind"
            );
        }
    }
}
