//! Drawing pieces for Big Picture: tiles, pill buttons, text that fits,
//! glows and the moving background.

use egui::epaint::Shadow;
use egui::text::LayoutJob;
use egui::{Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, UiBuilder, pos2, vec2};
use ui::{Theme, widgets as w};

use super::focus::Hit;
use super::steam_skin::SpPalette;

/// Minimum comfortable logical hit-target dimension for handheld controls (Odin 3 1080p@150%).
pub const MIN_HIT_TARGET_PX: f32 = 44.0;

/// Returns `true` when `ActiveSkin::SteamGameMode` is active in `ctx` temp storage.
#[inline]
pub(crate) fn is_steam_skin_ctx(ctx: &egui::Context) -> bool {
    crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx)
}

/// Returns `true` when reduced-motion / instant-menus mode is active in `ctx` temp storage.
#[inline]
pub(crate) fn is_reduced_motion_ctx(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_reduced_motion"))
            .unwrap_or(false)
    })
}

/// Publishes the current `bigpicture_instant_menus` / reduced-motion preference to `ctx`.
#[inline]
pub(crate) fn set_reduced_motion_ctx(ctx: &egui::Context, enabled: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_reduced_motion"), enabled));
}

/// A child Ui over `rect` drawn at `opacity` (for fades).
pub fn faded(ui: &mut Ui, rect: Rect, opacity: f32) -> Ui {
    let mut c = ui.new_child(UiBuilder::new().max_rect(rect));
    c.multiply_opacity(opacity.clamp(0.0, 1.0));
    c
}

/// `rect` grown around its center by `factor`.
pub fn grow(rect: Rect, factor: f32) -> Rect {
    Rect::from_center_size(rect.center(), rect.size() * factor)
}

/// Expands `rect` around its center so both axes meet [`MIN_HIT_TARGET_PX`].
#[cfg(test)]
pub fn hit_target_rect(rect: Rect) -> Rect {
    let w = if rect.width().is_finite() { rect.width().max(MIN_HIT_TARGET_PX) } else { MIN_HIT_TARGET_PX };
    let h = if rect.height().is_finite() { rect.height().max(MIN_HIT_TARGET_PX) } else { MIN_HIT_TARGET_PX };
    Rect::from_center_size(rect.center(), vec2(w, h))
}

/// Scales a preferred interactive row height by `s`, never dropping below [`MIN_HIT_TARGET_PX`].
pub fn row_height(preferred: f32, s: f32) -> f32 {
    if !s.is_finite() || s <= 0.0 || !preferred.is_finite() {
        return MIN_HIT_TARGET_PX;
    }
    (preferred * s).max(MIN_HIT_TARGET_PX)
}

/// Standard interactive pill button height at scale `s`, never dropping below [`MIN_HIT_TARGET_PX`].
#[cfg(test)]
pub fn pill_height(s: f32) -> f32 {
    row_height(56.0, s)
}

pub fn radius(r: f32) -> CornerRadius {
    let clamped = if r.is_finite() { r.round().clamp(0.0, 255.0) as u8 } else { 0 };
    CornerRadius::same(clamped)
}

/// Perceptual relative luminance (`0.0` = black, `1.0` = white) from sRGB channels.
pub fn relative_luminance(c: Color32) -> f32 {
    (0.2126 * f32::from(c.r()) + 0.7152 * f32::from(c.g()) + 0.0722 * f32::from(c.b())) / 255.0
}

/// Dual-contrast focus ring colors `(outer_halo, primary_stroke, inner_keyline)` at `glow` (`0..=1`).
///
/// The dark inner keyline separates bright/white cover art from the accent stroke,
/// while the bright primary stroke separates dark cover art from dark chrome.
pub fn focus_contrast_colors(t: &Theme, glow: f32) -> (Color32, Color32, Color32) {
    let g = glow.clamp(0.0, 1.0);
    if g <= 0.0 {
        return (Color32::TRANSPARENT, Color32::TRANSPARENT, Color32::TRANSPARENT);
    }
    let outer_halo = if t.dark {
        t.accent.gamma_multiply(0.28 * g)
    } else {
        Color32::from_black_alpha((72.0 * g).round() as u8)
    };
    let primary_base = if t.dark {
        w::mix(t.accent, Color32::WHITE, 0.28 * g)
    } else {
        w::mix(t.accent, Color32::BLACK, 0.12 * g)
    };
    let primary_stroke = primary_base.gamma_multiply(g);
    let inner_keyline = Color32::from_black_alpha((215.0 * g).round() as u8);
    (outer_halo, primary_stroke, inner_keyline)
}

/// Crisp dual-contrast focus frame: outer halo + outer accent stroke + dark inner keyline
/// so focus remains clearly visible on pure white, bright pastel, and dark cover art.
pub fn focus_ring(p: &Painter, t: &Theme, rect: Rect, r: f32, s: f32, glow: f32) {
    if glow <= 0.01 || !rect.is_positive() {
        return;
    }
    if is_steam_skin_ctx(p.ctx()) {
        let g = glow.clamp(0.0, 1.0);
        let safe_s = if s.is_finite() { s.max(0.1) } else { 1.0 };
        let steam_r = radius(r.clamp(2.0 * safe_s, 4.0 * safe_s));
        let inner_w = (1.25 * safe_s).clamp(1.0, 2.0);
        let ring_w = (2.0 * safe_s).clamp(1.5, 3.5);
        p.rect_stroke(
            rect,
            steam_r,
            Stroke::new(inner_w, SpPalette::GREYNEUTRAL_2.gamma_multiply(0.9 * g)),
            StrokeKind::Inside,
        );
        p.rect_stroke(
            rect,
            steam_r,
            Stroke::new(ring_w, SpPalette::FOCUS_BG.gamma_multiply(g)),
            StrokeKind::Outside,
        );
        return;
    }
    let (outer_halo, primary_stroke, inner_keyline) = focus_contrast_colors(t, glow);
    let r_corner = radius(r);
    let inner_w = (1.75 * s).clamp(1.25, 3.0);
    let primary_w = (2.25 * s).clamp(1.5, 4.0);
    let halo_expand = (2.5 * s).max(2.0);
    let halo_w = (3.0 * s).clamp(2.0, 5.0);

    p.rect_stroke(
        rect.expand(halo_expand),
        radius(r + halo_expand),
        Stroke::new(halo_w, outer_halo),
        StrokeKind::Outside,
    );
    p.rect_stroke(rect, r_corner, Stroke::new(inner_w, inner_keyline), StrokeKind::Inside);
    p.rect_stroke(rect, r_corner, Stroke::new(primary_w, primary_stroke), StrokeKind::Outside);
}

/// Paint the verbatim Steam Game Mode (`sp.css`) 4-stage animated `.FocusRing`:
/// - Collapsing white outline (`12px -> 2px` over `0.4s ease`, modulated by `outline_alpha`
///   and the 20-cycle `1.2s` breathing pulse).
/// - Subtle white flash wash (`0.08 -> 0.0` over `0.5s ease`).
///
/// Strictly for `ActiveSkin::SteamGameMode`; never alters `ActiveSkin::AuroraDefault`.
pub(crate) fn steam_focus_ring_animated(
    p: &Painter,
    rect: Rect,
    r: f32,
    s: f32,
    sample: super::ui_motion::SteamFocusRingSample,
) {
    super::steam_ui::primitives::sp_focus_frame(p, rect, r, s, sample);
}

fn track_bg(t: &Theme) -> Color32 {
    if t.dark {
        Color32::from_white_alpha(28)
    } else {
        Color32::from_black_alpha(26)
    }
}

