// Pure shared chrome layout/painters. Desktop state and input stay in chrome.rs.

// The same source is included by native chrome.rs and headless scene.rs.
// Keep this leaf relative to the shared painter, with no launcher-state dependency.
pub(crate) mod launcher_caret {
    include!("launcher_caret.rs");
}

// Convert the measured Home CSS intervals into the existing logical scale.
// Reference: 1.42 capture px/CSS px at the 1.50 Home-scale sample. The
// ratio is applied once; the live layout scale still owns text zoom/DPI.
pub(super) fn home_css_unit(scale: f32) -> f32 {
    scale * (1.42 / 1.50)
}

/// Single-1.42x SteamOS CSS scale for standard launcher chrome
/// (`ui_text_scale_pct == 100`, non-high-contrast). Eliminates `user_scale=1.3`
/// double-inflation (`71 -> 57px` header / `71 -> 59px` footer on 1080p) without
/// ever shrinking smaller desktop scales or compact viewports.
pub fn steam_launcher_css_scale(
    screen: Rect,
    scale: f32,
    pixels_per_point: f32,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if !primitives::rect_is_finite(screen)
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return s;
    }
    // egui screen.width() is already logical points: do not apply DPR twice.
    let reference_css = (screen.width() / 1353.5).max(pixels_per_point.recip());
    s.min(reference_css)
}

// ---------- Bar Height Helpers (used by `mod.rs::frame`, `mod.rs::toast_metrics`, `chrome.rs`) ----------

/// Scaled logical height of the `40px` SteamOS Top Bar, clamped to `25%` of `screen.height()`.
pub(crate) fn header_height(screen: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let base = SpMetrics::HEADER_HEIGHT * s;
    let max_h = if screen.height().is_finite() && screen.height() > 0.0 {
        screen.height() * 0.25
    } else {
        base
    };
    base.min(max_h).max(0.0)
}

/// Scaled logical height of the `40px` SteamOS Bottom Action Bar, clamped to `25%` of `screen.height()`.
pub(crate) fn footer_height(screen: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    // Reserve the touch height in the layout itself on compact screens:
    // expanding only the interaction rectangle would steal hits above the bar.
    let natural = SpMetrics::FOOTER_HEIGHT * s;
    let base = if screen.width() <= 720.0 { natural.max(paint::MIN_HIT_TARGET_PX) } else { natural };
    let max_h = if screen.height().is_finite() && screen.height() > 0.0 {
        screen.height() * 0.25
    } else {
        base
    };
    base.min(max_h).max(0.0)
}

/// Unified SteamOS `.BasicFooter` height (`41.5 CSS px * css_scale`, ~59px on 1080p)
/// shared between `chrome.rs` and `menu.rs` so the Left Menu drawer bottom edge meets
/// the translucent footer with zero gap or overlap.
pub fn standard_launcher_footer_height(screen: Rect, css_scale: f32) -> f32 {
    let s = primitives::sanitize_scale(css_scale);
    let natural = 41.5 * s;
    let base = if screen.width() <= 720.0 { natural.max(paint::MIN_HIT_TARGET_PX) } else { natural };
    let max_h = if screen.height().is_finite() && screen.height() > 0.0 {
        screen.height() * 0.25
    } else {
        base
    };
    base.min(max_h).max(0.0)
}

// Independent stock-relative text sizing: it never replaces root view scale.
fn header_text_factor(factor: f32) -> f32 {
    if factor.is_finite() { factor.clamp(1.0, 1.5) } else { 1.0 }
}

fn header_height_with_text(screen: Rect, scale: f32, factor: f32) -> f32 {
    let base = header_height(screen, scale);
    let factor = header_text_factor(factor);
    if factor <= 1.0 || !primitives::rect_is_finite(screen) || !screen.is_positive() {
        return base;
    }
    (base + 18.0 * primitives::sanitize_scale(scale) * (factor - 1.0)).min(screen.height() * 0.25)
}

const FOOTER_LABEL_LINE_HEIGHT_RATIO: f32 = 1.5;
const FOOTER_MAX_SCREEN_HEIGHT_SHARE: f32 = 0.075;