// QA is off by default. Never buffer arbitrary painter strings: line/wrapped are also used for
// conversations, account names and editable controls. Unknown text deliberately yields null.
enum QaPaintLabel { Semantic(Option<String>), Control(String), Catalog(u32) }
thread_local! {
    static QA_PAINT_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static QA_PAINT: std::cell::RefCell<Vec<(Rect,QaPaintLabel)>> = const { std::cell::RefCell::new(Vec::new()) };
    // Separate from underlying page geometry: a menu may cover a private header.
    static QA_MENU_CONTROLS: std::cell::RefCell<Vec<(egui::Id, Rect, Option<String>)>> = const { std::cell::RefCell::new(Vec::new()) };
    static QA_GAME_TITLE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
#[inline]
pub(super) fn qa_paint_enabled() -> bool {
    QA_PAINT_ON.with(|v| v.get())
}

pub(super) fn qa_begin_frame(enabled: bool) {
    let was=QA_PAINT_ON.with(|v|v.replace(enabled));
    if was || enabled {QA_MENU_CONTROLS.with(|v| v.borrow_mut().clear());QA_PAINT.with(|v|v.borrow_mut().clear());QA_GAME_TITLE.with(|v|*v.borrow_mut()=None);}
}
pub(super) fn qa_allow_game_title(title: Option<&str>) {
    if QA_PAINT_ON.with(|v|v.get()) {
        QA_GAME_TITLE.with(|s|*s.borrow_mut()=title.and_then(super::qa_state::safe_title));
    }
}
/// Only static UI vocabulary can be published as a control. Never record arbitrary
/// row notes/values, user-selected names, chat text or a path component.
const CONTROL: &[&str] = &[
    "Basic View", "Advanced View",
    "Switch to Desktop", "Change Account", "Exit Big Picture", "Exit Big Picture Mode",
    "Quit Aurora", "Return to game", "Resume game", "Exit game", "Stop game", "Lock",
    "System Power", "System power", "Shut down", "Sign out of account", "Sign out", "Exit anyway",
    "Running game", "View game details", "Game details", "Switch Windows", "Achievements",
    "Guides", "Notes", "Broadcasts", "News", "Profile", "Controller settings",
    "Disable plugin", "Enable plugin", "Reload plugin",
    "Hide from plugin list", "Show in plugin list", "Move up",
    "Move down", "Clear quarantine", "Sort alphabetically",
    "Use manual order", "Plugin order", "Install plugin", "Install plugin (Local ZIP)",
    "Install plugin (Store)", "Update plugin", "Upgrade plugin", "Roll back plugin",
    "Uninstall plugin", "Refresh", "Refresh plugin list", "Default Proton",
    "Saved permissions", "Revoke permission", "Check updates", "Confirm install",
    "Confirm upgrade", "Confirm rollback", "Confirm uninstall",
    "Reset quarantine & retry",
    "Clear shader cache (this game only)", "Clean compatibility prefix (preserves saves)",
    "Confirm shader cache cleanup", "Confirm compatibility prefix cleanup", "Confirm cleanup",
    "Uninstalling…", "Size on disk", "Location", "Security", "In-game overlay", "Appearance",
    "Interface", "Cloud", "Family", "Friends & Chat", "Account",
    "Accessibility", "Achievement unlocked pop-ups", "Active input languages",
    "Add Aurora game library", "Add library folder or restore backup (desktop)", "Advanced",
    "Advanced controller settings (desktop)", "All Games", "All settings (leaves Big Picture)",
    "Allow background processing of Vulkan shaders", "Allow downloads during gameplay",
    "Allow downloads while playing", "Apply", "Ask which account to use", "Audio", "Audio input",
    "Audio output", "Aurora version", "Auto", "Auto Do Not Disturb in games",
    "Auto-mute on unplug", "Auto-sleep on AC", "Auto-sleep on battery", "Automatic",
    "Automatic updates", "Automatically Set Resolution", "Automatically Scale User Interface", "Back", "Battery", "Battery charge limit",
    "Battery health", "Betas", "Bluetooth", "Brightness", "Browse files", "Browse local files",
    "Button hints", "Cancel", "Cancel preview", "Charge limit (last sensor reading)", "Charge limit request",
    "Clean up", "Cleanup", "Clear picture cache", "Close", "Close to tray", "Cold-Boot Clock Sync",
    "Collections", "Color", "Color Gamut Preset", "Color temperature", "Color vibrancy",
    "Colorblind Filter", "Compatibility", "Compile shaders before a game starts", "Confirm",
    "Confirm move", "Connect to hidden network", "Continue", "Controller", "Controller Settings",
    "Controller layout cloud sync", "Controller vibration (rumble)", "Controllers connected",
    "Cooling fans (RPM, read-only)", "Current button layout", "Customization", "DLC", "Decky",
    "Default", "Default install drive", "Default virtual controller",
    "Default virtual controller target", "Desktop", "Details", "Dim screen on AC",
    "Dim screen on battery", "Disable", "Disconnect Wi-Fi", "Display", "Display Scaling Mode",
    "Do Not Disturb", "Dock & External Display Profile", "Done", "Download complete pop-ups",
    "Download region", "Download settings", "Downloads", "Dual-trackpad sensitivity", "Enable",
    "Enable Steam Cloud", "Enable Steam Input for PlayStation controllers",
    "Enable Steam Input for Switch Pro controllers", "Enable Steam Input for Xbox controllers",
    "Enable Steam Input for generic controllers", "Enable gyroscope & motion sensors",
    "Enable shader pre-caching", "Example binding", "External display apply status",
    "External display mode", "FPS counter", "Family data", "Favorites", "Filter",
    "Finish test and restore previous targets", "Frame Limit", "Friends", "From", "Fullscreen",
    "Game Recording", "Game Rumble", "Game Settings", "Game Versions & Betas", "Game rumble",
    "Gamepad", "General", "Global face button layout", "Graphics", "Gyro calibration",
    "Gyro sensitivity", "Gyroscope (global)", "HDR Color Guard",
    "Hardware / NPU Telemetry (Read-Only)", "Held button repeat", "Help", "Hidden Games",
    "Hide chat previews", "High Contrast", "High contrast color", "Home", "Install", "Installed",
    "Installed Files", "Installed games by storage", "Instant menus", "Interface Skin",
    "Interface haptics", "Interface size", "Internet", "Keep awake during downloads & games",
    "Key hover haptics", "Keyboard", "Keyboard opacity", "Keyboard scale",
    "Keyboard touchpad haptics", "Language", "Large artwork mode", "Launch",
    "Launcher clock time zone", "Layout description", "Left stick deadzone",
    "Left stick deadzone (global)", "Library", "Library folders", "Library opens on",
    "Limit bandwidth", "Lock Family View", "Manage", "Manage plugins", "Manage your Steam Family",
    "Max safe volume", "Media", "Microphone input", "Microphone mute", "Mode", "More", "Move",
    "Move content", "Move to EG8Y7", "NPU power status (read-only)", "Network", "Network details",
    "New chat messages", "Night Mode Warmth", "Night mode", "Nintendo face-button layout (global)",
    "No", "No installed Proton versions found.", "Notification corner", "Notifications", "OK",
    "Off", "Offline mode", "On", "Only show product updates in What's New", "Open",
    "Open notifications", "Overview", "P1 (R4)", "P2 (L4)", "P3 (R5)", "P4 (L5)",
    "Parallel connections", "Pause", "Pending cloud saves", "Performance",
    "Personalized store content on Home", "Picture cache", "Play", "Plugins", "Power",
    "Preview button layout", "Preview overlay", "Privacy", "Privacy and security", "Properties",
    "Quick Access", "Quick Settings", "Recording mode", "Recording quality", "Reduce Motion",
    "Refresh Proton list", "Refresh Rate", "Refresh Steam Family", "Refresh controllers",
    "Refresh rate", "Refresh storage info", "Reload themes", "Reorder controllers",
    "Reset Display Colors to Default", "Reset calibration", "Resolution", "Restart", "Resume",
    "Return to Gaming Mode", "Review", "Right stick deadzone", "Run Clock Sync Diagnostics",
    "SSH safety guard", "Save", "Save scale", "Saved Proton is unavailable", "Screenshot management",
    "Scroll speed", "Search", "Select", "Session", "Settings", "Settings view", "Shortcut",
    "Show What's new", "Show speeds in bits per second", "Show the overlay in games", "Shut Down",
    "Sleep", "Sleep inhibition", "Smooth scrolling", "Sort", "Sort by", "Speed limit",
    "Start Aurora in Big Picture", "Start offline when Steam is unreachable", "Status",
    "Steam Cloud", "Steam Input for Xbox controllers", "Steam notifications", "Stick sensitivity",
    "Stop", "Storage", "Store", "Store preferences", "Streaming support", "Swap A and B",
    "Switch to fallback audio output", "Sync System Clock Now", "System",
    "System diagnostics (read-only)", "Target volume", "Test Device Inputs",
    "Test a short vibration pulse", "Test vibration", "To", "Touchscreen", "Trigger threshold",
    "UI navigation sounds", "UI Scale", "UI Text Scale", "Uninstall", "Unlock Family View", "Update", "Updates",
    "Use Nintendo button layout", "Use schedule", "Verify integrity of game files",
    "Vibration (global)", "Volume", "Wi-Fi", "Wi-Fi status", "Workshop", "Yes",
];

fn qa_control_label(text: &str) -> Option<&'static str> {
    if text.is_empty() || text.len() > 2048 { return None; }
    for template in ["Move to {path}", i18n::tr("Move to {path}")] {
        if let Some((prefix, suffix)) = template.split_once("{path}")
            && let Some(path) = text.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix))
            && let Some(rest) = path.strip_prefix("/run/media/")
        {
            // Only export the known public device alias, never a username, custom
            // volume name, or library path. Unknown media get a static action.
            let mut parts = rest.split('/');
            if parts.clone().any(|c| c.is_empty() || c == "." || c == ".." || c.contains('\\') || c.chars().any(char::is_control)) {
                return None;
            }
            return Some(if parts.any(|c| c == "EG8Y7") { "Move to EG8Y7" } else { "Move" });
        }
    }
    qa_exact_control_label(text)
}