/// Bounded footer height derived from real glyph height (`25 * s`), scaled
/// single-line label height (`12 * 1.5 * s * text_factor`), and official
/// vertical margin (`16.5 * s` standard `.BasicFooter` / `15.0 * s` legacy 40px).
/// Preserves 100% Auto 1.42x (`58.93px` @ 1080p) and the `width <= 720` 44pt
/// touch floor while capping high view-scale / large-text combinations so the
/// footer never crowds page content or bottom focus boundaries.
pub(crate) fn footer_height_with_text(
    screen: Rect,
    scale: f32,
    text_factor: f32,
    standard: bool,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let tf = header_text_factor(text_factor);
    let base_unit_h = if standard { 41.5 } else { SpMetrics::FOOTER_HEIGHT };
    let glyph_h = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
    let label_h = SpTypography::FOOTER_LABEL * FOOTER_LABEL_LINE_HEIGHT_RATIO * s * tf;
    let pad_y = (base_unit_h - SpMetrics::FOOTER_GLYPH_HEIGHT) * s;
    let natural = glyph_h.max(label_h) + pad_y;
    let touch_floor = if screen.width().is_finite() && screen.width() > 0.0 && screen.width() <= 720.0 {
        paint::MIN_HIT_TARGET_PX
    } else {
        0.0
    };
    let desired = natural.max(touch_floor);
    if screen.height().is_finite() && screen.height() > 0.0 {
        let cap = (screen.height() * FOOTER_MAX_SCREEN_HEIGHT_SHARE)
            .max(touch_floor)
            .min(screen.height() * 0.25);
        desired.min(cap).max(0.0)
    } else {
        desired.max(0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum UserPresence {
    #[default]
    Online,
    InGame,
    Away,
    Offline,
}

impl UserPresence {
    const fn accent_color(self) -> Color32 {
        match self {
            Self::Online => SpPalette::FRIEND_ONLINE,
            Self::InGame => SpPalette::FRIEND_IN_GAME,
            Self::Away => SpPalette::AMBER,
            Self::Offline => SpPalette::FRIEND_OFFLINE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TopBarLayout {
    live: Option<Re5Cells>,
    status_unit: f32,
    pub bar_rect: Rect,
    pub search_rect: Rect,
    pub download_rect: Option<Rect>,
    pub bell_rect: Rect,
    pub recording_rect: Option<Rect>,
    pub bt_rect: Option<Rect>,
    pub wifi_rect: Rect,
    pub battery_rect: Option<Rect>,
    pub clock_rect: Rect,
    pub avatar_rect: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CapsulePhase {
    Preparing,
    Network,
    Disk,
    Checking,
    Finishing,
    Unknown,
    Paused,
    Failed,
    Offline,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HeaderDownload<'a> {
    #[cfg(test)]
    Measured { fraction: f32, label: &'a str },
    #[cfg(test)]
    Indeterminate,
    Task { phase: CapsulePhase, progress: Option<(f32, &'a str)> },
}

/// Pure painter state; the native adapter is responsible for account/login
/// and paired cloud evidence. Never infer success or synthesize a status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderCloud { Hidden, Syncing, Conflict, Failed }

impl HeaderCloud {
    fn is_visible(self) -> bool { self != Self::Hidden }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderRecording {
    Stopped,
    Recording,
    /// Healthy current background capture with an actual closed replay interval.
    BackgroundReplay,
    /// Valid current capture ticket, but the actual nonblocking readback is unavailable.
    Checking,
}

impl HeaderRecording {

    fn is_visible(self) -> bool {
        self != Self::Stopped
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderBluetooth {
    Hidden,
    // Current evidence is withdrawn or missing, not a powered/off claim.
    Unknown,
    Powered,
    Connected,
}

impl HeaderBluetooth {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn from_probe(powered: bool, connected: bool) -> Self {
        match (powered, connected) {
            (true, true) => Self::Connected,
            (true, false) => Self::Powered,
            _ => Self::Hidden,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn from_observation(power: Option<bool>, unavailable: bool, connected: bool) -> Self {
        // Unsupported/confirmed unavailable and an explicit Off still remove
        // the lane. Unknown is a current, neutral readout, not cached On.
        if unavailable { return Self::Hidden; }
        match power {
            Some(powered) => Self::from_probe(powered, connected),
            None => Self::Unknown,
        }
    }

    fn is_visible(self) -> bool {
        self != Self::Hidden
    }
}

/// Actual association and actual measured signal are separate. The legacy
/// TopBarState strength field remains source-compatible with headless fixtures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderWifi {
    Unknown,
    Connecting,
    Disconnected,
    Connected(Option<u8>),
}

impl HeaderWifi {
    fn from_observation(associated: Option<bool>, connecting: bool, strength: Option<u8>) -> Self {
        match (associated, connecting) {
            (Some(true), false) => Self::Connected(strength.filter(|n| (1..=4).contains(n))),
            (Some(false), false) => Self::Disconnected,
            (None, true) => Self::Connecting,
            _ => Self::Unknown,
        }
    }

    fn from_strength(strength: Option<u8>) -> Self {
        match strength {
            Some(0) => Self::Disconnected,
            Some(n @ 1..=4) => Self::Connected(Some(n)),
            _ => Self::Unknown,
        }
    }

    fn strength(self) -> Option<u8> {
        match self {
            Self::Disconnected => Some(0),
            Self::Connected(strength) => strength,
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TopBarState<'a> {
    /// Normalized backdrop opacity `0.0..=1.0` (`0.0` transparent at Hero top; `1.0` = `rgba(0,0,0,0.5)`).
    pub bg_opacity: f32,
    /// When `true` (covered / high-contrast), paints solid `#000000`.
    pub opaque: bool,
    /// Optional subpage title displayed on the left when search is not focused (e.g. `None` on Home/Library/Detail).
    pub page_title: Option<&'a str>,
    pub search_focused: bool,
    pub home_edge_search: bool,
    pub search_placeholder: &'a str,
    pub download_summary: Option<HeaderDownload<'a>>,
    pub download_focused: bool,
    pub unread_notifications: usize,
    pub bell_focused: bool,
    pub recording: HeaderRecording,
    pub bluetooth: HeaderBluetooth,
    /// Wi-Fi strength 1..=4, known disconnect (0), or unknown (None).
    pub wifi_strength: Option<u8>,
    /// Host battery percentage `Some(0..=100)` when a battery is present.
    pub battery_percent: Option<u8>,
    pub battery_charging: bool,
    pub clock_text: &'a str,
    pub avatar_initials: &'a str,
    pub presence: UserPresence,
    pub avatar_focused: bool,
    /// When `true`, skips drawing fallback monogram because caller painted real texture cover.
    pub skip_avatar_fill: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageChrome {
    Home,
    Library,
    Detail,
    Settings,
    Community,
}

/// Visual projection of an already-routed surface. QAM and Left Main Menu have
/// no underlying page chrome (search/options/glass), but share modern native
/// launcher status ink (fan Wi-Fi, solid bell, green charging battery, zero wattage).
/// This does not grant focus, contacts, actions or a new backdrop transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChromeAppearance {
    page: Option<PageChrome>,
    launcher_qam: bool,
    launcher_main_menu: bool,
    expanded_search: bool,
    two_column_rail: bool,
    overlay_suppressed: bool,
    unified_footer: bool,
    search_page_input: bool,
    search_has_query: bool,
    search_caret: usize,
    search_selected_all: bool,
    search_show_caret: bool,
}

impl From<Option<PageChrome>> for ChromeAppearance {
    fn from(page: Option<PageChrome>) -> Self {
        Self {
            page,
            launcher_qam: false,
            launcher_main_menu: false,
            expanded_search: page == Some(PageChrome::Library),
            two_column_rail: page == Some(PageChrome::Settings),
            overlay_suppressed: false,
            unified_footer: page.is_some(),
            search_page_input: false,
            search_has_query: false,
            search_caret: 0,
            search_selected_all: false,
            search_show_caret: false,
        }
    }
}

impl ChromeAppearance {
    fn ordinary_launcher_qam() -> Self {
        Self {
            page: None,
            launcher_qam: true,
            launcher_main_menu: false,
            expanded_search: false,
            two_column_rail: false,
            overlay_suppressed: true,
            unified_footer: true,
            search_page_input: false,
            search_has_query: false,
            search_caret: 0,
            search_selected_all: false,
            search_show_caret: false,
        }
    }

    fn ordinary_launcher_main_menu() -> Self {
        Self {
            page: None,
            launcher_qam: false,
            launcher_main_menu: true,
            expanded_search: false,
            two_column_rail: false,
            overlay_suppressed: true,
            unified_footer: true,
            search_page_input: false,
            search_has_query: false,
            search_caret: 0,
            search_selected_all: false,
            search_show_caret: false,
        }
    }

    fn launcher_drawer(self) -> bool {
        self.launcher_qam || self.launcher_main_menu
    }

    fn unified_footer(self) -> bool {
        self.unified_footer || self.launcher_drawer() || self.page.is_some()
    }
}

// Reserve the actual optional cells, a usable leading search target, gaps
// and safe edges before allocating one shared icon/text scale to the cluster.
mod status_flow {
    pub(super) fn unit(
        base: f32,
        width: f32,
        height: f32,
        download: bool,
        recording: bool,
        bluetooth: bool,
        battery: bool,
    ) -> f32 {
        // Measured SteamOS flex cells: 20 right pad + 64 search/left + 32 avatar + 10 gap
        // + 86 clock + 38 wifi + 38 bell + 6 margin = 294 CSS px base.
        let mut budget = 294.0;
        let optional = [
            (download, 76.0),
            (recording, 28.0),
            (bluetooth, 26.0),
            (battery, 48.0),
        ];
        for (present, points) in optional {
            if present {
                budget += points;
            }
        }
        base.min(width / budget).min(height / 32.0)
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn optional_cells_at_logical_dpi_fit_without_a_resolution_or_skin_cutoff() {
            for (w, h) in [
                (1280.0, 720.0),
                (1280.0, 800.0),
                (1920.0, 1080.0),
                (1007.0, 661.0),
            ] {
                for dpi in [1.0, 1.5] {
                    for bits in 0u8..16 {
                        let fit = |width| {
                            unit(
                                2.6,
                                width,
                                40.0_f32.min(h / dpi * 0.25),
                                bits & 1 != 0,
                                bits & 2 != 0,
                                bits & 4 != 0,
                                bits & 8 != 0,
                            )
                        };
                        let s = fit(w / dpi);
                        assert!(s > 0.0 && s <= 2.6 && fit(w / dpi + 1.0) >= s);
                    }
                }
            }
            let fit = |all| unit(3.0, 760.0, 120.0, all, all, all, all);
            assert!(fit(true) < fit(false));
        }
    }
}

/// Compute pure, strictly non-overlapping `40px` Top Bar layout with ZERO Aurora nav tabs
/// and the single unified SteamOS right status cluster strictly L→R:
/// `[Download*] [Bell] [Recording*] [BT*] [Wi-Fi] [Battery*] [Clock] [32×32 Square Avatar]`.
fn compute_top_bar_layout(
    screen: Rect,
    scale: f32,
    has_download: bool,
    is_recording: bool,
    has_bluetooth: bool,
    has_battery: bool,
    appearance: impl Into<ChromeAppearance>,
) -> TopBarLayout {
    let appearance = appearance.into();
    let s = primitives::sanitize_scale(scale);
    let safe_screen=screen;
    if !primitives::rect_is_finite(screen) {
        return TopBarLayout {live:None,status_unit:s,bar_rect:Rect::NOTHING,search_rect:Rect::NOTHING,
            download_rect:None,bell_rect:Rect::NOTHING,recording_rect:None,bt_rect:None,
            wifi_rect:Rect::NOTHING,battery_rect:None,clock_rect:Rect::NOTHING,avatar_rect:Rect::NOTHING};
    }

    let bar_h = header_height(safe_screen, s);
    let bar_rect = Rect::from_min_max(
        safe_screen.min,
        pos2(safe_screen.right(), safe_screen.top() + bar_h),
    );
    let s = status_flow::unit(s,bar_rect.width(),bar_h,has_download,is_recording,has_bluetooth,has_battery);
    let cy = bar_rect.center().y;
    // Unconditional 20 CSS px trailing inset across every SteamGameMode route & overlay.
    let pad_right = 20.0 * home_css_unit(s);
    let inline_search = appearance.expanded_search;
    let pad_left = if inline_search { 0.0 } else {
        (bar_rect.width() * SpMetrics::PAGE_GUTTER_VW)
            .clamp(8.0 * s, (bar_rect.width() * 0.08).max(8.0 * s))
    };
    let gap = (14.0 * s).min(bar_rect.width() * 0.015);

    let slot = |right: f32, w: f32, h: f32| {
        let h = h.min(bar_h).max(1.0);
        let y = (cy - h * 0.5).max(bar_rect.top()).min(bar_rect.bottom() - h);
        Rect::from_min_max(pos2(right - w, y), pos2(right, y + h))
    };
    let mut rx = bar_rect.right() - pad_right;

    // Reserve the same square at the trailing edge on every route.
    let side = (SpMetrics::AVATAR_SIZE * s).min(bar_h).max(1.0);
    let avatar_rect = slot(rx, side, side);
    // Measured SteamOS gap between avatar image left (1301.5 CSS) and clock cell right (1291.5 CSS).
    rx = avatar_rect.left() - (10.0 * s).min(bar_rect.width() * 0.015);

    // 7. Clock (.Clock: 86 CSS px cell with 10px horizontal padding).
    let clock_w = (86.0 * s).min((bar_rect.width() * 0.14).max(32.0 * s));
    let clock_rect = slot(rx, clock_w, 24.0 * s);
    rx = clock_rect.left();

    // 6. Battery icon in its own 48 CSS px cell; no percentage text or wattage.
    let battery_rect = if has_battery {
        let bat_w = 48.0 * s;
        let r = slot(rx, bat_w, SpMetrics::HEADER_BATTERY_HEIGHT * s);
        rx = r.left();
        Some(r)
    } else {
        None
    };

    // 5. Wi-Fi Signal Icon (18px fan glyph centered in measured 38 CSS px cell).
    let wifi_size = (SpMetrics::HEADER_ICON_SIZE * s + 4.0 * s).min(bar_h).max(1.0);
    let wifi_w = (38.0 * s).min((bar_rect.width() * 0.08).max(wifi_size));
    let wifi_rect = slot(rx, wifi_w, wifi_size);
    rx = wifi_rect.left();

    // 4. Optional Bluetooth Indicator.
    let bt_rect = if has_bluetooth {
        let bt_h = (SpMetrics::HEADER_ICON_SIZE * s).min(bar_h).max(1.0);
        let bt_w = (26.0 * s).min(bar_h).max(bt_h);
        let r = slot(rx, bt_w, bt_h);
        rx = r.left();
        Some(r)
    } else {
        None
    };

    // 3. Optional Game Recording Indicator.
    let recording_rect = if is_recording {
        let rec_w = (28.0 * s).min(bar_h).max(1.0);
        let rec_h = (SpMetrics::HEADER_ICON_SIZE * s).min(bar_h).max(1.0);
        let r = slot(rx, rec_w, rec_h);
        rx = r.left();
        Some(r)
    } else {
        None
    };

    // 2. Notification Bell (.NotificationsIcon: 18px solid silhouette in 38 CSS px cell).
    let bell_side = (SpMetrics::AVATAR_SIZE * s).min(bar_h).max(1.0);
    let bell_w = (38.0 * s).min((bar_rect.width() * 0.08).max(bell_side));
    let bell_h = bell_side.min(bar_h * 0.74);
    let bell_rect = slot(rx, bell_w, bell_h);
    rx = bell_rect.left() - 2.0 * s;

    // 1. Optional Download Progress Capsule (.HeaderDownloadContainer).
    let download_rect = if has_download {
        let dl_w = (72.0 * s).min((bar_rect.width() * 0.12).max(48.0 * s));
        let dl_h = (28.0 * s).min((bar_h - 4.0 * s).max(1.0)).max(1.0);
        let r = slot(rx, dl_w, dl_h);
        rx = r.left() - gap;
        Some(r)
    } else {
        None
    };

    // Left flex-grow Search / Title Container (.SearchAndTitleContainer).
    let search_h = if inline_search { bar_h } else {
        (SpMetrics::AVATAR_SIZE * s).min(bar_h).max(1.0)
    };
    let search_right = (rx - 4.0 * s).max(bar_rect.left() + 1.0);
    let search_left = (bar_rect.left() + pad_left).min((search_right - 1.0).max(bar_rect.left()));
    let search_rect = slot(
        search_right.max(search_left + 1.0),
        search_right.max(search_left + 1.0) - search_left,
        search_h,
    ).intersect(bar_rect);

    TopBarLayout {
        live: None,
        status_unit:s,
        bar_rect,
        search_rect,
        download_rect,
        bell_rect,
        recording_rect,
        bt_rect,
        wifi_rect,
        battery_rect,
        clock_rect,
        avatar_rect,
    }
}

/// Read-only frame evidence. A false/unknown predicate gets no rectangle, no ink and no input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Re5Left { Browser, Title, ControllerTitle, Expanded, Icon, Hidden }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Re5Indicators {
    controller: bool, download: bool, settings: bool, support: bool, bell: bool,
    chat: bool, recording: bool, party: bool, bluetooth: bool, battery: bool, avatar: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Re5Cells {
    left: Re5Left,
    nominal_unit: f32,
    text_factor: f32,
    controller: Option<Rect>, settings: Option<Rect>,
    support: Option<Rect>, chat: Option<Rect>, party: Option<Rect>, avatar_hit: Option<Rect>, battery_text: bool,
    reason: Option<Rect>, cloud_sync: Option<Rect>, recording_save: Option<Rect>,
}

// Additional real, non-actionable activity and measured clock ink. Keeping
// these separate from the static status flags avoids inventing a busy badge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Re5Activity {
    cloud_sync: bool,
    recording_save: bool,
    clock_ink_width: Option<f32>,
}

// Additional desired text widths, not new indicators or action targets.
#[derive(Clone, Copy, Debug, Default)]
struct Re5TextSizing {
    factor: f32,
    battery_ink_width: Option<f32>,
    download_ink_width: Option<f32>,
}

fn header_battery_icon_cell(layout: &TopBarLayout, cell: Rect, unit: f32) -> Rect {
    if layout.live.is_some_and(|live| live.battery_text) {
        let width = (30.0 * unit).min(cell.width() * 0.52);
        Rect::from_min_size(cell.min, vec2(width, cell.height()))
    } else {
        cell
    }
}

fn header_label_unit(layout: &TopBarLayout, legacy_unit: f32) -> f32 {
    layout.live.filter(|live| live.text_factor > 1.0)
        .map_or(legacy_unit, |live| live.nominal_unit * live.text_factor)
}

fn header_reason_font(unit: f32, height: f32) -> FontId {
    w::font((18.0 * unit).max(1.0).min(height * 0.70))
}

/// Allocate from the trailing edge in reverse presentation order. Do not leave a stub
/// or gap for a missing indicator, including the notification bell. Both hit-testing
/// and painting use these exact cells. The left field yields to a crowded cluster.
#[cfg(test)]
fn re5_header_layout(screen: Rect, scale: f32, left: Re5Left, flags: Re5Indicators) -> TopBarLayout {
    re5_header_layout_with_battery_text(screen, scale, left, flags, false)
}

#[cfg(test)]
fn re5_header_layout_with_battery_text(
    screen: Rect, scale: f32, left: Re5Left, flags: Re5Indicators, battery_text: bool,
) -> TopBarLayout {
    re5_header_layout_with_reason(screen, scale, left, flags, battery_text, None)
}

#[cfg(test)]
fn re5_header_layout_with_reason(
    screen: Rect, scale: f32, left: Re5Left, flags: Re5Indicators, battery_text: bool,
    reason_width: Option<f32>,
) -> TopBarLayout {
    re5_header_layout_with_activity(screen, scale, left, flags, battery_text, reason_width, Re5Activity::default())
}

const RE5_BELL_LANE: usize = 5;
const RE5_BELL_ENTRY_MIN: f32 = 32.0;
const RE5_RECORDING_LANE: usize = 7;
const RE5_BLUETOOTH_LANE: usize = 9;
const RE5_CLOCK_LANE: usize = 12;
const RE5_AVATAR_LANE: usize = 13;
const RE5_RECORDING_SAVE_LANE: usize = 15;
const RE5_AVATAR_SIDE: f32 = 32.0;
const RE5_AVATAR_LEADING_GAP: f32 = 4.0;

fn re5_header_nominal_unit(scale: f32, bar_height: f32) -> f32 {
    primitives::sanitize_scale(scale).min(bar_height / RE5_AVATAR_SIDE)
}

#[cfg(test)]
fn re5_header_layout_with_activity(
    screen: Rect, scale: f32, left: Re5Left, flags: Re5Indicators, battery_text: bool,
    reason_width: Option<f32>, activity: Re5Activity,
) -> TopBarLayout {
    re5_header_layout_with_text(screen, scale, left, flags, battery_text, reason_width,
        activity, Re5TextSizing::default())
}

fn re5_header_layout_with_text(
    screen: Rect, scale: f32, left: Re5Left, flags: Re5Indicators, battery_text: bool,
    reason_width: Option<f32>, activity: Re5Activity, text: Re5TextSizing,
) -> TopBarLayout {
    let s = primitives::sanitize_scale(scale);
    let factor = header_text_factor(text.factor);
    let mut out = TopBarLayout { live:None,status_unit:s,bar_rect:Rect::NOTHING,search_rect:Rect::NOTHING,
        download_rect:None,bell_rect:Rect::NOTHING,recording_rect:None,bt_rect:None,
        wifi_rect:Rect::NOTHING,battery_rect:None,clock_rect:Rect::NOTHING,avatar_rect:Rect::NOTHING };
    if !primitives::rect_is_finite(screen) || !screen.is_positive() { return out; }
    let bar = Rect::from_min_size(screen.min, vec2(screen.width(),header_height_with_text(screen,s,factor)));
    if !bar.is_positive() { return out; }
    out.bar_rect = bar;

    let battery_text = flags.battery && battery_text;
    let widths = [38.0, 38.0, 72.0, 38.0, 38.0, 38.0, 38.0, 28.0, 38.0, 28.0,
        38.0, if battery_text { 82.0 } else { 48.0 }, 86.0, 42.0, 28.0, 28.0];
    let shown = [left == Re5Left::Icon, flags.controller, flags.download, flags.settings,
        flags.support, flags.bell, flags.chat, flags.recording, flags.party, flags.bluetooth,
        true, flags.battery, true, flags.avatar, activity.cloud_sync, activity.recording_save];
    let actionable = [true, false, true, true, false, true, false, false, true, false,
        true, true, false, true, false, false];
    let nominal = re5_header_nominal_unit(s, bar.height());
    let margin = (20.0 * nominal).min(bar.width() * 0.08);
    let space = (bar.width() - margin).max(0.0);
    let mut desired = widths.map(|w| w * nominal);
    if factor > 1.0 {
        // Numeric labels get space for measured ink without enlarging all
        // status icons. Width pressure continues through the shared allocator.
        if battery_text && let Some(ink) = text.battery_ink_width.filter(|w| w.is_finite() && *w > 0.0) {
            desired[11] = desired[11].max((ink + 32.0 * nominal).min(150.0 * nominal));
        }
        if flags.download && let Some(ink) = text.download_ink_width.filter(|w| w.is_finite() && *w > 0.0) {
            desired[2] = desired[2].max((ink + 30.0 * nominal).min(136.0 * nominal));
        }
    }
    // Normal stock clock geometry stays 86 CSS px. A genuinely longer
    // localized clock gets space for its measured ink and both insets before
    // the smallest status cells or text need compression. Bound extreme input.
    if let Some(measured) = activity.clock_ink_width.filter(|w| w.is_finite() && *w > 0.0) {
        let clock = &mut desired[RE5_CLOCK_LANE];
        *clock = clock.max((measured + 20.0 * nominal).min(240.0 * nominal));
    }
    // Real connection text participates in the same allocator as every
    // badge. With no actual message the old geometry remains unchanged.
    let reason_desired = reason_width.filter(|w| w.is_finite() && *w > 0.0)
        .map_or(0.0, |w| w.clamp(32.0 * nominal, 320.0 * nominal));
    let mut reason_floor = reason_desired.min(32.0 * nominal).min(42.0);
    // The expanded field is an actual input, not leftover decoration.
    // Without a floor, a full cluster could consume its entire rect even
    // when there is no connection reason. Reserve ink beyond the magnifier
    // in either case; wide, unconstrained cells keep their measured widths.
    let left_preferred = if matches!(left, Re5Left::Expanded | Re5Left::Title | Re5Left::ControllerTitle | Re5Left::Browser)
    { (96.0 * nominal).min(space * 0.20) } else { 0.0 };
    // Keep useful space for the time and opt-in battery reading before
    // returning surplus to long status copy. Keep the normal CSS widths when
    // room permits and retain a separate live cell for every present status.
    let mut floors: [f32; 16] = std::array::from_fn(|i| {
        if !shown[i] { return 0.0; }
        desired[i].min(match i {
            RE5_CLOCK_LANE => 48.0, // clock, including a localized day-period suffix
            RE5_RECORDING_LANE => (16.0 * nominal).max(12.0),
            RE5_BLUETOOTH_LANE => (18.0 * nominal).max(12.0),
            11 if battery_text => 48.0,
            _ if actionable[i] => 32.0,
            _ => 12.0,
        })
    });
    let bell_need = if flags.bell {
        (RE5_BELL_ENTRY_MIN * nominal - floors[RE5_BELL_LANE])
            .clamp(0.0, (desired[RE5_BELL_LANE] - floors[RE5_BELL_LANE]).max(0.0))
    } else { 0.0 };
    let avatar_need = if flags.avatar {
        (desired[RE5_AVATAR_LANE] - floors[RE5_AVATAR_LANE]).max(0.0)
    } else { 0.0 };
    let square_need = ((RE5_AVATAR_SIDE + RE5_AVATAR_LEADING_GAP) * nominal
        - floors[RE5_AVATAR_LANE]).clamp(0.0, avatar_need);
    let minimum = floors.iter().sum::<f32>() + reason_floor;
    // Yield extra left-field padding before squeezing the protected bell and
    // account-square+gap budgets at scaled narrow widths, while keeping at
    // least 44px so an expanded search field retains ink (> 50 * status_unit
    // when cells sit at their 32px floor).
    let left_reserve = left_preferred
        .min((space - (minimum + bell_need + square_need)).max(left_preferred.min(44.0)));
    let allocation_space = (space - left_reserve).max(0.0);
    // Tight widths give up reason and decorative padding before the clock
    // or a control. If even the reduced floors cannot fit, scale them as a
    // last resort; do not overlap, invent or drop a live cell.
    let reason_slack = (reason_floor - 26.0).max(0.0);
    let decoration_slack = |i: usize, floor: f32| {
        if i == RE5_CLOCK_LANE || actionable[i] { return 0.0; }
        let ink_floor = match i {
            RE5_RECORDING_LANE => (12.0 * nominal).max(8.0),
            RE5_BLUETOOTH_LANE => (14.0 * nominal).max(8.0),
            _ => 8.0,
        };
        (floor - ink_floor).max(0.0)
    };
    let slack = floors.iter().enumerate().map(|(i, &f)| decoration_slack(i, f)).sum::<f32>()
        + reason_slack;
    let trim = ((minimum - allocation_space) / slack.max(0.001)).clamp(0.0, 1.0);
    for (i, floor) in floors.iter_mut().enumerate() {
        *floor -= decoration_slack(i, *floor) * trim;
    }
    reason_floor -= reason_slack * trim;
    let status_ideal = desired.iter().zip(shown).filter(|(_, on)| *on).map(|(w, _)| *w).sum::<f32>();
    let status_minimum = floors.iter().sum::<f32>();
    let minimum = status_minimum + reason_floor;
    // The trailing gutter is not a control. Once the passive cells have
    // given up their padding, reclaim only the missing width from that
    // gutter before reducing every hit and its ink together. Keep the
    // inset at the outer edge and the clock/avatar gap inside its cell.
    let reclaimed = (minimum - allocation_space).max(0.0).min((margin - 4.0).max(0.0));
    let margin = margin - reclaimed;
    let allocation_space = allocation_space + reclaimed;
    // An extended localized connection reason may take unused width, but may
    // not shrink otherwise-fitting Wi-Fi, battery, clock or activity cells.
    // Preserve the real reason's minimum and the same last-resort compression
    // at extreme widths; the old stock geometry is unchanged with no reason.
    let status_space = (allocation_space - reason_floor).max(0.0);
    // After every live cell's floor, protect the account, bell and clock cells.
    // The clock can grow into spare room, but its extra width must not shrink
    // the account square or bell entry when they can fit without cutting the
    // clock's reading floor.
    let surplus = (status_space - status_minimum).max(0.0);
    let clock_need = (desired[RE5_CLOCK_LANE].min(128.0 * nominal) - floors[RE5_CLOCK_LANE]).max(0.0);
    let trailing_need = clock_need + bell_need + avatar_need;
    let trailing_fit = (surplus / trailing_need.max(0.001)).min(1.0);
    let trailing_budget = trailing_need * trailing_fit;
    let mut clock_priority = clock_need * trailing_fit;
    let mut bell_priority = bell_need * trailing_fit;
    let mut avatar_priority = avatar_need * trailing_fit;
    // Transfer only from the clock's surplus, not its floor, and only
    // enough to keep the account square+gap and bell entry reachable.
    let square_shortfall = (square_need - avatar_priority).max(0.0).min(clock_priority);
    avatar_priority += square_shortfall;
    clock_priority -= square_shortfall;
    let bell_shortfall = (bell_need - bell_priority).max(0.0).min(clock_priority);
    bell_priority += bell_shortfall;
    clock_priority -= bell_shortfall;
    // After the bell and account targets are protected, an extra-long
    // clock can trade its surplus for the current recording-save glyph's
    // nominal ink width. Do not take space from the clock reading floor,
    // or alter ordinary clock, no-save, and extreme-width layouts.
    let save_priority = if activity.recording_save && desired[RE5_CLOCK_LANE] > 128.0 * nominal {
        (16.0 * nominal - floors[RE5_RECORDING_SAVE_LANE]).max(0.0).min(clock_priority)
    } else { 0.0 };
    clock_priority -= save_priority;
    let compression = if status_space >= status_ideal { 1.0 } else {
        ((surplus - trailing_budget) / (status_ideal - status_minimum - trailing_budget).max(0.001))
            .clamp(0.0, 1.0)
    };
    let reduced = (allocation_space / minimum.max(0.001)).min(1.0);
    let reason_extra = (status_space - status_ideal).max(0.0).min(reason_desired - reason_floor);
    let reason_cell_width = (reason_floor + reason_extra) * reduced;
    let cells: [f32; 16] = std::array::from_fn(|i| {
        if !shown[i] { return 0.0; }
        if compression == 1.0 { return desired[i] * reduced; }
        let priority = match i {
            RE5_BELL_LANE => bell_priority,
            RE5_CLOCK_LANE => clock_priority,
            RE5_AVATAR_LANE => avatar_priority,
            RE5_RECORDING_SAVE_LANE => save_priority,
            _ => 0.0,
        };
        (floors[i] + priority + (desired[i] - floors[i] - priority) * compression) * reduced
    });
    let css = nominal.min(cells[10] / widths[10]);
    let mut x = bar.right() - margin;
    let mut cell = |i: usize| {
        if !shown[i] { return None; }
        let right = x;
        x = (x - cells[i]).max(bar.left());
        Some(Rect::from_min_max(pos2(x, bar.top()), pos2(right, bar.bottom())))
    };
    let avatar_hit = cell(RE5_AVATAR_LANE);
    out.avatar_rect = avatar_hit.map(|r| {
        // The clock/avatar gap belongs to this cell. Leave some separation
        // even when the portrait cannot use its nominal side length.
        let gap = (RE5_AVATAR_LEADING_GAP * nominal).min(r.width() / 8.0);
        let side = (RE5_AVATAR_SIDE * nominal).min(r.width() - gap).min(r.height());
        Rect::from_center_size(pos2(r.right() - side * 0.5, bar.center().y), vec2(side, side))
    }).unwrap_or(Rect::NOTHING);
    out.clock_rect = cell(RE5_CLOCK_LANE).unwrap();
    out.battery_rect = cell(11);
    out.wifi_rect = cell(10).unwrap();
    out.bt_rect = cell(RE5_BLUETOOTH_LANE);
    let party = cell(8);
    out.recording_rect = cell(RE5_RECORDING_LANE);
    let recording_save = cell(RE5_RECORDING_SAVE_LANE);
    let chat = cell(6);
    out.bell_rect = cell(5).unwrap_or(Rect::NOTHING);
    let support = cell(4);
    let settings = cell(3);
    let cloud_sync = cell(14);
    out.download_rect = cell(2);
    let controller = cell(1);
    // Right cluster is allocated first. End that borrow before reserving the
    // reason and then the Icon cell, so the text cannot overwrite any hit.
    drop(cell);
    let reason = (reason_cell_width > 0.0).then(|| {
        let right = x;
        x = (x - reason_cell_width).max(bar.left());
        Rect::from_min_max(pos2(x, bar.top()), pos2(right, bar.bottom()))
    }).filter(|r| r.is_positive());
    let icon = if shown[0] {
        let right = x;
        x = (x - cells[0]).max(bar.left());
        Some(Rect::from_min_max(pos2(x, bar.top()), pos2(right, bar.bottom())))
    } else { None };
    out.search_rect = match left {
        Re5Left::Icon => icon.unwrap(),
        Re5Left::Hidden => Rect::NOTHING,
        _ => Rect::from_min_max(bar.min, pos2(x.min(bar.left()+1069.5*css).max(bar.left()),bar.bottom())),
    };
    out.status_unit = css;
    out.live = Some(Re5Cells { left, nominal_unit: nominal, text_factor: factor, controller, settings, support, chat, party,
        avatar_hit, battery_text, reason, cloud_sync, recording_save });
    out
}

    #[cfg(test)]
    #[test]
    fn w44_activity_cells_and_long_clock_are_separate_and_preserve_normal_geometry() {
        let flags = Re5Indicators { controller:true, download:true, settings:true, support:true,
            bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true };
        for width in [500.0, 800.0, 1353.5, 1920.0] {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let screen = Rect::from_min_size(pos2(17.0,5.0), vec2(width,720.0));
                let normal = re5_header_layout_with_reason(screen, scale, Re5Left::Expanded, flags, true, None);
                let short = re5_header_layout_with_activity(screen, scale, Re5Left::Expanded, flags, true, None,
                    Re5Activity { clock_ink_width: Some(50.0 * scale), ..Default::default() });
                assert_eq!(normal, short, "normal clock keeps the stock geometry");
                let active = re5_header_layout_with_activity(screen, scale, Re5Left::Expanded, flags, true, Some(120.0 * scale),
                    Re5Activity { cloud_sync: true, recording_save: true, clock_ink_width: Some(135.0 * scale) });
                let c = active.live.unwrap();
                let rects = [Some(active.search_rect), c.controller, active.download_rect, c.cloud_sync, c.settings,
                    c.support, Some(active.bell_rect), c.chat, c.recording_save, active.recording_rect, c.party,
                    active.bt_rect, Some(active.wifi_rect), active.battery_rect, Some(active.clock_rect), c.avatar_hit, c.reason];
                let rects: Vec<_> = rects.into_iter().flatten().collect();
                assert_eq!(rects.len(), 17);
                for (i, r) in rects.iter().enumerate() {
                    assert!(r.is_positive() && active.bar_rect.contains_rect(*r));
                    assert!(rects[..i].iter().all(|old| !old.intersect(*r).is_positive()));
                }
                if width >= 1353.5 {
                    assert!(active.clock_rect.width() > normal.clock_rect.width());
                }
                assert!(normal.live.unwrap().cloud_sync.is_none() && normal.live.unwrap().recording_save.is_none());
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn w50_long_offline_reason_yields_extra_width_before_real_status_cells() {
        let flags = Re5Indicators { controller:true, download:true, settings:true, support:true,
            bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true };
        for scale in [1.0, 1.25, 1.5] {
            let screen = Rect::from_min_size(pos2(17.0,5.0), vec2(1000.0*scale,720.0));
            let activity = Re5Activity { cloud_sync:true, recording_save:true, clock_ink_width:Some(105.0*scale) };
            let normal = re5_header_layout_with_activity(screen,scale,Re5Left::Icon,flags,true,None,activity);
            let offline = re5_header_layout_with_activity(screen,scale,Re5Left::Icon,flags,true,Some(600.0*scale),activity);
            let old = normal.live.unwrap();
            let new = offline.live.unwrap();
            assert_eq!(offline.status_unit,normal.status_unit);
            assert_eq!(offline.wifi_rect,normal.wifi_rect);
            assert_eq!(offline.battery_rect,normal.battery_rect);
            assert_eq!(offline.clock_rect,normal.clock_rect);
            assert_eq!(offline.download_rect,normal.download_rect);
            assert_eq!(offline.bell_rect,normal.bell_rect);
            assert_eq!(offline.recording_rect,normal.recording_rect);
            assert_eq!(new.cloud_sync,old.cloud_sync);
            assert_eq!(new.recording_save,old.recording_save);
            assert_eq!(new.avatar_hit,old.avatar_hit);
            let reason = new.reason.expect("real non-online status retains its own cell");
            assert!(reason.is_positive() && reason.width() < 320.0*scale);
            assert!(offline.search_rect.right() <= reason.left() + 0.01);
            for cell in [Some(offline.wifi_rect),offline.battery_rect,Some(offline.clock_rect),
                offline.download_rect,Some(offline.bell_rect),offline.recording_rect,new.cloud_sync,new.recording_save,new.avatar_hit]
                .into_iter().flatten()
            {
                assert!(cell.is_positive() && offline.bar_rect.contains_rect(cell));
                assert!(!cell.intersect(reason).is_positive());
            }
            let narrow = Rect::from_min_size(pos2(17.0,5.0),vec2(420.0,720.0));
            let short = re5_header_layout_with_activity(narrow,scale,Re5Left::Icon,flags,true,Some(80.0*scale),activity);
            let long = re5_header_layout_with_activity(narrow,scale,Re5Left::Icon,flags,true,Some(600.0*scale),activity);
            assert_eq!(long.battery_rect,short.battery_rect);
            assert_eq!(long.clock_rect,short.clock_rect);
            assert!(long.battery_rect.unwrap().is_positive());
            assert!(long.live.unwrap().reason.unwrap().is_positive());
        }
    }

    #[cfg(test)]
    #[test]
    fn w29_header_reason_has_positive_exclusive_cell_with_icon_and_every_badge() {
        let flags = Re5Indicators { controller:true, download:true, settings:true, support:true,
            bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true };
        for width in [500.0, 960.0, 1353.5, 1920.0] {
            for scale in [1.0, 1.25, 1.5] {
                let screen = Rect::from_min_size(pos2(17.0,5.0), vec2(width, 720.0));
                for left in [Re5Left::Icon, Re5Left::Expanded, Re5Left::Title, Re5Left::Browser] {
                    let normal = re5_header_layout_with_battery_text(screen, scale, left, flags, true);
                    assert!(normal.live.unwrap().reason.is_none());
                    for reason_width in [110.0, 600.0] {
                        let layout = re5_header_layout_with_reason(screen, scale, left, flags, true, Some(reason_width));
                        let c = layout.live.unwrap();
                        let reason = c.reason.expect("a real reason always has a current exclusive cell");
                        assert!(reason.is_positive() && layout.bar_rect.contains_rect(reason));
                        assert!(layout.search_rect.is_positive());
                        for badge in [Some(layout.search_rect), c.controller, layout.download_rect,
                            c.settings, c.support, Some(layout.bell_rect), c.chat, layout.recording_rect,
                            c.party, layout.bt_rect, Some(layout.wifi_rect), layout.battery_rect,
                            Some(layout.clock_rect), c.avatar_hit].into_iter().flatten()
                        {
                            assert!(badge.is_positive() && layout.bar_rect.contains_rect(badge));
                            assert!(!reason.intersect(badge).is_positive());
                        }
                        assert!(layout.search_rect.right() <= reason.left() + 0.01);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn re5_optional_cells_take_no_space_and_never_steal_another_hit() {
        let screen=Rect::from_min_size(pos2(17.0,5.0),vec2(1353.5,761.5));
        let base=re5_header_layout(screen,1.0,Re5Left::Icon,Re5Indicators{avatar:true,..Default::default()});
        assert!(!base.bell_rect.is_positive() && base.download_rect.is_none());
        assert_eq!(base.search_rect.right(),base.wifi_rect.left());
        assert_eq!(base.search_rect.width(),38.0);
        assert_eq!(screen.right()-base.avatar_rect.right(),20.0);
        assert_eq!(base.avatar_rect.size(),vec2(32.0,32.0));
        let flags=Re5Indicators{controller:true, download:true, settings:true,support:true,bell:true,
            chat:true,recording:true,party:true,bluetooth:true,battery:true,avatar:true};
        let all=re5_header_layout(screen,1.0,Re5Left::Icon,flags);
        let c=all.live.unwrap();
        let cells=[all.search_rect,c.controller.unwrap(),all.download_rect.unwrap(),c.settings.unwrap(),c.support.unwrap(),
            all.bell_rect,c.chat.unwrap(),all.recording_rect.unwrap(),c.party.unwrap(),all.bt_rect.unwrap(),all.wifi_rect,
            all.battery_rect.unwrap(),all.clock_rect,all.avatar_rect];
        assert!(cells.windows(2).all(|pair|pair[0].right() <= pair[1].left()));
        assert!(cells.iter().all(|r|screen.contains_rect(*r)));
        let only_bell=re5_header_layout(screen,1.0,Re5Left::Icon,Re5Indicators{bell:true,avatar:true,..Default::default()});
        assert_eq!(base.search_rect.left()-only_bell.search_rect.left(),38.0);
        let expanded=re5_header_layout(screen,1.0,Re5Left::Expanded,Re5Indicators::default());
        assert_eq!(expanded.search_rect.width(),1069.5);
        assert_eq!(expanded.search_rect.height(),40.0);
        assert!(!re5_header_layout(screen,1.0,Re5Left::Hidden,flags).search_rect.is_positive());
    }

#[cfg(test)]
#[test]
fn w36_dense_native_header_keeps_search_ink_and_disjoint_status_cells() {
    for width in [500.0, 720.0, 1280.0, 1920.0] {
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let view = Rect::from_min_size(pos2(13.0, 7.0), vec2(width, 720.0));
            // Model current worker, Bluetooth and recording variants, not
            // sticky UI memory. Use both absent and present transport text.
            for (download, bluetooth, recording) in [
                (Some(CapsulePhase::Network), HeaderBluetooth::Connected, HeaderRecording::Recording),
                (Some(CapsulePhase::Failed), HeaderBluetooth::Powered, HeaderRecording::Checking),
                (Some(CapsulePhase::Offline), HeaderBluetooth::Connected, HeaderRecording::Recording),
                (None, HeaderBluetooth::Hidden, HeaderRecording::Stopped),
            ] {
                let flags = Re5Indicators {
                    settings: true, bell: true, battery: true, avatar: true,
                    controller: true, chat: true, support: true, party: true,
                    download: download.is_some(), bluetooth: bluetooth.is_visible(),
                    recording: recording.is_visible(),
                };
                for reason in [None, Some(320.0 * scale)] {
                    let bar = re5_header_layout_with_reason(view, scale, Re5Left::Expanded, flags, true, reason);
                    let live = bar.live.unwrap();
                    assert!(bar.search_rect.width() > 50.0 * bar.status_unit);
                    assert_eq!(live.reason.is_some(), reason.is_some());
                    assert_eq!(bar.download_rect.is_some(), flags.download);
                    assert_eq!(bar.bt_rect.is_some(), flags.bluetooth);
                    assert_eq!(bar.recording_rect.is_some(), flags.recording);
                    let cells: Vec<_> = [
                        Some(bar.search_rect), live.reason, live.controller, bar.download_rect,
                        live.settings, live.support, Some(bar.bell_rect), live.chat, bar.recording_rect,
                        live.party, bar.bt_rect, Some(bar.wifi_rect), bar.battery_rect,
                        Some(bar.clock_rect), live.avatar_hit,
                    ].into_iter().flatten().collect();
                    assert!(cells.iter().all(|r| r.is_positive() && bar.bar_rect.contains_rect(*r)));
                    assert!(cells.windows(2).all(|r| r[0].right() <= r[1].left()));
                }
            }
        }
    }
}

// home.topbar.default.layout.json /nodes/13: avatar image 32 CSS px.
// Keep the focus/hit slot and trailing reservation; every SteamGameMode route
// and overlay shares the same 32 CSS px square avatar rect.
fn top_avatar_ink_rect(slot: Rect, s: f32) -> Rect {
    if !primitives::rect_is_finite(slot) { return slot; }
    let side = (32.0 * home_css_unit(s)).min(slot.width()).min(slot.height());
    if !side.is_finite() || side <= 0.0 { return slot; }
    Rect::from_min_size(pos2(slot.right() - side, slot.center().y - side * 0.5), vec2(side, side))
}

// Home goldens (topbar /nodes/12..13, pinned tabs /nodes/21..22)
// separate the 3 CSS presence strip from the 32 CSS avatar. Keep the
// texture/monogram rect and the actionable slot unchanged.
fn home_avatar_presence_strip(avatar: Rect, bar: Rect) -> Rect {
    if !primitives::rect_is_finite(avatar) || !primitives::rect_is_finite(bar) {
        return Rect::NOTHING;
    }
    Rect::from_min_size(
        avatar.right_top(),
        vec2(avatar.width() * (3.0 / 32.0), avatar.height()),
    ).intersect(bar)
}

fn paint_top_avatar_presence(p: &Painter, avatar: Rect, bar: Rect, presence: UserPresence) {
    let strip = home_avatar_presence_strip(avatar, bar);
    if strip.is_positive() {
        p.rect_filled(strip, CornerRadius::ZERO, presence.accent_color());
    }
}

fn paint_translucent_top_band(p: &Painter, bar: Rect, opacity: f32) {
    // The uncovered Home header lets the hero show through and uses
    // the same scroll/focus opacity input, not a coloured scene wash.
    let op = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if op > 0.001 {
        let bg = if op >= 0.999 {
            SpPalette::BAR_TRANSLUCENT_BG
        } else {
            let a = (f32::from(SpPalette::BAR_TRANSLUCENT_BG.a()) * op)
                .round()
                .clamp(0.0, 255.0) as u8;
            Color32::from_rgba_unmultiplied(0, 0, 0, a)
        };
        p.rect_filled(bar, CornerRadius::ZERO, bg);
    }
}

fn paint_home_search_mark(
    p: &Painter, center: Pos2, radius: f32, weight: f32, inner: f32, tail: f32,
) {
    let stroke = Stroke::new(weight, SpPalette::HIGH_EMPHASIS);
    p.circle_stroke(center, radius, stroke);
    p.line_segment(
        [center + vec2(inner, inner), center + vec2(tail, tail)],
        stroke,
    );
}

// Stable Home controls share ink and spacing; callers reserve the actual
// live status cells first and pass only the remaining usable interval.
#[derive(Clone, Copy)]
struct HomeTopMarks {
    search: Rect,
    settings: Rect,
    css: f32,
}

fn home_top_marks(bar: Rect, css: f32, available_right: f32) -> Option<HomeTopMarks> {
    if !bar.is_finite() || !bar.is_positive() || !css.is_finite() || css <= 0.0
        || !available_right.is_finite() || bar.height() < 36.0 * css
    {
        return None;
    }
    let gear_x = (bar.right() - 293.5 * css).min(available_right - 21.0 * css);
    let search_x = gear_x - 37.0 * css;
    if search_x - 20.0 * css < bar.left() { return None; }
    let y = bar.center().y;
    Some(HomeTopMarks {
        search: Rect::from_center_size(pos2(search_x, y), vec2(18.0, 18.0) * css),
        settings: Rect::from_center_size(pos2(gear_x, y), vec2(36.0, 36.0) * css),
        css,
    })
}

fn paint_home_top_search(p: &Painter, marks: HomeTopMarks) {
    paint_steam_top_search_glyph(p, marks.search, marks.css);
}

fn paint_steam_top_search_glyph(p: &Painter, rect: Rect, s: f32) {
    paint_home_search_mark(
        p,
        rect.center() - vec2(0.8 * s, 0.45 * s),
        4.75 * s,
        2.45 * s,
        3.55 * s,
        6.95 * s,
    );
}

/// The Settings header reserves six CSS px before the status cells. The
/// reference mark ends eight CSS px before those cells, leaving two px within
/// the search slot. Size it against the actual slot, not a fixed screen x.
fn settings_header_search_mark(slot: Rect, scale: f32) -> Option<(Rect, f32)> {
    if !slot.is_finite() || !slot.is_positive() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let css = scale.min(slot.height() / 18.0).min(slot.width() / 20.0);
    let size = vec2(18.0, 18.0) * css;
    let corner = pos2(slot.right() - 20.0 * css, slot.center().y - size.y * 0.5);
    Some((Rect::from_min_size(corner, size), css))
}

#[cfg(test)]
#[test]
fn w98_settings_header_search_tracks_the_actual_slot_and_stays_inside_it() {
    let normal = Rect::from_min_size(pos2(40.0, 0.0), vec2(1034.0, 40.0));
    let (mark, css) = settings_header_search_mark(normal, 1.0).unwrap();
    assert_eq!(css, 1.0);
    assert_eq!(mark, Rect::from_min_size(pos2(1054.0, 11.0), vec2(18.0, 18.0)));
    let narrow = Rect::from_min_size(pos2(8.0, 10.0), vec2(13.0, 14.0));
    let (mark, css) = settings_header_search_mark(narrow, 1.4).unwrap();
    assert!(css < 1.0 && mark.width() > 0.0);
    assert!(narrow.expand(1e-3).contains_rect(mark));
    assert!(settings_header_search_mark(Rect::NOTHING, 1.4).is_none());
}

fn paint_solid_top_gear(p: &Painter, center: Pos2, css: f32, ink: Color32) {
    let u = css.max(0.5);
    let r_in = 2.6 * u;
    let r_out = 5.9 * u;
    const SEGS: usize = 16;
    let mut mesh = egui::Mesh::default();
    for i in 0..SEGS {
        let a = std::f32::consts::TAU * i as f32 / SEGS as f32;
        let (sin, cos) = a.sin_cos();
        mesh.colored_vertex(center + vec2(cos, sin) * r_in, ink);
        mesh.colored_vertex(center + vec2(cos, sin) * r_out, ink);
    }
    for i in 0..SEGS {
        let next = (i + 1) % SEGS;
        let i0 = (2 * i) as u32;
        let o0 = i0 + 1;
        let i1 = (2 * next) as u32;
        let o1 = i1 + 1;
        mesh.add_triangle(i0, o0, o1);
        mesh.add_triangle(i0, o1, i1);
    }
    let r_tooth_in = 5.3 * u;
    let r_tooth_out = 8.4 * u;
    let hw_in = 1.6 * u;
    let hw_out = 1.3 * u;
    for k in 0..8 {
        let a = std::f32::consts::FRAC_PI_4 * k as f32;
        let (sin, cos) = a.sin_cos();
        let dir = vec2(cos, sin);
        let perp = vec2(-sin, cos);
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(center + dir * r_tooth_in - perp * hw_in, ink);
        mesh.colored_vertex(center + dir * r_tooth_out - perp * hw_out, ink);
        mesh.colored_vertex(center + dir * r_tooth_out + perp * hw_out, ink);
        mesh.colored_vertex(center + dir * r_tooth_in + perp * hw_in, ink);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    p.add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
#[test]
fn home_top_controls_keep_known_positions_and_reserve_live_status_space() {
    let bar = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 40.0));
    let marks = home_top_marks(bar, 1.0, bar.right()).unwrap();
    assert_eq!(marks.search.center(), pos2(1023.0, 20.0));
    assert_eq!(marks.settings.center(), pos2(1060.0, 20.0));
    let busy = home_top_marks(bar, 1.0, 620.0).unwrap();
    assert!(busy.settings.right() < 620.0);
    assert!(busy.search.right() < busy.settings.left());
    assert!(home_top_marks(bar, 1.0, 70.0).is_none());
    assert!(home_top_marks(bar, f32::NAN, bar.right()).is_none());
}

/// Pure painter for the SteamOS `40px` Top Bar.
/// Uncovered Controller Overview: the stock title starts 38 CSS px into the
/// left slot. Yield the inset only when needed for readable title ink in a
/// compressed bar; the right boundary still belongs to the actual left cell.
fn controller_title_text_cell(slot: Rect, s: f32, text_unit: f32) -> Option<Rect> {
    if !slot.is_positive() || !primitives::rect_is_finite(slot) { return None; }
    let trailing = (8.0 * s).min(slot.width() * 0.10);
    // Reserve two actual text ems when possible: a full-width glyph and
    // room for elision. Dense signals compress the status unit while enlarged
    // text still uses nominal text sizing. Yield this title cell's decorative
    // leading inset, never its adjacent status/control ownership.
    let min_ink_width = (32.0 * text_unit.max(s)).max(1.0);
    let leading = (38.0 * s).min((slot.width() - trailing - min_ink_width).max(0.0));
    let cell = Rect::from_min_max(
        pos2(slot.left() + leading, slot.top()),
        pos2(slot.right() - trailing, slot.bottom()),
    );
    (cell.width() >= 1.0).then_some(cell)
}

/// A cell always retains its allocated owner; there is no ink or hit when
/// its intersection with the actual painter/viewport clip is empty.
fn header_clipped_cell(cell: Rect, clip: Rect) -> Option<Rect> {
    if !primitives::rect_is_finite(cell) { return None; }
    let visible = cell.intersect(clip);
    primitives::rect_is_finite(visible).then_some(visible)
}

fn paint_top_bar_chrome(
    p: &Painter,
    layout: &TopBarLayout,
    state: &TopBarState<'_>,
    _scale: f32,
    odin: Option<PageChrome>,
) {
    paint_top_bar_with_home_marks(p, layout, state, odin, None);
}

fn paint_top_bar_with_home_marks(
    p: &Painter,
    layout: &TopBarLayout,
    state: &TopBarState<'_>,
    appearance: impl Into<ChromeAppearance>,
    home_marks: Option<(HomeTopMarks, bool)>,
) {
    paint_top_bar_with_radio(p, layout, state, appearance, home_marks, HeaderWifi::from_strength(state.wifi_strength));
}

fn paint_top_bar_with_radio(
    p: &Painter,
    layout: &TopBarLayout,
    state: &TopBarState<'_>,
    appearance: impl Into<ChromeAppearance>,
    home_marks: Option<(HomeTopMarks, bool)>,
    wifi: HeaderWifi,
) {
    paint_top_bar_with_radio_and_full(p, layout, state, appearance, home_marks, wifi, false);
}

#[derive(Default)]
struct TopBarInk {
    clock: Option<Rect>,
}

fn paint_top_bar_with_radio_and_full(
    p: &Painter,
    layout: &TopBarLayout,
    state: &TopBarState<'_>,
    appearance: impl Into<ChromeAppearance>,
    home_marks: Option<(HomeTopMarks, bool)>,
    wifi: HeaderWifi,
    battery_full: bool,
) -> TopBarInk {
    let appearance = appearance.into();
    let odin = appearance.page;
    if !primitives::rect_is_finite(layout.bar_rect) {
        return TopBarInk::default();
    }
    let s = layout.status_unit;
    let native_unit = layout.live.map_or(s, |live| live.nominal_unit);
    let text_unit = header_label_unit(layout, s);
    // This route is encoded only for uncovered Settings. Older snapshot
    // callers supplied a generic opaque flag before native chrome unified.
    let opaque = state.opaque && odin != Some(PageChrome::Settings);
    let title = if appearance.two_column_rail { None } else { state.page_title };
    let is_home_header = odin == Some(PageChrome::Home) && !opaque;

    // 1. Dynamic backdrop: SteamOS Left Menu dark scrim `rgba(0,0,0,0.886)` (matching
    //    `home.steam-menu.home.png` composite of blurred 0.70 dim + 0.50 header),
    //    solid `#000000` when opaque (OpaqueBlack / QAM / modal / HC), else scroll-faded `rgba(0,0,0,0.5)`.
    if appearance.launcher_main_menu {
        p.rect_filled(layout.bar_rect, CornerRadius::ZERO, Color32::from_black_alpha(226));
    } else if opaque {
        p.rect_filled(layout.bar_rect, CornerRadius::ZERO, SpPalette::FOOTER_QAM_BG);
    } else {
        paint_translucent_top_band(p, layout.bar_rect, state.bg_opacity);
    }

    // 2. Left Search / Title container and uncovered Home (or Left Menu over Home) Settings shortcut.
    let home_marks = home_marks.filter(|_| is_home_header || appearance.launcher_main_menu);
    if let Some(live) = layout.live {
        match live.left {
            Re5Left::Icon if layout.search_rect.is_positive() => {
                let cell = layout.search_rect;
                let p = p.with_clip_rect(cell);
                let s = s.min(cell.width().min(cell.height()) / 18.0);
                if state.search_focused {
                    p.rect_filled(cell, CornerRadius::ZERO, SpPalette::FOCUS_BG);
                }
                let ink = if state.search_focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
                let c = cell.center() - vec2(1.7, 1.7)*s;
                let pen = Stroke::new(2.0*s, ink);
                p.circle_stroke(c, 5.6*s, pen);
                p.line_segment([c+vec2(3.9,3.9)*s,c+vec2(9.4,9.4)*s],pen);
            }
            Re5Left::Icon => {}
            Re5Left::Expanded => {
                // sp.css UniversalSearch has a transparent resting wrapper; the
                // header owns the backdrop. Never composite a second black wash.
                paint_search_bar_with_text(p, layout.search_rect, appearance.search_page_input || state.search_focused,
                    state.search_placeholder, None, s, text_unit, false, appearance);
            }
            Re5Left::ControllerTitle => {
                if let (Some(label), Some(cell)) =
                    (title, controller_title_text_cell(layout.search_rect, s, text_unit)
                        .and_then(|r| header_clipped_cell(r, p.clip_rect().intersect(layout.bar_rect))))
                {
                    paint::line(&p.with_clip_rect(cell), cell.left_center(), Align2::LEFT_CENTER,
                        label, w::font_medium(16.0 * text_unit), SpPalette::HIGH_EMPHASIS, cell.width());
                }
            }
            Re5Left::Title | Re5Left::Browser => {
                let r = layout.search_rect;
                let inset = (16.0 * s).min(r.width() * 0.25);
                let text = Rect::from_min_max(r.min + vec2(inset, 0.0), r.max);
                if let Some(label) = state.page_title
                    && let Some(cell) = header_clipped_cell(text, p.clip_rect().intersect(layout.bar_rect))
                {
                    paint::line(&p.with_clip_rect(cell), cell.left_center(), Align2::LEFT_CENTER,
                        label, w::font_medium(16.0 * text_unit), SpPalette::HIGH_EMPHASIS, cell.width());
                }
            }
            Re5Left::Hidden => {}
        }
        for (cell, glyph) in [(live.controller, icons::CONTROLLER), (live.support, "!")] {
            if let Some(r) = cell {
                paint_complete_header_text(p, r, glyph, w::font(18.0 * s),
                    SpPalette::HIGH_EMPHASIS, false);
            }
        }
        if let Some(r) = live.party.filter(|r| r.is_positive()) {
            // Two distinct people; no private pictogram dependency in the modal renderer.
            let p = p.with_clip_rect(r);
            let s = s.min(r.width().min(r.height()) / 18.0);
            for (dx,dy) in [(-3.5_f32,0.0_f32),(3.5,1.0)] {
                let c=r.center()+vec2(dx,dy)*s;
                p.circle_filled(c-vec2(0.0,3.0)*s,2.7*s,SpPalette::HIGH_EMPHASIS);
                p.rect_filled(Rect::from_center_size(c+vec2(0.0,3.0)*s,vec2(7.0,4.0)*s),2.0,SpPalette::HIGH_EMPHASIS);
            }
        }
        if let Some(r) = live.settings.filter(|r| r.is_positive()) {
            let p = p.with_clip_rect(r);
            let s = native_unit.min(r.width().min(r.height()) / 22.0);
            paint_solid_top_gear(&p, r.center(), s, SpPalette::HIGH_EMPHASIS);
            p.circle_filled(r.center()+vec2(7.0,-7.0)*s, 2.5*s, SpPalette::BATTERY_LOW_YELLOW);
        }
    } else if let Some((marks, _)) = home_marks.filter(|_| !state.search_focused && state.page_title.is_none()) {
        paint_home_top_search(p, marks);
    } else if appearance.two_column_rail && !opaque && !state.search_focused
        && state.page_title.is_none()
        && let Some((mark, css)) = settings_header_search_mark(layout.search_rect, s)
    {
        paint_steam_top_search_glyph(&p.with_clip_rect(layout.search_rect), mark, css);
    } else if layout.search_rect.is_positive()
        && (is_home_header || appearance.launcher_drawer())
        && !state.search_focused && state.page_title.is_none()
    {
        let slot = layout.search_rect;
        let center = pos2(slot.right() - 11.5 * s, layout.bar_rect.center().y - 0.8 * s);
        let r = (5.2 * s).min(slot.height() * 0.20);
        paint_home_search_mark(&p.with_clip_rect(slot), center, r, (2.2 * s).min(r * 0.48),
            r * 0.72, r * 1.35);
    } else if layout.search_rect.is_positive() {
        paint_search_bar(
            p,
            layout.search_rect,
            state.search_focused,
            state.search_placeholder,
            title,
            s,
            state.home_edge_search,
            appearance,
        );
    }

    // A reference position alone never establishes an update alert.

    // 3. Optional Download progress capsule.
    if let (Some(dl_rect), Some(progress)) = (layout.download_rect, state.download_summary)
        && dl_rect.is_positive()
    {
        let badge_unit = primitives::fit_chrome_unit(dl_rect, native_unit, vec2(36.0, 16.0));
        if let Some(unit) = badge_unit {
            paint_download_capsule_with_text(&p.with_clip_rect(dl_rect), dl_rect, progress,
                state.download_focused, unit, header_label_unit(layout, native_unit));
        }
    }

    // 4. Native layout reserves the current account's inbox entry even at
    // zero unread. The dot alone reflects the observed unread count. Keep
    // the legacy fixture layout's historical zero-unread behavior.
    if layout.bell_rect.is_positive() && (layout.live.is_some() || state.unread_notifications > 0) {
        paint_bell_cell(&p.with_clip_rect(layout.bell_rect), layout.bell_rect,
            state.unread_notifications, state.bell_focused, native_unit);
    }

    // 5. Optional Game Recording indicator.
    if state.recording.is_visible()
        && let Some(rec_rect) = layout.recording_rect.filter(|r| r.is_positive())
    {
        paint_recording_indicator(&p.with_clip_rect(rec_rect), rec_rect, native_unit, state.recording);
    }

    // 6. Optional Bluetooth indicator.
    if state.bluetooth.is_visible()
        && let Some(bt_rect) = layout.bt_rect
        && bt_rect.is_positive()
    {
        let icon = Rect::from_center_size(
            bt_rect.center(),
            vec2((16.0 * native_unit).min(bt_rect.width()), (20.0 * native_unit).min(bt_rect.height())),
        );
        let ink = match state.bluetooth {
            HeaderBluetooth::Connected => SpPalette::HIGH_EMPHASIS,
            HeaderBluetooth::Unknown => WIFI_UNLIT_INK,
            _ => SpPalette::FIELD_LABEL,
        };
        paint_bluetooth_icon(&p.with_clip_rect(bt_rect), icon, native_unit, ink);
    }

    // 7. Wi-Fi quarter-circle fan signal icon (unconditionally single SteamOS engine).
    if layout.wifi_rect.is_positive() {
        paint_header_wifi(&p.with_clip_rect(layout.wifi_rect), layout.wifi_rect, wifi, native_unit);
    }

    // 8. Optional Host Battery (25.5×22 CSS SVG, 0 wattage / 0 % text).
    if let (Some(bat_rect), Some(pct)) = (layout.battery_rect, state.battery_percent.filter(|pct|*pct<=100))
        && bat_rect.is_positive()
    {
        let p = p.with_clip_rect(bat_rect);
        if layout.live.is_some_and(|c| c.battery_text) {
            let icon = header_battery_icon_cell(layout, bat_rect, native_unit);
            paint_battery_indicator_observed(&p.with_clip_rect(icon), icon, pct, state.battery_charging, battery_full, native_unit);
            let inner = Rect::from_min_max(pos2(icon.right(), bat_rect.top()), bat_rect.max);
            let text = format!("{pct}%");
            paint_complete_header_text(&p, inner, &text, w::font_medium(14.0 * header_label_unit(layout, native_unit)),
                SpPalette::HIGH_EMPHASIS, false);
        } else {
            paint_battery_indicator_observed(&p, bat_rect, pct, state.battery_charging, battery_full, native_unit);
        }
    }

    // 9. Clock: start at the measured font size; only its own visible
    // ink cell, not the width of the Wi-Fi slot, can force a reduction.
    let clock_ink = if layout.clock_rect.is_positive() && !state.clock_text.is_empty()
        && p.is_visible() && p.opacity() > 0.0
    {
        let cell = layout.clock_rect;
        let pad_x = (10.0 * home_css_unit(native_unit)).min(cell.width() * 0.18);
        let inner = cell.shrink2(vec2(pad_x, 0.0));
        let unit = if layout.live.is_some() { header_label_unit(layout, native_unit) } else { home_css_unit(s) };
        let font = w::font_medium(16.0 * unit);
        paint_complete_header_text_ink(p, inner, state.clock_text, font, SpPalette::HIGH_EMPHASIS, false)
    } else {
        None
    };

    // 10. Square 32 CSS px user avatar with 2px micro-radius + 3px right presence strip.
    if layout.avatar_rect.is_positive() {
        let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
        if state.avatar_focused {
            let owner = layout.live.and_then(|c| c.avatar_hit).unwrap_or(layout.bar_rect);
            let focus_cell = layout.avatar_rect.expand(2.0 * s).intersect(owner);
            p.rect_filled(focus_cell, r_sm, SpPalette::FOCUS_BG);
        }
        if !state.skip_avatar_fill {
            let (ink_rect, ink_unit) = if layout.live.is_some() {
                (layout.avatar_rect, layout.avatar_rect.width() / RE5_AVATAR_SIDE)
            } else {
                (top_avatar_ink_rect(layout.avatar_rect, s), s)
            };
            paint_avatar_fallback(p, ink_rect, state.avatar_initials, ink_unit);
            paint_top_avatar_presence(p, ink_rect, layout.bar_rect, state.presence);
        }
    }
    TopBarInk { clock: clock_ink }
}

// The focused field on the uncovered Steam Home touches the top and left
// edges. Keep the right boundary computed from the live optional status
// widgets, so downloads and other statuses do not overlap the search area.
fn home_search_area(bar: Rect, search: Rect, home: bool) -> Rect {
    if home {
        Rect::from_min_max(bar.min, pos2(search.right(), bar.bottom())).intersect(bar)
    } else {
        search
    }
}

/// UniversalSearch input's CSS is 16px normal weight, zero letter spacing;
/// input::placeholder supplies italic. Use the same regular family and scale
/// for all locale strings, rather than fitting the measured Chinese width.
fn paint_steam_search_placeholder(p: &Painter, rect: Rect, x: f32, text: &str, css: f32, ink: Color32) {
    if text.is_empty() || rect.right() <= x + 1.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = rect.right() - x;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.append(text, 0.0, egui::TextFormat {
        font_id: w::font(16.0 * css),
        color: ink,
        italics: true,
        extra_letter_spacing: 0.0,
        ..Default::default()
    });
    let galley = p.layout_job(job);
    let pos = pos2(x, rect.center().y - galley.size().y * 0.5);
    p.with_clip_rect(rect.intersect(p.clip_rect())).galley(pos, galley, ink);
}

fn search_text_clip(p: &Painter, rect: Rect, text_x: f32, s: f32) -> Rect {
    Rect::from_min_max(
        pos2(text_x, rect.top()),
        pos2((rect.right() - 8.0 * s).max(text_x + 1.0), rect.bottom()),
    )
    .intersect(rect)
    .intersect(p.clip_rect())
}

fn search_query_ink(
    p: &Painter, rect: Rect, text_x: f32, s: f32, text: f32, query: &str, caret: usize,
) -> (std::sync::Arc<egui::Galley>, Pos2, f32) {
    let galley = p.layout_no_wrap(query.to_owned(), w::font_medium(SpTypography::HEADER_SEARCH * text),
        SpPalette::FOCUS_INK);
    let cursor = egui::text::CCursor::new(launcher_caret::osk_snap_caret(query, caret));
    let prefix_w = galley.pos_from_cursor(cursor).min.x;
    let clip = search_text_clip(p, rect, text_x, s);
    let origin_x = launcher_caret::visible_single_line_origin(text_x, prefix_w, clip,
        (2.0 * s).clamp(1.0, 3.0), 6.0 * s);
    let origin = pos2(origin_x, rect.center().y - galley.size().y * 0.5);
    (galley, origin, prefix_w)
}

// The native Expanded Search renderer uses the same inset, visible clip,
// font, shaping and scroll origin for both drawing and tap-to-caret.
fn expanded_search_editor_clip(p: &Painter, rect: Rect, s: f32) -> Rect {
    search_text_clip(p, rect, rect.left() + 40.0 * home_css_unit(s), s)
}

fn search_label_unit(rect: Rect, s: f32, text: f32) -> f32 {
    // A top-docked OSK can relocate the editor to a smaller field. Fit
    // the font to that field in BOTH shaping and pointer-to-caret.
    if text <= s { text } else {
        text.min(rect.height().max(0.0) / (SpTypography::HEADER_SEARCH * 1.36))
    }
}

fn expanded_search_editor_caret_with_text(
    p: &Painter, rect: Rect, s: f32, text: f32, query: &str, caret: usize, at: Pos2,
) -> usize {
    if query.is_empty() { return 0; }
    let text = search_label_unit(rect, s, text);
    let (galley, origin, _) = search_query_ink(p, rect, rect.left() + 40.0 * home_css_unit(s), s, text, query, caret);
    launcher_caret::launcher_caret_from_paint(query, &galley, origin, at)
}

fn paint_search_bar(
    p: &Painter,
    rect: Rect,
    focused: bool,
    placeholder: &str,
    page_title: Option<&str>,
    s: f32,
    home_edge: bool,
    appearance: ChromeAppearance,
) {
    paint_search_bar_with_text(p, rect, focused, placeholder, page_title, s, s, home_edge, appearance);
}

fn paint_search_bar_with_text(
    p: &Painter, rect: Rect, focused: bool, placeholder: &str, page_title: Option<&str>,
    s: f32, text: f32, home_edge: bool, appearance: ChromeAppearance,
) {
    if !rect.is_finite() || !rect.is_positive() { return; }
    let text = search_label_unit(rect, s, text);
    let inline_library = appearance.expanded_search;
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let cy = rect.center().y;
    let icon_font = w::font(SpMetrics::HEADER_ICON_SIZE * s);

    if focused {
        let clipped;
        let (p, radius, icon_inset, text_inset, u) = if inline_library {
            // The universal search field starts at the viewport edge on Library/Search.
            clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
            (&clipped, CornerRadius::ZERO, 15.0, 40.0, home_css_unit(s))
        } else if home_edge {
            // An expanding strip may briefly be narrower than its content.
            // Clip the magnifier and placeholder to the actual white field.
            clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
            (&clipped, CornerRadius::ZERO, 20.0, 54.0, s)
        } else {
            (p, r_sm, 10.0, 34.0, s)
        };
        // Official `tb1d1.search.all` (`sp.js@595168`): Page::Search focused ExpandedSearch
        // uses `#B8BCBF` (`GREYNEUTRAL_12`) light gray fill + `#0E141B` (`FOCUS_INK`) query & caret.
        let fill = if appearance.search_page_input {
            SpPalette::GREYNEUTRAL_12
        } else {
            SpPalette::FOCUS_BG
        };
        p.rect_filled(rect, radius, fill);
        let icon_pos = pos2(rect.left() + icon_inset * u, cy);
        p.text(icon_pos, Align2::LEFT_CENTER, icons::SEARCH, icon_font, SpPalette::FOCUS_INK);
        let text_x = rect.left() + text_inset * u;
        let max_w = (rect.right() - text_x - 10.0 * s).max(1.0);
        let font_size = SpTypography::HEADER_SEARCH * text;
        let font = w::font_medium(font_size);
        if appearance.search_page_input {
            let text_clip = search_text_clip(p, rect, text_x, s);
            if !text_clip.is_positive() || text_clip.right() <= text_x { return; }
            let tp = p.with_clip_rect(text_clip);
            if appearance.search_has_query {
                let (galley, text_pos, prefix_w) =
                    search_query_ink(&tp, rect, text_x, s, text, placeholder, appearance.search_caret);
                if appearance.search_selected_all && galley.size().x > 0.0 {
                    let sel = Rect::from_min_size(
                        pos2(text_pos.x, cy - font_size * 0.68),
                        vec2(galley.size().x, font_size * 1.36),
                    );
                    tp.rect_filled(sel, primitives::corner_radius(2.0 * s), SpPalette::BLUE_8.gamma_multiply(0.30));
                }
                tp.galley(text_pos, galley, SpPalette::FOCUS_INK);
                if appearance.search_show_caret && !appearance.search_selected_all {
                    let cx = text_pos.x + prefix_w;
                    tp.vline(
                        cx,
                        (cy - font_size * 0.65)..=(cy + font_size * 0.65),
                        Stroke::new((2.0 * s).clamp(1.0, 3.0), SpPalette::FOCUS_INK),
                    );
                }
            } else {
                if inline_library {
                    // The input's 2 CSS px side padding follows its 40px wrapper inset.
                    paint_steam_search_placeholder(&tp, text_clip, text_x + 2.0 * s, placeholder, text, SpPalette::GREYNEUTRAL_10);
                } else {
                    paint::line(
                        &tp, pos2(text_x, cy), Align2::LEFT_CENTER, placeholder,
                        font, SpPalette::GREYNEUTRAL_10, max_w,
                    );
                }
                if appearance.search_show_caret {
                    let x = launcher_caret::visible_single_line_origin(text_x, 0.0, text_clip,
                        (2.0 * s).clamp(1.0, 3.0), 6.0 * s);
                    tp.vline(
                        x,
                        (cy - font_size * 0.65)..=(cy + font_size * 0.65),
                        Stroke::new((2.0 * s).clamp(1.0, 3.0), SpPalette::FOCUS_INK),
                    );
                }
            }
        } else if inline_library {
            paint_steam_search_placeholder(p, rect, text_x + 2.0 * s, placeholder, text, SpPalette::GREYNEUTRAL_11);
        } else {
            paint::line(
                p,
                pos2(text_x, cy),
                Align2::LEFT_CENTER,
                placeholder,
                font,
                SpPalette::GREYNEUTRAL_11,
                max_w,
            );
        }
    } else if inline_library && page_title.is_none() {
        // Leave the Library's search affordance visible at the leading edge
        // when focus remains on the game grid; it still opens Aurora's real
        // Search page and advertises only the query it supports.
        let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
        paint_home_search_mark(
            &clipped,
            pos2(rect.left() + 22.8 * s, cy - 0.55 * s),
            4.75 * s,
            2.45 * s,
            3.55 * s,
            7.05 * s,
        );
        let x = rect.left() + 42.0 * s; // 40 CSS wrapper padding + 2 CSS input padding.
        if appearance.search_page_input && appearance.search_has_query {
            // Typed input is not placeholder ink.
            paint::line(
                &clipped, pos2(x, cy), Align2::LEFT_CENTER, placeholder,
                w::font_medium(SpTypography::HEADER_SEARCH * text), SpPalette::HIGH_EMPHASIS,
                (rect.right() - x).max(1.0),
            );
        } else {
            paint_steam_search_placeholder(&clipped, rect, x, placeholder, text, SpPalette::GREYNEUTRAL_11);
        }
    } else {
        if let Some(title) = page_title
            && !title.is_empty()
        {
            let max_w = (rect.width() - 34.0 * s).max(1.0);
            paint::line(
                p,
                pos2(rect.left(), cy),
                Align2::LEFT_CENTER,
                title,
                w::font_semibold(SpTypography::HEADER_SEARCH * text),
                SpPalette::FIELD_LABEL,
                max_w,
            );
        }
        let icon_pos = pos2(rect.right() - 8.0 * s, cy);
        p.text(icon_pos, Align2::RIGHT_CENTER, icons::SEARCH, icon_font, SpPalette::HIGH_EMPHASIS);
    }
}

fn paint_complete_header_text(
    p: &Painter,
    cell: Rect,
    text: &str,
    font: FontId,
    ink: Color32,
    leading: bool,
) -> bool {
    paint_complete_header_text_ink(p, cell, text, font, ink, leading).is_some()
}

/// Fit one complete reading or glyph in its owned slot and return its ink.
/// Actual ink can exceed logical advance due to glyph overhang. Remeasure
/// after adjusting the font because fractional DPI snapping need not be linear.
fn paint_complete_header_text_ink(
    p: &Painter,
    cell: Rect,
    text: &str,
    mut font: FontId,
    ink: Color32,
    leading: bool,
) -> Option<Rect> {
    let cell = header_clipped_cell(cell, p.clip_rect())?;
    if text.is_empty() { return None; }
    // Fit into the visible ownership, not an unclipped slot whose crop could
    // turn a true reading such as 100% into a different apparent value.
    for _ in 0..4 {
        if font.size < 1.0 || !font.size.is_finite() { return None; }
        let galley = p.layout_no_wrap(text.to_owned(), font.clone(), ink);
        let bounds = primitives::chrome_galley_bounds(&galley);
        if bounds.width() <= cell.width() && bounds.height() <= cell.height() {
            let origin = if leading {
                cell.left_center() - bounds.left_center().to_vec2()
            } else {
                cell.center() - bounds.center().to_vec2()
            };
            p.with_clip_rect(cell).galley(origin, galley, ink);
            return Some(bounds.translate(origin.to_vec2()).intersect(cell));
        }
        let fit = (cell.width() / bounds.width().max(1.0))
            .min(cell.height() / bounds.height().max(1.0));
        font.size *= fit * 0.97;
    }
    // An unfit numeric run is not a partial or ellipsized reading.
    None
}

fn paint_cloud_warning(p:&Painter, rect:Rect, s:f32, cloud:HeaderCloud, high_contrast:bool) -> bool {
    let r=(8.0*s).min(rect.width().min(rect.height())*0.38);
    if !r.is_finite() || r < 1.0 { return false; }
    let c=rect.center();
    let pt=|x:f32,y:f32|c+vec2(x*r,y*r);
    let ink=if high_contrast {SpPalette::HIGH_EMPHASIS} else {
        match cloud {HeaderCloud::Conflict=>SpPalette::AMBER,HeaderCloud::Failed=>SpPalette::DANGER,
            _=>return false}
    };
    let width=(1.5*s).min(r*0.25);
    if !width.is_finite() || width <= 0.0 { return false; }
    let stroke=Stroke::new(width,ink);
    let p=p.with_clip_rect(rect);
    match cloud {
        HeaderCloud::Conflict => {
            // Diamond with opposing arrows: two incompatible copies.
            for (a,b) in [(pt(0.,-1.),pt(1.,0.)),(pt(1.,0.),pt(0.,1.)),
                (pt(0.,1.),pt(-1.,0.)),(pt(-1.,0.),pt(0.,-1.)),
                (pt(-0.53,-0.19),pt(0.46,-0.19)),(pt(0.17,-0.43),pt(0.46,-0.19)),
                (pt(0.46,-0.19),pt(0.17,0.04)),(pt(0.53,0.22),pt(-0.46,0.22)),
                (pt(-0.17,-0.01),pt(-0.46,0.22)),(pt(-0.46,0.22),pt(-0.17,0.46))]
            { p.line_segment([a,b],stroke); }
        }
        HeaderCloud::Failed => {
            // Triangle and exclamation, distinct even in monochrome.
            for (a,b) in [(pt(0.,-0.98),pt(0.95,0.75)),(pt(0.95,0.75),pt(-0.95,0.75)),
                (pt(-0.95,0.75),pt(0.,-0.98)),(pt(0.,-0.38),pt(0.,0.16))]
            { p.line_segment([a,b],stroke); }
            p.circle_filled(pt(0.,0.46), (0.12*r).max(stroke.width*0.45), ink);
        }
        _=>return false,
    }
    true
}

/// Frame-local clipped ownership of badges whose ink was actually submitted.
/// This is not state/readback or an actionable header target.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct HeaderActivityInk {
    cloud: Option<Rect>,
    recording_save: Option<Rect>,
    pending_visible: bool,
}

/// Only genuinely pending sync/save cells pulse; persistent cloud warnings
/// never enqueue animation or claim success.
fn paint_header_activity_badges(p: &Painter, layout: &TopBarLayout, cloud:HeaderCloud,
    recording_save:bool, now: f64, animate: bool, high_contrast:bool) -> HeaderActivityInk {
    let Some(cells) = layout.live else { return HeaderActivityInk::default(); };
    if !p.is_visible() || p.opacity() <= 0.0 {
        return HeaderActivityInk::default();
    }
    let factor = if animate && now.is_finite() {
        (0.82 + 0.18 * (now.rem_euclid(1.5) * std::f64::consts::TAU / 1.5).cos()) as f32
    } else { 1.0 };
    let clip = p.clip_rect().intersect(layout.bar_rect);
    let pixel = p.ctx().pixels_per_point().recip();
    let cell = |r: Option<Rect>| {
        r.and_then(|rect| header_clipped_cell(rect, clip))
            .filter(|rect| rect.width() >= pixel && rect.height() >= pixel)
    };
    let ink = SpPalette::HIGH_EMPHASIS.gamma_multiply(factor);
    let cloud_rect = cell(cells.cloud_sync).filter(|&rect| match cloud {
        HeaderCloud::Syncing => paint_complete_header_text(
            p, rect, icons::REFRESH, w::font(16.0 * cells.nominal_unit), ink, false,
        ),
        HeaderCloud::Conflict | HeaderCloud::Failed =>
            paint_cloud_warning(p, rect, cells.nominal_unit, cloud, high_contrast),
        HeaderCloud::Hidden => false,
    });
    let save_rect = cell(cells.recording_save).filter(|&rect| recording_save &&
        paint_complete_header_text(
            p, rect, icons::CLOCK, w::font(16.0 * cells.nominal_unit), ink, false,
        )
    );
    HeaderActivityInk {
        cloud: cloud_rect,
        recording_save: save_rect,
        pending_visible: save_rect.is_some()
            || (cloud == HeaderCloud::Syncing && cloud_rect.is_some()),
    }
}

#[cfg(test)]
fn paint_download_capsule(
    p: &Painter,
    rect: Rect,
    progress: HeaderDownload<'_>,
    focused: bool,
    s: f32,
) {
    paint_download_capsule_with_text(p, rect, progress, focused, s, s);
}

fn paint_download_capsule_with_text(
    p: &Painter, rect: Rect, progress: HeaderDownload<'_>, focused: bool, s: f32, text: f32,
) {
    if !primitives::rect_is_finite(rect) { return; }
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let (bg, fg) = if focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else {
        (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::HIGH_EMPHASIS)
    };
    p.rect_filled(rect, r_sm, bg);

    // The capsule has genuine phase/byte totals but no live rate field.
    // A tiny steady task marker is not an invented speed or throughput sample.
    let network_mark = matches!(progress, HeaderDownload::Task {
        phase:CapsulePhase::Network, progress:Some((fraction,_))
    } if fraction.is_finite() && (0.0..=1.0).contains(&fraction));
    let (icon, ink, progress) = match progress {
        #[cfg(test)]
        HeaderDownload::Measured { fraction, label } => (icons::DOWNLOAD, SpPalette::BLUE_8, Some((fraction, label))),
        #[cfg(test)]
        HeaderDownload::Indeterminate => (icons::DOWNLOAD, SpPalette::BLUE_8, None),
        HeaderDownload::Task { phase, progress } => match phase {
            CapsulePhase::Network => (icons::DOWNLOAD, SpPalette::BLUE_8, progress),
            CapsulePhase::Disk => (icons::DRIVES, SpPalette::PLAY_GREEN, progress),
            CapsulePhase::Checking => (icons::SEARCH, fg, None),
            CapsulePhase::Preparing => (icons::CLOCK, fg, None),
            CapsulePhase::Finishing => (icons::REFRESH, fg, None),
            CapsulePhase::Unknown => (icons::DOWNLOAD, SpPalette::BLUE_8, None),
            CapsulePhase::Failed => (icons::WARNING, SpPalette::DANGER, None),
            CapsulePhase::Offline => (icons::PLUGS, fg, None),
            CapsulePhase::Paused => {
                let block = (2.0 * s).min(rect.width() * 0.12);
                let height = (10.0 * s).min(rect.height() * 0.6);
                for side in [-1.0, 1.0] {
                    let center = rect.center() + vec2(side * block, 0.0);
                    p.rect_filled(Rect::from_center_size(center, vec2(block, height)), 0, fg);
                }
                return;
            }
        }
    };
    // A phase can be real even when its latest totals are not. Do not
    // clamp a malformed value into a convincing 0/100% or show its label.
    let Some((fraction, label)) = progress.filter(|(fraction,label)|
        fraction.is_finite() && (0.0..=1.0).contains(fraction) && !label.is_empty()) else {
        paint_complete_header_text(p, rect, icon, w::font(13.0 * s),
            if focused { fg } else { ink }, false);
        return;
    };
    let frac = fraction;
    if !focused && frac > 0.005 {
        let fill_rect = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
        p.with_clip_rect(fill_rect)
            .rect_filled(rect, r_sm, ink.gamma_multiply(0.55));
    }
    if !focused {
        p.rect_stroke(
            rect,
            r_sm,
            Stroke::new(1.0, ink.gamma_multiply(0.75)),
            StrokeKind::Inside,
        );
    }

    // The icon and whole percentage have separate measured ink bounds, so
    // a compressed icon can neither overlap nor truncate the real reading.
    let divider = rect.left() + (24.0 * s).min(rect.width() * 0.46);
    let left = rect.left() + (8.0 * s).min(rect.width() * 0.12);
    let right = rect.right() - (6.0 * s).min(rect.width() * 0.12);
    let icon_rect = Rect::from_min_max(pos2(left, rect.top()), pos2(divider, rect.bottom()));
    let number_rect = Rect::from_min_max(pos2(divider, rect.top()), pos2(right, rect.bottom()));
    let dot = network_mark.then(|| {
        let radius = (1.65 * s).min(rect.height() * 0.085);
        let center = rect.min + vec2(4.0 * s, 4.0 * s);
        // The dot owns only its actual circle, not the full design width.
        let bounds = Rect::from_center_size(center, egui::Vec2::splat(2.0 * radius));
        (center, radius, bounds)
    }).filter(|(_, radius, bounds)| *radius > 0.0 && rect.contains_rect(*bounds));
    let number_font = w::font_bold((SpTypography::BADGE_TINY + 1.5) * text);
    // If the measured reading cannot fit in the split cell, let it use the
    // phase icon's width. Keep the real network dot in its own vertical band.
    // Truly unfit readings still yield to the phase icon, never partial text.
    let split_fits = paint_complete_header_text(p, number_rect, label,
        number_font.clone(), fg, true);
    let compact_fits = !split_fits && paint_complete_header_text(p,
        Rect::from_min_max(pos2(left, dot.map_or(rect.top(), |(_, _, ink)| ink.bottom())),
            pos2(right, rect.bottom())), label, number_font, fg, false);
    if split_fits || !compact_fits {
        paint_complete_header_text(p, icon_rect, icon, w::font(13.0 * s),
            if focused { fg } else { ink }, true);
    }
    if let Some((center, radius, _)) = dot {
        p.with_clip_rect(rect).circle_filled(center, radius,
            if focused { fg } else { SpPalette::BLUE_10 });
    }
}

fn paint_bell_cell(p: &Painter, rect: Rect, unread: usize, focused: bool, s: f32) {
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let fg = if focused {
        p.rect_filled(rect, r_sm, SpPalette::FOCUS_BG);
        SpPalette::FOCUS_INK
    } else {
        SpPalette::HIGH_EMPHASIS
    };

    // Measured SteamOS 18×18 CSS solid bell (20×22px @ 1.42x): subtle crown,
    // rounded dome, vertical barrel, gently flared brim, and flat-topped
    // semicircular clapper centered vertically on the status bar baseline.
    let c = rect.center();
    let u = (7.0 * s).min(rect.height() * 0.26).min(rect.width() * 0.26);
    let pt = |x, y| c + vec2(u * x, u * y);
    p.circle_filled(pt(0.0, -0.88), u * 0.14, fg);
    p.circle_filled(pt(0.0, -0.32), u * 0.66, fg);
    p.rect_filled(
        Rect::from_min_max(pt(-0.66, -0.32), pt(0.66, 0.18)),
        CornerRadius::ZERO,
        fg,
    );
    p.add(egui::Shape::convex_polygon(
        vec![
            pt(-0.66, 0.12),
            pt(0.66, 0.12),
            pt(0.82, 0.36),
            pt(0.95, 0.56),
            pt(-0.95, 0.56),
            pt(-0.82, 0.36),
        ],
        fg,
        Stroke::NONE,
    ));
    p.add(egui::Shape::convex_polygon(
        vec![
            pt(-0.35, 0.84),
            pt(0.35, 0.84),
            pt(0.24, 1.02),
            pt(0.0, 1.11),
            pt(-0.24, 1.02),
        ],
        fg,
        Stroke::NONE,
    ));

    if unread > 0 {
        let u = s.min(rect.width().min(rect.height()) / 18.0);
        let dot_pos = pos2(rect.center().x + 5.8 * u, rect.center().y - 5.8 * u);
        let dot_r = (3.2 * u).clamp(2.2, 5.5).min(3.2 * rect.width().min(rect.height()) / 18.0);
        p.circle_filled(dot_pos, dot_r, SpPalette::BLUE_8);
    }
}

fn paint_recording_indicator(p: &Painter, rect: Rect, s: f32, state: HeaderRecording) {
    // Fit the stroke as well as the nominal radius: a 45% centerline
    // already uses most of a narrow cell, before the stroke is considered.
    let Some(s) = primitives::fit_chrome_unit(rect, s, vec2(15.0, 15.0)) else {
        return;
    };
    let c = rect.center();
    let outer_r = (6.5 * s).min(rect.width().min(rect.height()) * 0.45);
    let inner_r = (4.0 * s).min(outer_r * 0.7);
    match state {
        HeaderRecording::Recording => {
            p.circle_filled(c, outer_r, SpPalette::DESTRUCTIVE_RED.gamma_multiply(0.35));
            p.circle_filled(c, inner_r, SpPalette::DESTRUCTIVE_RED);
        }
        HeaderRecording::BackgroundReplay => {
            // Closed replay is independently witnessed. A circular arrow is
            // visibly different from the solid manual red recording dot.
            let ink=SpPalette::BLUE_10;
            let r=outer_r*0.8;
            let sw=Stroke::new((1.45*s).min(r*0.35),ink);
            let pt=|a:f32|c+vec2(a.cos(),a.sin())*r;
            for step in 0..9 {
                let a=-0.65+step as f32*0.58;
                p.line_segment([pt(a),pt(a+0.58)],sw);
            }
            let tip=pt(-0.65);
            p.line_segment([tip,tip+vec2(-r*0.6,-r*0.06)],sw);
            p.line_segment([tip,tip+vec2(-r*0.1,r*0.56)],sw);
        }
        HeaderRecording::Checking => {
            // Neutral, steady hollow indicator; never reuse the real capture's
            // red mark, elapsed state or active claim without a fresh receipt.
            let ink = SpPalette::FIELD_LABEL;
            p.circle_stroke(c, outer_r, Stroke::new((1.25 * s).min(outer_r), ink));
            p.line_segment([pos2(c.x-inner_r*0.5,c.y), pos2(c.x+inner_r*0.5,c.y)],
                Stroke::new((1.0*s).min(inner_r), ink));
        }
        HeaderRecording::Stopped => {}
    }
}

fn paint_bluetooth_icon(p: &Painter, rect: Rect, s: f32, ink: Color32) {
    let Some(s) = primitives::fit_chrome_unit(rect,s,vec2(16.0,20.0)) else {return;};
    let stroke = Stroke::new((1.5*s).clamp(1.0,2.5).min(rect.width().min(rect.height())/8.0),ink);
    let cx = rect.center().x;
    let cy = rect.center().y;
    let top = rect.top() + 2.5 * s;
    let bot = rect.bottom() - 2.5 * s;
    let dx = (rect.width() * 0.30).max(2.5 * s);
    let dy = ((bot - top) * 0.25).max(2.5 * s);
    let pts = [
        pos2(cx - dx * 0.85, cy - dy),
        pos2(cx + dx, cy + dy),
        pos2(cx, bot),
        pos2(cx, top),
        pos2(cx + dx, cy - dy),
        pos2(cx - dx * 0.85, cy + dy),
    ];
    for pair in pts.windows(2) {
        p.line_segment([pair[0], pair[1]], stroke);
    }
}

fn paint_status_wifi(p: &Painter, rect: Rect, signal: Option<u8>, s: f32) {
    paint_odin_wifi_icon(p, rect, signal, s);
}

// Keep unmeasured levels visible without lighting them as measured signal.
// The dark edge remains visible against a light Hero, while the opaque grey
// interior remains legible on dark backgrounds (and on the edge itself).
const WIFI_UNLIT_INK: Color32 = Color32::from_gray(114);
const WIFI_EDGE_INK: Color32 = Color32::from_black_alpha(235);

fn wifi_edge(stroke: Stroke, unit: f32) -> Stroke {
    Stroke::new(stroke.width + 1.4 * unit, WIFI_EDGE_INK)
}

fn paint_header_wifi(p: &Painter, rect: Rect, wifi: HeaderWifi, s: f32) {
    if !primitives::rect_is_finite(rect) { return; }
    if !matches!(wifi, HeaderWifi::Connected(None) | HeaderWifi::Connecting) {
        paint_status_wifi(p, rect, wifi.strength(), s);
        return;
    }
    // The dim fan and distinct association/connecting mark own separate
    // portions of the actual cell, even when the live status cluster shrinks.
    let split = rect.left() + rect.width() * 0.69;
    let fan = Rect::from_min_max(rect.min, pos2(split, rect.bottom()));
    let marker = Rect::from_min_max(pos2(split, rect.top()), rect.max);
    paint_status_wifi(&p.with_clip_rect(fan), fan, None, s);
    let Some(unit) = primitives::fit_chrome_unit(marker, s, vec2(9.0, 9.0)) else { return; };
    let center = marker.center();
    let p = p.with_clip_rect(marker);
    let width = (1.25 * unit).min(marker.width().min(marker.height()) / 6.0);
    if wifi == HeaderWifi::Connecting {
        let stroke = Stroke::new(width, WIFI_UNLIT_INK);
        p.circle_stroke(center, 2.8 * unit, wifi_edge(stroke, unit));
        p.circle_stroke(center, 2.8 * unit, stroke);
    } else {
        let start = center + vec2(-2.5, 0.0) * unit;
        let turn = center + vec2(-0.7, 1.8) * unit;
        let end = center + vec2(2.8, -2.1) * unit;
        let stroke = Stroke::new(width, SpPalette::HIGH_EMPHASIS);
        for pen in [wifi_edge(stroke, unit), stroke] {
            p.line_segment([start, turn], pen);
            p.line_segment([turn, end], pen);
        }
    }
}

fn paint_odin_wifi_icon(p: &Painter, rect: Rect, strength: Option<u8>, s: f32) {
    // Measured SteamOS 18×18 CSS Wi-Fi quarter-circle fan: one wedge plus
    // three arcs. Fit the dark edge inside the signal cell, including at
    // the minimum cluster width; keep the incoming clip for partial cells.
    let Some(s) = primitives::fit_chrome_unit(rect, s, vec2(18.0, 18.0)) else { return; };
    let span = (14.4 * s).min(rect.width().min(rect.height()) * 0.80);
    let corner = rect.center() + vec2(-span * 0.465, span * 0.465);
    let known_strength = strength.filter(|n| (1..=4).contains(n)).unwrap_or(0);
    let ink = |level| if level <= known_strength {
        SpPalette::HIGH_EMPHASIS
    } else {
        WIFI_UNLIT_INK
    };
    let sw = (2.10 * s).min(3.3);
    let arc = |radius| -> Vec<Pos2> {
        (0..=8).map(|i| {
            let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_2 * (i as f32 / 8.0);
            corner + vec2(angle.cos() * radius, angle.sin() * radius)
        }).collect()
    };

    let wedge_points: Vec<_> = std::iter::once(corner).chain(arc(span * 0.255)).collect();
    let mut wedge = egui::Mesh::default();
    for &point in &wedge_points {
        wedge.colored_vertex(point, ink(1));
    }
    for i in 1..wedge_points.len() as u32 - 1 {
        wedge.add_triangle(0, i, i + 1);
    }
    let mut edges = vec![egui::Shape::closed_line(wedge_points, Stroke::new(1.4 * s, WIFI_EDGE_INK))];
    let mut arcs = Vec::with_capacity(3);
    for (level, frac) in [(2_u8, 0.435_f32), (3_u8, 0.695_f32), (4_u8, 0.955_f32)] {
        let points = arc(span * frac);
        let stroke = Stroke::new(sw, ink(level));
        edges.push(egui::Shape::line(points.clone(), wifi_edge(stroke, s)));
        arcs.push(egui::Shape::line(points, stroke));
    }
    // Draw all edges first, so they never cover an adjacent active level.
    p.add(egui::Shape::Vec(edges));
    p.add(egui::Shape::mesh(wedge));
    p.extend(arcs);
    if strength == Some(0) {
        let box_r = Rect::from_center_size(rect.center(), vec2(span, span)).intersect(rect);
        let stroke = Stroke::new(sw, SpPalette::DESTRUCTIVE_RED);
        let segment = [box_r.left_bottom(), box_r.right_top()];
        p.line_segment(segment, wifi_edge(stroke, s));
        p.line_segment(segment, stroke);
    }
}

#[cfg(test)]
#[test]
fn m42i_wifi_paint_distinguishes_signal_and_keeps_contrast_under_clip() {
    let rect_at = |size: egui::Vec2| Rect::from_min_size(pos2(20.0, 20.0), size);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0));
    let dark = Color32::from_gray(30);
    let light = Color32::from_gray(225);
    let dim = Color32::from_gray(114);
    let bright = SpPalette::HIGH_EMPHASIS;
    let edge = Color32::from_black_alpha(235);
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    for dpr in [1.0, 1.42, 1.5] {
        for (cell, trim) in [(rect_at(vec2(38.0, 26.0)), 0.0), (rect_at(vec2(14.0, 12.0)), 0.75)] {
            let clip = Rect::from_min_max(cell.min, cell.max - vec2(trim, trim));
            for background in [dark, light] {
                for (wifi, count, slash, ring, check) in [
                    (HeaderWifi::Unknown, 0, false, false, false),
                    (HeaderWifi::Connected(None), 0, false, false, true),
                    (HeaderWifi::Connecting, 0, false, true, false),
                    (HeaderWifi::Disconnected, 0, true, false, false),
                    (HeaderWifi::Connected(Some(1)), 1, false, false, false),
                    (HeaderWifi::Connected(Some(2)), 2, false, false, false),
                    (HeaderWifi::Connected(Some(3)), 3, false, false, false),
                    (HeaderWifi::Connected(Some(4)), 4, false, false, false),
                ] {
                    let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                    let mut out = ctx.run_ui(input, |ui| {
                        ui.painter().rect_filled(screen, CornerRadius::ZERO, background);
                        paint_header_wifi(&ui.painter().with_clip_rect(clip), cell, wifi, 1.0);
                    });
                    textures.finish(&mut out);
                    assert!((out.pixels_per_point - dpr).abs() < 1e-4);
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
                        egui::Shape::Rect(r) if r.fill == background && r.rect == screen)));
                    let fan_clip = if ring || check {
                        Rect::from_min_max(clip.min, pos2(cell.left() + cell.width() * 0.69, clip.bottom()))
                    } else { clip };
                    let fan = out.shapes.iter().filter(|s| s.clip_rect == fan_clip).collect::<Vec<_>>();
                    let wedge = fan.iter().find_map(|s| match &s.shape {
                        egui::Shape::Mesh(m) if m.vertices.len() == 10 => Some(m),
                        _ => None,
                    }).expect("fan wedge must be painted inside its live clip");
                    assert!(wedge.vertices.iter().all(|v| v.color == if count > 0 { bright } else { dim }));
                    let arcs: Vec<_> = fan.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Path(path) if path.points.len() == 9 => Some(&path.stroke.color),
                        _ => None,
                    }).collect();
                    assert_eq!(arcs.len(), 3);
                    for (i, color) in arcs.into_iter().enumerate() {
                        let expected = if i + 2 <= count { bright } else { dim };
                        assert!(matches!(color, egui::epaint::ColorMode::Solid(actual) if *actual == expected));
                    }
                    assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape,
                        egui::Shape::LineSegment { stroke, .. } if stroke.color == SpPalette::DESTRUCTIVE_RED)), slash);
                    assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape,
                        egui::Shape::Circle(c) if c.stroke.color == dim && c.fill == Color32::TRANSPARENT)), ring);
                    assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                        egui::Shape::LineSegment { stroke, .. } if stroke.color == bright)).count(), if check { 2 } else { 0 });
                    // Inspect actual tessellated ink, not just nominal shape bounds.
                    let meshes = ctx.tessellate(out.shapes, out.pixels_per_point);
                    let fan_meshes: Vec<_> = meshes.iter().filter_map(|m| match &m.primitive {
                        egui::epaint::Primitive::Mesh(mesh) if m.clip_rect == fan_clip => Some(mesh),
                        _ => None,
                    }).collect();
                    assert!(!fan_meshes.is_empty());
                    assert!(fan_meshes.iter().flat_map(|m| &m.vertices).any(|v|
                        v.color == edge && fan_clip.contains(v.pos)), "{wifi:?} {cell:?} @ {dpr}");
                    if count < 4 {
                        assert!(fan_meshes.iter().flat_map(|m| &m.vertices).any(|v|
                            v.color == dim && fan_clip.contains(v.pos)));
                    }
                    assert!(meshes.iter().filter(|m| m.clip_rect != screen).all(|m|
                        clip.contains_rect(m.clip_rect)));
                }
            }
        }
    }
}

fn paint_battery_indicator(p: &Painter, rect: Rect, percent: u8, charging: bool, s: f32) {
    paint_battery_indicator_observed(p, rect, percent, charging, false, s);
}

fn paint_battery_indicator_observed(
    p: &Painter, rect: Rect, percent: u8, charging: bool, full: bool, s: f32,
) {
    if percent > 100 { return; } // a missing/inconsistent measurement is not full
    let pct = percent;
    let fill_color = if charging {
        SpPalette::PLAY_GREEN
    } else if pct <= 10 {
        SpPalette::DESTRUCTIVE_RED
    } else if pct <= 20 {
        SpPalette::BATTERY_LOW_YELLOW
    } else {
        SpPalette::HIGH_EMPHASIS
    };
    // Measured SteamOS SVG: 25.5×22 CSS px (34×21px crisp sharp-corner white shell
    // + 3.5×7px right cap + 2px dark inner air gap at 1.42x). Solid `#59BF40` green
    // inner fill + crisp white charging lightning bolt; ZERO % or wattage text.
    let Some(u)=primitives::fit_chrome_unit(rect,s,vec2(28.0,16.5)) else {return;};
    let center = rect.center();
    let body = Rect::from_center_size(center - vec2(1.40 * u, 0.0), vec2(23.7, 14.8) * u);
    let outline = if charging || pct > 20 {
        SpPalette::HIGH_EMPHASIS
    } else {
        fill_color
    };
    p.rect_stroke(
        body,
        CornerRadius::ZERO,
        Stroke::new((1.85*u).max(1.0).min(body.height()*0.20),outline),
        StrokeKind::Inside,
    );
    let cap = Rect::from_center_size(pos2(body.right() + 1.25 * u, center.y), vec2(2.5, 5.0) * u);
    p.rect_filled(cap, CornerRadius::ZERO, outline);
    let inner = body.shrink(3.3 * u);
    if pct > 0 && inner.is_positive() {
        p.rect_filled(inner.with_max_x(inner.left() + inner.width() * f32::from(pct) / 100.0),
            CornerRadius::ZERO, fill_color);
    }
    if charging {
        let q = |x, y| body.center() + vec2(x, y) * u;
        let ink = SpPalette::HIGH_EMPHASIS;
        if full {
            let pen = Stroke::new(1.8 * u, ink);
            p.line_segment([q(-3.6, 0.0), q(-1.0, 2.6)], pen);
            p.line_segment([q(-1.0, 2.6), q(3.8, -3.0)], pen);
            return;
        }
        let mut bolt = egui::Mesh::default();
        for xy in [(1.4, -4.2), (-2.9, 0.6), (-0.4, 0.6), (-1.4, 4.2), (2.9, -0.6), (0.4, -0.6)] {
            bolt.colored_vertex(q(xy.0, xy.1), ink);
        }
        for (a, b, c) in [(0, 1, 2), (0, 2, 5), (2, 3, 4), (2, 4, 5)] {
            bolt.add_triangle(a, b, c);
        }
        p.add(bolt);
    }
}

fn paint_avatar_fallback(p: &Painter, rect: Rect, initials: &str, s: f32) {
    if !rect.is_positive() || !primitives::rect_is_finite(rect) { return; }
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let p = p.with_clip_rect(rect);
    p.rect_filled(rect, r_sm, SpPalette::GREYNEUTRAL_7);
    let (label, font) = if initials.is_empty() {
        (icons::USER, w::font(15.0 * s))
    } else {
        (initials, w::font_bold(13.0 * s))
    };
    let pad = s.min(rect.width().min(rect.height()) * 0.1);
    paint_complete_header_text(&p, rect.shrink(pad), label, font, SpPalette::HIGH_EMPHASIS, false);
}

fn paint_avatar_presence_border(
    p: &Painter, rect: Rect, presence: UserPresence, s: f32, odin: bool,
) {
    if odin {
        paint_top_avatar_presence(p, rect, p.clip_rect(), presence);
        return;
    }
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let border_w = (2.0 * s).clamp(1.0, 3.0);
    p.rect_stroke(
        rect,
        r_sm,
        Stroke::new(border_w, presence.accent_color()),
        StrokeKind::Inside,
    );
}


#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FooterPrompt<'a> {
    pub glyph: SteamGlyph,
    pub label: &'a str,
    pub align_left: bool,
    pub flashed: bool,
    pub hint_index: usize,
}

fn footer_glyph(glyph: SteamGlyph, family: GlyphFamily, appearance: impl Into<ChromeAppearance>, home: bool) -> SteamGlyph {
    let appearance = appearance.into();
    match (family, glyph) {
        (GlyphFamily::Xbox, SteamGlyph::Steam) if appearance.unified_footer() => SteamGlyph::XboxGuide,
        (GlyphFamily::Xbox, SteamGlyph::Menu) if home && appearance.page == Some(PageChrome::Home) => SteamGlyph::XboxStart,
        _ => glyph,
    }
}

#[cfg(test)]
#[test]
fn native_menu_glyph_uses_actual_family_on_each_route() {
    for page in [PageChrome::Home, PageChrome::Library, PageChrome::Detail, PageChrome::Settings, PageChrome::Community] {
        let route = Some(page);
        let home = page == PageChrome::Home;
        assert_eq!(footer_glyph(SteamGlyph::Steam, GlyphFamily::SteamDeck, route, home), SteamGlyph::Steam);
        assert_eq!(footer_glyph(SteamGlyph::Steam, GlyphFamily::Xbox, route, home), SteamGlyph::XboxGuide);
        assert_eq!(footer_glyph(SteamGlyph::Steam, GlyphFamily::PlayStation, route, home), SteamGlyph::Steam);
        assert_eq!(footer_glyph(SteamGlyph::KeyCap("Home"), GlyphFamily::Keyboard, route, home), SteamGlyph::KeyCap("Home"));
    }
}

#[cfg(test)]
#[test]
fn launcher_qam_uses_native_status_but_preserves_opaque_backdrop_and_input_family() {
    let mode = ChromeAppearance::ordinary_launcher_qam();
    assert_eq!(mode.page, None);
    assert!(mode.unified_footer());
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.0));
    let qam = compute_top_bar_layout(screen, 1.0, false, false, false, true, mode);
    let native = compute_top_bar_layout(screen, 1.0, false, false, false, true, Some(PageChrome::Home));
    assert_eq!(qam, native);
    for (family, expected) in [
        (GlyphFamily::SteamDeck, SteamGlyph::Steam),
        (GlyphFamily::Xbox, SteamGlyph::XboxGuide),
        (GlyphFamily::PlayStation, SteamGlyph::Steam),
        (GlyphFamily::Keyboard, SteamGlyph::KeyCap("Home")),
    ] {
        let menu = if family == GlyphFamily::Keyboard { SteamGlyph::KeyCap("Home") } else { SteamGlyph::Steam };
        assert_eq!(footer_glyph(menu, family, mode, false), expected);
    }
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    for (level, slash) in [(Some(4), false), (None, false), (Some(0), true)] {
        let mut f = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let state = TopBarState {
                bg_opacity: 0.0, opaque: true, page_title: None,
                search_focused: false, home_edge_search: false, search_placeholder: "",
                download_summary: None, download_focused: false, unread_notifications: 0,
                bell_focused: false, recording: HeaderRecording::Stopped, bluetooth: HeaderBluetooth::Hidden,
                wifi_strength: level, battery_percent: Some(100), battery_charging: true,
                clock_text: "", avatar_initials: "", presence: UserPresence::Offline,
                avatar_focused: false, skip_avatar_fill: true,
            };
            paint_top_bar_with_home_marks(ui.painter(), &qam, &state, mode, None);
        });
        textures.finish(&mut f);
        assert!(f.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == qam.bar_rect && r.fill == SpPalette::FOOTER_QAM_BG)));
        assert_eq!(f.shapes.iter().filter(|s| matches!(&s.shape,
            egui::Shape::Path(path) if path.points.len() == 9
                && path.points.iter().all(|pt| qam.wifi_rect.contains(*pt)))).count(), 3);
        assert_eq!(f.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::LineSegment { points, stroke }
                if qam.wifi_rect.contains(points[0]) && qam.wifi_rect.contains(points[1])
                    && stroke.color == SpPalette::DESTRUCTIVE_RED)), slash);
    }
}