fn qa_exact_control_label(text: &str) -> Option<&'static str> {
    CONTROL.iter().find_map(|&english| {
        if text == english { Some(english) } else {
            let localized = i18n::tr(english);
            (text == localized).then_some(localized)
        }
    })
}
pub(super) fn qa_choice_label(text: &str) -> Option<&'static str> {
    if !QA_PAINT_ON.with(|v| v.get()) { return None; }
    qa_control_label(text)
}
fn qa_push_control(p: &Painter, rect: Rect, text: &str) {
    let clipped = rect.intersect(p.clip_rect());
    if !clipped.is_positive() { return; }
    let Some(label) = super::qa_state::safe_title(text) else { return; };
    QA_PAINT.with(|v| {
        let mut items = v.borrow_mut();
        if items.len() < 512 { items.push((clipped, QaPaintLabel::Control(label))); }
    });
}
pub(crate) fn qa_record_control(p: &Painter, rect: Rect, label: &str) {
    if !QA_PAINT_ON.with(|v| v.get()) { return; }
    let rect = rect.intersect(p.clip_rect());
    if !rect.is_positive() { return; }
    let safe = qa_control_label(label).and_then(super::qa_state::safe_title);
    QA_PAINT.with(|v| {
        let mut items = v.borrow_mut();
        // A redacted control still owns its space: never use its painted value or note instead.
        if items.len() < 512 { items.push((rect, QaPaintLabel::Semantic(safe))); }
    });
}
// Movie QA is deliberately separate from local accessibility: only this
// finite status vocabulary can cross the QA boundary, never a title or URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MovieCardQaStatus {
    Default, CachedOnly, Unavailable, Downloaded, Downloading, Failed,
    NotDownloaded, Unknown, PlaybackFailed,
}
impl MovieCardQaStatus {
    pub(super) fn label(self) -> String {
        use i18n::t;
        let status = match self {
            Self::Default => return t!("Default").into(),
            Self::CachedOnly => t!("Cached; this format isn't supported offline.").to_owned(),
            Self::Unavailable => t!("Unavailable: no verified playable startup movie.").to_owned(),
            Self::Downloaded => t!("Downloaded").to_owned(),
            Self::Downloading => t!("Downloading").to_owned(),
            Self::Failed => t!("Download failed").to_owned(),
            Self::NotDownloaded => i18n::steam_loc_or("#Settings_Customization_StartupVideo_NotDownloaded", t!("Not downloaded")),
            Self::Unknown => t!("Download status not confirmed").to_owned(),
            Self::PlaybackFailed => t!("Could not play startup movie.").to_owned(),
        };
        format!("{} \u{b7} {}", i18n::steam_loc_or(
            "#Settings_Customization_StartupVideo_Type_PointsShop", "From Points Shop"), status)
    }
}
pub(super) fn qa_record_movie_card_status(p: &Painter, rect: Rect, status: MovieCardQaStatus) {
    if !QA_PAINT_ON.with(|v| v.get()) || !rect.is_positive() || !p.clip_rect().contains_rect(rect) { return; }
    let label = status.label();
    let safe = (label.len() <= 2048).then(|| super::qa_state::safe_title(&label)).flatten();
    QA_PAINT.with(|v| {
        let mut items = v.borrow_mut();
        if items.len() < 512 { items.push((rect, QaPaintLabel::Semantic(safe))); }
    });
}

/// Record explicit menu labels only. Geometry from a nickname, value or underlying page
/// cannot win a left-menu lookup, even where it overlaps a focused row.
pub(super) fn qa_record_menu_control(p: &Painter, id: egui::Id, rect: Rect, label: &str) {
    if !QA_PAINT_ON.with(|v| v.get()) { return; }
    let rect = rect.intersect(p.clip_rect());
    if !rect.is_positive() { return; }
    qa_record_control(p, rect, label);
    let safe = qa_exact_control_label(label).and_then(super::qa_state::safe_title);
    QA_MENU_CONTROLS.with(|v| {
        let mut v = v.borrow_mut();
        if v.len() < 64 { v.push((id, rect, safe)); }
    });
}

pub(super) fn qa_menu_label(id: egui::Id, rect: Rect) -> Option<String> {
    if !QA_PAINT_ON.with(|v| v.get()) || !rect.is_positive() { return None; }
    QA_MENU_CONTROLS.with(|v| v.borrow().iter().rev()
        .find(|(key, r, _)| *key == id && r.intersects(rect))
        .and_then(|(_, _, label)| label.clone()))
}

fn qa_record(p: &Painter, rect: Rect, text: &str) {
    if !QA_PAINT_ON.with(|v| v.get()) { return; }
    if let Some(safe) = qa_control_label(text) {
        qa_push_control(p, rect, safe);
    } else if QA_GAME_TITLE.with(|v| v.borrow().as_deref() == Some(text)) {
        qa_push_control(p, rect, text);
    }
}
fn qa_catalog_art(urls:&[&str])->Option<u32> {
    // Match *only* known public Steam CDN app directories (not private/local artwork or arbitrary URLs).
    urls.iter().find_map(|url| {
        let Some((host,path))=url.strip_prefix("https://").and_then(|x|x.split_once('/')) else {return None;};
        if !matches!(host,"cdn.akamai.steamstatic.com"|"cdn.cloudflare.steamstatic.com"|"shared.akamai.steamstatic.com"|
            "shared.cloudflare.steamstatic.com"|"cdn.fastly.steamstatic.com"|"shared.fastly.steamstatic.com") {return None;}
        let Some(rest)=path.strip_prefix("steam/apps/").or_else(||path.strip_prefix("store_item_assets/steam/apps/")) else {return None;};
        rest.split_once('/')?.0.parse::<u32>().ok().filter(|id|*id>0 && *id<0x8000_0000)
    })
}
fn qa_lookup<T>(focus_rect:Rect, get:impl FnOnce(&QaPaintLabel)->Option<T>)->Option<T> {
    if !QA_PAINT_ON.with(|v|v.get()) || !focus_rect.is_positive(){return None;}
    QA_PAINT.with(|v| {
        let items=v.borrow();
        items.iter().rev().filter(|(r,_)|focus_rect.contains(r.center()) || r.contains(focus_rect.center()))
            .min_by(|(a,_),(b,_)|a.center().distance_sq(focus_rect.center()).total_cmp(&b.center().distance_sq(focus_rect.center())))
            .and_then(|(_,label)|get(label))
    })
}
fn qa_semantic(rect: Rect) -> Option<Option<String>> {
    if !QA_PAINT_ON.with(|v|v.get()) || !rect.is_positive() { return None; }
    QA_PAINT.with(|v| {
        let items = v.borrow();
        items.iter().rev().filter_map(|(r, label)| match label {
            QaPaintLabel::Semantic(s) if r.contains(rect.center()) || rect.contains(r.center()) =>
                Some((r.center().distance_sq(rect.center()), s)),
            _ => None,
        }).min_by(|a,b| a.0.total_cmp(&b.0)).map(|(_,s)| s.clone())
    })
}
pub(super) fn qa_lookup_label(rect:Rect)->Option<String> {
    if let Some(s) = qa_semantic(rect) { return s; }
    qa_lookup(rect,|v|if let QaPaintLabel::Control(s)=v {Some(s.clone())}else{None})
}
pub(super) fn qa_lookup_catalog(rect:Rect)->Option<u32> {
    if qa_semantic(rect).is_some() { return None; }
    qa_lookup(rect,|v|if let QaPaintLabel::Catalog(id)=v {Some(*id)}else{None})
}

/// One line of text, cut with "…" to fit `max_width`. Returns its rect.
pub fn line(p: &Painter, pos: Pos2, align: Align2, text: &str, font: FontId, color: Color32, max_width: f32) -> Rect {
    let galley = layout_line(p, text, font, color, max_width);
    line_galley(p, pos, align, text, galley, color)
}

pub(super) fn layout_line(p: &Painter, text: &str, font: FontId, color: Color32, max_width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple(text.to_string(), font, color, max_width.max(1.0));
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

/// Paint an already laid-out line, retaining the standard redacted QA record.
pub(super) fn line_galley(
    p: &Painter, pos: Pos2, align: Align2, text: &str,
    galley: std::sync::Arc<egui::Galley>, color: Color32,
) -> Rect {
    let rect = align.anchor_size(pos, galley.size());
    let origin = rect.min - galley.rect.min.to_vec2();
    qa_record(p, rect, text);
    p.galley(origin, galley, color);
    rect
}

/// Measure the exact same wrapping without painting or recording clipped text.
pub(super) fn wrapped_galley(p: &Painter, text: &str, font: FontId, color: Color32, max_width: f32, rows: usize) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple(text.to_string(), font, color, max_width.max(1.0));
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

/// Wrapped text, at most `rows` lines. Returns its rect.
pub fn wrapped(p: &Painter, pos: Pos2, text: &str, font: FontId, color: Color32, max_width: f32, rows: usize) -> Rect {
    let galley = wrapped_galley(p, text, font, color, max_width, rows);
    let rect = Rect::from_min_size(pos, galley.size());
    qa_record(p,rect,text);
    p.galley(pos, galley, color);
    rect
}

pub fn text_width(p: &Painter, text: &str, font: FontId) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    p.layout_no_wrap(text.to_string(), font, Color32::WHITE).size().x
}

/// A soft drop shadow / glow under a raised thing.
pub fn shadow(p: &Painter, rect: Rect, r: f32, s: f32, strength: f32, color: Color32) {
    draw_shadow(p, rect, r, s, strength, color, 12.0);
}

fn draw_shadow(p: &Painter, rect: Rect, r: f32, s: f32, strength: f32, color: Color32, offset_y: f32) {
    if strength <= 0.01 || !rect.is_positive() || color.a() == 0 {
        return;
    }
    let sh = Shadow {
        offset: [0, (offset_y * s * strength).clamp(0.0, 127.0) as i8],
        blur: (44.0 * s).clamp(0.0, 255.0) as u8,
        spread: (2.0 * s * strength).clamp(0.0, 255.0) as u8,
        color: color.gamma_multiply(strength),
    };
    p.add(sh.as_shape(rect, radius(r)));
}