#[cfg(test)]
#[test]
fn launcher_main_menu_uses_modern_status_cluster_zero_wattage_and_dynamic_glyphs() {
    let mode = ChromeAppearance::ordinary_launcher_main_menu();
    assert_eq!(mode.page, None);
    assert!(mode.unified_footer());
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let scale = steam_launcher_css_scale(screen, 1.7665, 1.0);
    assert!((scale - screen.width() / 1353.5).abs() < 1e-4);
    let layout = compute_top_bar_layout(screen, scale, false, false, false, true, mode);
    let home = compute_top_bar_layout(screen, scale, false, false, false, true, Some(PageChrome::Home));
    assert_eq!(layout, home);
    for (family, expected) in [
        (GlyphFamily::SteamDeck, SteamGlyph::Steam),
        (GlyphFamily::Xbox, SteamGlyph::XboxGuide),
        (GlyphFamily::PlayStation, SteamGlyph::Steam),
        (GlyphFamily::Nintendo, SteamGlyph::Steam),
        (GlyphFamily::Keyboard, SteamGlyph::KeyCap("Home")),
    ] {
        let menu = if family == GlyphFamily::Keyboard { SteamGlyph::KeyCap("Home") } else { SteamGlyph::Steam };
        assert_eq!(footer_glyph(menu, family, mode, false), expected);
    }
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        let state = TopBarState {
            bg_opacity: 0.0, opaque: true, page_title: None,
            search_focused: false, home_edge_search: false, search_placeholder: "",
            download_summary: None, download_focused: false, unread_notifications: 2,
            bell_focused: false, recording: HeaderRecording::Stopped, bluetooth: HeaderBluetooth::Hidden,
            wifi_strength: Some(4), battery_percent: Some(100), battery_charging: true,
            clock_text: "2:35 AM", avatar_initials: "A", presence: UserPresence::Online,
            avatar_focused: false, skip_avatar_fill: false,
        };
        paint_top_bar_with_home_marks(ui.painter(), &layout, &state, mode, None);
    });
    textures.finish(&mut out);
    // SteamOS Left Menu dark translucent top scrim (rgba(0,0,0,0.886), matching golden)
    // and unified ~59px launcher footer height.
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.rect == layout.bar_rect && r.fill == Color32::from_black_alpha(226))));
    assert!((standard_launcher_footer_height(screen, scale) - 58.87).abs() < 0.05);
    // Fan Wi-Fi (3 nested 9-point sector arcs), NOT legacy 4 vertical bars.
    assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
        egui::Shape::Path(path) if path.points.len() == 9
            && path.points.iter().all(|pt| layout.wifi_rect.contains(*pt)))).count(), 3);
    // Solid bell silhouette + #1a9fff blue unread dot.
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Path(path)
        if path.closed && path.fill == SpPalette::HIGH_EMPHASIS
            && path.points.iter().all(|pt| layout.bell_rect.contains(*pt)))));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
        if c.fill == SpPalette::BLUE_8 && layout.bell_rect.contains(c.center))));
    // Green charging battery + lightning bolt mesh, ZERO wattage or % text.
    let bat = layout.battery_rect.unwrap();
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
        if r.fill == SpPalette::PLAY_GREEN && bat.contains_rect(r.rect))));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(m)
        if m.vertices.len() == 6 && m.vertices.iter().all(|v| bat.contains(v.pos)))));
    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
        if t.galley.job.text.contains('W') || t.galley.job.text.contains('%'))));
}