/// A light sheen that sweeps across `rect` once, `e` going 0→1.
pub fn sheen(p: &Painter, rect: Rect, e: f32) {
    if is_reduced_motion_ctx(p.ctx()) || !(0.0..1.0).contains(&e) || !rect.intersect(p.clip_rect()).is_positive() {
        return;
    }
    let alpha = ((std::f32::consts::PI * e).sin() * 0.16 * 255.0) as u8;
    if alpha == 0 {
        return;
    }
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let w = rect.width().max(rect.height()) * 0.45;
    let x = rect.left() - w + (rect.width() + 2.0 * w) * e;
    let tilt = rect.height() * 0.5;
    let c = Color32::from_white_alpha(alpha);
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(6);
    mesh.indices.reserve(12);
    // A slanted band: clear edges, bright middle.
    let pts = [
        (pos2(x - w / 2.0 + tilt, rect.top()), Color32::TRANSPARENT),
        (pos2(x + tilt, rect.top()), c),
        (pos2(x + w / 2.0 + tilt, rect.top()), Color32::TRANSPARENT),
        (pos2(x - w / 2.0 - tilt, rect.bottom()), Color32::TRANSPARENT),
        (pos2(x - tilt, rect.bottom()), c),
        (pos2(x + w / 2.0 - tilt, rect.bottom()), Color32::TRANSPARENT),
    ];
    for (pos, col) in pts {
        mesh.colored_vertex(pos, col);
    }
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);
    p.add(mesh);
}

/// A round glow: `color` in the middle fading to nothing at `r`.
pub fn glow(p: &Painter, center: Pos2, r: f32, color: Color32) {
    if !r.is_finite() || r <= 0.0 || color.a() == 0 {
        return;
    }
    const SEGMENTS: usize = 40;
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(SEGMENTS + 1);
    mesh.indices.reserve(SEGMENTS * 3);
    mesh.colored_vertex(center, color);
    let step = std::f32::consts::TAU / SEGMENTS as f32;
    for i in 0..SEGMENTS {
        let (sin, cos) = (i as f32 * step).sin_cos();
        mesh.colored_vertex(center + vec2(cos, sin) * r, Color32::TRANSPARENT);
    }
    for i in 1..SEGMENTS as u32 {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, SEGMENTS as u32, 1);
    p.add(mesh);
}

/// A game's art in a tile that grows and glows with focus.
/// `urls` in order of preference. Returns the drawn (grown) rect.
pub fn art_tile(ui: &mut Ui, t: &Theme, rect: Rect, urls: &[&str], title: &str, hit: &Hit, s: f32, sheen_e: f32) -> Rect {
    let steam = is_steam_skin_ctx(ui.ctx());
    let reduced = is_reduced_motion_ctx(ui.ctx());
    let r = if steam { 4.0 * s } else { 10.0 * s };
    let r_corner = radius(r);
    let growth = if reduced {
        1.0
    } else if steam {
        1.0 + 0.04 * super::ui_motion::cubic_bezier_steam_focus(hit.glow)
    } else {
        1.0 + 0.07 * hit.glow
    };
    let shown = grow(rect, growth);
    if QA_PAINT_ON.with(|v|v.get()) {
        let area=shown.intersect(ui.clip_rect());
        if let Some(id)=qa_catalog_art(urls).filter(|_|area.is_positive()){
            // Hold only the public AppID. Never copy an alias from the tile's caller.
            QA_PAINT.with(|v|{let mut v=v.borrow_mut();if v.len()<512 {v.push((area,QaPaintLabel::Catalog(id)));}});
        } else {qa_record(ui.painter(),shown,title);}
    }
    shadow(ui.painter(), shown, r, s, 0.35 + 0.65 * hit.glow, Color32::from_black_alpha(200));
    if !w::paint_portrait_capsule_first(ui, shown, urls, r_corner) {
        // Loading, or no art at all: the name on a gradient (like the library's tiles).
        title_card(ui.painter(), t, shown, title, s);
    }
    let p = ui.painter();
    if hit.focused && !reduced {
        sheen(p, shown, sheen_e);
    }
    if hit.glow > 0.01 {
        focus_ring(p, t, shown, r, s, hit.glow);
    } else {
        let edge = if steam {
            SpPalette::GREYNEUTRAL_8.gamma_multiply(0.55)
        } else if t.dark {
            Color32::from_white_alpha(18)
        } else {
            Color32::from_black_alpha(24)
        };
        p.rect_stroke(shown, r_corner, Stroke::new(s.clamp(0.75, 1.5), edge), StrokeKind::Inside);
    }
    shown
}

/// Art-less card: the title on the theme's gradient.
pub fn title_card(p: &Painter, t: &Theme, rect: Rect, title: &str, s: f32) {
    qa_record(p,rect,title);
    if is_steam_skin_ctx(p.ctx()) {
        let r = 4.0 * s;
        let r_corner = radius(r);
        p.rect_filled(rect, r_corner, SpPalette::GREYNEUTRAL_6);
        let inner = rect.shrink(1.0);
        if inner.is_positive() {
            w::gradient(
                &p.with_clip_rect(inner),
                inner,
                SpPalette::GREYNEUTRAL_7,
                SpPalette::GREYNEUTRAL_2,
                false,
            );
        }
        p.rect_stroke(rect, r_corner, Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.65)), StrokeKind::Inside);
        wrapped(
            p,
            rect.min + vec2(14.0 * s, 14.0 * s),
            title,
            w::font_bold(20.0 * s),
            SpPalette::HIGH_EMPHASIS,
            (rect.width() - 28.0 * s).max(1.0),
            4,
        );
        return;
    }
    let r = 10.0 * s;
    p.rect_filled(rect, radius(r), t.surface);
    let inner = rect.shrink(r);
    if inner.is_positive() {
        w::gradient(&p.with_clip_rect(inner), inner, t.accent.gamma_multiply(0.25), t.accent_2.gamma_multiply(0.25), true);
    }
    wrapped(p, rect.min + vec2(16.0 * s, 16.0 * s), title, w::font_bold(22.0 * s), t.text, rect.width() - 32.0 * s, 4);
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Play,
    Primary,
    Secondary,
    Danger,
    /// Shown but does nothing now (Queued…).
    Muted,
}

/// A big pill button. `progress` fills it (downloads).
pub fn pill(ui: &Ui, t: &Theme, rect: Rect, icon: Option<&str>, label: &str, kind: Kind, hit: &Hit, s: f32, progress: Option<f32>) -> Rect {
    let p = ui.painter();
    let steam = is_steam_skin_ctx(ui.ctx());
    let reduced = is_reduced_motion_ctx(ui.ctx());
    let shown = if reduced {
        rect
    } else if steam {
        grow(rect, 1.0 + 0.02 * hit.glow)
    } else {
        grow(rect, 1.0 + 0.04 * hit.glow)
    };
    qa_record(p,shown,label);
    let r = if steam { 4.0 * s } else { shown.height() / 2.0 };
    let r_corner = radius(r);
    let (fill, text) = if steam {
        let (base_fill, base_text) = match kind {
            Kind::Play => (SpPalette::PLAY_GREEN, SpPalette::GREYNEUTRAL_2),
            Kind::Primary => (SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_2),
            Kind::Danger => (SpPalette::DANGER, SpPalette::HIGH_EMPHASIS),
            Kind::Secondary => (SpPalette::GREYNEUTRAL_6, SpPalette::HIGH_EMPHASIS),
            Kind::Muted => (SpPalette::GREYNEUTRAL_2, SpPalette::GREYNEUTRAL_11),
        };
        if kind == Kind::Muted {
            (w::mix(base_fill, SpPalette::GREYNEUTRAL_6, hit.glow), base_text)
        } else {
            let fg = if hit.focused || hit.glow > 0.5 { SpPalette::FOCUS_INK } else { base_text };
            (w::mix(base_fill, SpPalette::FOCUS_BG, hit.glow), fg)
        }
    } else {
        let (base_fill, base_text) = match kind {
            Kind::Play => (t.play, Color32::WHITE),
            Kind::Primary => (t.accent, t.on_accent),
            Kind::Danger => (t.danger, Color32::WHITE),
            Kind::Secondary => (w::mix(t.raised, Color32::WHITE, 0.06), t.text),
            Kind::Muted => (t.surface, t.text_dim),
        };
        (w::mix(base_fill, Color32::WHITE, 0.12 * hit.glow), base_text)
    };
    if !steam {
        if matches!(kind, Kind::Play | Kind::Primary) {
            draw_shadow(p, shown, r, s, 0.3 + 0.5 * hit.glow, fill, 0.0);
        } else {
            shadow(p, shown, r, s, 0.3 + 0.5 * hit.glow, Color32::from_black_alpha(160));
        }
    }
    p.rect_filled(shown, r_corner, fill);
    if let Some(f) = progress {
        let done = Rect::from_min_size(shown.min, vec2(shown.width() * f.clamp(0.0, 1.0), shown.height()));
        let prog_fill = if steam { SpPalette::BLUE_8 } else { w::mix(t.accent, Color32::WHITE, 0.1) };
        p.with_clip_rect(done).rect_filled(shown, r_corner, prog_fill);
    }
    // Only the active, visible primary action gets the decorative sheen.
    if !steam && !reduced && hit.focused && ui.is_rect_visible(shown) && matches!(kind, Kind::Play | Kind::Primary) {
        let time = ui.input(|i| i.time) as f32;
        sheen(p, shown, (time * 0.25).fract() * 2.5);
    }
    if hit.glow > 0.01 {
        if steam {
            focus_ring(p, t, shown, r, s, hit.glow);
        } else {
            let g = hit.glow.clamp(0.0, 1.0);
            let keyline = if relative_luminance(fill) > 0.55 {
                Color32::from_black_alpha((170.0 * g).round() as u8)
            } else {
                Color32::from_white_alpha((195.0 * g).round() as u8)
            };
            p.rect_stroke(shown, r_corner, Stroke::new((1.5 * s).clamp(1.0, 2.5), keyline), StrokeKind::Inside);
        }
    } else if matches!(kind, Kind::Secondary | Kind::Muted) {
        let border = if steam {
            SpPalette::GREYNEUTRAL_8
        } else if t.dark {
            Color32::from_white_alpha(26)
        } else {
            Color32::from_black_alpha(28)
        };
        p.rect_stroke(shown, r_corner, Stroke::new(s.clamp(1.0, 1.5), border), StrokeKind::Inside);
    }
    let font = w::font_bold(24.0 * s);
    let icon_w = if icon.is_some() { 30.0 * s } else { 0.0 };
    let label_galley = (!label.is_empty()).then(|| {
        let max_label_w = (shown.width() - icon_w - 20.0 * s).max(1.0);
        let mut job = LayoutJob::simple(label.to_string(), font, text, max_label_w);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    });
    let label_w = label_galley.as_ref().map_or(0.0, |g| g.size().x);
    let start = shown.center().x - (label_w + icon_w) / 2.0;
    if let Some(i) = icon.filter(|i| !i.is_empty()) {
        p.text(pos2(start, shown.center().y), Align2::LEFT_CENTER, i, w::font(24.0 * s), text);
    }
    if let Some(galley) = label_galley {
        let text_rect = Align2::LEFT_CENTER.anchor_size(pos2(start + icon_w, shown.center().y), galley.size());
        p.galley(text_rect.min, galley, text);
    }
    shown
}