#[cfg(test)]
#[test]
fn native_chrome_shares_status_geometry_and_paints_no_battery_text() {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let routed = [PageChrome::Home, PageChrome::Library, PageChrome::Detail, PageChrome::Settings, PageChrome::Community];
    let [home, library, detail, settings, community] = routed.map(|page|
        compute_top_bar_layout(screen, 1.5, false, false, false, true, Some(page)));
    for other in [library, detail, settings, community] {
        assert_eq!(home.wifi_rect, other.wifi_rect);
        assert_eq!(home.battery_rect, other.battery_rect);
        assert_eq!(home.clock_rect, other.clock_rect);
        assert_eq!(home.bell_rect, other.bell_rect);
        assert_eq!(home.avatar_rect, other.avatar_rect);
        assert!(other.bt_rect.is_none());
    }
    assert_eq!(library.search_rect.left_top(), screen.left_top());
    assert!(library.search_rect.right() < library.bell_rect.left());

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let cell = library.battery_rect.unwrap();
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        paint_battery_indicator(ui.painter(), cell, 100, true, 1.5);
    });
    textures.finish(&mut out);
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.fill == SpPalette::PLAY_GREEN && cell.contains_rect(r.rect))));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Mesh(m) if m.vertices.len() == 6 && m.vertices.iter().all(|v| cell.contains(v.pos)))));
    assert!(!out.shapes.iter().any(|s| matches!(s.shape, egui::Shape::Text(_))));
}

fn footer_safe_inset(width: f32, s: f32, home: bool) -> f32 {
    // Use page-relative safe edges, with a minimum measured in logical units.
    let inset = if home {
        width * 0.026
    } else {
        width * (SpMetrics::PAGE_GUTTER_VW * 0.5) + 4.0 * s
    };
    inset.clamp(8.0 * s, (width * 0.08).max(8.0 * s))
}

// Home controller legend: home.topbar.default.layout.json /nodes/75..82.
// First and last ink 31 CSS px from the outer edges, face glyph 25 CSS,
// label gap 8 CSS, and 16 CSS between adjacent prompts' ink. The 1.4vw
// safe edge plus 12 CSS tracks viewport width; remove each slot's own
// inset once so it is not charged twice. No changes to keyboard bindings.
fn home_controller_footer_geometry(width: f32, s: f32, item_inset: f32) -> (f32, f32, f32) {
    let unit = primitives::sanitize_scale(home_css_unit(s));
    let (inset, gap) = footer_legend_spacing(width, unit, item_inset);
    (unit, inset, gap)
}

fn footer_legend_spacing(width: f32, unit: f32, item_inset: f32) -> (f32, f32) {
    let inset = (width * 0.014 + (12.0 - item_inset) * unit)
        .clamp(8.0 * unit, (width * 0.08).max(8.0 * unit));
    (inset, (16.0 - 2.0 * item_inset).max(0.0) * unit)
}