/// Width a pill needs for this label.
pub fn pill_width(ui: &Ui, icon: bool, label: &str, s: f32) -> f32 {
    let label_w = text_width(ui.painter(), label, w::font_bold(24.0 * s));
    (label_w + if icon { 30.0 * s } else { 0.0 } + 72.0 * s).max(MIN_HIT_TARGET_PX)
}

/// Thin progress bar with a subtle moving shine when `animate` is true.
pub fn bar(ui: &Ui, t: &Theme, rect: Rect, value: f32, animate: bool) {
    if !ui.is_rect_visible(rect) { return; }
    let p = ui.painter();
    let steam = is_steam_skin_ctx(ui.ctx());
    let reduced = is_reduced_motion_ctx(ui.ctx());
    let r = if steam { (rect.height() / 2.0).min(4.0) } else { rect.height() / 2.0 };
    let r_corner = radius(r);
    p.rect_filled(rect, r_corner, if steam { SpPalette::GREYNEUTRAL_2 } else { track_bg(t) });
    let safe_value = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
    let done = Rect::from_min_size(rect.min, vec2(rect.width() * safe_value, rect.height()));
    if done.width() > 0.5 {
        let c = p.with_clip_rect(done);
        if steam {
            c.rect_filled(rect, r_corner, SpPalette::BLUE_8);
        } else {
            w::gradient(&c, rect, t.accent, t.accent_2, true);
        }
        if animate && safe_value < 1.0 && !reduced && ui.is_rect_visible(done) {
            let time = ui.input(|i| i.time) as f32;
            sheen(&c, Rect::from_min_size(done.min, vec2(done.width().max(rect.height() * 4.0), rect.height())), (time * 0.6).fract());
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

/// Static, battery-friendly loading placeholder for Big Picture (never spins an idle 30fps loop).
pub fn skeleton(ui: &Ui, _t: &Theme, rect: Rect, r: CornerRadius) {
    #[cfg(test)]
    if !is_steam_skin_ctx(ui.ctx()) {
        paint_skeleton(
            ui, rect, r, _t.surface, _t.surface_hover.gamma_multiply(0.55),
            _t.surface.gamma_multiply(0.85),
        );
        return;
    }
    paint_skeleton(
        ui, rect, r, SpPalette::GREYNEUTRAL_5,
        SpPalette::GREYNEUTRAL_7.gamma_multiply(0.55), SpPalette::GREYNEUTRAL_5.gamma_multiply(0.85),
    );
}

fn paint_skeleton(ui: &Ui, rect: Rect, r: CornerRadius, base: Color32, hi: Color32, lo: Color32) {
    ui.painter().rect_filled(rect, r, base);
    let inner = rect.shrink(1.0);
    if inner.is_positive() {
        w::gradient(
            &ui.painter().with_clip_rect(inner),
            inner,
            hi,
            lo,
            true,
        );
    }
}

/// A compact status badge/pill (for unread counts, running game, Deck telemetry).
pub fn badge(p: &Painter, pos: Pos2, align: Align2, text: &str, s: f32, bg: Color32, fg: Color32) -> Rect {
    let steam = is_steam_skin_ctx(p.ctx());
    let font = w::font_bold(15.0 * s);
    let galley = (!text.is_empty()).then(|| p.layout_no_wrap(text.to_string(), font, fg));
    let tw = galley.as_ref().map_or(0.0, |g| g.size().x);
    let h = 28.0 * s;
    let wdt = (tw + 18.0 * s).max(h);
    let rect = align.anchor_size(pos, vec2(wdt, h));
    let r_corner = radius(if steam { 4.0 * s } else { h / 2.0 });
    p.rect_filled(rect, r_corner, bg);
    let stroke_color = if steam { SpPalette::GREYNEUTRAL_8 } else { fg.gamma_multiply(0.22) };
    p.rect_stroke(rect, r_corner, Stroke::new(s.clamp(0.75, 1.5), stroke_color), StrokeKind::Inside);
    if let Some(g) = galley {
        let text_rect = Align2::CENTER_CENTER.anchor_size(rect.center(), g.size());
        p.galley(text_rect.min, g, fg);
    }
    rect
}

/// A clean horizontal level bar with thumb (for volume, brightness, calibration).
pub fn level_bar(p: &Painter, t: &Theme, rect: Rect, fraction: f32, active: bool) {
    let steam = is_steam_skin_ctx(p.ctx());
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let r = rect.height() / 2.0;
    let r_corner = radius(r);
    let track = if steam { SpPalette::SLIDER_TRACK_UNFILLED } else { track_bg(t) };
    p.rect_filled(rect, r_corner, track);
    let filled = Rect::from_min_size(rect.min, vec2((rect.width() * f).max(rect.height()), rect.height()));
    if f > 0.005 {
        let fill = if steam {
            if active { SpPalette::BLUE_8 } else { SpPalette::GREYNEUTRAL_10 }
        } else if active {
            t.accent
        } else {
            t.text_dim
        };
        p.rect_filled(filled, r_corner, fill);
    }
    let knob_x = rect.left() + r + (rect.width() - rect.height()).max(0.0) * f;
    let knob_center = pos2(knob_x, rect.center().y);
    let knob_r = rect.height() * 0.72;
    let knob_fill = if steam { SpPalette::FOCUS_BG } else { Color32::WHITE };
    let knob_stroke = if steam {
        SpPalette::GREYNEUTRAL_2.gamma_multiply(0.75)
    } else {
        Color32::from_black_alpha(120)
    };
    p.circle_filled(knob_center, knob_r, knob_fill);
    p.circle_stroke(knob_center, knob_r, Stroke::new(1.0, knob_stroke));
}

pub fn glyph_width(p: &Painter, label: &str, round: bool, s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let h = 34.0 * s;
    if round {
        h
    } else {
        (text_width(p, label, w::font_bold(18.0 * s)) + 18.0 * s).max(h)
    }
}

/// Controller / input glyph family for Big Picture prompts, QAM footer, and chord sheets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GlyphFamily {
    #[default]
    Xbox,
    Nintendo,
    PlayStation,
    SteamDeck,
    Keyboard,
}

impl GlyphFamily {
    /// Resolve a [`GlyphFamily`] from `pad_mode` and `swap_ab`.
    pub const fn from_pad_mode(pad_mode: bool, swap_ab: bool) -> Self {
        if !pad_mode {
            Self::Keyboard
        } else if swap_ab {
            Self::Nintendo
        } else {
            Self::Xbox
        }
    }

    /// Resolve a [`GlyphFamily`] from `pad_mode`, `swap_ab`, and an optional live controller name.
    pub fn from_controller_hint(pad_mode: bool, swap_ab: bool, controller_name: Option<&str>) -> Self {
        if !pad_mode {
            return Self::Keyboard;
        }
        if let Some(name) = controller_name {
            let lower = name.to_ascii_lowercase();
            if lower.contains("dualsense")
                || lower.contains("dualshock")
                || lower.contains("playstation")
                || lower.contains("ps5")
                || lower.contains("ps4")
                || lower.contains("sony")
            {
                return Self::PlayStation;
            }
            if lower.contains("steam deck") || lower.contains("neptune") || lower.contains("valve") {
                return Self::SteamDeck;
            }
            if lower.contains("nintendo") || lower.contains("switch") || lower.contains("joy-con") {
                return Self::Nintendo;
            }
        }
        Self::from_pad_mode(true, swap_ab)
    }

    /// Returns `(label, is_round)` for a logical face-button action in this glyph family.
    pub const fn face_glyph(self, action: FaceAction) -> (&'static str, bool) {
        match (self, action) {
            (Self::Xbox | Self::SteamDeck, FaceAction::Confirm) => ("A", true),
            (Self::Xbox | Self::SteamDeck, FaceAction::Back) => ("B", true),
            (Self::Xbox | Self::SteamDeck, FaceAction::Search) => ("X", true),
            #[cfg(test)]
            (Self::Xbox | Self::SteamDeck, FaceAction::Filter) => ("Y", true),
            (Self::Nintendo, FaceAction::Confirm) => ("B", true),
            (Self::Nintendo, FaceAction::Back) => ("A", true),
            (Self::Nintendo, FaceAction::Search) => ("Y", true),
            #[cfg(test)]
            (Self::Nintendo, FaceAction::Filter) => ("X", true),
            (Self::PlayStation, FaceAction::Confirm) => ("×", true),
            (Self::PlayStation, FaceAction::Back) => ("○", true),
            (Self::PlayStation, FaceAction::Search) => ("□", true),
            #[cfg(test)]
            (Self::PlayStation, FaceAction::Filter) => ("△", true),
            (Self::Keyboard, FaceAction::Confirm) => ("Enter", false),
            (Self::Keyboard, FaceAction::Back) => ("Esc", false),
            (Self::Keyboard, FaceAction::Search) => ("/", false),
            #[cfg(test)]
            (Self::Keyboard, FaceAction::Filter) => ("F", false),
        }
    }

    /// Returns `(left_shoulder, right_shoulder)` glyph labels for this family.
    pub const fn shoulder_glyphs(self) -> (&'static str, &'static str) {
        match self {
            Self::PlayStation => ("L1", "R1"),
            Self::Nintendo => ("L", "R"),
            Self::Xbox | Self::SteamDeck => ("LB", "RB"),
            Self::Keyboard => ("Q", "E"),
        }
    }

    /// Returns `(left_trigger, right_trigger)` glyph labels for this family.
    #[cfg(test)]
    pub const fn trigger_glyphs(self) -> (&'static str, &'static str) {
        match self {
            Self::PlayStation => ("L2", "R2"),
            Self::Nintendo => ("ZL", "ZR"),
            Self::Xbox | Self::SteamDeck => ("LT", "RT"),
            Self::Keyboard => ("[", "]"),
        }
    }

    /// Returns the primary guide/home button label for chord sheets.
    pub const fn guide_glyph(self) -> &'static str {
        match self {
            Self::SteamDeck => "STEAM",
            Self::PlayStation => "PS",
            Self::Nintendo => "HOME",
            Self::Xbox => "Guide",
            Self::Keyboard => "Guide",
        }
    }

    /// Returns the Select/View/Share button label for chord sheets.
    pub const fn select_glyph(self) -> &'static str {
        match self {
            Self::PlayStation => "Share",
            Self::Nintendo => "-",
            Self::SteamDeck => "View",
            Self::Xbox => "Select",
            Self::Keyboard => "Tab",
        }
    }

    /// Returns the Start/Menu/Options button label for chord sheets.
    pub const fn start_glyph(self) -> &'static str {
        match self {
            Self::PlayStation => "Options",
            Self::Nintendo => "+",
            Self::SteamDeck => "Menu",
            Self::Xbox => "Start",
            Self::Keyboard => "M",
        }
    }
}

/// Logical face-button role for `swap_ab`-aware controller prompt badges.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FaceAction {
    Confirm,
    Back,
    Search,
    #[cfg(test)]
    Filter,
}

/// A button glyph for the hints: a round "A", a pill "LB", or a key cap.
pub fn glyph(p: &Painter, t: &Theme, left_center: Pos2, label: &str, round: bool, s: f32, flash: f32) -> Rect {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let flash = if flash.is_finite() { flash.clamp(0.0, 1.0) } else { 0.0 };
    let h = 34.0 * s;
    let fill = w::mix(Color32::from_gray(32), t.accent, flash);
    let fg = w::mix(Color32::WHITE, t.on_accent, flash);
    let galley = (!label.is_empty()).then(|| p.layout_no_wrap(label.to_string(), w::font_bold(18.0 * s), fg));
    let wdt = if round {
        h
    } else {
        (galley.as_ref().map_or(0.0, |g| g.size().x) + 18.0 * s).max(h)
    };
    let rect = Rect::from_min_size(pos2(left_center.x, left_center.y - h / 2.0), vec2(wdt, h));
    let stroke = Stroke::new(s.max(1.0), Color32::from_white_alpha(145));
    if round {
        p.circle_filled(rect.center(), h / 2.0, fill);
        p.circle_stroke(rect.center(), (h / 2.0 - stroke.width * 0.5).max(0.0), stroke);
    } else {
        let r_corner = radius(8.0 * s);
        p.rect_filled(rect, r_corner, fill);
        p.rect_stroke(rect, r_corner, stroke, StrokeKind::Inside);
    }
    if let Some(g) = galley {
        let text_rect = Align2::CENTER_CENTER.anchor_size(rect.center(), g.size());
        p.galley(text_rect.min, g, fg);
    }
    rect
}

/// Vertices for a crisp vector chevron triangle centered at `center`.
///
/// When `expanded` is `true`, points downward (`▾`); when `false`, points right (`▸`).
pub fn chevron_triangle_points(center: Pos2, size: f32, expanded: bool) -> [Pos2; 3] {
    let half = size * 0.5;
    let depth = size * 0.36;
    if expanded {
        [
            pos2(center.x - half, center.y - depth),
            pos2(center.x + half, center.y - depth),
            pos2(center.x, center.y + half),
        ]
    } else {
        [
            pos2(center.x - depth, center.y - half),
            pos2(center.x + half, center.y),
            pos2(center.x - depth, center.y + half),
        ]
    }
}

/// Vertices for an upward-pointing vector chevron triangle (`▴`) centered at `center`.
pub fn chevron_triangle_up_points(center: Pos2, size: f32) -> [Pos2; 3] {
    let half = size * 0.5;
    let depth = size * 0.36;
    [
        pos2(center.x, center.y - half),
        pos2(center.x + half, center.y + depth),
        pos2(center.x - half, center.y + depth),
    ]
}

/// Paint a crisp vector chevron triangle using `egui::Shape::convex_polygon`,
/// avoiding missing-glyph tofu boxes (`☒`) for Unicode `▸`/`▾` on handheld fonts.
pub fn chevron_triangle(p: &Painter, center: Pos2, size: f32, expanded: bool, color: Color32) {
    if !size.is_finite() || size <= 0.0 || color.a() == 0 {
        return;
    }
    let pts = chevron_triangle_points(center, size, expanded);
    p.add(egui::Shape::convex_polygon(pts.to_vec(), color, Stroke::NONE));
}