/// Pure painter for the `40px` SteamOS `.BasicFooter` / `.QuickAccessFooter`:
/// translucent `rgba(0,0,0,0.5)` (or `#000000` when `opaque`) + `sp_gradient_divider` top hairline,
/// left prompts (`STEAM Menu`) and right contextual prompts rendered exclusively via
/// `glyphs::paint_prompt_item`. Returns `(hint_index, visual_rect)` pairs for pointer click mapping.
pub(crate) fn paint_footer_chrome(
    p: &Painter,
    bar_rect: Rect,
    prompts: &[FooterPrompt<'_>],
    family: GlyphFamily,
    scale: f32,
    opaque: bool,
) -> Vec<(usize, Rect)> {
    paint_footer_chrome_for_home(p, bar_rect, prompts, family, scale, opaque, false, None)
}

fn eligible_footer_backdrop(odin_home: bool, p: &Painter, bar: Rect) -> bool {
    odin_home && home_scene_paint::footer_underlay_present(p, bar)
}

#[allow(clippy::too_many_arguments)]
fn paint_footer_chrome_for_home(
    p: &Painter,
    bar_rect: Rect,
    prompts: &[FooterPrompt<'_>],
    family: GlyphFamily,
    scale: f32,
    opaque: bool,
    home: bool,
    odin: Option<PageChrome>,
) -> Vec<(usize, Rect)> {
    paint_footer_chrome_with_material(p, bar_rect, prompts, family, scale, opaque, home, odin, None)
}

#[allow(clippy::too_many_arguments)]
fn paint_footer_chrome_with_material(
    p: &Painter,
    bar_rect: Rect,
    prompts: &[FooterPrompt<'_>],
    family: GlyphFamily,
    scale: f32,
    opaque: bool,
    home: bool,
    appearance: impl Into<ChromeAppearance>,
    material: Option<fn(&Painter, Rect)>,
) -> Vec<(usize, Rect)> {
    paint_footer_chrome_with_text(p, bar_rect, prompts, family, scale, opaque, home,
        appearance, material, 1.0)
}

fn footer_label_job(label: &str, s: f32, text_factor: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(&label.to_uppercase(), 0.0, egui::TextFormat {
        font_id: w::font_bold(SpTypography::FOOTER_LABEL * s * text_factor),
        extra_letter_spacing: 0.5 * s * text_factor,
        color: SpPalette::HIGH_EMPHASIS,
        ..Default::default()
    });
    job
}

#[allow(clippy::too_many_arguments)]
fn paint_footer_chrome_with_text(
    p: &Painter,
    bar_rect: Rect,
    prompts: &[FooterPrompt<'_>],
    family: GlyphFamily,
    scale: f32,
    opaque: bool,
    home: bool,
    appearance: impl Into<ChromeAppearance>,
    material: Option<fn(&Painter, Rect)>,
    text_factor: f32,
) -> Vec<(usize, Rect)> {
    let appearance = appearance.into();
    let odin = appearance.page;
    let unified = appearance.unified_footer();
    if !primitives::rect_is_finite(bar_rect) {
        return Vec::new();
    }
    let s = primitives::sanitize_scale(scale);
    let opaque = opaque && odin != Some(PageChrome::Settings);

    // 1. Backdrop (`#000000` when opaque, `rgba(0,0,0,0.5)` translucent otherwise).
    let fill = if opaque {
        SpPalette::FOOTER_QAM_BG
    } else {
        SpPalette::BAR_TRANSLUCENT_BG
    };
    let dpr = p.ctx().pixels_per_point();
    let snapped_bar = if unified && !opaque && dpr.is_finite() && dpr > 1.0 {
        // Align the translucent `.BasicFooter` top seam and 1px hairline to the
        // first complete physical framebuffer row (e.g. y=1022 at 1080p DPR 1.42),
        // matching SteamOS `sp.css` and `library_backplate_paint`.
        let top = (bar_rect.top() * dpr - 1e-4).ceil() / dpr;
        Rect::from_min_max(pos2(bar_rect.left(), top.min(bar_rect.bottom())), bar_rect.max)
    } else {
        bar_rect
    };
    let odin_home = home && !opaque && odin == Some(PageChrome::Home);
    // BasicFooter on Home composites rgba(0,0,0,0.5) over live news art when present,
    // or the SteamOS translucent footer reflection wash when no news art overlaps the footer.
    let has_footer_underlay = eligible_footer_backdrop(odin_home, p, snapped_bar);
    if has_footer_underlay {
        paint_home_footer_backdrop(p, snapped_bar);
    }
    let shared_detail = !opaque && odin == Some(PageChrome::Detail);
    let shared_settings = !opaque && odin == Some(PageChrome::Settings);
    if let Some(paint_material) = material {
        paint_material(p, bar_rect);
    } else if shared_detail {
        detail_body_paint::paint_detail_footer_material(
            p, bar_rect, detail_body_paint::DetailFooterMaterial::Retained,
        );
    } else {
        if shared_settings {
            // Continue PagedSettings' two-column material (#2B2D33 rail | #1A1C21 pane)
            // beneath the translucent rgba(0,0,0,0.5) footer in both desktop and headless
            // so the footer blends cleanly over Settings instead of falling through to #070A0D.
            let (rail, pane) = settings_paint::settings_chrome_columns(
                p.ctx(), bar_rect,
                settings_paint::rail_width(bar_rect.width(), s),
            );
            settings_paint::paint_footer_columns(
                &p.with_clip_rect(p.clip_rect().intersect(bar_rect)), rail, pane,
            );
        }
        p.rect_filled(snapped_bar, CornerRadius::ZERO, fill);
    }
    if material.is_none() && !shared_detail && home && !opaque && !has_footer_underlay {
        paint_home_footer_wash(p, snapped_bar);
    }

    // 2. Top 1px gradient hairline (`rgba(255,255,255,0.05)` peak across 25%..75%
    //    on unified `.BasicFooter`, center-peaked on standalone/protected routes).
    let hairline_h = if unified && dpr.is_finite() && dpr > 0.0 {
        1.0 / dpr
    } else {
        1.0
    };
    let hairline_rect = Rect::from_min_max(
        snapped_bar.min,
        pos2(snapped_bar.right(), (snapped_bar.top() + hairline_h).min(snapped_bar.bottom())),
    );
    if material.is_none() && !shared_detail {
        if unified {
            primitives::sp_footer_hairline(p, hairline_rect, SpPalette::FOOTER_TOP_HAIRLINE);
        } else {
            primitives::sp_gradient_divider(p, hairline_rect, SpPalette::FOOTER_TOP_HAIRLINE);
        }
    }

    // 3. Preserve keyboard and standalone footer geometry; unified SteamOS
    // controller legends share the measured 31 CSS px safe inset & 16 CSS gap.
    // Fit `glyph_scale` to `bar_rect.height()` on both unified and !unified
    // (high-contrast / in-game / standalone) bars so height-capped bars keep
    // complete legible Confirm/Back hit targets instead of dropping all hits.
    let item_inset = if unified { 1.35 } else { 8.0 };
    let tf = header_text_factor(text_factor);
    let min_bar_unit = SpMetrics::FOOTER_GLYPH_HEIGHT
        .max(SpTypography::FOOTER_LABEL * 1.55 * tf)
        + 5.0;
    let glyph_scale = s.min(bar_rect.height() / min_bar_unit);
    let measured_controller = unified
        && (appearance.launcher_drawer() || appearance.overlay_suppressed || !opaque)
        && family != GlyphFamily::Keyboard;
    let measured_settings_keyboard = appearance.two_column_rail && !opaque
        && family == GlyphFamily::Keyboard;
    let (s, pad_x, item_gap) = if measured_controller {
        home_controller_footer_geometry(bar_rect.width(), glyph_scale, item_inset)
    } else if measured_settings_keyboard {
        // Use the same safe-edge rule as the measured keyboard cap leader
        // without shrinking keycap text or changing any actions/hit mapping.
        let (inset, gap) = footer_legend_spacing(bar_rect.width(), glyph_scale, item_inset);
        (glyph_scale, inset, gap)
    } else {
        (glyph_scale, footer_safe_inset(bar_rect.width(), glyph_scale, unified || (home && !opaque)),
            if unified { 16.0 * glyph_scale } else { 12.0 * glyph_scale })
    };
    let inner = Rect::from_min_max(
        pos2(bar_rect.left() + pad_x, bar_rect.top()),
        pos2(bar_rect.right() - pad_x, bar_rect.bottom()),
    );
    if !inner.is_positive() {
        return Vec::new();
    }

    // Home /nodes/74..82: footer center 740.25 CSS, caption/face glyphs
    // center 741 CSS. Preserve the reserved footer and scale the ink offset
    // once with the same unit as the horizontal intervals.
    let cy = bar_rect.center().y
        + if measured_controller || measured_settings_keyboard { 0.75 * s } else { 0.0 };
    let flash_radius = primitives::corner_radius(SpMetrics::RADIUS_MD * s);
    let clipped = p.with_clip_rect(inner);
    let mut hit_rects = Vec::with_capacity(prompts.len());

    // 4. Left-aligned prompts (e.g. `[STEAM] MENU`).
    let style_for = |item: &FooterPrompt<'_>| {
        if item.flashed {
            GlyphStyle::PressedFlash
        } else if unified && family == GlyphFamily::SteamDeck {
            GlyphStyle::OdinHomeDeckLight
        } else if unified {
            GlyphStyle::OdinFooterLight
        } else {
            GlyphStyle::FooterLight
        }
    };
    let glyph_for = |item: &FooterPrompt<'_>| footer_glyph(item.glyph, family, appearance, odin_home);

    let ordered: Vec<_> = prompts.iter().filter(|i| i.align_left)
        .chain(prompts.iter().filter(|i| !i.align_left)).collect();
    // The stock painter returns the glyph plus 5 CSS px of padding above
    // and below. A height-capped footer can fit the whole glyph and caption
    // but not those margins. Measure the actual ink in that case as well.
    let half_item = (SpMetrics::FOOTER_GLYPH_HEIGHT * 0.5 + 5.0) * s;
    let fits_height = cy - half_item >= inner.top() && cy + half_item <= inner.bottom();
    let mut label_galleys: Vec<_> = ordered.iter().map(|i| (!i.label.is_empty())
        .then(||p.layout_job(footer_label_job(i.label,s,tf)))).collect();
    let measures: Vec<_> = ordered.iter().zip(&label_galleys).map(|(i, galley)| {
        let min = glyphs::measure_prompt_item_inset(p,glyph_for(i),"",family,s,item_inset);
        let natural = galley.as_ref().map_or(min,|g|
            min+8.0*s+primitives::chrome_galley_bounds(g).width());
        let face = matches!(glyph_for(i), SteamGlyph::FaceConfirm | SteamGlyph::FaceBack | SteamGlyph::DpadHoriz
            | SteamGlyph::KeyCap("Enter" | "Esc" | "Escape" | "Return" | "←/→" | "←" | "→"));
        (min, natural, face)
    }).collect();
    // Home LowerTabs paints two physical shoulder actions, but the caption
    // belongs to both. Never retain an isolated, unlabeled shoulder when the
    // responsive legend folds an optional item.
    let shared_pair = ordered.windows(2).position(|pair| {
        !pair[0].align_left && !pair[1].align_left
            && pair[0].hint_index.checked_add(1) == Some(pair[1].hint_index)
            && pair[0].label.is_empty() && !pair[1].label.is_empty()
            && matches!((glyph_for(pair[0]), glyph_for(pair[1])),
                (SteamGlyph::Lb, SteamGlyph::Rb)
                    | (SteamGlyph::KeyCap("Q"), SteamGlyph::KeyCap("E")))
    }).map(|a| (a, a + 1));
    let pair_hits = shared_pair.map(|(a, b)| (ordered[a].hint_index, ordered[b].hint_index));
    let left_count = ordered.iter().take_while(|i| i.align_left).count();
    let (keep, slots) = footer_flow::legend_with_shared_caption(
        inner.width(), item_gap, &measures, left_count, shared_pair);
    for (index, (a,b)) in keep.into_iter().zip(slots) {
        let item = ordered[index];
        let (min, natural, _) = measures[index];
        let galley = label_galleys[index].take();
        let slot = Rect::from_min_max(pos2(inner.left()+a,bar_rect.top()),
            pos2(inner.left()+b,bar_rect.bottom()));
        if !slot.is_positive() { continue; }
        let cell = clipped.with_clip_rect(clipped.clip_rect().intersect(slot));
        let style = style_for(item);
        let glyph = glyph_for(item);
        let stock_label = tf <= 1.0 && galley.as_ref().is_none_or(|g|
            Rect::from_min_size(Pos2::ZERO,g.size()).contains_rect(primitives::chrome_galley_bounds(g)));
        let (visual, legible) = if fits_height && stock_label && natural <= slot.width()+0.01 {
            (glyphs::paint_prompt_item_inset(&cell,pos2(slot.left(),cy),glyph,item.label,family,style,s,item_inset), true)
        } else {
            let glyph_height = (SpMetrics::FOOTER_GLYPH_HEIGHT * s).min(slot.height());
            let width = glyphs::measure_glyph(&cell, glyph, family, glyph_height, s);
            let fit = (slot.width() / min.max(1.0)).min(1.0);
            let gr = Rect::from_min_size(pos2(slot.left() + item_inset * s * fit, cy - glyph_height * fit * 0.5),
                vec2(width * fit, glyph_height * fit));
            let tx = gr.right() + 8.0 * s;
            let label_room = slot.right() - item_inset * s - tx;
            let galley = if item.label.is_empty() || label_room <= 0.0 {
                None
            } else if natural <= slot.width()+0.01 && galley.is_some() {
                galley
            } else {
                let mut job = footer_label_job(item.label,s,tf);
                job.wrap.max_width=label_room;
                job.wrap.max_rows=1;
                job.wrap.break_anywhere=true;
                job.wrap.overflow_character=Some('…');
                let mut g=cell.layout_job(job.clone());
                // Actual glyph ink can protrude from the line's logical
                // width. Refit the contextual prefix without reducing the
                // accessibility text size or inventing an active hit.
                for _ in 0..2 {
                    let excess=primitives::chrome_galley_bounds(&g).width()-label_room;
                    if excess <= 0.01 {break;}
                    job.wrap.max_width=(job.wrap.max_width-excess-0.01).max(0.0);
                    g=cell.layout_job(job.clone());
                }
                Some(g)
            };
            let label_pair=galley.as_ref().map(|g| {
                let bounds=primitives::chrome_galley_bounds(g);
                let origin=pos2(tx,cy)-bounds.left_center().to_vec2();
                (origin,bounds.translate(origin.to_vec2()))
            });
            let label_rect=label_pair.map(|(_,bounds)|bounds);
            let ink = label_rect.map_or(gr, |r| gr.union(r));
            let visual = ink.expand2(vec2(item_inset * s, 5.0 * s)).intersect(slot);
            let clip = cell.clip_rect().expand(0.01);
            let readable_prefix = galley.as_ref().is_some_and(|g| !g.elided
                || g.rows.first().is_some_and(|row| row.row.glyphs.iter()
                    .any(|letter| !letter.chr.is_whitespace() && letter.chr != '…')));
            // Deliberate ellipsis with a real visible prefix is a complete
            // compact legend. Glyph-only due to pressure or an actual clip
            // is not a touch affordance. The gamepad and owner stay unchanged.
            let legible = fit >= 0.99 && glyph_height >= SpMetrics::FOOTER_GLYPH_HEIGHT * s
                && clip.contains_rect(gr)
                && (item.label.is_empty() || (readable_prefix
                    && label_rect.is_some_and(|r| r.is_positive() && clip.contains_rect(r))));
            if item.flashed { cell.rect_filled(visual, flash_radius, SpPalette::SURFACE_TRANSLUCENT_15); }
            glyphs::paint_glyph(&cell, gr, glyph, family, style, s);
            if let (Some(g),Some((origin,_)))=(galley,label_pair) {
                cell.galley(origin,g,SpPalette::HIGH_EMPHASIS);
            }
            (visual, legible)
        };
        if legible && visual.is_positive() && cell.clip_rect().expand(0.01).contains_rect(visual) {
            hit_rects.push((item.hint_index, visual.intersect(slot)));
        }
    }

    footer_flow::retire_partial_shared_hits(&mut hit_rects, pair_hits);
    hit_rects
}

// Logical keyboard/legend geometry. Measure content first; place it against
// the actual safe edges. A viewport's pixel resolution never selects a route.
mod footer_flow {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Key {
        Menu,
        Filter,
        Sort,
        Options,
        Select,
        Back,
    }
    pub(super) fn unit(w: f32, h: f32, target: f32) -> Option<f32> {
        if ![w, h, target].into_iter().all(|v| v.is_finite() && v > 0.0)
            || w < 3.0 * target
            || h < target
        {
            return None;
        }
        Some(h / (target + 20.0))
    }
    pub(super) type Slot = (Key, f32, f32, f32, f32);
    pub(super) fn fitted_slots(
        lib: bool,
        opt: bool,
        w: f32,
        mut measure: impl FnMut(Key) -> (f32, f32),
    ) -> Option<Vec<Slot>> {
        use Key::*;
        if !w.is_finite() || w <= 0.0 {
            return None;
        }
        let inset = (w * 0.026).clamp(8.0, 52.0);
        let gap = 12.0;
        let mut keys = vec![Menu];
        if lib {
            keys.extend([Filter, Sort]);
        }
        if opt {
            keys.push(Options);
        }
        keys.extend([Select, Back]);
        let mut slots = Vec::with_capacity(keys.len());
        let mut trailing = w - inset;
        for key in keys.into_iter().rev() {
            let (cap_text, label) = measure(key);
            if ![cap_text, label]
                .into_iter()
                .all(|x| x.is_finite() && x >= 0.0)
            {
                return None;
            }
            let cap = (cap_text + 18.0).max(42.0);
            let span = cap + gap + label + 2.0;
            let x = if key == Menu { inset } else { trailing - span };
            if x < inset || x + span > trailing + 0.001 {
                return None;
            }
            slots.push((key, x, cap, x + cap + gap, x + span));
            trailing = x - gap;
        }
        slots.reverse();
        Some(slots)
    }

    /// If keeping every hint cannot preserve minimum inter-item gaps and full
    /// Confirm/Back/Adjust labels, fold optional decorations before losing
    /// primary legibility or touch hits. Preserve the source index (and the
    /// real Press lookup) instead of compacting the action list.
    pub(super) fn retained_hints(w: f32, gap: f32, measures: &[(f32, f32, bool)]) -> Vec<usize> {
        let n = measures.len();
        let all = 0..n;
        if n == 0 || !w.is_finite() || w <= 0.0 || !measures.iter().any(|m| m.2)
            || measures.iter().any(|&(min, natural, _)| {
                !min.is_finite() || !natural.is_finite() || min <= 0.0 || natural < min
            })
        {
            return all.collect();
        }
        let min_gap_for = |count: usize| {
            if count <= 1 || !gap.is_finite() || gap <= 0.0 {
                0.0
            } else {
                gap.min(w / (3.0 * count as f32)) * 0.25
            }
        };
        let all_needed = measures
            .iter()
            .map(|&(min, natural, face)| if face { natural } else { min })
            .sum::<f32>()
            + min_gap_for(n) * n.saturating_sub(1) as f32;
        if all_needed <= w {
            return all.collect();
        }

        let mut kept_count = measures.iter().filter(|m| m.2).count();
        let mut used = measures.iter().filter(|m| m.2).map(|m| m.1).sum::<f32>();
        all.filter(|&i| {
            let (min, _, face) = measures[i];
            if face {
                true
            } else {
                let next_count = kept_count + 1;
                let next_used = used + min;
                let next_gaps = min_gap_for(next_count) * kept_count as f32;
                if next_used + next_gaps <= w {
                    kept_count = next_count;
                    used = next_used;
                    true
                } else {
                    false
                }
            }
        })
        .collect()
    }

    /// An unlabeled first shoulder and the second shoulder's shared caption
    /// are one optional visual legend. Reserve the complete caption or fold
    /// the pair together, keeping the original source indices for touch.
    pub(super) fn legend_with_shared_caption(
        w: f32, gap: f32, measures: &[(f32, f32, bool)], left: usize,
        pair: Option<(usize, usize)>,
    ) -> (Vec<usize>, Vec<(f32, f32)>) {
        let mut keep = retained_hints(w, gap, measures);
        let layout = |keep: &[usize]| {
            let m: Vec<_> = keep.iter().map(|&i| measures[i]).collect();
            legend(w, gap, &m, keep.iter().take_while(|&&i| i < left).count())
        };
        let mut slots = layout(&keep);
        if let Some((a, b)) = pair {
            let first = keep.iter().position(|&i| i == a);
            let second = keep.iter().position(|&i| i == b);
            let complete = first.zip(second).is_some_and(|(ai, bi)| {
                slots.get(ai).zip(slots.get(bi)).is_some_and(|(&(al, ar), &(bl, br))|
                    ar - al + 0.01 >= measures[a].1 && br - bl + 0.01 >= measures[b].1)
            });
            if !complete && (first.is_some() || second.is_some()) {
                keep.retain(|&i| i != a && i != b);
                slots = layout(&keep);
            }
        }
        (keep, slots)
    }

    /// If physical clipping leaves either member without painted ink, the
    /// other member must not retain an actionable, ambiguous touch target.
    pub(super) fn retire_partial_shared_hits<T>(
        hits: &mut Vec<(usize, T)>, pair: Option<(usize, usize)>,
    ) {
        if let Some((a, b)) = pair {
            let first = hits.iter().any(|(i, _)| *i == a);
            let second = hits.iter().any(|(i, _)| *i == b);
            if first != second {
                hits.retain(|(i, _)| *i != a && *i != b);
            }
        }
    }

    /// One slot per retained hint. Preserve normal geometry while it fits,
    /// then take space from captions before touching the glyph budget.
    pub(super) fn legend(
        w: f32,
        gap: f32,
        measures: &[(f32, f32, bool)],
        left: usize,
    ) -> Vec<(f32, f32)> {
        let n = measures.len();
        if n == 0 || !w.is_finite() || w <= 0.0 {
            return vec![];
        }
        if measures.iter().any(|&(min,natural,_)|!min.is_finite() || !natural.is_finite()
            || min<=0.0 || natural<min) {return vec![];}
        let stock_gap=gap.max(0.0).min(w/(3.0*n as f32));
        let min_sum=measures.iter().map(|m|m.0).sum::<f32>();
        let gap_count=n.saturating_sub(1) as f32;
        let critical=measures.iter().filter(|m|m.2).map(|m| m.1-m.0).sum::<f32>();
        let preferred=critical+measures.iter().filter(|m|!m.2)
            .map(|m|(m.1-m.0).min(m.0*1.25)).sum::<f32>();
        // Give up avoidable decorative gaps before shrinking real
        // keycaps. Preserve measured stock geometry whenever it fits.
        let gap=if gap_count>0.0 && min_sum+preferred+stock_gap*gap_count>w {
            let glyph_gap=((w-min_sum)/gap_count).max(0.0);
            let compact_gap=((w-min_sum-preferred)/gap_count).max(stock_gap*0.25);
            stock_gap.min(compact_gap).min(glyph_gap)
        } else {stock_gap};
        let room=w-gap*gap_count;
        let glyph_ratio=(room/min_sum.max(f32::EPSILON)).min(1.0);
        let text_room=(room-min_sum).max(0.0);
        let portions = |min: f32, natural: f32| {
            let extra = (natural - min).max(0.0);
            let prefix = extra.min(min * 1.25);
            (prefix, extra - prefix)
        };
        let mut prefix_sum = 0.0;
        let mut priority_sum = 0.0;
        let mut other_sum = 0.0;
        for &(min,natural,face) in measures {
            let (prefix,rest)=portions(min,natural);
            if face {priority_sum+=prefix+rest;} else {prefix_sum+=prefix;other_sum+=rest;}
        }
        let ratio=|room:f32,need:f32|(room/need.max(f32::EPSILON)).clamp(0.0,1.0);
        // Confirm/Back and a focused horizontal adjustment are primary. Retain their real
        // full labels before distributing optional long contextual copy; all
        // hints still retain their own ordered glyph and original index.
        let priority_fit=ratio(text_room,priority_sum);
        let after_priority=(text_room-priority_sum).max(0.0);
        let prefix_fit=ratio(after_priority,prefix_sum);
        let other_fit=ratio((after_priority-prefix_sum).max(0.0),other_sum);
        let widths:Vec<f32>=measures.iter().map(|&(min,natural,face)|{
            let (prefix,rest)=portions(min,natural);
            min*glyph_ratio+if face {(prefix+rest)*priority_fit}
                else {prefix*prefix_fit+rest*other_fit}
        }).collect();
        let left = left.min(n);
        let rw = widths[left..].iter().sum::<f32>() + gap * n.saturating_sub(left + 1) as f32;
        let mut x = 0.0_f32;
        widths
            .into_iter()
            .enumerate()
            .map(|(i, width)| {
                if i == left {
                    x = (w - rw).max(x);
                }
                let start = x.min(w);
                let end = (x + width).min(w);
                x = end + gap;
                (start, end)
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn live_edges_follow_logical_room_and_actual_text_not_reference_offsets() {
            for (physical, dpi) in [(1280.0, 1.0), (1280.0, 1.5), (1920.0, 1.5), (1717.0, 1.25)] {
                let w = physical / dpi;
                for lib in [false, true] {
                    for opt in [false, true] {
                        let r = fitted_slots(lib, opt, w, |_| (26.0, 45.0)).unwrap();
                        assert_eq!(r.iter().any(|v| v.0 == Key::Options), opt);
                        assert_eq!(r.iter().any(|v| v.0 == Key::Filter), lib);
                        assert!(r.windows(2).all(|a| a[0].4 < a[1].1));
                        assert!(r.iter().all(|s| s.1 >= 0.0
                            && s.1 + s.2 < s.3
                            && s.3 + 45.0 <= s.4
                            && s.4 <= w));
                    }
                }
            }
            assert!(fitted_slots(true, true, 400.0, |_| (90.0, 400.0)).is_none());
            assert_eq!(unit(f32::NAN, 64.0, 44.0), None);
        }
        #[test]
        fn m48s_shared_shoulder_caption_keeps_both_or_neither() {
            for s in [1.0_f32, 1.25, 1.5] {
                // Actual Home LowerTabs order: Menu, LB, RB + shared caption,
                // Confirm, Back. Vary width at identical text scale.
                let base = [(30.0, 68.0, false), (34.0, 34.0, false),
                    (34.0, 168.0, false), (32.0, 92.0, true), (32.0, 100.0, true)];
                let m: Vec<_> = base.map(|(a,b,c)|(a*s,b*s,c)).to_vec();
                for w in [230.0, 265.0, 305.0, 400.0, 700.0] {
                    let (keep, slots) = legend_with_shared_caption(w*s, 16.0*s, &m, 1, Some((1,2)));
                    assert_eq!(keep.contains(&1), keep.contains(&2), "{s} {w}: {keep:?}");
                    assert!(keep.contains(&3) && keep.contains(&4));
                    for (i, &(l,r)) in keep.iter().zip(&slots) {
                        if *i == 1 || *i == 2 { assert!(r-l+0.01 >= m[*i].1); }
                    }
                    assert!(slots.windows(2).all(|x|x[0].1 <= x[1].0+0.01));
                }
                let (keep, _) = legend_with_shared_caption(700.0*s, 16.0*s, &m, 1, Some((1,2)));
                assert_eq!(keep, [0,1,2,3,4]);
                let (keep, slots) = legend_with_shared_caption(265.0*s,16.0*s,&m,1,None);
                assert_eq!(keep, retained_hints(265.0*s,16.0*s,&m));
                let visible: Vec<_> = keep.iter().map(|&i|m[i]).collect();
                assert_eq!(slots, legend(265.0*s,16.0*s,&visible,keep.iter().take_while(|&&i|i==0).count()));
            }
        }

        #[test]
        fn m48s_shared_shoulder_clipping_retires_only_pair_hit() {
            for mut hits in [vec![(0,0),(1,1),(3,3),(4,4)], vec![(0,0),(2,2),(3,3),(4,4)]] {
                retire_partial_shared_hits(&mut hits, Some((1,2)));
                assert_eq!(hits, [(0,0),(3,3),(4,4)]);
            }
            let mut both = vec![(0,0),(1,1),(2,2),(3,3),(4,4)];
            let original = both.clone();
            retire_partial_shared_hits(&mut both, Some((1,2)));
            assert_eq!(both, original);
            retire_partial_shared_hits(&mut both, None);
            assert_eq!(both, original);
        }

        #[test]
        fn w52_compact_footer_keeps_full_confirm_back_before_optional_copy() {
            let m = [(35.0,140.0,false), (40.0,300.0,false),
                (24.0,55.0,true), (24.0,54.0,true)];
            let r = legend(200.0,16.0,&m,2);
            assert!(r.windows(2).all(|pair| pair[0].1 <= pair[1].0));
            assert!(r.iter().zip(m).all(|(&(a,b),(min,_,_))| b-a >= min-0.01));
            assert!((r[2].1-r[2].0-55.0).abs()<0.01);
            assert!((r[3].1-r[3].0-54.0).abs()<0.01);

            // Tight width where bare glyph sum (495) <= w (500), yet inter-item gaps +
            // Confirm/Back readable label budget require folding optional hints so
            // Confirm/Back keep full readable widths instead of starving text_room to ~0.
            let crowded = [
                (140.0, 320.0, false),
                (135.0, 300.0, false),
                (60.0, 170.0, false),
                (85.0, 260.0, true),
                (75.0, 150.0, true),
            ];
            let w = 500.0;
            assert!(crowded.iter().map(|item| item.0).sum::<f32>() <= w);
            let keep = retained_hints(w, 16.0, &crowded);
            assert!(keep.contains(&3) && keep.contains(&4));
            assert!(keep.len() < crowded.len());
            let visible: Vec<_> = keep.iter().map(|&i| crowded[i]).collect();
            let slots = legend(w, 16.0, &visible, 0);
            assert!(slots.windows(2).all(|pair| pair[0].1 <= pair[1].0));
            for (&(a, b), &idx) in slots.iter().zip(&keep) {
                if crowded[idx].2 {
                    assert!((b - a - crowded[idx].1).abs() < 0.01);
                } else {
                    assert!(b - a >= crowded[idx].0 - 0.01);
                }
            }
        }

        #[test]
        fn w52_under_glyph_pressure_folds_optional_and_preserves_confirm_back() {
            for scale in [1.0, 1.15, 1.25, 1.42, 1.5] {
                let m = [(35.0, 140.0, false), (40.0, 300.0, false),
                    (24.0, 55.0, true), (24.0, 54.0, true)];
                let m = m.map(|(min, full, face)| (min * scale, full * scale, face));
                let w = 116.0 * scale;
                let keep = retained_hints(w, 16.0 * scale, &m);
                assert_eq!(keep, [2, 3]);
                let visible: Vec<_> = keep.iter().map(|&i| m[i]).collect();
                let slots = legend(w, 16.0 * scale, &visible, 0);
                for ((a, b), &id) in slots.iter().zip(&keep) {
                    assert!((b - a - m[id].1).abs() < 0.01);
                    assert!(*a >= 0.0 && *b <= w);
                }
                assert!(slots[0].1 <= slots[1].0);
                assert_eq!(retained_hints(200.0 * scale, 16.0 * scale, &m), [0, 1, 2, 3]);
            }
        }

        #[test]
        fn every_localized_hint_keeps_its_own_target_on_overflow() {
            let m = [
                (32.0, 80.0, false),
                (48.0, 400.0, false),
                (55.0, 620.0, false),
                (21.0, 84.0, true),
                (32.0, 206.0, true),
            ];
            for w in [90.0, 300.0, 853.0, 1280.0, 2000.0] {
                for left in 0..=m.len() {
                    let r = legend(w, 16.0, &m, left);
                    assert_eq!(r.len(), m.len());
                    assert!(r.windows(2).all(|a| a[0].1 <= a[1].0));
                    assert!(r.iter().all(|&(a, b)| a >= 0.0 && a < b && b <= w));
                    if w > 1600.0 {
                        for (&(a, b), m) in r.iter().zip(m) {
                            assert!((b - a - m.1).abs() < 0.01);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod chrome_footer_material_tests {
    use super::*;

    #[test]
    fn m48s_real_footer_shared_caption_and_hit_pair_follow_width_and_input_family() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        for (family, glyphs) in [
            (GlyphFamily::Xbox, [SteamGlyph::Steam, SteamGlyph::Lb, SteamGlyph::Rb,
                SteamGlyph::FaceConfirm, SteamGlyph::FaceBack]),
            (GlyphFamily::Keyboard, [SteamGlyph::KeyCap("Home"), SteamGlyph::KeyCap("Q"),
                SteamGlyph::KeyCap("E"), SteamGlyph::KeyCap("Enter"), SteamGlyph::KeyCap("Esc")]),
        ] {
            for scale in [1.0, 1.25, 1.5] {
                for (width, label) in [
                    (420.0, "Zwischen den Registerkarten wechseln"),
                    (560.0, "Zwischen den Registerkarten wechseln"),
                    (920.0, "Zwischen den Registerkarten wechseln"),
                    (1920.0, "Switch tabs"),
                ] {
                    let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(width, 800.0));
                    let bar = Rect::from_min_max(pos2(screen.left(), screen.bottom() - 60.0 * scale), screen.max);
                    let labels = ["Menu", "", label, "Select", "Back to top"];
                    let prompts: Vec<_> = glyphs.iter().enumerate().map(|(i, &glyph)| FooterPrompt {
                        glyph, label: labels[i], align_left: i == 0, flashed: false, hint_index: i,
                    }).collect();
                    let mut hits = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        hits = paint_footer_chrome_with_text(ui.painter(), bar, &prompts, family,
                            scale, false, true, Some(PageChrome::Home), None, 1.25);
                    });
                    textures.finish(&mut out);
                    let first = hits.iter().any(|(i, _)| *i == 1);
                    let second = hits.iter().any(|(i, _)| *i == 2);
                    assert_eq!(first, second, "{family:?} {scale} {width}: {hits:?}");
                    assert!(hits.iter().all(|(_, r)| r.is_positive() && bar.contains_rect(*r)));
                    assert!(hits.windows(2).all(|p| p[0].1.right() <= p[1].1.left() + 0.01));
                    if width == 1920.0 {
                        assert!(first && second);
                        assert!(hits.iter().any(|(i, _)| *i == 3));
                        assert!(hits.iter().any(|(i, _)| *i == 4));
                    }
                }
            }
        }
    }

    #[test]
    fn m49v_live_clock_formats_and_missing_reading_keep_bell_and_recording_ink() {
        let flags = Re5Indicators {
            controller: true, settings: true, support: true, bell: true, chat: true,
            recording: true, party: true, bluetooth: true, battery: true, avatar: true,
            ..Default::default()
        };
        for (width, dpr) in [(440.0, 1.0), (620.5, 1.42), (1353.5, 1.5)] {
            let screen = Rect::from_min_size(pos2(13.25, 7.125), vec2(width, 360.0));
            let scale = 1.42;
            let ctx = egui::Context::default();
            super::install_chrome_footer_test_fonts(&ctx);
            ctx.set_pixels_per_point(dpr);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut previous_font = 0.0_f32;
            for factor in [1.0, 1.5] {
                for (label, pct) in [
                    ("11:59 PM", 67),
                    ("vendredi 1 janvier · 23:59", 100),
                    ("--:--", 0),
                    ("", 100),
                    ("00:00", 67),
                ] {
                    let mut painted = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let p = ui.painter();
                        let height = header_height_with_text(screen, scale, factor);
                        let nominal = re5_header_nominal_unit(scale, height);
                        let unit = nominal * factor;
                        let ink_width = |text: &str, size| {
                            let g = p.layout_no_wrap(
                                text.to_owned(), w::font_medium(size), SpPalette::HIGH_EMPHASIS,
                            );
                            primitives::chrome_galley_bounds(&g).width()
                        };
                        let layout = re5_header_layout_with_text(
                            screen, scale, Re5Left::Icon, flags, true, None,
                            Re5Activity {
                                cloud_sync: false, recording_save: true,
                                clock_ink_width: (!label.is_empty()).then(|| ink_width(label, 16.0 * unit)),
                            },
                            Re5TextSizing {
                                factor, battery_ink_width: Some(ink_width("100%", 14.0 * unit)),
                                download_ink_width: None,
                            },
                        );
                        let state = TopBarState {
                            bg_opacity: 0.0, opaque: false, page_title: None, search_focused: false,
                            home_edge_search: false, search_placeholder: "", download_summary: None,
                            download_focused: false, unread_notifications: 3, bell_focused: false,
                            recording: HeaderRecording::Recording, bluetooth: HeaderBluetooth::Connected,
                            wifi_strength: None, battery_percent: Some(pct), battery_charging: pct > 0,
                            clock_text: label, avatar_initials: "", presence: UserPresence::Offline,
                            avatar_focused: false, skip_avatar_fill: true,
                        };
                        let ink = paint_top_bar_with_radio_and_full(
                            p, &layout, &state, Some(PageChrome::Home), None, HeaderWifi::Unknown, false,
                        );
                        let activity = paint_header_activity_badges(
                            p, &layout, HeaderCloud::Hidden, true, 0.0, false, false,
                        );
                        painted = Some((layout, ink.clock, activity));
                    });
                    textures.finish(&mut out);
                    let (layout, clock_ink, activity) = painted.unwrap();
                    let live = layout.live.unwrap();
                    let save = live.recording_save.unwrap();
                    let recording = layout.recording_rect.unwrap();
                    let battery = layout.battery_rect.unwrap();
                    let cells = [layout.bell_rect, save, recording, battery, layout.clock_rect];
                    assert!(cells.iter().all(|r| r.is_positive() && layout.bar_rect.contains_rect(*r)));
                    assert!(cells.windows(2).all(|p| p[0].right() <= p[1].left()));
                    let bell_floor = if width < 500.0 { 32.0 } else {
                        RE5_BELL_ENTRY_MIN * live.nominal_unit
                    };
                    assert!(layout.bell_rect.width() + 0.05 >= bell_floor);
                    assert_eq!(activity.recording_save, Some(save));
                    assert!(activity.pending_visible && activity.cloud.is_none());
                    let shapes_for = |cell: Rect| out.shapes.iter()
                        .filter(move |s| cell.contains_rect(s.clip_rect));
                    assert!(shapes_for(layout.bell_rect).any(|s| matches!(&s.shape,
                        egui::Shape::Circle(c) if c.fill == SpPalette::BLUE_8)));
                    assert!(shapes_for(recording).any(|s| matches!(&s.shape,
                        egui::Shape::Circle(c) if c.fill == SpPalette::DESTRUCTIVE_RED)));
                    let save_glyph = shapes_for(save).find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.text() == icons::CLOCK => Some(t),
                        _ => None,
                    }).expect("a current recording-save status must paint its own glyph");
                    if width >= 600.0 && label.starts_with("vendredi") {
                        let font = save_glyph.galley.job.sections[0].format.font_id.size;
                        assert!((font - 16.0 * live.nominal_unit).abs() < 0.01,
                            "extended clock squeezed recording-save font to {font} at width {width}, text scale {factor}");
                    }
                    let battery_label = format!("{pct}%");
                    assert!(shapes_for(battery).any(|s| matches!(&s.shape,
                        egui::Shape::Text(t) if t.galley.text() == battery_label)));
                    let clock_labels: Vec<_> = shapes_for(layout.clock_rect).filter_map(|s| {
                        match &s.shape {
                            egui::Shape::Text(t) => Some((t, s.clip_rect)),
                            _ => None,
                        }
                    }).collect();
                    if label.is_empty() {
                        assert!(clock_ink.is_none() && clock_labels.is_empty(),
                            "an absent supplied label must have no stale or fabricated clock ink");
                    } else {
                        let clock_ink = clock_ink.expect("nonempty reading should fit completely");
                        assert_eq!(clock_labels.len(), 1);
                        let (t, clip) = clock_labels[0];
                        assert_eq!(t.galley.text(), label, "only the current snapshot's label may paint");
                        assert!(clip.expand(0.01).contains_rect(clock_ink));
                        let mesh_ink = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                        assert!(clip.expand(0.01).contains_rect(mesh_ink));
                        if width > 1000.0 && label == "00:00" {
                            let font = t.galley.job.sections[0].format.font_id.size;
                            assert!((font - 16.0 * live.nominal_unit * factor).abs() < 0.01);
                            assert!(font > previous_font);
                            previous_font = font;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w39_dense_header_measures_whole_readings_inside_their_live_cells() {
        let reason = "Steam Offline · \u{062a}\u{0646}\u{0628}\u{064a}\u{0647} \u{0637}\u{0648}\u{064a}\u{0644} · \u{79bb}\u{7ebf}\u{72b6}\u{6001} · ".repeat(8);
        let clock = "23:59 \u{0645}\u{0633}\u{0627}\u{0621}";
        let initials = "A\u{754c}V\u{05d0}";
        let flags = Re5Indicators {
            controller: true, download: true, settings: true, support: true, bell: true,
            chat: true, recording: true, party: true, bluetooth: true, battery: true, avatar: true,
        };
        for (width, scale, left) in [
            (360.0, 1.25, Re5Left::Icon),
            (500.0, 1.50, Re5Left::Expanded),
            (320.0, 1.50, Re5Left::Expanded),
            (480.0, 1.42, Re5Left::Icon),
            (1353.5, 1.42, Re5Left::Icon),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            super::install_chrome_footer_test_fonts(&ctx);
            ctx.set_pixels_per_point(scale);
            let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(width, 360.0));
            let used = std::cell::Cell::new(None);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                // Match the production reason measurement, without private state or device input.
                let measured = p.layout_no_wrap(reason.clone(), w::font(18.0 * scale),
                    SpPalette::HIGH_EMPHASIS).size().x + 20.0 * scale;
                let l = re5_header_layout_with_reason(screen, scale, left, flags, true, Some(measured));
                used.set(Some(l));
                let state = TopBarState {
                    bg_opacity: 0.0, opaque: false, page_title: None, search_focused: true,
                    home_edge_search: false, search_placeholder: &reason,
                    download_summary: Some(HeaderDownload::Task {
                        phase: CapsulePhase::Network, progress: Some((0.97, "97%")),
                    }),
                    download_focused: true, unread_notifications: 3, bell_focused: true,
                    recording: HeaderRecording::Recording, bluetooth: HeaderBluetooth::Connected,
                    wifi_strength: Some(0), battery_percent: Some(100), battery_charging: true,
                    clock_text: clock, avatar_initials: initials, presence: UserPresence::Offline,
                    avatar_focused: true, skip_avatar_fill: false,
                };
                paint_top_bar_with_home_marks(p, &l, &state, Some(PageChrome::Home), None);
            });
            textures.finish(&mut out);
            let l = used.get().unwrap();
            let live = l.live.unwrap();
            let cells = [
                l.search_rect, live.reason.unwrap(), live.controller.unwrap(), l.download_rect.unwrap(),
                live.settings.unwrap(), live.support.unwrap(), l.bell_rect, live.chat.unwrap(),
                l.recording_rect.unwrap(), live.party.unwrap(), l.bt_rect.unwrap(), l.wifi_rect,
                l.battery_rect.unwrap(), l.clock_rect, live.avatar_hit.unwrap(),
            ];
            assert!(cells.iter().all(|r| r.is_positive() && l.bar_rect.contains_rect(*r)));
            assert!(cells.windows(2).all(|pair| pair[0].right() <= pair[1].left()));
            assert!(l.clock_rect.width() >= 32.0, "clock no longer gets a passive icon floor");
            if width >= 480.0 {
                assert!(l.clock_rect.width() >= 47.99);
                assert!(l.download_rect.unwrap().width() >= 31.99);
                assert!(live.avatar_hit.unwrap().width() >= 31.99);
            }
            for (label, owner) in [
                (clock, l.clock_rect), ("97%", l.download_rect.unwrap()),
                ("100%", l.battery_rect.unwrap()), (initials, l.avatar_rect),
            ] {
                let (shape, text) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => Some((shape, text)),
                    _ => None,
                }).unwrap_or_else(|| panic!("missing whole {label:?} at width {width} scale {scale}"));
                assert!(!text.galley.elided);
                assert!(owner.expand(0.01).contains_rect(shape.clip_rect));
                assert!(shape.clip_rect.expand(0.51).contains_rect(text.visual_bounding_rect()),
                    "clipped {label:?} at width {width} scale {scale}");
            }
        }
    }

    #[test]
    fn w52_observed_full_differs_from_charging_unplugged_and_invalid_amount() {
        let bounds=Rect::from_min_size(Pos2::ZERO,vec2(400.0,200.0));
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        for cell_size in [vec2(8.0,9.0), vec2(42.0,30.0)] {
            let cell=Rect::from_min_size(pos2(20.0,20.0),cell_size);
            for (pct,charging,full,checks,bolts,fill) in [
                // Observed stopped (e.g. a charge limit) is not Full and
                // does not claim the green charge/bolt indicator.
                (80,false,false,0,0,Some(SpPalette::HIGH_EMPHASIS)),
                (80,true,true,2,0,Some(SpPalette::PLAY_GREEN)),
                (100,true,false,0,1,Some(SpPalette::PLAY_GREEN)),
                (100,false,true,0,0,Some(SpPalette::HIGH_EMPHASIS)),
                (4,false,false,0,0,Some(SpPalette::DESTRUCTIVE_RED)),
                (15,false,false,0,0,Some(SpPalette::BATTERY_LOW_YELLOW)),
                (4,true,false,0,1,Some(SpPalette::PLAY_GREEN)),
                (101,true,true,0,0,None),
            ] {
                let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(bounds), ..Default::default() }, |ui| {
                    let p=ui.painter().with_clip_rect(cell);
                    paint_battery_indicator_observed(&p,cell,pct,charging,full,1.5);
                });
                textures.finish(&mut out);
                let shapes=out.shapes.iter().filter(|shape|shape.clip_rect==cell).collect::<Vec<_>>();
                assert_eq!(shapes.iter().filter(|shape|matches!(&shape.shape,
                    egui::Shape::LineSegment { points, stroke } if stroke.color==SpPalette::HIGH_EMPHASIS
                        && points.iter().all(|&point|cell.contains(point)))).count(),checks);
                assert_eq!(shapes.iter().filter(|shape|matches!(&shape.shape,
                    egui::Shape::Mesh(m) if m.vertices.len()==6
                        && m.vertices.iter().all(|v|cell.contains(v.pos)))).count(),bolts);
                assert!(shapes.iter().all(|shape|!matches!(&shape.shape,
                    egui::Shape::Rect(r) if !cell.contains_rect(r.rect))));
                assert_eq!(shapes.is_empty(),pct>100);
                if let Some(fill)=fill {
                    // The inner energy fill is an actual rectangle with no
                    // outline, distinct from the stroke/cap and overlaid glyph.
                    assert!(shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Rect(r) if r.fill==fill && r.rect.is_positive()
                            && r.rect.center().x < cell.center().x
                            && cell.contains_rect(r.rect) && r.stroke.is_empty())));
                    if !charging && fill != SpPalette::PLAY_GREEN {
                        assert!(!shapes.iter().any(|shape|matches!(&shape.shape,
                            egui::Shape::Rect(r) if r.fill==SpPalette::PLAY_GREEN)));
                    }
                }
            }
        }
        let cell=Rect::from_min_size(pos2(20.0,10.0),vec2(130.0,42.0));
        for value in [f32::NAN,-0.2,1.5] {
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(bounds), ..Default::default()}, |ui| {
                paint_download_capsule(ui.painter(),cell,
                    HeaderDownload::Task{phase:CapsulePhase::Network,progress:Some((value,"BAD%"))},false,1.0);
            });
            textures.finish(&mut out);
            let rendered=out.shapes.iter().filter_map(|shape|match &shape.shape{
                egui::Shape::Text(t)=>Some(t.galley.job.text.as_str()),_=>None
            }).collect::<Vec<_>>();
            assert!(rendered.contains(&icons::DOWNLOAD));
            assert!(!rendered.contains(&"BAD%"));
            assert!(!out.shapes.iter().any(|shape|matches!(&shape.shape,
                egui::Shape::Circle(c) if c.fill==SpPalette::BLUE_10)));
        }
    }


    #[test]
    fn m46c_fractionally_compressed_download_keeps_measured_network_mark() {
        let ctx = egui::Context::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let flags = Re5Indicators {
            controller: true, download: true, settings: true, support: true, bell: true,
            chat: true, recording: true, party: true, bluetooth: true, battery: true, avatar: true,
        };
        let mut layouts = Vec::new();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (scale, factor) in [(1.42, 1.25), (1.5, 1.5)] {
            // Keep every real badge, a long offline reason, battery text and
            // a long clock in play. At some translated fractional widths the
            // compressed download cell lies exactly on the fit boundary.
            let allocate = |screen| re5_header_layout_with_text(screen, scale, Re5Left::Icon,
                flags, true, Some(200.0),
                Re5Activity { cloud_sync: true, recording_save: true, clock_ink_width: Some(220.0) },
                Re5TextSizing { factor, battery_ink_width: Some(55.0), download_ink_width: Some(61.0) });
            let (screen, layout) = (1600..14400).find_map(|eighth| {
                let size = vec2(eighth as f32 * 0.125, 440.0);
                let nominal_cell = allocate(Rect::from_min_size(pos2(0.0, 7.125), size)).download_rect?;
                // A translated viewport can straddle the coordinate zero.
                [-nominal_cell.center().x, 0.0, 13.375].into_iter().find_map(|x| {
                    let screen = Rect::from_min_size(pos2(x, 7.125), size);
                    let layout = allocate(screen);
                    let cell = layout.download_rect?;
                    let unit = primitives::fit_chrome_unit(cell, scale, vec2(36.0, 16.0))?;
                    (unit < scale && 36.0 * unit > cell.width()).then_some((screen, layout))
                })
            }).unwrap_or_else(|| panic!("no round-trip overflow for {scale}, {factor}"));
            layouts.push((screen, layout, scale, false));

            // The float round trip above exercises geometry, not whether this
            // host's real percentage ink fits the split column. Keep that case
            // and independently measure a second, compressed layout. Never
            // inspect the capsule under test to choose its expected branch.
            let probe_screen = Rect::from_min_size(Pos2::ZERO, vec2(2000.0, 480.0));
            let mut raw = egui::RawInput { screen_rect: Some(probe_screen), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
            let mut measured = None;
            let mut probe = ctx.run_ui(raw, |ui| {
                measured = (256..14400).rev().step_by(8)
                    .chain((256..1600).rev()).find_map(|eighth| {
                    let screen = Rect::from_min_size(pos2(13.375, 7.125),
                        vec2(eighth as f32 * 0.125, 440.0));
                    let layout = allocate(screen);
                    let cell = layout.download_rect?;
                    let native = layout.live?.nominal_unit;
                    let unit = primitives::fit_chrome_unit(cell, native, vec2(36.0, 16.0))?;
                    if unit >= native { return None; }
                    let divider = cell.left() + (24.0 * unit).min(cell.width() * 0.46);
                    let left = cell.left() + (8.0 * unit).min(cell.width() * 0.12);
                    let right = cell.right() - (6.0 * unit).min(cell.width() * 0.12);
                    let radius = (1.65 * unit).min(cell.height() * 0.085);
                    let center = cell.min + vec2(4.0 * unit, 4.0 * unit);
                    let mark = Rect::from_center_size(center, egui::Vec2::splat(2.0 * radius));
                    if !(radius > 0.0 && cell.contains_rect(mark)) { return None; }
                    let split = Rect::from_min_max(pos2(divider, cell.top()), pos2(right, cell.bottom()));
                    let compact = Rect::from_min_max(pos2(left, mark.bottom()), pos2(right, cell.bottom()));
                    let font = w::font_bold((SpTypography::BADGE_TINY + 1.5)
                        * header_label_unit(&layout, native));
                    let p = ui.painter().with_clip_rect(cell);
                    let fits = |rect, label, leading| paint_complete_header_text(
                        &p, rect, label, font.clone(), SpPalette::HIGH_EMPHASIS, leading);
                    if fits(split, "100%", true) || !fits(compact, "100%", false)
                        || !(fits(split, "99%", true) || fits(compact, "99%", false)) {
                        return None;
                    }
                    Some((screen, layout, scale, true))
                });
            });
            textures.finish(&mut probe);
            layouts.push(measured.unwrap_or_else(||
                panic!("no measured split-to-compact boundary at {scale}, {factor}")));
        }
        let mut compact_readings = 0;
        for (screen, layout, scale, expect_compact) in layouts {
            let cell = layout.download_rect.unwrap();
            let avatar = layout.live.unwrap().avatar_hit.unwrap();
            assert!(layout.bar_rect.contains_rect(cell));
            assert!(!cell.intersect(avatar).is_positive());
            assert!(!cell.intersect(layout.bell_rect).is_positive());
            assert!(!cell.intersect(layout.battery_rect.unwrap()).is_positive());
            // The painter is shared with the headless tool. Use the same
            // clipping primitive as the native hit target and require the whole cell.
            assert_eq!(header_clipped_cell(cell, layout.bar_rect.intersect(screen)), Some(cell));
            let clipped_cell = Rect::from_min_max(pos2(cell.center().x, cell.top()), cell.max);
            let partial_view = Rect::from_min_max(pos2(clipped_cell.left(), screen.top()), screen.max);
            assert_eq!(header_clipped_cell(cell, layout.bar_rect.intersect(partial_view)), Some(clipped_cell));
            let hidden_view = Rect::from_min_max(pos2(cell.right() + 1.0, screen.top()), screen.max);
            assert_eq!(header_clipped_cell(cell, layout.bar_rect.intersect(hidden_view)), None);
            for (phase, progress, mark) in [
                (CapsulePhase::Network, Some((1.0, "100%")), true),
                (CapsulePhase::Offline, Some((1.0, "100%")), false),
                (CapsulePhase::Network, None, false),
                (CapsulePhase::Network, Some((0.99, "99%")), true),
                (CapsulePhase::Disk, Some((0.99, "99%")), false),
                (CapsulePhase::Network, Some((f32::NAN, "BAD%")), false),
            ] {
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                let mut output = ctx.run_ui(raw, |ui| {
                    let native = layout.live.unwrap().nominal_unit;
                    paint_download_capsule_with_text(&ui.painter().with_clip_rect(cell), cell,
                        HeaderDownload::Task { phase, progress }, false, primitives::fit_chrome_unit(cell, native, vec2(36.0, 16.0)).unwrap(),
                        header_label_unit(&layout, native));
                });
                textures.with_frame(&mut output, |frame, output| {
                    let dots = output.shapes.iter().filter_map(|item| match &item.shape {
                        egui::Shape::Circle(dot) if dot.fill == SpPalette::BLUE_10 => Some((item, dot)),
                        _ => None,
                    }).collect::<Vec<_>>();
                    assert_eq!(dots.len(), usize::from(mark), "phase={phase:?} cell={cell:?}");
                    for (item, dot) in &dots {
                        assert_eq!(item.clip_rect, cell);
                        assert!(cell.contains_rect(Rect::from_center_size(dot.center, egui::Vec2::splat(2.0 * dot.radius))));
                    }
                    if matches!(phase, CapsulePhase::Network | CapsulePhase::Disk)
                        && let Some((n, label)) = progress.filter(|(n, _)| n.is_finite()) {
                        assert!(n > 0.0);
                        assert!(output.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Text(t)
                            if t.galley.job.text == label && !t.galley.elided
                                && cell.contains_rect(item.clip_rect))), "missing complete {label}");
                        if mark && label == "100%" {
                            let unit = primitives::fit_chrome_unit(cell, layout.live.unwrap().nominal_unit,
                                vec2(36.0, 16.0)).unwrap();
                            let divider = cell.left() + (24.0 * unit).min(cell.width() * 0.46);
                            let reading = output.shapes.iter().find(|item| matches!(&item.shape,
                                egui::Shape::Text(text) if text.galley.job.text == label)).unwrap();
                            if expect_compact {
                                assert!(reading.clip_rect.left() < divider,
                                    "measured compact case did not take the fallback");
                            }
                            if reading.clip_rect.left() < divider {
                                compact_readings += 1;
                                assert!(dots.iter().all(|(_, dot)| reading.clip_rect.top()
                                    >= dot.center.y + dot.radius), "complete reading covers network mark");
                                assert!(!output.shapes.iter().any(|item| matches!(&item.shape,
                                    egui::Shape::Text(text) if text.galley.job.text == icons::DOWNLOAD)));
                            }
                        }
                    }
                    let mesh = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                    assert!(mesh.iter().any(|item| cell.contains_rect(item.clip_rect) && matches!(
                        &item.primitive, egui::epaint::Primitive::Mesh(mesh) if frame.image(mesh.texture_id).is_some()
                    )));
                });
            }
        }
        assert!(compact_readings > 0, "test must cover the measured fallback");
    }


    #[test]
    fn m47e_download_keeps_short_reading_and_rejects_unfit_or_invalid_reading() {
        let ctx = egui::Context::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(280.0, 100.0));
        let impossible = format!("{}%", "9".repeat(200));
        let mut textures = crate::test_textures::FrameTextures::default();
        for (width, fraction, label, show_number, show_icon, show_dot) in [
            (30.375, 0.0, "0%", true, true, true),
            (11.375, 0.8, impossible.as_str(), false, true, true),
            (11.375, f32::NAN, "BAD%", false, true, false),
        ] {
            let cell = Rect::from_min_size(pos2(14.375, 8.125), vec2(width, 32.0));
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.5);
            let mut output = ctx.run_ui(raw, |ui| {
                let unit = primitives::fit_chrome_unit(cell, 1.5, vec2(36.0, 16.0)).unwrap();
                paint_download_capsule_with_text(&ui.painter().with_clip_rect(cell), cell,
                    HeaderDownload::Task { phase: CapsulePhase::Network, progress: Some((fraction, label)) },
                    false, unit, 2.25);
            });
            textures.with_frame(&mut output, |_, output| {
                let texts = output.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(text) => Some((s.clip_rect, text)),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(texts.iter().filter(|(_, t)| t.galley.job.text == label).count(),
                    usize::from(show_number), "{label}");
                assert_eq!(texts.iter().any(|(_, t)| t.galley.job.text == icons::DOWNLOAD),
                    show_icon, "{label}");
                assert!(texts.iter().all(|(clip, t)| !t.galley.elided && cell.contains_rect(*clip)
                    && (t.galley.job.text == label || t.galley.job.text == icons::DOWNLOAD)));
                let dot = output.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Circle(dot) if dot.fill == SpPalette::BLUE_10 => Some(dot),
                    _ => None,
                });
                assert_eq!(dot.is_some(), show_dot, "{label}");
                if let Some(dot) = dot {
                    let ink = Rect::from_center_size(dot.center, egui::Vec2::splat(2.0 * dot.radius));
                    assert!(cell.contains_rect(ink));
                }
            });
        }
    }

    #[test]
    fn w13_download_task_capsule_uses_phase_and_only_measured_progress() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0));
        let rect = Rect::from_min_size(pos2(20.0, 10.0), vec2(130.0, 42.0));
        for (phase, expected_icon, shows_amount) in [
            (CapsulePhase::Network, Some(icons::DOWNLOAD), true),
            (CapsulePhase::Disk, Some(icons::DRIVES), true),
            (CapsulePhase::Checking, Some(icons::SEARCH), false),
            (CapsulePhase::Preparing, Some(icons::CLOCK), false),
            (CapsulePhase::Finishing, Some(icons::REFRESH), false),
            (CapsulePhase::Unknown, Some(icons::DOWNLOAD), false),
            (CapsulePhase::Failed, Some(icons::WARNING), false),
            (CapsulePhase::Offline, Some(icons::PLUGS), false),
            (CapsulePhase::Paused, None, false),
        ] {
            for supplied in [None, Some((0.42, "42%"))] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
                    paint_download_capsule(ui.painter(), rect,
                        HeaderDownload::Task { phase, progress: supplied }, false, 1.0);
                });
                textures.finish(&mut out);
                let rendered = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                    _ => None,
                }).collect::<Vec<_>>();
                if let Some(icon) = expected_icon {
                    assert!(rendered.contains(&icon), "phase {phase:?} must paint its own icon");
                } else {
                    assert!(rendered.is_empty(), "paused uses its two pause bars, not telemetry");
                    assert!(out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(_))).count() >= 3);
                }
                assert_eq!(rendered.contains(&"42%"), shows_amount && supplied.is_some(),
                    "phase {phase:?} must never invent or retain an inappropriate amount");
                assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape,
                    egui::Shape::Circle(c) if c.fill == SpPalette::BLUE_10)),
                    phase == CapsulePhase::Network && supplied.is_some(),
                    "only a current network task with measured amount owns the static micro mark");
            }
        }
    }

    #[test]
    fn w50_header_static_warning_and_replay_shapes_have_distinct_bounded_ink() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        for scale in [1.0,1.25,1.5] {
            for width in [380.0,1280.0] {
                let screen=Rect::from_min_size(pos2(9.,11.),vec2(width,400.));
                let l=re5_header_layout_with_activity(screen,scale,Re5Left::Icon,
                    Re5Indicators {recording:true,..Default::default()},false,None,
                    Re5Activity {cloud_sync:true,..Default::default()});
                let cloud_rect=l.live.unwrap().cloud_sync.unwrap();
                let rec_rect=l.recording_rect.unwrap();
                assert!(l.bar_rect.contains_rect(cloud_rect) && l.bar_rect.contains_rect(rec_rect));
                assert!(cloud_rect.right()<=rec_rect.left());
                for (cloud,high_contrast,ink) in [
                    (HeaderCloud::Conflict,false,SpPalette::AMBER),
                    (HeaderCloud::Failed,false,SpPalette::DANGER),
                    (HeaderCloud::Conflict,true,SpPalette::HIGH_EMPHASIS),
                    (HeaderCloud::Failed,true,SpPalette::HIGH_EMPHASIS),
                ] {
                    let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                        let activity = paint_header_activity_badges(ui.painter(),&l,cloud,false,1.,true,high_contrast);
                        assert!(activity.cloud.is_some());
                        assert!(!activity.pending_visible);
                        paint_recording_indicator(&ui.painter().with_clip_rect(rec_rect),rec_rect,
                            l.status_unit,HeaderRecording::BackgroundReplay);
                    });
                    textures.finish(&mut out);
                    assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::LineSegment {stroke,..}
                        if stroke.color==ink && cloud_rect.expand(0.01).contains_rect(s.clip_rect))));
                    assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::LineSegment {stroke,..}
                        if stroke.color==SpPalette::BLUE_10 && rec_rect.expand(0.01).contains_rect(s.clip_rect))));
                    assert!(!out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Circle(c)
                        if c.fill==SpPalette::DESTRUCTIVE_RED)));
                }
            }
        }
    }

    #[test]
    fn w51_pending_header_badges_only_wake_for_drawn_ink() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(12.375, 5.125), vec2(720.5, 360.0));
        let layout = re5_header_layout_with_activity(screen, 1.42, Re5Left::Icon,
            Re5Indicators { download: true, recording: true, battery: true,
                bluetooth: true, bell: true, ..Default::default() }, true, None,
            Re5Activity { cloud_sync: true, recording_save: true, ..Default::default() });
        let live = layout.live.unwrap();
        let cloud = live.cloud_sync.unwrap();
        let save = live.recording_save.unwrap();
        for (clip, count) in [(cloud.union(save), 2), (save, 1), (cloud, 1),
            (Rect::from_center_size(cloud.center(), vec2(0.01, 0.01)), 0),
            (Rect::from_center_size(save.center(), vec2(0.01, 0.01)), 0)]
        {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let wake = paint_header_activity_badges(&ui.painter().with_clip_rect(clip),
                    &layout, HeaderCloud::Syncing, true, 1.0, true, false);
                assert_eq!(wake.pending_visible, count != 0);
            });
            textures.finish(&mut out);
            let drawn = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == icons::REFRESH || t.galley.job.text == icons::CLOCK)).count();
            assert_eq!(drawn, count);
        }
    }

    #[test]
    fn w51_height_capped_footer_keeps_complete_keys_but_rejects_real_clips() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let prompts = [
            FooterPrompt { glyph: SteamGlyph::KeyCap("Shift + Tab"), label: "Systemeinstellungen",
                align_left: true, flashed: false, hint_index: 12 },
            FooterPrompt { glyph: SteamGlyph::KeyCap("Enter"), label: "Auswahl bestätigen",
                align_left: false, flashed: true, hint_index: 7 },
        ];
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let view = Rect::from_min_size(pos2(8.375, 7.625), vec2(1152.0, 128.0) * scale);
            let h = standard_launcher_footer_height(view, scale);
            let bar = Rect::from_min_max(pos2(view.left(), view.bottom() - h), view.max);
            let mut draw = |clip: Rect| {
                let mut hits = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    hits = paint_footer_chrome_with_text(&ui.painter().with_clip_rect(clip), bar,
                        &prompts, GlyphFamily::Keyboard, scale, false, false, Some(PageChrome::Settings),
                        None, 1.0);
                });
                textures.finish(&mut out);
                (hits, out.shapes)
            };
            let (hits, shapes) = draw(view);
            assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), [12, 7]);
            assert!(hits[0].1.right() < hits[1].1.left());
            for ((_, target), prompt) in hits.iter().zip(&prompts) {
                assert!(bar.contains_rect(*target));
                let caption = prompt.label.to_uppercase();
                let SteamGlyph::KeyCap(cap) = prompt.glyph else { unreachable!() };
                for expected in [cap, caption.as_str()] {
                    assert!(shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                        if t.galley.job.text == expected && !t.galley.elided
                        && target.contains(t.visual_bounding_rect().center())
                        && shape.clip_rect.expand(0.51).contains_rect(t.visual_bounding_rect()))),
                        "{expected} at {scale}");
                }
            }
            let (partial, _) = draw(view.with_max_x(hits[1].1.center().x));
            assert_eq!(partial.iter().map(|h| h.0).collect::<Vec<_>>(), [12]);
            assert!(draw(view.with_max_y(bar.center().y)).0.is_empty());
        }
        // Non-unified (high-contrast / in-game / standalone) height-capped bars
        // must also fit glyph_scale to bar.height() instead of dropping all hits.
        for (scale, text_factor) in [(1.42_f32, 1.0_f32), (1.42, 1.5), (1.5, 1.5)] {
            let view = Rect::from_min_size(pos2(8.375, 7.625), vec2(1152.0, 128.0));
            let h = footer_height(view, scale);
            assert!(h < SpMetrics::FOOTER_GLYPH_HEIGHT * scale);
            let bar = Rect::from_min_max(pos2(view.left(), view.bottom() - h), view.max);
            let mut draw_hc = |clip: Rect| {
                let mut hits = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    hits = paint_footer_chrome_with_text(
                        &ui.painter().with_clip_rect(clip), bar, &prompts, GlyphFamily::Keyboard,
                        scale, true, false, ChromeAppearance::from(None), None, text_factor,
                    );
                });
                textures.finish(&mut out);
                (hits, out.shapes)
            };
            let (hits, shapes) = draw_hc(view);
            assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), [12, 7]);
            assert!(hits.iter().all(|(_, r)| bar.contains_rect(*r)));
            assert!(hits[0].1.right() < hits[1].1.left());
            for ((_, target), prompt) in hits.iter().zip(&prompts) {
                let caption = prompt.label.to_uppercase();
                assert!(shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.job.text == caption
                        && t.galley.rows[0].row.glyphs.iter().any(|g| g.chr.is_alphabetic())
                        && target.contains(t.visual_bounding_rect().center())
                        && bar.expand(0.51).contains_rect(t.visual_bounding_rect()))),
                    "high-contrast capped {caption} at {scale}/{text_factor}");
            }
            assert!(draw_hc(view.with_max_y(bar.center().y)).0.is_empty());
        }
    }

    #[test]
    fn w36_long_locale_keeps_face_keys_linked_to_their_own_visible_targets() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let prompts = [
            FooterPrompt { glyph: SteamGlyph::FaceConfirm, label: "Auswahl bestätigen",
                align_left: false, flashed: false, hint_index: 11 },
            FooterPrompt { glyph: SteamGlyph::Steam, label: "Systemeinstellungen und Bedienungshinweise öffnen",
                align_left: true, flashed: false, hint_index: 29 },
            FooterPrompt { glyph: SteamGlyph::Menu, label: "Erweiterte Sortieroptionen für diese Ansicht anzeigen",
                align_left: false, flashed: false, hint_index: 3 },
            FooterPrompt { glyph: SteamGlyph::FaceBack, label: "Zurück zur Übersicht",
                align_left: false, flashed: false, hint_index: 19 },
        ];
        // At 560 the navigation labels can exhaust the whole text budget.
        // Also force the intermediate case: both face labels fit in full but
        // neither contextual caption fits, including at 100% text size.
        for width in [560.0, 1100.0] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 320.0));
            let bar = Rect::from_min_size(pos2(0.0, 250.0), vec2(width, 70.0));
            for pct in [100_u8, 125, 142, 150] {
                let mut draw = |clip: Rect| {
                    let mut hits = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                        hits = paint_footer_chrome_with_text(
                            &ui.painter().with_clip_rect(clip), bar, &prompts, GlyphFamily::Xbox,
                            1.35, false, false, Some(PageChrome::Library), None, f32::from(pct) / 100.0,
                        );
                    });
                    textures.finish(&mut out);
                    (hits, out.shapes)
                };
                let (hits, shapes) = draw(view);
                let hit = |id| hits.iter().find(|(index, _)| *index == id).unwrap().1;
                let select = hit(11);
                let back = hit(19);
                assert!(select.right() < back.left());
                assert!(hits.iter().all(|(_, r)| bar.contains_rect(*r)));
                assert!(hits.windows(2).all(|r| r[0].1.right() <= r[1].1.left()));
                for (target, key, prompt) in [(select, "A", &prompts[0]), (back, "B", &prompts[3])] {
                    assert!(shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                        if t.galley.job.text == key && target.contains(t.visual_bounding_rect().center()))));
                    let caption = prompt.label.to_uppercase();
                    assert!(shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                        if t.galley.job.text == caption
                            && (width == 560.0 || !t.galley.elided)
                            && t.galley.rows[0].row.glyphs.iter().any(|g| g.chr.is_alphabetic())
                            && target.contains(t.visual_bounding_rect().center())
                            && s.clip_rect.expand(0.51).contains_rect(t.visual_bounding_rect()))),
                        "{key} caption at {width}/{pct}");
                }
                if width == 1100.0 {
                    assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), [29, 11, 3, 19]);
                    for (id, prefix) in [(29, "SYSTEMEINSTELLUNGEN"), (3, "ERWEITERTE SORTIEROPTIONEN")] {
                        let target = hit(id);
                        assert!(shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                            if t.galley.elided && t.galley.job.text.starts_with(prefix)
                                && t.galley.rows[0].row.glyphs.iter().any(|g| g.chr.is_alphabetic())
                                && t.galley.rows[0].row.glyphs.iter().any(|g| g.chr == '…')
                                && target.contains(t.visual_bounding_rect().center())
                                && s.clip_rect.expand(0.51).contains_rect(t.visual_bounding_rect()))),
                            "{prefix} needs a visible elided prefix in hint {id} at {pct}");
                    }
                }
                // Same physical slots, but a real root/viewport clip cannot make
                // a partial-action release actionable.
                let (clipped, _) = draw(view.with_max_x(select.center().x));
                assert!(!clipped.iter().any(|(id, _)| *id == 11 || *id == 19));
            }
        }
        // Long keycap chords + localized labels under tight width at 1.42x and 150% text:
        // fold optional keycaps before losing readable Confirm/Back hits.
        let key_prompts = [
            FooterPrompt { glyph: SteamGlyph::KeyCap("Shift + Tab"), label: "Systemeinstellungen",
                align_left: true, flashed: false, hint_index: 1 },
            FooterPrompt { glyph: SteamGlyph::KeyCap("Backspace"), label: "Inhalte entfernen",
                align_left: false, flashed: false, hint_index: 2 },
            FooterPrompt { glyph: SteamGlyph::key_chord("Shift+Ctrl+K").unwrap(), label: "Sortieren nach",
                align_left: false, flashed: false, hint_index: 3 },
            FooterPrompt { glyph: SteamGlyph::KeyCap("Enter"), label: "Auswahl bestätigen",
                align_left: false, flashed: false, hint_index: 4 },
            FooterPrompt { glyph: SteamGlyph::KeyCap("Esc"), label: "Zurück",
                align_left: false, flashed: false, hint_index: 5 },
        ];
        let tight = Rect::from_min_size(Pos2::ZERO, vec2(580.0, 320.0));
        let tight_bar = Rect::from_min_size(pos2(0.0, 250.0), vec2(580.0, 70.0));
        let mut tight_hits = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(tight), ..Default::default() }, |ui| {
            tight_hits = paint_footer_chrome_with_text(
                ui.painter(), tight_bar, &key_prompts, GlyphFamily::Keyboard,
                1.42, false, false, Some(PageChrome::Library), None, 1.5,
            );
        });
        textures.finish(&mut out);
        let confirm = tight_hits.iter().find(|(id, _)| *id == 4).expect("Enter Confirm hit").1;
        let back = tight_hits.iter().find(|(id, _)| *id == 5).expect("Esc Back hit").1;
        assert!(confirm.right() <= back.left());
        assert!(tight_hits.iter().all(|(_, r)| tight_bar.contains_rect(*r)));
        for (target, label) in [(confirm, "AUSWAHL BESTÄTIGEN"), (back, "ZURÜCK")] {
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == label
                    && t.galley.rows[0].row.glyphs.iter().any(|g| g.chr.is_alphabetic())
                    && target.contains(t.visual_bounding_rect().center())
                    && tight_bar.expand(0.51).contains_rect(t.visual_bounding_rect()))),
                "long-keycap tight footer lost readable {label}");
        }
    }

    #[test]
    fn m30zo_long_keycaps_and_high_contrast_footer_retain_confirm_back_hits() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let ctx_handle = ctx.clone();

        let locales: [(&str, [&str; 5]); 3] = [
            ("zh-CN", ["菜单", "删除筛选条件", "排序方式选项", "确认选择", "返回"]),
            ("de", ["Systemeinstellungen", "Eintrag entfernen", "Sortieren nach", "Auswahl bestätigen", "Zurück"]),
            ("ru", ["Системное меню", "Удалить запись", "Сортировка списка", "Выбрать элемент", "Назад"]),
        ];
        let chord = SteamGlyph::key_chord("Shift+Ctrl+K").expect("valid key chord");

        for (locale, labels) in locales {
            for family in [GlyphFamily::SteamDeck, GlyphFamily::Xbox, GlyphFamily::Keyboard] {
                let (g_menu, g_opt1, g_opt2, g_confirm, g_back) = if family == GlyphFamily::Keyboard {
                    (
                        SteamGlyph::KeyCap("Shift + Tab"),
                        SteamGlyph::KeyCap("Backspace"),
                        chord,
                        SteamGlyph::KeyCap("Enter"),
                        SteamGlyph::KeyCap("Esc"),
                    )
                } else {
                    (
                        SteamGlyph::Steam,
                        SteamGlyph::Menu,
                        SteamGlyph::QuickAccess,
                        SteamGlyph::FaceConfirm,
                        SteamGlyph::FaceBack,
                    )
                };
                let prompts = [
                    FooterPrompt { glyph: g_menu, label: labels[0], align_left: true, flashed: false, hint_index: 10 },
                    FooterPrompt { glyph: g_opt1, label: labels[1], align_left: false, flashed: false, hint_index: 20 },
                    FooterPrompt { glyph: g_opt2, label: labels[2], align_left: false, flashed: false, hint_index: 30 },
                    FooterPrompt { glyph: g_confirm, label: labels[3], align_left: false, flashed: false, hint_index: 40 },
                    FooterPrompt { glyph: g_back, label: labels[4], align_left: false, flashed: false, hint_index: 50 },
                ];

                for (mode, opaque, view_size, bar_h) in [
                    (ChromeAppearance::from(Some(PageChrome::Library)), false, vec2(620.0, 360.0), 70.0),
                    (ChromeAppearance::from(Some(PageChrome::Library)), false, vec2(1353.5, 761.0), 59.0),
                    // High-contrast / !unified short viewport where bar_h < 25 * scale.
                    (ChromeAppearance::from(None), true, vec2(680.0, 128.0), 32.0),
                    (ChromeAppearance::from(None), true, vec2(1152.0, 120.0), 30.0),
                ] {
                    let view = Rect::from_min_size(Pos2::ZERO, view_size);
                    let bar = Rect::from_min_max(pos2(0.0, view.bottom() - bar_h), view.max);
                    for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                        for text_factor in [1.0_f32, 1.25, 1.5] {
                            let mut hits = Vec::new();
                            let mut out = ctx_handle.run_ui(
                                egui::RawInput { screen_rect: Some(view), ..Default::default() },
                                |ui| {
                                    hits = paint_footer_chrome_with_text(
                                        ui.painter(), bar, &prompts, family, scale, opaque,
                                        false, mode, None, text_factor,
                                    );
                                },
                            );
                            textures.finish(&mut out);

                            assert!(!hits.is_empty(), "{locale}/{family:?} s={scale} tf={text_factor} h={bar_h}");
                            let confirm = hits.iter().find(|(id, _)| *id == 40)
                                .unwrap_or_else(|| panic!("missing Confirm hit: {locale}/{family:?} s={scale} tf={text_factor} h={bar_h}")).1;
                            let back = hits.iter().find(|(id, _)| *id == 50)
                                .unwrap_or_else(|| panic!("missing Back hit: {locale}/{family:?} s={scale} tf={text_factor} h={bar_h}")).1;
                            assert!(confirm.right() <= back.left() + 0.01);
                            assert!(hits.iter().all(|(_, r)| r.is_positive() && bar.contains_rect(*r)));
                            assert!(hits.windows(2).all(|pair| pair[0].1.right() <= pair[1].1.left() + 0.01));

                            for (target, raw_label) in [(confirm, labels[3]), (back, labels[4])] {
                                let upper = raw_label.to_uppercase();
                                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                                    if t.galley.job.text == upper
                                        && t.galley.rows.first().is_some_and(|row| row.row.glyphs.iter()
                                            .any(|g| !g.chr.is_whitespace() && g.chr != '…'))
                                        && target.contains(t.visual_bounding_rect().center())
                                        && bar.expand(0.51).contains_rect(t.visual_bounding_rect())
                                        && s.clip_rect.expand(0.51).contains_rect(t.visual_bounding_rect()))),
                                    "unreadable/clipped {upper} at {locale}/{family:?} s={scale} tf={text_factor} h={bar_h}");
                            }
                            // Verify every emitted text shape stays finite, vertically within bar,
                            // and clips all painted ink strictly inside bar.
                            for s in &out.shapes {
                                if let egui::Shape::Text(t) = &s.shape {
                                    let b = t.visual_bounding_rect();
                                    assert!(b.min.x.is_finite() && b.min.y.is_finite()
                                        && b.max.x.is_finite() && b.max.y.is_finite());
                                    assert!(
                                        b.top() >= bar.top() - 0.51 && b.bottom() <= bar.bottom() + 0.51
                                            && bar.expand(0.51).contains_rect(s.clip_rect)
                                            && bar.expand(0.51).contains_rect(b.intersect(s.clip_rect)),
                                        "ink escaped bar at {locale}/{family:?} s={scale} tf={text_factor} h={bar_h}: {b:?} clip={:?} vs {bar:?}",
                                        s.clip_rect
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // KeyCap/KeyChord padding scales with constrained height (independent of unclamped scale),
        // and non-finite mesh_bounds produce finite bounds with zero NaN.
        let view = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 200.0));
        let mut out = ctx_handle.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let p = ui.painter();
            for glyph in [SteamGlyph::KeyCap("Shift + Tab"), SteamGlyph::KeyCap("Backspace"), chord] {
                let w_low_s = glyphs::measure_glyph(p, glyph, GlyphFamily::Keyboard, 18.0, 1.0);
                let w_high_s = glyphs::measure_glyph(p, glyph, GlyphFamily::Keyboard, 18.0, 2.5);
                let w_tall = glyphs::measure_glyph(p, glyph, GlyphFamily::Keyboard, 25.0, 2.5);
                assert!((w_low_s - w_high_s).abs() < 1e-3,
                    "height-constrained {glyph:?} width must not inflate with unclamped scale");
                assert!(w_low_s < w_tall, "shorter {glyph:?} must measure narrower than full height");
            }
            // Whitespace-only label has Rect::NOTHING mesh_bounds in epaint.
            let ws_w = glyphs::measure_prompt_item(p, SteamGlyph::KeyCap("Shift + Tab"), "   ", GlyphFamily::Keyboard, 1.42);
            assert!(ws_w.is_finite() && ws_w > 0.0);
            let ws_rect = glyphs::paint_prompt_item(
                p, pos2(16.0, 40.0), SteamGlyph::KeyCap("Shift + Tab"), "   ",
                GlyphFamily::Keyboard, GlyphStyle::FooterLight, 1.42,
            );
            assert!(primitives::rect_is_finite(ws_rect));
        });
        textures.finish(&mut out);

        // Explicit non-finite mesh_bounds / size guard yields zero NaN or Inf.
        for bad_mesh in [
            Rect::NOTHING,
            Rect::from_min_max(pos2(f32::NAN, 0.0), pos2(12.0, 12.0)),
            Rect::from_min_max(pos2(0.0, f32::NEG_INFINITY), pos2(f32::INFINITY, 12.0)),
        ] {
            let r = glyphs::bounded_label_rect(vec2(48.0, 18.0), bad_mesh);
            assert!(primitives::rect_is_finite(r));
            assert_eq!(r, Rect::from_min_size(Pos2::ZERO, vec2(48.0, 18.0)));
        }
        let bad_size = glyphs::bounded_label_rect(vec2(f32::NAN, -1.0), Rect::NOTHING);
        assert!(bad_size.min.x.is_finite() && bad_size.min.y.is_finite()
            && bad_size.max.x.is_finite() && bad_size.max.y.is_finite());

        // Preserve existing SteamDeck text pill and native controller family mappings.
        let deck_mode = ChromeAppearance::from(Some(PageChrome::Home));
        assert_eq!(footer_glyph(SteamGlyph::Steam, GlyphFamily::SteamDeck, deck_mode, false), SteamGlyph::Steam);
        assert_eq!(footer_glyph(SteamGlyph::Steam, GlyphFamily::Xbox, deck_mode, false), SteamGlyph::XboxGuide);
        assert_eq!(footer_glyph(SteamGlyph::Steam, GlyphFamily::PlayStation, deck_mode, false), SteamGlyph::Steam);
        assert_eq!(footer_glyph(SteamGlyph::Steam, GlyphFamily::Nintendo, deck_mode, false), SteamGlyph::Steam);
    }

    #[test]
    fn w12_footer_galley_uses_six_text_sizes_and_its_measured_slots() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::install_chrome_footer_test_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 300.0));
        let bar = Rect::from_min_size(pos2(0.0, 240.0), vec2(800.0, 60.0));
        let prompts = [
            FooterPrompt { glyph: SteamGlyph::Steam, label: "Menu", align_left: true,
                flashed: false, hint_index: 0 },
            FooterPrompt { glyph: SteamGlyph::FaceConfirm, label: "Long action label", align_left: false,
                flashed: false, hint_index: 1 },
        ];
        let mut last_w = 0.0;
        let mut last_font = 0.0;
        for pct in [100_u8, 110, 120, 130, 140, 150] {
            let factor = f32::from(pct) / 100.0;
            let mut slots = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                slots = paint_footer_chrome_with_text(ui.painter(), bar, &prompts, GlyphFamily::Xbox,
                    1.0, false, false, None, None, factor);
            });
            textures.finish(&mut output);
            assert_eq!(slots.iter().map(|s| s.0).collect::<Vec<_>>(), [0, 1]);
            let slot = slots[1].1;
            assert!(bar.contains_rect(slot));
            assert!(!slot.intersects(slots[0].1));
            assert!(slot.width() > last_w);
            last_w = slot.width();
            let font = output.shapes.iter().find_map(|s| {
                let egui::Shape::Text(text) = &s.shape else { return None; };
                (text.galley.job.text == "LONG ACTION LABEL").then(||
                    text.galley.job.sections[0].format.font_id.size)
            }).expect("live footer label uses its measured galley");
            assert!(font > last_font);
            last_font = font;
        }
    }


    #[test]
    fn w52ch_settled_footer_repaints_the_supplied_family_and_keeps_protected_ink() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.entry(w::font_bold(12.0).family).or_insert(fallback);
        ctx.set_fonts(fonts);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.0));
        let bar = Rect::from_min_max(pos2(0.0, 721.0), screen.max);
        let mut draw = |mode, opaque, family, menu, confirm, contrast| {
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), contrast));
            let prompts = [
                FooterPrompt { glyph: confirm, label: "", align_left: false, flashed: false, hint_index: 31 },
                FooterPrompt { glyph: menu, label: "", align_left: true, flashed: false, hint_index: 17 },
            ];
            let mut hits = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                hits = paint_footer_chrome_with_material(
                    ui.painter(), bar, &prompts, family, 1.0, opaque, false, mode, None,
                );
            });
            textures.finish(&mut out);
            assert_eq!(hits.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [17, 31]);
            assert!(hits.iter().all(|(_, rect)| rect.is_positive() && bar.contains_rect(*rect)));
            assert!(hits[0].1.right() < hits[1].1.left());
            (hits, out.shapes)
        };
        let text_in = |shapes: &[egui::epaint::ClippedShape], rect: Rect, expected: &str| {
            shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if rect.contains(t.visual_bounding_rect().center()) && t.galley.job.text == expected))
        };
        for (mode, opaque) in [
            (Some(PageChrome::Library).into(), false),
            (Some(PageChrome::Community).into(), false),
            (ChromeAppearance::ordinary_launcher_qam(), true),
        ] {
            for (family, expected_menu, expected_confirm) in [
                (GlyphFamily::SteamDeck, Some("STEAM"), Some("A")),
                (GlyphFamily::Xbox, None, Some("A")),
                (GlyphFamily::PlayStation, Some("PS"), None),
                (GlyphFamily::Nintendo, Some("HOME"), Some("B")),
                (GlyphFamily::Keyboard, Some("Home"), Some("Enter")),
            ] {
                let (menu, confirm) = if family == GlyphFamily::Keyboard {
                    (SteamGlyph::KeyCap("Home"), SteamGlyph::KeyCap("Enter"))
                } else {
                    (SteamGlyph::Steam, SteamGlyph::FaceConfirm)
                };
                let (hits, shapes) = draw(mode, opaque, family, menu, confirm, false);
                for label in ["STEAM", "PS", "HOME", "Home"] {
                    assert_eq!(text_in(&shapes, hits[0].1, label), expected_menu == Some(label), "{family:?}");
                }
                if let Some(label) = expected_confirm {
                    assert!(text_in(&shapes, hits[1].1, label), "{family:?}");
                }
                if family == GlyphFamily::Xbox {
                    assert_eq!(shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Path(path)
                        if !path.closed && path.points.len() == 5
                            && path.points.iter().all(|point| hits[0].1.contains(*point)))).count(), 2);
                }
            }
        }
        // The caller keeps covered/protected routes out of native Chrome.
        let (hits, shapes) = draw(ChromeAppearance::from(None), true, GlyphFamily::Keyboard,
            SteamGlyph::KeyCap("Home"), SteamGlyph::KeyCap("Enter"), true);
        assert!(text_in(&shapes, hits[0].1, "Home") && text_in(&shapes, hits[1].1, "Enter"));
        assert!(shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == bar && r.fill == SpPalette::FOOTER_QAM_BG)));
    }
    #[test]
    fn only_an_uncovered_home_can_use_recorded_same_pass_news() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_max(pos2(0.0,0.0),pos2(200.0,160.0));
        let bar=Rect::from_min_max(pos2(0.0,120.0),pos2(200.0,160.0));
        let mut frame=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui| {
            let p=ui.painter();
            assert!(!eligible_footer_backdrop(true,p,bar));
            let art=bar.shrink(2.0);
            assert!(home_scene_paint::paint_news_art(p,art,egui::TextureId::Managed(19),vec2(100.0,100.0)));
            assert!(eligible_footer_backdrop(true,p,bar));
            assert!(!eligible_footer_backdrop(false,p,bar));
        });
        textures.finish(&mut frame);
    }

    #[test]
    fn w52_settings_chrome_footer_uses_painted_split_and_tall_real_aperture() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 980.0), screen.max);
        let body = Rect::from_min_max(pos2(0.0, 85.0), pos2(screen.right(), bar.top()));
        let (rail, pane) = settings_paint::columns(body, 527.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            settings_paint::paint_settings_body_columns(ui.painter(), rail, pane);
            let _ = paint_footer_chrome_with_text(ui.painter(), bar, &[], GlyphFamily::Keyboard,
                2.07, false, false, Some(PageChrome::Settings), None, 1.5);
        });
        textures.finish(&mut out);
        // Previously s alone gave x497 and 100pt > 80 skipped the blur.
        let (fr, fp) = settings_paint::columns(bar, rail.width());
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::PROPERTIES_NAV_BG && r.rect == fr)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::PROPERTIES_CONTENT_BG && r.rect == fp)));
        let blur = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Mesh(m) if m.vertices.len() == 50 => Some((m, s.clip_rect)),
            _ => None,
        }).expect("real tall footer seam mesh");
        assert!(blur.0.vertices.iter().any(|v| v.pos.y == bar.top()));
        assert!(blur.0.vertices.iter().any(|v| v.pos.y == bar.bottom()));
        assert!(bar.expand(0.01).contains_rect(blur.1));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::BAR_TRANSLUCENT_BG && r.rect == bar)));
    }

    #[test]
    fn w91_b1_settings_footer_blends_rgba_05_over_two_column_backdrop_with_4stop_hairline() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.0));
        let bar = Rect::from_min_max(pos2(0.0, 719.5), screen.max);
        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(1.42);
        let mut out = ctx.run_ui(input, |ui| {
            let _ = paint_footer_chrome_with_material(
                ui.painter(),
                bar,
                &[],
                GlyphFamily::Keyboard,
                1.0,
                false,
                false,
                Some(PageChrome::Settings),
                None,
            );
        });
        textures.finish(&mut out);
        // Order: two-column Settings base (#2B2D33 rail | #1A1C21 pane), then
        // rgba(0,0,0,0.5) translucent fill, then 4-stop (8-vertex) 1px top hairline.
        let rail_idx = out.shapes.iter().position(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::PROPERTIES_NAV_BG && r.rect.left() == 0.0
        )).expect("Settings footer rail backdrop");
        let pane_idx = out.shapes.iter().position(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::PROPERTIES_CONTENT_BG && r.rect.right() == screen.right()
        )).expect("Settings footer pane backdrop");
        let scrim_idx = out.shapes.iter().position(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::BAR_TRANSLUCENT_BG
                && (r.rect.top() * 1.42 - 1022.0).abs() < 0.01
        )).expect("translucent rgba(0,0,0,0.5) footer scrim snapped to y=1022");
        let hairline_idx = out.shapes.iter().position(|s| matches!(&s.shape,
            egui::Shape::Mesh(m) if m.vertices.len() == 8
                && m.vertices[0].color == Color32::TRANSPARENT
                && m.vertices[2].color == SpPalette::FOOTER_TOP_HAIRLINE
                && m.vertices[4].color == SpPalette::FOOTER_TOP_HAIRLINE
                && m.vertices[6].color == Color32::TRANSPARENT
        )).expect("4-stop 25%..75% top hairline mesh");
        assert!(rail_idx < scrim_idx && pane_idx < scrim_idx && scrim_idx < hairline_idx);
    }

    #[test]
    fn w91_b1_top_bar_right_cluster_matches_steamos_cells_without_wattage() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1352.1127, 760.5634));
        let layout = compute_top_bar_layout(
            screen,
            1.0,
            false,
            false,
            false,
            true,
            Some(PageChrome::Detail),
        );
        // Official SteamOS cell widths: 86 clock, 48 battery, 38 wifi, 38 bell, 32 avatar.
        assert!((layout.clock_rect.width() - 86.0).abs() < 0.01);
        assert!((layout.battery_rect.unwrap().width() - 48.0).abs() < 0.01);
        assert!((layout.wifi_rect.width() - 38.0).abs() < 0.01);
        assert!((layout.bell_rect.width() - 38.0).abs() < 0.01);
        assert!((layout.avatar_rect.width() - 32.0).abs() < 0.01);
        // Physical 1080p centers match SteamOS goldens within ~1.5px.
        let px = |x: f32| x * 1.42;
        assert!((px(layout.clock_rect.center().x) - 1773.0).abs() < 2.0);
        assert!((px(layout.battery_rect.unwrap().center().x) - 1676.5).abs() < 2.0);
        assert!((px(layout.wifi_rect.center().x) - 1616.5).abs() < 2.0);
        assert!((px(layout.bell_rect.center().x) - 1562.5).abs() < 2.0);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.entry(w::font_medium(16.0).family).or_insert(fallback);
        ctx.set_fonts(fonts);
        let state = TopBarState {
            bg_opacity: 0.0,
            opaque: false,
            page_title: None,
            search_focused: false,
            home_edge_search: false,
            search_placeholder: "",
            download_summary: None,
            download_focused: false,
            unread_notifications: 1,
            bell_focused: false,
            recording: HeaderRecording::Stopped,
            bluetooth: HeaderBluetooth::Hidden,
            wifi_strength: Some(4),
            battery_percent: Some(85),
            battery_charging: true,
            clock_text: "2:37 AM",
            avatar_initials: "A",
            presence: UserPresence::Online,
            avatar_focused: false,
            skip_avatar_fill: false,
        };
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_top_bar_with_home_marks(ui.painter(), &layout, &state, Some(PageChrome::Detail), None),
        );
        textures.finish(&mut out);
        // Zero wattage or percentage text anywhere in normal top bar.
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.job.text.contains('W') || t.galley.job.text.contains('%')
        )));
        // Clock preserves full "2:37 AM" un-elided.
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.job.text == "2:37 AM" && !t.galley.elided
        )));
        // Wi-Fi paints quarter-circle wedge mesh + 3 concentric 9-point arcs.
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Mesh(m) if m.vertices.len() == 10
                && m.vertices.iter().all(|v| layout.wifi_rect.contains(v.pos))
        )));
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            egui::Shape::Path(path) if !path.closed && path.points.len() == 9
                && path.points.iter().all(|pt| layout.wifi_rect.contains(*pt))
        )).count(), 3);
    }

    #[test]
    fn w92_b5_decky_subpage_and_file_picker_appearance_keeps_modern_chrome_no_wattage() {
        // Shared painter contract for QAM Decky plugin subpages & native file pickers:
        // ChromeAppearance::ordinary_launcher_qam() must emit fan Wi-Fi, solid bell,
        // bright white clock, green charging lightning battery (ZERO wattage), and
        // dynamic bottom-left Menu prompt switching across controller families.
        let mode = ChromeAppearance::ordinary_launcher_qam();
        assert!(mode.unified_footer());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let scale = steam_launcher_css_scale(screen, 1.7665, 1.0);
        let layout = compute_top_bar_layout(screen, scale, false, false, false, true, mode);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(16.0).family, w::font_bold(12.0).family] {
            fonts.families.entry(family).or_insert_with(|| fallback.clone());
        }
        ctx.set_fonts(fonts);

        let state = TopBarState {
            bg_opacity: 1.0,
            opaque: true,
            page_title: None,
            search_focused: false,
            home_edge_search: false,
            search_placeholder: "",
            download_summary: None,
            download_focused: false,
            unread_notifications: 1,
            bell_focused: false,
            recording: HeaderRecording::Stopped,
            bluetooth: HeaderBluetooth::Hidden,
            wifi_strength: Some(4),
            battery_percent: Some(88),
            battery_charging: true,
            clock_text: "02:35",
            avatar_initials: "A",
            presence: UserPresence::Online,
            avatar_focused: false,
            skip_avatar_fill: false,
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_top_bar_with_home_marks(ui.painter(), &layout, &state, mode, None);
        });
        textures.finish(&mut out);

        // Fan Wi-Fi (10-vertex wedge mesh + 3 concentric 9-point arcs), NOT legacy 4 bars.
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(m)
            if m.vertices.len() == 10 && m.vertices.iter().all(|v| layout.wifi_rect.contains(v.pos)))));
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Path(path)
            if !path.closed && path.points.len() == 9
                && path.points.iter().all(|pt| layout.wifi_rect.contains(*pt)))).count(), 3);
        // Solid SteamOS bell (no hollow Phosphor BELL glyph fallback).
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Path(path)
            if path.closed && path.fill == SpPalette::HIGH_EMPHASIS
                && path.points.iter().all(|pt| layout.bell_rect.contains(*pt)))));
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == icons::BELL)));
        // Green charging battery + white lightning bolt, ZERO wattage or % text.
        let bat = layout.battery_rect.unwrap();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.fill == SpPalette::PLAY_GREEN && bat.contains_rect(r.rect))));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(m)
            if m.vertices.len() == 6 && m.vertices.iter().all(|v| bat.contains(v.pos)))));
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text.contains('W') || t.galley.job.text.contains('%'))));
        // Bright white un-elided clock.
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == "02:35" && !t.galley.elided)));

        // Dynamic bottom-left Menu glyph switching (NEVER hardcode STEAM pill).
        for (family, expected) in [
            (GlyphFamily::SteamDeck, SteamGlyph::Steam),
            (GlyphFamily::Xbox, SteamGlyph::XboxGuide),
            (GlyphFamily::PlayStation, SteamGlyph::Steam),
            (GlyphFamily::Nintendo, SteamGlyph::Steam),
            (GlyphFamily::Keyboard, SteamGlyph::KeyCap("Home")),
        ] {
            let menu = if family == GlyphFamily::Keyboard {
                SteamGlyph::KeyCap("Home")
            } else {
                SteamGlyph::Steam
            };
            assert_eq!(footer_glyph(menu, family, mode, false), expected);
        }
    }
}