/// Paint an upward-pointing vector chevron triangle (`▴`) for open dropdown triggers.
pub fn chevron_triangle_up(p: &Painter, center: Pos2, size: f32, color: Color32) {
    if !size.is_finite() || size <= 0.0 || color.a() == 0 {
        return;
    }
    let pts = chevron_triangle_up_points(center, size);
    p.add(egui::Shape::convex_polygon(pts.to_vec(), color, Stroke::NONE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_target_rect_enforces_handheld_minimum() {
        let tiny = Rect::from_center_size(pos2(100.0, 50.0), vec2(24.0, 28.0));
        let expanded = hit_target_rect(tiny);
        assert_eq!(expanded.center(), tiny.center());
        assert_eq!(expanded.width(), MIN_HIT_TARGET_PX);
        assert_eq!(expanded.height(), MIN_HIT_TARGET_PX);

        let wide_row = Rect::from_center_size(pos2(200.0, 80.0), vec2(160.0, 30.0));
        let expanded_row = hit_target_rect(wide_row);
        assert_eq!(expanded_row.center(), wide_row.center());
        assert_eq!(expanded_row.width(), 160.0);
        assert_eq!(expanded_row.height(), MIN_HIT_TARGET_PX);

        let large = Rect::from_center_size(pos2(300.0, 120.0), vec2(120.0, 56.0));
        assert_eq!(hit_target_rect(large), large);
    }

    #[test]
    fn row_height_respects_handheld_floor() {
        // Odin 3 1080p@150% logical scale (~0.67): compact 52px row clamps to 44px floor.
        assert_eq!(row_height(52.0, 0.67), MIN_HIT_TARGET_PX);
        assert!((row_height(72.0, 1.0) - 72.0).abs() < 1e-4);
        assert_eq!(row_height(60.0, 0.0), MIN_HIT_TARGET_PX);
        assert_eq!(row_height(60.0, -1.0), MIN_HIT_TARGET_PX);
        assert_eq!(row_height(60.0, f32::NAN), MIN_HIT_TARGET_PX);
        assert_eq!(row_height(f32::INFINITY, 1.0), MIN_HIT_TARGET_PX);
    }

    #[test]
    fn focus_contrast_colors_visible_on_white_and_black_covers() {
        for theme in [Theme::nevko(), Theme::daylight()] {
            let (halo, primary, inner) = focus_contrast_colors(&theme, 1.0);
            assert!(halo.a() > 0, "outer halo should be visible for {}", theme.name);
            assert!(primary.a() >= 200, "primary stroke should be opaque for {}", theme.name);
            assert!(
                relative_luminance(primary) > 0.15,
                "primary stroke must stand out against black cover art for {}",
                theme.name
            );
            assert!(inner.a() >= 180, "inner keyline should be strongly visible for {}", theme.name);
            assert!(
                relative_luminance(inner) < 0.15,
                "inner keyline must stay dark to contrast against white cover art for {}",
                theme.name
            );

            let (h0, p0, i0) = focus_contrast_colors(&theme, 0.0);
            assert_eq!((h0.a(), p0.a(), i0.a()), (0, 0, 0));
        }
    }

    #[test]
    fn grow_and_radius_geometry_bounds() {
        let base = Rect::from_center_size(pos2(50.0, 60.0), vec2(100.0, 80.0));
        let grown = grow(base, 1.07);
        assert!((grown.center().x - 50.0).abs() < 1e-4);
        assert!((grown.center().y - 60.0).abs() < 1e-4);
        assert!((grown.width() - 107.0).abs() < 1e-4);
        assert!((grown.height() - 85.6).abs() < 1e-4);

        assert_eq!(radius(-4.0), CornerRadius::same(0));
        assert_eq!(radius(f32::NAN), CornerRadius::same(0));
        assert_eq!(radius(9.6), CornerRadius::same(10));
        assert_eq!(radius(300.0), CornerRadius::same(255));
    }

    #[test]
    fn relative_luminance_extremes() {
        assert_eq!(relative_luminance(Color32::BLACK), 0.0);
        assert!((relative_luminance(Color32::WHITE) - 1.0).abs() < 1e-5);
        assert!(relative_luminance(Color32::GREEN) > relative_luminance(Color32::RED));
        assert!(relative_luminance(Color32::RED) > relative_luminance(Color32::BLUE));
    }

    #[test]
    fn steam_skin_focus_ring_uses_crisp_white_without_aurora_halo() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                super::super::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0));
        let card = Rect::from_min_size(pos2(40.0, 40.0), vec2(120.0, 60.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus_ring(ui.painter(), &Theme::default(), card, 12.0, 1.0, 1.0);
        });
        textures.finish(&mut out);
        let strokes: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some((r.stroke.color, r.corner_radius)),
            _ => None,
        }).collect();
        // Exactly 2 strokes: dark inner contrast edge + crisp white outer ring (no 3rd halo).
        assert_eq!(strokes.len(), 2);
        assert_eq!(strokes[1].0, Color32::WHITE);
        assert_eq!(strokes[1].1, CornerRadius::same(4));
    }

    #[test]
    fn sheen_suppressed_under_reduced_motion() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0));
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 60.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sheen(ui.painter(), rect, 0.5);
        });
        textures.finish(&mut out);
        let meshes = out.shapes.iter().filter(|s| matches!(s.shape, egui::Shape::Mesh(_))).count();
        assert_eq!(meshes, 0);
    }

    #[test]
    fn chevron_triangle_points_oriented_and_renders_convex_polygon() {
        let center = pos2(100.0, 50.0);
        let collapsed = chevron_triangle_points(center, 12.0, false);
        // Right-pointing: tip is strictly to the right of the vertical base.
        assert!(collapsed[1].x > collapsed[0].x);
        assert!((collapsed[0].x - collapsed[2].x).abs() < 1e-4);
        assert!(collapsed[0].y < collapsed[1].y && collapsed[1].y < collapsed[2].y);

        let expanded = chevron_triangle_points(center, 12.0, true);
        // Down-pointing: tip is strictly below the horizontal base.
        assert!(expanded[2].y > expanded[0].y);
        assert!((expanded[0].y - expanded[1].y).abs() < 1e-4);
        assert!(expanded[0].x < expanded[2].x && expanded[2].x < expanded[1].x);

        let up = chevron_triangle_up_points(center, 12.0);
        // Up-pointing: tip is strictly above the horizontal base.
        assert!(up[0].y < up[1].y);
        assert!((up[1].y - up[2].y).abs() < 1e-4);
        assert!(up[2].x < up[0].x && up[0].x < up[1].x);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            chevron_triangle(ui.painter(), center, 12.0, false, Color32::WHITE);
            chevron_triangle(ui.painter(), center, 12.0, true, Color32::WHITE);
            chevron_triangle_up(ui.painter(), center, 12.0, Color32::WHITE);
            // Degenerate / transparent calls must be ignored.
            chevron_triangle(ui.painter(), center, 0.0, false, Color32::WHITE);
            chevron_triangle(ui.painter(), center, f32::NAN, true, Color32::WHITE);
            chevron_triangle_up(ui.painter(), center, 12.0, Color32::TRANSPARENT);
        });
        textures.finish(&mut out);
        let triangles = out
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Path(p) if p.closed && p.points.len() == 3))
            .count();
        assert_eq!(triangles, 3);
    }

    #[test]
    fn face_action_glyph_respects_swap_ab_and_pill_height_floor() {
        let xbox = GlyphFamily::from_pad_mode(true, false);
        assert_eq!(xbox.face_glyph(FaceAction::Confirm), ("A", true));
        assert_eq!(xbox.face_glyph(FaceAction::Back), ("B", true));
        assert_eq!(xbox.face_glyph(FaceAction::Search), ("X", true));
        assert_eq!(xbox.face_glyph(FaceAction::Filter), ("Y", true));

        let nintendo = GlyphFamily::from_pad_mode(true, true);
        assert_eq!(nintendo.face_glyph(FaceAction::Confirm), ("B", true));
        assert_eq!(nintendo.face_glyph(FaceAction::Back), ("A", true));
        assert_eq!(nintendo.face_glyph(FaceAction::Search), ("Y", true));
        assert_eq!(nintendo.face_glyph(FaceAction::Filter), ("X", true));

        let keyboard = GlyphFamily::from_pad_mode(false, true);
        assert_eq!(keyboard.face_glyph(FaceAction::Confirm), ("Enter", false));
        assert_eq!(keyboard.face_glyph(FaceAction::Back), ("Esc", false));

        assert!(pill_height(0.67) >= MIN_HIT_TARGET_PX);
        assert!(pill_height(1.0) >= MIN_HIT_TARGET_PX);
        assert!(pill_height(f32::NAN) >= MIN_HIT_TARGET_PX);
    }

    #[test]
    fn steam_focus_ring_animated_paints_flash_and_collapsing_outline_and_guards_nan() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0));
        let card = Rect::from_min_size(pos2(40.0, 40.0), vec2(120.0, 60.0));
        let collapsing = super::super::ui_motion::SteamFocusRingSample {
            outline_width_px: 10.0,
            outline_alpha: 0.45,
            flash_alpha: 0.07,
            animating: true,
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            steam_focus_ring_animated(ui.painter(), card, 4.0, 1.0, collapsing);
        });
        textures.finish(&mut out);
        let fills = out
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill.a() > 0))
            .count();
        let strokes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some(r.stroke.width),
                _ => None,
            })
            .collect();
        assert_eq!(fills, 1, "flash wash should emit 1 filled rect");
        assert_eq!(strokes.len(), 1, "collapsing outline should emit 1 outer stroke");
        assert!((strokes[0] - 10.0).abs() < 1e-4);

        // Non-finite sample / rect must emit zero shapes and never panic.
        let bad_sample = super::super::ui_motion::SteamFocusRingSample {
            outline_width_px: f32::NAN,
            outline_alpha: f32::NAN,
            flash_alpha: f32::INFINITY,
            animating: false,
        };
        let mut nan_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            steam_focus_ring_animated(ui.painter(), card, f32::NAN, f32::NAN, bad_sample);
            steam_focus_ring_animated(
                ui.painter(),
                Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(100.0, 50.0)),
                4.0,
                1.0,
                collapsing,
            );
        });
        textures.finish(&mut nan_out);
        assert!(nan_out.shapes.is_empty(), "non-finite sample/rect must emit zero shapes");
    }

    #[test]
    fn legacy_persisted_skin_cannot_select_legacy_skeleton_paint() {
        use crate::bigpicture::steam_skin_switch::{SkinPreferenceStore, publish_active_skin};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let old = SkinPreferenceStore::from_json(r#"{"active_skin":"aurora_default"}"#).unwrap();
        publish_active_skin(&ctx, old.active_skin());
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 200.0));
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 40.0));
        let theme = Theme::daylight();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| skeleton(ui, &theme, rect, CornerRadius::same(10)));
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Rect(s) => s.rect == rect && s.fill == SpPalette::GREYNEUTRAL_5,
            _ => false,
        }));
    }

    #[test]
    fn steam_skin_uses_sp_palette_in_skeleton_level_bar_and_glyph_while_preserving_aurora_default() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 200.0));
        let skel_rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 40.0));
        let bar_rect = Rect::from_min_size(pos2(10.0, 70.0), vec2(180.0, 12.0));
        let theme = Theme::nevko();

        // SteamGameMode uses SpPalette tokens.
        let steam_ctx = egui::Context::default();
        let mut steam_textures = crate::test_textures::FrameTextures::default();
        // No publication on frame zero: paint must already use the Steam palette.
        let mut steam_out = steam_ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            skeleton(ui, &theme, skel_rect, CornerRadius::same(4));
            level_bar(ui.painter(), &theme, bar_rect, 0.5, true);
        });
        steam_textures.finish(&mut steam_out);
        let has_steam_skel = steam_out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.rect == skel_rect && r.fill == SpPalette::GREYNEUTRAL_5,
            _ => false,
        });
        let has_steam_bar = steam_out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.rect == bar_rect && r.fill == SpPalette::SLIDER_TRACK_UNFILLED,
            _ => false,
        });
        assert!(has_steam_skel, "SteamGameMode skeleton must use SpPalette::GREYNEUTRAL_5");
        assert!(has_steam_bar, "SteamGameMode level_bar track must use SpPalette::SLIDER_TRACK_UNFILLED");

        // AuroraDefault remains untouched (uses Theme::nevko surface & 8px glyph radius).
        let aurora_ctx = egui::Context::default();
        let mut aurora_textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &aurora_ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault,
        );
        let mut aurora_out = aurora_ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            skeleton(ui, &theme, skel_rect, CornerRadius::same(10));
            level_bar(ui.painter(), &theme, bar_rect, 0.5, true);
            let _ = glyph(ui.painter(), &theme, pos2(10.0, 130.0), "LB", false, 1.0, 0.0);
        });
        aurora_textures.finish(&mut aurora_out);
        let has_aurora_skel = aurora_out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.rect == skel_rect && r.fill == theme.surface,
            _ => false,
        });
        let has_aurora_glyph = aurora_out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.fill == Color32::from_gray(32) && r.corner_radius == CornerRadius::same(8),
            _ => false,
        });
        assert!(has_aurora_skel, "AuroraDefault skeleton must preserve Theme::surface");
        assert!(has_aurora_glyph, "AuroraDefault glyph must preserve 8px radius and gray(32) fill");
    }

    #[test]
    fn glyph_family_maps_xbox_nintendo_playstation_steam_deck_and_keyboard() {
        assert_eq!(GlyphFamily::Xbox.face_glyph(FaceAction::Confirm), ("A", true));
        assert_eq!(GlyphFamily::Xbox.face_glyph(FaceAction::Back), ("B", true));
        assert_eq!(GlyphFamily::Xbox.shoulder_glyphs(), ("LB", "RB"));
        assert_eq!(GlyphFamily::Xbox.trigger_glyphs(), ("LT", "RT"));
        assert_eq!(GlyphFamily::Xbox.select_glyph(), "Select");

        assert_eq!(GlyphFamily::Nintendo.face_glyph(FaceAction::Confirm), ("B", true));
        assert_eq!(GlyphFamily::Nintendo.face_glyph(FaceAction::Back), ("A", true));
        assert_eq!(GlyphFamily::Nintendo.face_glyph(FaceAction::Search), ("Y", true));
        assert_eq!(GlyphFamily::Nintendo.face_glyph(FaceAction::Filter), ("X", true));
        assert_eq!(GlyphFamily::Nintendo.shoulder_glyphs(), ("L", "R"));
        assert_eq!(GlyphFamily::Nintendo.trigger_glyphs(), ("ZL", "ZR"));

        assert_eq!(GlyphFamily::PlayStation.face_glyph(FaceAction::Confirm), ("×", true));
        assert_eq!(GlyphFamily::PlayStation.face_glyph(FaceAction::Back), ("○", true));
        assert_eq!(GlyphFamily::PlayStation.face_glyph(FaceAction::Search), ("□", true));
        assert_eq!(GlyphFamily::PlayStation.face_glyph(FaceAction::Filter), ("△", true));
        assert_eq!(GlyphFamily::PlayStation.shoulder_glyphs(), ("L1", "R1"));
        assert_eq!(GlyphFamily::PlayStation.trigger_glyphs(), ("L2", "R2"));
        assert_eq!(GlyphFamily::PlayStation.select_glyph(), "Share");

        assert_eq!(GlyphFamily::SteamDeck.guide_glyph(), "STEAM");
        assert_eq!(GlyphFamily::SteamDeck.select_glyph(), "View");
        assert_eq!(GlyphFamily::Keyboard.face_glyph(FaceAction::Confirm), ("Enter", false));
        assert_eq!(GlyphFamily::Keyboard.face_glyph(FaceAction::Back), ("Esc", false));

        assert_eq!(GlyphFamily::from_controller_hint(false, true, Some("DualSense")), GlyphFamily::Keyboard);
        assert_eq!(GlyphFamily::from_controller_hint(true, false, Some("Sony DualSense Wireless")), GlyphFamily::PlayStation);
        assert_eq!(GlyphFamily::from_controller_hint(true, false, Some("Valve Steam Deck")), GlyphFamily::SteamDeck);
        assert_eq!(GlyphFamily::from_controller_hint(true, false, Some("Nintendo Switch Pro")), GlyphFamily::Nintendo);
        assert_eq!(GlyphFamily::from_controller_hint(true, true, None), GlyphFamily::Nintendo);
        assert_eq!(GlyphFamily::from_controller_hint(true, false, None), GlyphFamily::Xbox);
    }
}

#[cfg(test)]
mod w28_control_tests {
    use super::*;
    #[test]
    fn w53_movie_qa_reports_only_fixed_status_not_title_or_hidden_row() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(400., 300.));
        let row = Rect::from_min_size(pos2(20., 20.), vec2(300., 80.));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let evil = "synthetic-private-title /private/owner/ https://example.invalid/media";
            qa_begin_frame(true);
            qa_record_control(p, row, evil);
            assert_eq!(qa_lookup_label(row), None);
            qa_record_movie_card_status(p, row, MovieCardQaStatus::Downloading);
            assert_eq!(qa_lookup_label(row), super::super::qa_state::safe_title(&MovieCardQaStatus::Downloading.label()));
            assert_eq!(qa_lookup_catalog(row), None);
            qa_begin_frame(true);
            qa_record_control(p, row, evil);
            qa_record_movie_card_status(&p.with_clip_rect(row.shrink(5.)), row, MovieCardQaStatus::Failed);
            assert_eq!(qa_lookup_label(row), None);
            qa_record_movie_card_status(p, row, MovieCardQaStatus::Unknown);
            assert_eq!(qa_lookup_label(row), super::super::qa_state::safe_title(&MovieCardQaStatus::Unknown.label()));
            qa_begin_frame(false);
            qa_record_movie_card_status(p, row, MovieCardQaStatus::Downloaded);
            assert_eq!(qa_lookup_label(row), None);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }
    #[test]
    fn semantic_row_wins_even_when_its_child_value_is_centered() {
        let r = Rect::from_min_size(pos2(10., 10.), vec2(160., 40.));
        qa_begin_frame(true);
        QA_PAINT.with(|q| q.borrow_mut().extend([
            (r, QaPaintLabel::Semantic(Some("Brightness".into()))),
            (r, QaPaintLabel::Control("On".into())),
        ]));
        assert_eq!(qa_lookup_label(r).as_deref(), Some("Brightness"));
        QA_PAINT.with(|q| q.borrow_mut().push((r, QaPaintLabel::Semantic(None))));
        assert_eq!(qa_lookup_label(r), None);
        assert_eq!(qa_lookup_catalog(r), None);
        qa_begin_frame(false);
        assert_eq!(qa_choice_label("Brightness"), None);
    }
    #[test]
    fn w36_decky_controls_only_accept_static_actions() {
        for key in ["Disable plugin", "Install plugin (Local ZIP)", "Refresh", "Plugin order",
                    "Update plugin", "Revoke permission", "Confirm rollback",
                    "Reset quarantine & retry"] {
            assert_eq!(qa_control_label(key), Some(key));
            let localized = i18n::tr(key);
            assert_eq!(qa_control_label(localized), Some(localized));
            assert!(qa_control_label(&format!("{localized}: PrivatePlugin")).is_none());
        }
        for private in ["PrivatePlugin", "Disable plugin PrivatePlugin", "/private/Plugin.zip",
                        "Reset quarantine: PrivatePlugin", "Decky Loader 3.2.0"] {
            assert!(qa_control_label(private).is_none());
        }
    }
    #[test]
    fn w43_scale_controls_export_only_exact_english_and_chinese_labels() {
        // Run only this synthetic fixture in its own test process: the locale is global.
        const CHILD: &str = "AURORA_W43_SCALE_QA_LABEL_FIXTURE";
        const DONE: &str = "w43-scale-qa-label-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .expect("launch offline QA label fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        i18n::set_language(i18n::Lang::SimplifiedChinese);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(360., 200.));
        let row = Rect::from_min_size(pos2(20., 20.), vec2(300., 40.));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                for (key, zh) in [
                    ("Basic View", "基础视图"),
                    ("Advanced View", "高级视图"),
                    ("Automatically Scale User Interface", "自动缩放用户界面"),
                    ("Save scale", "保存缩放设置"),
                    ("UI Scale", "UI \u{6bd4}\u{4f8b}"),
                    ("UI Text Scale", "\u{754c}\u{9762}\u{6587}\u{5b57}\u{7f29}\u{653e}"),
                    ("Cancel preview", "\u{53d6}\u{6d88}\u{9884}\u{89c8}"),
                ] {
                    assert_eq!(i18n::tr(key), zh);
                    if key == "UI Text Scale" {
                        assert_ne!(zh, key, "existing Chinese translation required");
                        assert_ne!(zh, i18n::tr("UI Scale"), "text scale must not alias overall scale");
                    }
                    for label in [key, zh] {
                        qa_begin_frame(true);
                        qa_record_control(ui.painter(), row, label);
                        assert_eq!(qa_lookup_label(row).as_deref(), Some(label));

                        qa_begin_frame(true);
                        qa_push_control(ui.painter(), row, "On");
                        qa_record_control(ui.painter(), row, &format!("{label}: synthetic-private-note"));
                        assert_eq!(qa_lookup_label(row), None);
                    }
                }

                qa_begin_frame(true);
                qa_push_control(ui.painter(), row, "On");
                qa_record_control(ui.painter(), row, "Unknown synthetic control");
                assert_eq!(qa_lookup_label(row), None);
                qa_begin_frame(false);
            },
        );
        textures.finish(&mut out);
        println!("{DONE}");
    }
    #[test]
    fn fixed_controls_are_reportable_but_free_text_is_not() {
        for control in ["Installed Files", "Updates", "Game Versions & Betas", "DLC", "Privacy", "Shortcut",
                        "Workshop", "Game Recording", "Customization", "Browse local files", "Test Device Inputs"] {
            assert_eq!(qa_control_label(control), Some(control));
        }
        for private in ["my screen name","chat: see you later","Password","PIN","Token","abc@example.test",
                        "ABCD-EFGH-IJKL", "/home/user/save", r"C:\Users\user\save"] {
            assert_eq!(qa_control_label(private), None);
        }
        assert_eq!(qa_control_label("Move to /run/media/example-user/EG8Y7"), Some("Move to EG8Y7"));
        assert_eq!(qa_control_label("Move to /run/media/sensitive-owner/custom-volume"), Some("Move"));
        assert_eq!(qa_control_label("Move to /run/media/../EG8Y7"), None);
    }
}