#[cfg(test)]
#[test]
fn steam_search_placeholder_uses_css_style_at_every_scale() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    for css in [0.8, 1.0, 1.42, 2.0] {
        for text in ["Search for games or profiles...", "搜索游戏或个人资料……"] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 80.0));
            let bar = Rect::from_min_size(Pos2::ZERO, vec2(540.0 * css, 40.0 * css));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_steam_search_placeholder(ui.painter(), bar, 42.0 * css, text, css, SpPalette::GREYNEUTRAL_11);
            });
            textures.finish(&mut out);
            let ink = out.shapes.iter().find_map(|x| match &x.shape {
                egui::Shape::Text(t) if t.galley.job.text == text => Some(t),
                _ => None,
            }).expect("placeholder text");
            let f = &ink.galley.job.sections[0].format;
            assert!(f.italics);
            assert_eq!(f.font_id, w::font(16.0 * css));
            assert_eq!(f.extra_letter_spacing, 0.0);
            assert_eq!(f.color, SpPalette::GREYNEUTRAL_11);
            assert!((ink.pos.x - 42.0 * css).abs() < 0.001);
        }
    }
}

#[cfg(test)]
#[test]
fn w11_dense_header_keeps_geometry_and_battery_text_separate() {
    let flags = Re5Indicators { controller: true, download: true, settings: true, support: true,
        bell: true, chat: true, recording: true, party: true, bluetooth: true, battery: true, avatar: true };
    for (width, scale) in [(366.0, 1.42), (366.0, 0.85), (366.0, 1.0), (366.0, 1.25),
        (366.0, 1.5), (420.0, 2.0), (720.0, 1.5)] {
        let screen = Rect::from_min_size(pos2(13.0, 4.0), vec2(width, 280.0));
        let l = re5_header_layout_with_battery_text(screen, scale, Re5Left::Icon, flags, true);
        let c = l.live.unwrap();
        let avatar = c.avatar_hit.unwrap();
        let targets = [l.search_rect, l.download_rect.unwrap(), c.settings.unwrap(), l.bell_rect,
            c.party.unwrap(), l.wifi_rect, l.battery_rect.unwrap(), l.avatar_rect];
        assert!(c.battery_text);
        assert!(targets.iter().all(|r| r.is_positive() && l.bar_rect.contains_rect(*r)));
        assert!(targets.windows(2).all(|rs| rs[0].right() <= rs[1].left()));
        assert!(targets[..7].iter().all(|r| r.width() >= 30.0),
            "width={width} scale={scale} targets={targets:?}");
        assert!(avatar.width() >= 30.0, "width={width} scale={scale} hit={avatar:?}");
        assert!(avatar.expand(0.001).contains_rect(l.avatar_rect));
        assert!(l.avatar_rect.left() > l.clock_rect.right());
        let cells = [l.search_rect, c.controller.unwrap(), l.download_rect.unwrap(), c.settings.unwrap(),
            c.support.unwrap(), l.bell_rect, c.chat.unwrap(), l.recording_rect.unwrap(), c.party.unwrap(),
            l.bt_rect.unwrap(), l.wifi_rect, l.battery_rect.unwrap(), l.clock_rect, avatar];
        assert!(cells.iter().all(|&r| r.is_positive() && header_clipped_cell(r, l.bar_rect) == Some(r)),
            "clipped owner at width={width} scale={scale}: {cells:?}");
        assert!(cells.windows(2).all(|rs| rs[0].right() <= rs[1].left()),
            "overlap at width={width} scale={scale}: {cells:?}");
        let absent = re5_header_layout_with_battery_text(screen, scale, Re5Left::Icon,
            Re5Indicators { battery: false, ..flags }, true);
        assert!(absent.battery_rect.is_none() && !absent.live.unwrap().battery_text);
    }
}
#[cfg(test)]
#[test]
fn w53_m55z_recording_outline_fits_its_dense_status_lane() {
    let ctx = egui::Context::default();
    // Use a real face even in the minimal headless font configuration.
    let mut fonts = egui::FontDefinitions::empty();
    let inter = egui::FontData::from_static(include_bytes!(
        "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
    ));
    fonts.font_data.insert("fixture-inter".into(), inter.into());
    fonts
        .families
        .insert(egui::FontFamily::Proportional, vec!["fixture-inter".into()]);
    ctx.set_fonts(fonts);
    let mut textures = crate::test_textures::FrameTextures::default();
    let clock = "11:59:59 PM (UTC+08:00)";
    let title = "Ausführliche Einstellungen für die Verbindung";
    for (width, scale, factor, dpr) in [
        (1920.0, 1.0, 1.0, 1.0),
        (480.0, 1.25, 1.5, 1.42),
        (240.0, 1.5, 1.5, 1.42),
        (200.0, 1.5, 1.5, 1.5),
    ] {
        let screen = Rect::from_min_size(pos2(17.25, 9.125), vec2(width, 510.0));
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(dpr);
        let mut proof = None;
        let mut output = ctx.run_ui(input, |ui| {
            let flags = Re5Indicators {
                controller: true,
                download: true,
                settings: true,
                support: true,
                bell: true,
                chat: true,
                recording: true,
                party: true,
                bluetooth: true,
                battery: true,
                avatar: true,
            };
            let p = ui.painter();
            let text_font = FontId::proportional(16.0 * scale * factor);
            let measure = |value: &str| {
                primitives::chrome_galley_bounds(&p.layout_no_wrap(
                    value.to_owned(),
                    text_font.clone(),
                    SpPalette::HIGH_EMPHASIS,
                ))
                .width()
            };
            let title_width = measure(title);
            let layout = re5_header_layout_with_text(
                screen,
                scale,
                Re5Left::Title,
                flags,
                true,
                Some(160.0),
                Re5Activity {
                    cloud_sync: true,
                    recording_save: true,
                    clock_ink_width: Some(measure(clock)),
                },
                Re5TextSizing {
                    factor,
                    battery_ink_width: Some(measure("100%")),
                    download_ink_width: Some(measure("100%")),
                },
            );
            let live = layout.live.unwrap();
            let rec = layout.recording_rect.unwrap();
            let cells = [
                layout.search_rect,
                layout.download_rect.unwrap(),
                live.cloud_sync.unwrap(),
                rec,
                layout.bt_rect.unwrap(),
                layout.wifi_rect,
                layout.battery_rect.unwrap(),
                layout.clock_rect,
                live.avatar_hit.unwrap(),
            ];
            for (i, r) in cells.into_iter().enumerate() {
                assert!(r.is_positive() && layout.bar_rect.contains_rect(r), "{r:?}");
                assert!(cells[..i].iter().all(|old| !old.intersect(r).is_positive()));
            }
            if width <= 480.0 {
                assert!(
                    title_width > layout.search_rect.width(),
                    "fixture is a long title"
                );
            }
            let unit = live.nominal_unit;
            let pad = (10.0 * home_css_unit(unit)).min(layout.clock_rect.width() * 0.18);
            let clock_inner = layout.clock_rect.shrink2(vec2(pad, 0.0));
            let clock_ink = paint_complete_header_text_ink(
                p,
                clock_inner,
                clock,
                FontId::proportional(16.0 * header_label_unit(&layout, unit)),
                SpPalette::HIGH_EMPHASIS,
                false,
            );
            if width >= 480.0 {
                assert!(clock_ink.is_some(), "whole clock fits at {width}");
            }
            if let Some(ink) = clock_ink {
                assert!(clock_inner.contains_rect(ink));
                assert!(!ink.intersect(layout.battery_rect.unwrap()).is_positive());
            }
            assert!(paint_cloud_warning(
                p,
                live.cloud_sync.unwrap(),
                unit,
                HeaderCloud::Conflict,
                false
            ));
            paint_bluetooth_icon(
                &p.with_clip_rect(layout.bt_rect.unwrap()),
                layout.bt_rect.unwrap(),
                unit,
                SpPalette::FIELD_LABEL,
            );
            paint_header_wifi(
                &p.with_clip_rect(layout.wifi_rect),
                layout.wifi_rect,
                HeaderWifi::Connecting,
                unit,
            );
            let battery = header_battery_icon_cell(&layout, layout.battery_rect.unwrap(), unit);
            paint_battery_indicator_observed(
                &p.with_clip_rect(battery),
                battery,
                67,
                true,
                false,
                unit,
            );
            for state in [
                HeaderRecording::Checking,
                HeaderRecording::BackgroundReplay,
                HeaderRecording::Recording,
            ] {
                paint_recording_indicator(&p.with_clip_rect(rec), rec, unit, state);
            }
            proof = Some((rec, unit));
        });
        textures.with_frame(&mut output, |frame, out| {
            let (rec, unit) = proof.unwrap();
            let mut checking = 0;
            let mut replay = 0;
            let mut recording = 0;
            for s in out.shapes.iter().filter(|s| s.clip_rect == rec) {
                // Check actual submitted ink, not the scissor that could hide
                // a clipped mark and make it look like another state.
                if let egui::Shape::Circle(c) = &s.shape {
                    let radius = c.radius + c.stroke.width * 0.5;
                    let bounds = Rect::from_center_size(c.center, vec2(2.0 * radius, 2.0 * radius));
                    assert!(rec.expand(0.001).contains_rect(bounds),
                        "recording outline escaped: {bounds:?} outside {rec:?} at {width}/{scale}/{dpr}");
                    if c.stroke.color == SpPalette::FIELD_LABEL {
                        checking += 1;
                        if width == 1920.0 {
                            assert_eq!(c.radius, 6.5 * unit, "stock radius remains unchanged");
                        }
                    }
                    if c.fill == SpPalette::DESTRUCTIVE_RED {
                        recording += 1;
                    }
                }
                if let egui::Shape::LineSegment { points, stroke } = &s.shape
                    && stroke.color == SpPalette::BLUE_10
                {
                    replay += 1;
                    assert!(points.iter().all(|&pt| rec.shrink(stroke.width * 0.5).contains(pt)),
                        "recording replay arrow not fully contained at {width}/{scale}/{dpr}");
                }
            }
            assert_eq!((checking, replay, recording), (1, 11, 1), "all distinct states still paint");
            let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
            assert!(meshes.iter().any(|item| item.clip_rect == rec
                && matches!(&item.primitive, egui::epaint::Primitive::Mesh(m)
                    if !m.vertices.is_empty() && frame.image(m.texture_id).is_some())));
        });
    }
}
