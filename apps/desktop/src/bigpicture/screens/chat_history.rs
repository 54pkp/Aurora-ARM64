//! One request window per chat view. The client only publishes successful
//! histories, so elapsed time permits retry but does not prove a server error.
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_ui::modals::zoo;
use std::borrow::Cow;
use std::time::{Duration, Instant};

const RETRY_AFTER: Duration = Duration::from_secs(30);
pub(super) const MAX_DISPLAY_CHARS: usize = 4096;
const MAX_PREVIEW_CHARS: usize = 160;
/// Maximum elapsed seconds between consecutive messages from the same sender
/// on the same local calendar day to collapse into a single visual bubble group.
pub(super) const BUBBLE_GROUP_WINDOW_SECS: u64 = 300;
pub(super) const SECONDS_PER_DAY: i64 = 86_400;

/// Exact Steam Game Mode Friends & Chat color tokens (`sp.css` / `SpPalette`).
pub(super) const STEAM_ROSTER_BG: egui::Color32 = SpPalette::GREYNEUTRAL_4;
pub(super) const STEAM_TRANSCRIPT_BG: egui::Color32 = SpPalette::GREYNEUTRAL_3;
pub(super) const STEAM_BUBBLE_INCOMING: egui::Color32 = egui::Color32::from_rgb(0x24, 0x2A, 0x34);
pub(super) const STEAM_BUBBLE_OUTGOING: egui::Color32 = egui::Color32::from_rgb(0x1A, 0x4B, 0x73);
pub(super) const STEAM_FRIEND_IN_GAME: egui::Color32 = SpPalette::FRIEND_IN_GAME;
pub(super) const STEAM_FRIEND_ONLINE: egui::Color32 = SpPalette::FRIEND_ONLINE;
pub(super) const STEAM_FRIEND_OFFLINE: egui::Color32 = SpPalette::FRIEND_OFFLINE;
pub(super) const STEAM_BORDER_SUBTLE: egui::Color32 = SpPalette::GREYNEUTRAL_8;
pub(super) const STEAM_TEXT_SECONDARY: egui::Color32 = SpPalette::GREYNEUTRAL_12;
pub(super) const STEAM_WARNING_AMBER: egui::Color32 = SpPalette::AMBER;
pub(super) const STEAM_DANGER_RED: egui::Color32 = egui::Color32::from_rgb(0xE9, 0x3D, 0x82);
pub(super) const STEAM_ACCENT_BLUE: egui::Color32 = SpPalette::BLUE_8;

pub(super) use crate::bigpicture::steam_skin_switch::is_steam_skin_ctx as is_steam_skin;

/// Resolve friend status accent color: exact Steam Game Mode hex values
/// (`#90ba3c` In-Game / `#57cbde` Online / `#898989` Offline) when `steam_skin`
/// is active, or the untouched Aurora default theme color otherwise.
pub(super) fn presence_accent_color(persona: &model::Persona, theme: &ui::Theme, steam_skin: bool) -> egui::Color32 {
    if presence_hidden(persona) {
        return if steam_skin { STEAM_FRIEND_OFFLINE } else { theme.text_faint };
    }
    if !steam_skin {
        return crate::shell::status_color(theme, persona);
    }
    if persona.in_game() { STEAM_FRIEND_IN_GAME } else { STEAM_FRIEND_ONLINE }
}

pub(super) fn presence_hidden(persona: &model::Persona) -> bool {
    matches!(persona.state, model::PersonaState::Offline | model::PersonaState::Invisible)
}

/// Chat bubble fill color for incoming (`#242a34`) / outgoing (`#1a4b73`) messages
/// in Steam Game Mode, preserving exact Aurora defaults when inactive.
pub(super) fn bubble_fill(outgoing: bool, theme: &ui::Theme, steam_skin: bool) -> egui::Color32 {
    if steam_skin {
        if outgoing { STEAM_BUBBLE_OUTGOING } else { STEAM_BUBBLE_INCOMING }
    } else if outgoing {
        theme.accent.gamma_multiply(0.55)
    } else {
        theme.raised
    }
}

/// Position of a chat message inside a consecutive same-sender bubble group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BubblePosition {
    Solo,
    First,
    Middle,
    Last,
}

/// Grouping and separator metadata computed for each message in a transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BubbleGroupMeta {
    pub position: BubblePosition,
    pub show_sender: bool,
    pub show_timestamp: bool,
    pub day_changed: bool,
}

/// Local calendar day number (days since 1970-01-01 in the caller's timezone
/// offset). Returns `None` for missing/zero timestamps so epoch-0 never creates
/// bogus 1970 day separators.
pub(super) fn unix_day_number(unix_secs: u64, tz_offset_secs: i64) -> Option<i64> {
    if unix_secs == 0 {
        return None;
    }
    let clamped_tz = i128::from(tz_offset_secs.clamp(-SECONDS_PER_DAY, SECONDS_PER_DAY));
    let local = i128::from(unix_secs) + clamped_tz;
    let day = local.div_euclid(i128::from(SECONDS_PER_DAY));
    Some(day.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
}

/// Convert days since Unix epoch (1970-01-01) to Gregorian `(year, month, day)`.
/// Uses Howard Hinnant's O(1) civil-from-days algorithm with exact leap-year handling.
pub(super) fn civil_from_days(days_since_epoch: i64) -> (i64, u8, u8) {
    let z = i128::from(days_since_epoch) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i64, m as u8, d as u8)
}

fn chat_month_abbr(month: u8, lang: i18n::Lang) -> &'static str {
    use crate::bigpicture::system::accessibility::label_for;
    match month {
        2 => label_for!(lang, t!("Feb")),
        3 => label_for!(lang, t!("Mar")),
        4 => label_for!(lang, t!("Apr")),
        5 => label_for!(lang, t!("May")),
        6 => label_for!(lang, t!("Jun")),
        7 => label_for!(lang, t!("Jul")),
        8 => label_for!(lang, t!("Aug")),
        9 => label_for!(lang, t!("Sep")),
        10 => label_for!(lang, t!("Oct")),
        11 => label_for!(lang, t!("Nov")),
        12 => label_for!(lang, t!("Dec")),
        _ => label_for!(lang, t!("Jan")),
    }
}

/// Format a message's local wall-clock timestamp as `"HH:MM"` (24-hour).
/// Returns an empty string for missing/zero timestamps.
pub(super) fn format_message_timestamp(unix_secs: u64, tz_offset_secs: i64) -> String {
    if unix_secs == 0 {
        return String::new();
    }
    let clamped_tz = i128::from(tz_offset_secs.clamp(-SECONDS_PER_DAY, SECONDS_PER_DAY));
    let secs_in_day =
        (i128::from(unix_secs) + clamped_tz).rem_euclid(i128::from(SECONDS_PER_DAY)) as u32;
    let hour = secs_in_day / 3600;
    let minute = (secs_in_day % 3600) / 60;
    format!("{hour:02}:{minute:02}")
}

/// Format a transcript day separator in the requested UI language. An unknown
/// message day has no separator; an unknown current day calls for the full date.
pub(super) fn format_day_separator_for_lang(
    msg_unix_secs: u64,
    now_unix_secs: u64,
    tz_offset_secs: i64,
    lang: i18n::Lang,
) -> Option<String> {
    use crate::bigpicture::system::accessibility::label_for;
    let msg_day = unix_day_number(msg_unix_secs, tz_offset_secs)?;
    let now_day = unix_day_number(now_unix_secs, tz_offset_secs);
    if now_day == Some(msg_day) {
        return Some(label_for!(lang, t!("Today")).to_owned());
    }
    if now_day.is_some_and(|day| msg_day.checked_add(1) == Some(day)) {
        return Some(label_for!(lang, t!("Yesterday")).to_owned());
    }
    let (year, month, day) = civil_from_days(msg_day);
    let template = if now_day.is_some_and(|n| civil_from_days(n).0 == year) {
        label_for!(lang, t!("{month} {day}|chat_date"))
    } else {
        label_for!(lang, t!("{month} {day}, {year}|chat_date"))
    };
    Some(template
        .replace("{month}", chat_month_abbr(month, lang))
        .replace("{day}", &day.to_string())
        .replace("{year}", &year.to_string()))
}

/// Whether two consecutive messages belong in the same visual bubble group:
/// same non-zero sender, monotonic timestamps within `BUBBLE_GROUP_WINDOW_SECS`,
/// and strictly on the same local calendar day (midnight splits groups).
pub(super) fn should_group_messages(
    prev_sender: model::SteamId,
    prev_time: u64,
    next_sender: model::SteamId,
    next_time: u64,
    tz_offset_secs: i64,
) -> bool {
    if prev_sender == 0 || prev_sender != next_sender || prev_time == 0 || next_time == 0 {
        return false;
    }
    let Some(delta) = next_time.checked_sub(prev_time) else {
        return false;
    };
    if delta > BUBBLE_GROUP_WINDOW_SECS {
        return false;
    }
    unix_day_number(prev_time, tz_offset_secs) == unix_day_number(next_time, tz_offset_secs)
}

/// Compute per-message bubble grouping and day-separator flags for a transcript.
pub(super) fn group_message_bubbles(
    messages: &[(model::SteamId, u64)],
    tz_offset_secs: i64,
) -> Vec<BubbleGroupMeta> {
    let n = messages.len();
    let mut out = Vec::with_capacity(n);
    let mut last_valid_day: Option<i64> = None;

    for i in 0..n {
        let (sender, time) = messages[i];
        let day = unix_day_number(time, tz_offset_secs);
        let day_changed = match day {
            Some(d) => {
                let changed = last_valid_day != Some(d);
                last_valid_day = Some(d);
                changed
            }
            None => false,
        };
        let grouped_with_prev = i > 0
            && should_group_messages(
                messages[i - 1].0,
                messages[i - 1].1,
                sender,
                time,
                tz_offset_secs,
            );
        let grouped_with_next = i + 1 < n
            && should_group_messages(
                sender,
                time,
                messages[i + 1].0,
                messages[i + 1].1,
                tz_offset_secs,
            );
        let position = match (grouped_with_prev, grouped_with_next) {
            (false, false) => BubblePosition::Solo,
            (false, true) => BubblePosition::First,
            (true, true) => BubblePosition::Middle,
            (true, false) => BubblePosition::Last,
        };
        out.push(BubbleGroupMeta {
            position,
            show_sender: matches!(position, BubblePosition::Solo | BubblePosition::First),
            show_timestamp: matches!(position, BubblePosition::Solo | BubblePosition::Last),
            day_changed,
        });
    }
    out
}

/// Common row plan for direct and group transcripts. Both skins use the same
/// boundaries; a missing timestamp does not imply an epoch date or a new day.
pub(super) fn transcript_rows(
    messages: &[(model::SteamId, u64)], now: u64, tz: i64, lang: i18n::Lang,
) -> Vec<(BubbleGroupMeta, Option<String>)> {
    group_message_bubbles(messages, tz).into_iter().zip(messages).map(|(meta, &(_, time))| {
        let separator = if meta.day_changed { format_day_separator_for_lang(time, now, tz, lang) } else { None };
        (meta, separator)
    }).collect()
}

/// Local native transcript/composer density. Font choice and compact are
/// separate: compact reduces empty space, never the selected type size or
/// the minimum action hit target. The default values are the old renderer.
#[derive(Clone, Copy, Debug)]
pub(super) struct ChatDensity {
    size: crate::app::ChatFontSize,
    pub(super) compact: bool,
    scale: f32,
    steam: bool,
}
impl ChatDensity {
    pub(super) fn new(size: crate::app::ChatFontSize, compact: bool, scale: f32, steam: bool) -> Self {
        Self { size, compact, scale, steam }
    }
    pub(super) fn is_default(self) -> bool {
        self.size==crate::app::ChatFontSize::Default && !self.compact
    }
    pub(super) fn font_scale(self) -> f32 { self.scale*self.size.factor() }
    pub(super) fn body_font(self) -> f32 { 22.0*self.font_scale() }
    pub(super) fn input_font(self) -> f32 {
        (if self.steam {18.0} else {26.0})*self.font_scale()
    }
    pub(super) fn placeholder_font(self) -> f32 {
        (if self.steam {17.0} else {26.0})*self.font_scale()
    }
    pub(super) fn outer_pad(self) -> f32 { (if self.compact {14.0} else {22.0})*self.scale }
    pub(super) fn bubble_inset(self) -> egui::Vec2 {
        if self.compact {egui::vec2(12.0,8.0)*self.scale}
        else {egui::vec2(18.0,12.0)*self.scale}
    }
    pub(super) fn editor_inset(self) -> egui::Vec2 {
        let base=if self.steam {egui::vec2(16.0,9.0)} else {egui::vec2(32.0,17.0)};
        base*self.scale*(if self.compact {0.75} else {1.0})
    }
    pub(super) fn wrap_width(self,area_width:f32) -> f32 {
        if !self.compact { return transcript_wrap_width(area_width,self.outer_pad(),self.scale); }
        transcript_wrap_with_insets(area_width,self.outer_pad(),self.bubble_inset().x,self.scale)
    }
    pub(super) fn cache_identity(self) -> (crate::app::ChatFontSize,bool,u32) {
        (self.size,self.compact,self.scale.to_bits())
    }
}

/// Bubble text width includes its two real body insets and transcript
/// horizontal padding; normal-width geometry is unchanged.
pub(super) fn transcript_wrap_width(area_width: f32, pad: f32, scale: f32) -> f32 {
    transcript_wrap_with_insets(area_width,pad,18.0*scale,scale)
}
fn transcript_wrap_with_insets(area_width:f32,pad:f32,inset:f32,scale:f32)->f32 {
    (area_width*0.68).max(200.0*scale).min((area_width-2.0*pad-2.0*inset).max(1.0))
}

/// Add break opportunities only to the layout, not to the copyable text or URL.
/// Ordinary prose uses word boundaries. Long unbroken IDs and CJK runs can wrap
/// at any glyph instead of forcing a bubble wider than its viewport.
pub(super) fn transcript_layout_job(
    text: &str, font: egui::FontId, color: egui::Color32, width: f32,
) -> egui::text::LayoutJob {
    let width = if width.is_finite() { width.max(1.0) } else { 1.0 };
    let mut job = egui::text::LayoutJob::simple(sanitize_display_text(text), font, color, width);
    job.wrap.break_anywhere = job.text.split_whitespace().any(|word| word.chars().nth(63).is_some());
    job
}

/// Compute per-corner radius for a chat bubble based on its group position and direction.
pub(super) fn bubble_corner_radius(
    position: BubblePosition,
    outgoing: bool,
    base: f32,
) -> egui::CornerRadius {
    let r = if base.is_finite() && base > 0.0 {
        base.round().clamp(0.0, 255.0) as u8
    } else {
        0
    };
    let tight = (r / 3).max(2).min(r);
    match (position, outgoing) {
        (BubblePosition::Solo, _) => egui::CornerRadius::same(r),
        (BubblePosition::First, true) => egui::CornerRadius { nw: r, ne: r, sw: r, se: tight },
        (BubblePosition::Middle, true) => egui::CornerRadius { nw: r, ne: tight, sw: r, se: tight },
        (BubblePosition::Last, true) => egui::CornerRadius { nw: r, ne: tight, sw: r, se: r },
        (BubblePosition::First, false) => egui::CornerRadius { nw: r, ne: r, sw: tight, se: r },
        (BubblePosition::Middle, false) => egui::CornerRadius { nw: tight, ne: r, sw: tight, se: r },
        (BubblePosition::Last, false) => egui::CornerRadius { nw: tight, ne: r, sw: r, se: r },
    }
}

/// Split-pane roster (`#171d25`) and chat transcript (`#141a21`) surfaces for Steam Game Mode.
pub(super) fn pane_surfaces(steam_skin: bool) -> (egui::Color32, egui::Color32) {
    if steam_skin {
        (STEAM_ROSTER_BG, STEAM_TRANSCRIPT_BG)
    } else {
        (egui::Color32::from_black_alpha(64), egui::Color32::from_black_alpha(90))
    }
}

/// N05.08 privacy-redacted preview helper: redacts non-empty previews when
/// `hide_chat_previews` is enabled, and sanitizes control/bidi chars otherwise.
pub(super) fn preview_text(raw: &str, hide_chat_previews: bool) -> String {
    if hide_chat_previews {
        return if has_display_text(raw) {
            i18n::t!("Message preview hidden").to_owned()
        } else { String::new() };
    }
    // This budget belongs only to a preview, never the opened message or Copy.
    let clean = sanitize_display_cow(Cow::Borrowed(raw));
    let mut compact = String::new();
    for word in clean.split_whitespace() {
        if !compact.is_empty() {
            compact.push(' ');
        }
        compact.push_str(word);
    }
    if compact.chars().take(MAX_PREVIEW_CHARS + 1).count() <= MAX_PREVIEW_CHARS {
        return compact;
    }

    // Reserve the ellipsis before cutting so a Steam emoticon or multi-scalar
    // emoji does not turn into a partial badge, dangling joiner or stray glyph.
    let mut remaining = MAX_PREVIEW_CHARS - 1;
    let mut end = 0;
    while let Some(ch) = compact[end..].chars().next() {
        let tail = &compact[end..];
        let token_bytes = crate::builtin::chat_render::chat_token_len(tail).unwrap_or(ch.len_utf8());
        let token_chars = tail[..token_bytes].chars().count();
        if token_chars > remaining {
            break;
        }
        end += token_bytes;
        remaining -= token_chars;
    }

    compact.truncate(compact[..end].trim_end().len());
    compact.push('…');
    compact
}

/// Scene 8 QoL: default Friends focus lands on the first non-collapsed
/// In-Game or Online friend when available, falling back to the first visible
/// Offline friend before section headers.
pub(super) fn default_friend_focus_target(
    friends: &[model::Persona],
    collapsed_groups: &std::collections::BTreeSet<u8>,
) -> Option<model::SteamId> {
    let group_key = |p: &model::Persona| -> u8 {
        if p.in_game() {
            0
        } else if matches!(p.state, model::PersonaState::Offline | model::PersonaState::Invisible) {
            2
        } else {
            1
        }
    };
    for target_group in [0u8, 1u8, 2u8] {
        if collapsed_groups.contains(&target_group) {
            continue;
        }
        if let Some(first) = friends.iter().find(|p| group_key(p) == target_group) {
            return Some(first.steam_id);
        }
    }
    None
}

/// Scene 8 QoL: guard against empty-draft or offline Send activations so
/// pressing Send produces clear muted/feedback state instead of a dead click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendGuard {
    Ready,
    Offline,
    EmptyDraft,
}

pub(super) fn evaluate_send_guard(connected: bool, draft: &str) -> SendGuard {
    if !connected {
        SendGuard::Offline
    } else if !super::super::chat_drafts::has_visible_content(draft) {
        SendGuard::EmptyDraft
    } else {
        SendGuard::Ready
    }
}

fn preserve_blocked_composer(bp: &mut super::BigPicture, target: super::ChatTarget, guard: SendGuard) {
    if guard == SendGuard::Ready { return; }
    bp.drafts.cancel_confirmation();
    if bp.focus.current == Some(super::Id::unique(("bp-chat-send", target))) {
        let input = super::chat_input_id();
        bp.focus.current = Some(input);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        bp.preferred = Some(input);
    }
}

#[cfg(test)]
pub(super) fn send_guard_feedback(guard: SendGuard) -> Option<&'static str> {
    match guard {
        SendGuard::Ready => None,
        SendGuard::Offline => Some(i18n::t!("You're offline")),
        SendGuard::EmptyDraft => Some(i18n::t!("Type a message before sending")),
    }
}

/// Scene 8 QoL: caret alpha respects input focus and reduced-motion preferences
/// (hidden when unfocused, steady solid when `reduced_motion` is active).
pub(super) fn caret_alpha(now: f64, focused: bool, reduced_motion: bool) -> f32 {
    if !focused {
        0.0
    } else if reduced_motion {
        1.0
    } else {
        ((now * 3.0).sin() as f32 * 0.5 + 0.5).powf(0.6)
    }
}

pub(super) fn is_stripped_control(ch: char) -> bool {
    (ch.is_control() && ch != '\n' && ch != '\t')
        || matches!(ch, '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{FEFF}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}' | '\u{2066}'..='\u{206F}' | '\u{FFF9}'..='\u{FFFB}')
}

pub(super) fn has_display_text(text: &str) -> bool {
    text.chars().any(|ch| !ch.is_whitespace() && !is_stripped_control(ch))
}

/// Sanitize incoming or formatted chat text for Big Picture layout:
/// normalize CR/CRLF line endings, strip unsafe control/bidi characters,
/// and clamp oversized payloads to `MAX_DISPLAY_CHARS` scalars with an ellipsis.
pub(super) fn sanitize_display_text(raw: &str) -> String {
    sanitize_display_cow(Cow::Borrowed(raw)).into_owned()
}

/// Borrow an unchanged input, or preserve its existing owned backing buffer.
/// Callers that require an owned String can use the compatibility wrapper.
pub(super) fn sanitize_display_cow(raw: Cow<'_, str>) -> Cow<'_, str> {
    let mut needs_clean = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\u{2028}' | '\u{2029}') || is_stripped_control(ch) {
            needs_clean = true;
            break;
        }
        count += 1;
        if count > MAX_DISPLAY_CHARS {
            needs_clean = true;
            break;
        }
    }
    if !needs_clean {
        return raw;
    }
    let mut out = String::with_capacity(raw.len().min(MAX_DISPLAY_CHARS.saturating_mul(4)));
    let mut written = 0usize;
    let mut truncated = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, '\r' | '\u{2028}' | '\u{2029}') {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if written >= MAX_DISPLAY_CHARS {
                truncated = true;
                break;
            }
            out.push('\n');
            written += 1;
        } else if !is_stripped_control(ch) {
            if written >= MAX_DISPLAY_CHARS {
                truncated = true;
                break;
            }
            out.push(ch);
            written += 1;
        }
    }
    if truncated {
        out.push('…');
    }
    Cow::Owned(out)
}

#[derive(Clone, Copy, Default)]
struct History {
    scope: Option<super::Id>,
    requested: Option<Instant>,
    initial: Option<Cursor>,
    older: Option<(Cursor, Instant)>,
    handled_direct_failure: Option<u64>,
    group_initial_seen: Option<(u64, client::GroupHistoryStatus)>,
    group_older_seen: Option<(u64, client::GroupHistoryStatus)>,
    prepend: Option<PrependPosition>,
    reading: Option<ReadingPosition>,
    picker_origin_frame: Option<u64>,
    picker_reading: Option<PickerReading>,
    picker_read_hold: bool,
    interrupted_reading: bool,
    bookmark: Option<crate::app::chat_tab_restore::ReaderPosition>,
    bookmark_checked: bool,
    bookmark_waiting: bool,
    bookmark_read_hold: bool,
    painted_head: Option<u64>,
}

type Cursor = (u32, u32);
type RowKey = (Cursor, model::SteamId);

#[derive(Clone, Copy)]
struct AnchorRow {
    key: Option<RowKey>,
    top: f32,
    height: f32,
}

type VisibleAnchor = crate::app::chat_tab_restore::ReaderAnchor;

// Keep a small ordered set from the actual old viewport. A deletion or
// an unconfirmed live echo must not discard the entire scroll position.
type VisibleAnchors = [Option<VisibleAnchor>; 4];

#[derive(Clone, Copy)]
struct ReadingPosition {
    frame: u64,
    pos: f32,
    anchors: VisibleAnchors,
    retried: bool,
}

// A continuous, actually painted ordinary picker can hide its parent history.
// Only the last eligible painted read anchor is retained, never a gesture,
// focus, message body, pending confirmation or request.
#[derive(Clone, Copy)]
struct PickerReading {
    covered_frame: u64,
    position: ReadingPosition,
    // A real host B/Esc closed the ordinary picker on a paint-only frame.
    // This is a one-frame bridge, never another covered frame/opener.
    host_back_frame: Option<u64>,
}

// A viewport clamped to a short/replaced history is not a user request to
// follow its tail. Only an already-following reader or an explicit movement
// toward the current bottom can restore tail-following.
pub(super) fn follow_after_scroll(follow: bool, toward_tail: bool, target: f32, max: f32) -> bool {
    follow || (toward_tail && target.is_finite() && max.is_finite()
        && max >= 0.0 && target >= max - 1.0)
}

#[derive(Clone, Copy)]
enum PrependPosition {
    Waiting(VisibleAnchors),
    Ready { frame: u64, anchors: VisibleAnchors, held_by_overlay: bool },
}

fn unique_anchor_row(
    rows: impl Iterator<Item = AnchorRow>, key: RowKey,
) -> Option<AnchorRow> {
    let mut matches = rows.filter(|row| row.key == Some(key));
    let row = matches.next()?;
    (matches.next().is_none() && row.top.is_finite()
        && row.height.is_finite() && row.height > 0.0).then_some(row)
}

fn visible_anchors(
    rows: impl Iterator<Item = AnchorRow> + Clone, pos: f32, clip: (f32, f32),
) -> VisibleAnchors {
    let mut anchors = [None; 4];
    let top = pos + clip.0;
    let bottom = pos + clip.1;
    if !top.is_finite() || !bottom.is_finite() || top >= bottom { return anchors; }
    let candidates = rows.clone().filter_map(|row| {
        let key = row.key?;
        (row.top < bottom && row.top + row.height > top).then_some((key, row.top))
    }).filter_map(|(key, y)| {
        unique_anchor_row(rows.clone(), key)?;
        Some(VisibleAnchor { row: key, inset: y - top })
    });
    for (slot, anchor) in anchors.iter_mut().zip(candidates) {
        *slot = Some(anchor);
    }
    anchors
}

fn relocated_scroll(
    rows: impl Iterator<Item = AnchorRow> + Clone, anchors: VisibleAnchors, clip: (f32, f32),
) -> Option<f32> {
    let clip_height = clip.1 - clip.0;
    if !clip_height.is_finite() || clip_height <= 0.0 { return None; }
    anchors.into_iter().flatten().find_map(|anchor| {
        let row = unique_anchor_row(rows.clone(), anchor.row)?;
        // If a wrap change made the row or viewport shorter, retain at
        // least one point of the same row instead of restoring past it.
        let inset = anchor.inset.clamp((1.0 - row.height).min(0.0), (clip_height - 1.0).max(0.0));
        let offset = row.top - clip.0 - inset;
        offset.is_finite().then_some(offset)
    })
}

fn relocated_reading(
    rows: impl Iterator<Item = AnchorRow> + Clone, reading: ReadingPosition, clip: (f32, f32),
) -> Option<Option<f32>> {
    let offset = relocated_scroll(rows, reading.anchors, clip)?;
    // Ordinary unchanged geometry should not reset native scrolling when
    // only the tail grew. On the one retry the interim page could have
    // clamped the live scroller, even if the original row returned in place.
    Some((reading.retried || (offset - reading.pos).abs() > 0.5).then_some(offset))
}

// Only the actually accepted paint-only host close may have spent an
// intervening frame clamping the underlying live scroller. Do not compare
// its restored row against the parked (pre-clamp) numeric position: even
// identical geometry must reassert the resolved offset exactly once.
// The ordinary picker/reader no-op and unique-row checks remain unchanged.
fn relocated_picker_return(
    rows: impl Iterator<Item = AnchorRow> + Clone, reading: ReadingPosition,
    clip: (f32, f32), hosted: bool,
) -> Option<f32> {
    if hosted {
        relocated_scroll(rows, reading.anchors, clip)
    } else {
        relocated_reading(rows, reading, clip).flatten()
    }
}

fn oldest_cursor(group: u64, room: u64, m: &model::GroupMessage) -> Option<Cursor> {
    if (m.group_id, m.chat_id) != (group, room) || m.time == 0 {
        return None;
    }
    Some((u32::try_from(m.time).ok()?, m.ordinal))
}

// The sorted transcript mixes live inserts and server history. Only a
// successful history page advances this frontier; a delayed live row
// before the first page must neither consume a request nor skip that gap.
fn page_cursor(state: &client::State, group: u64, room: u64) -> Option<Cursor> {
    state.group_history_cursor(group, room)
}

// A prepend or overlapping reply need not leave the newest room row last.
// Select the actual server ordering key, never another room or vector order.
pub(super) fn newest_room_message(group: u64, room: u64, messages: &[model::GroupMessage]) -> Option<&model::GroupMessage> {
    messages.iter().filter(|m| (m.group_id, m.chat_id) == (group, room))
        .max_by_key(|m| (m.time, m.ordinal))
}

fn room_tail(group: u64, room: u64, messages: &[model::GroupMessage]) -> Option<(u64, model::SteamId)> {
    newest_room_message(group, room, messages).map(|m| (m.time, m.from))
}

pub(super) fn reader_scope(owner: model::SteamId, login: u64, epoch: u64, target: super::ChatTarget) -> super::Id {
    super::Id::unique(("bp-chat-reader", owner, login, epoch, target))
}

fn older_cursor_advanced(before: Cursor, cursor: Option<Cursor>) -> bool {
    cursor.is_some_and(|next| next < before)
}

fn hold_prepend_head(
    fresh_view: bool,
    online: bool,
    at_head: bool,
    requested: Option<(Cursor, Instant)>,
    cursor: Option<Cursor>,
) -> bool {
    !fresh_view && online && at_head
        && requested.is_some_and(|(before, _)| older_cursor_advanced(before, cursor))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Earlier {
    Hidden,
    Pending(Duration),
    Available(Cursor),
}

#[derive(Debug, Eq, PartialEq)]
enum Step {
    Offline,
    Load,
    Wait(Duration),
    Ready,
}

impl History {
    fn head_painted(&self, frame: u64) -> bool {
        self.painted_head.and_then(|seen| frame.checked_sub(seen)).is_some_and(|age| age <= 1)
    }

    fn record_head(&mut self, frame: u64, at_head: bool) -> bool {
        let changed = at_head != self.head_painted(frame);
        self.painted_head = at_head.then_some(frame);
        changed
    }

    fn begin_prepend(&mut self, before: Cursor, now: Instant) {
        self.older = Some((before, now));
        self.prepend = Some(PrependPosition::Waiting([None; 4]));
    }

    // Load Older is an explicit head-reading action for both chat types.
    // A short group page also fits at its tail: park there before a live
    // message grows the transcript while the requested page is in flight.
    fn admit_head_prepend(&mut self, before: Cursor, now: Instant, follow: &mut bool, direct: bool) {
        self.begin_prepend(before, now);
        *follow = false;
        if direct {
            self.bookmark_read_hold = true;
        }
    }

    fn reconcile_prepend(
        &mut self, current: bool, pending: Option<(Cursor, Instant)>,
        cursor: Option<Cursor>, now: Instant, frame: u64, overlay_open: bool,
    ) {
        if !current {
            self.prepend = None;
            return;
        }
        match self.prepend {
            Some(PrependPosition::Waiting(anchors)) => {
                let advanced = pending.is_some_and(|(before, at)|
                    now.saturating_duration_since(at) <= RETRY_AFTER && older_cursor_advanced(before, cursor));
                if advanced {
                    self.prepend = anchors.iter().any(Option::is_some)
                        .then_some(PrependPosition::Ready { frame, anchors, held_by_overlay: overlay_open });
                } else if self.older.is_none() {
                    self.prepend = None;
                }
            }
            Some(PrependPosition::Ready { frame: old, anchors, held_by_overlay }) if old != frame => {
                // If an in-page composer overlay (OSK or emoticon picker) hid
                // the transcript when the older page arrived, carry the ready
                // anchor until the first uncovered frame can apply it once.
                self.prepend = held_by_overlay.then_some(PrependPosition::Ready {
                    frame,
                    anchors,
                    held_by_overlay: overlay_open,
                });
            }
            _ => {}
        }
    }

    fn forget_prepend_origin(&mut self) {
        if matches!(self.prepend, Some(PrependPosition::Waiting(_))) {
            self.prepend = Some(PrependPosition::Waiting([None; 4]));
        }
    }

    fn remember_prepend(&mut self, anchors: VisibleAnchors) {
        // An unmeasurable frame is not a new reading position. Keep the last
        // certified rows of this request; an explicit scroll clears them.
        if anchors.iter().any(Option::is_some)
            && matches!(self.prepend, Some(PrependPosition::Waiting(_)))
        {
            self.prepend = Some(PrependPosition::Waiting(anchors));
        }
    }

    fn take_prepend(&mut self, frame: u64, keep_input: bool) -> Option<VisibleAnchors> {
        let Some(PrependPosition::Ready { frame: ready, anchors, .. }) = self.prepend else { return None; };
        self.prepend = None;
        (frame == ready && !keep_input).then_some(anchors)
    }

    fn bookmark_candidate(&mut self, current: Option<crate::app::chat_tab_restore::ReaderPosition>,
        dormant: bool, explicit_scroll: bool) -> Option<crate::app::chat_tab_restore::ReaderPosition> {
        if explicit_scroll {
            self.bookmark = None;
            self.bookmark_checked = true;
            self.bookmark_waiting = false;
            self.bookmark_read_hold = false;
        } else if self.bookmark.is_some() && self.bookmark != current {
            self.bookmark = None;
            self.bookmark_waiting = dormant;
            self.bookmark_checked = !dormant;
            self.bookmark_read_hold = dormant;
        }
        self.bookmark
    }

    fn reading_deferred(&self, frame: u64) -> bool {
        self.reading.is_some_and(|row| row.frame == frame && row.retried)
    }

    fn remember_reading(&mut self, frame: u64, pos: f32, anchors: VisibleAnchors, blocked: bool) {
        if blocked || !pos.is_finite() {
            self.reading = None;
        } else if !self.reading_deferred(frame) {
            // A valid but disjoint interim paint is still not the old view.
            // Let the certified old rows spend their single retry first.
            self.reading = anchors.iter().any(Option::is_some)
                .then_some(ReadingPosition { frame, pos, anchors, retried: false });
        }
    }

    fn defer_reading_once(&mut self, frame: u64, reading: ReadingPosition) -> bool {
        if reading.retried || reading.frame.checked_add(1) != Some(frame) {
            return false;
        }
        self.reading = Some(ReadingPosition { frame, retried: true, ..reading });
        true
    }

    fn take_reading(&mut self, frame: u64, keep_input: bool) -> Option<ReadingPosition> {
        if keep_input {
            self.reading = None;
            return None;
        }
        // A same-frame second layout pass cannot spend a painted anchor;
        // a gap must not reuse geometry from a no-longer visible reader.
        let reading = self.reading?;
        if reading.frame == frame { return None; }
        self.reading = None;
        (reading.frame.checked_add(1) == Some(frame)).then_some(reading)
    }

    fn mark_picker_origin(&mut self, frame: u64, eligible: bool) {
        self.picker_origin_frame = (eligible && self.reading.is_some_and(|row|
            row.frame == frame && !row.retried)).then_some(frame);
    }

    fn cover_reader_with_picker(&mut self, frame: u64, eligible: bool, reopened: bool) {
        let origin = self.picker_origin_frame.take();
        let painted = self.reading.take();
        let previous = self.picker_reading.take();
        if !eligible {
            self.picker_read_hold = false;
            return;
        }
        // Every hidden frame must witness this same ordinary tray. A new
        // opener cannot inherit a different tray's suspended reading.
        self.picker_reading = if let Some(held) = previous {
            (!reopened && held.host_back_frame.is_none() && held.covered_frame.checked_add(1) == Some(frame))
                .then_some(PickerReading { covered_frame: frame, ..held })
        } else {
            painted.filter(|row| !row.retried && origin == Some(row.frame)
                && row.frame.checked_add(1) == Some(frame))
                .map(|position| PickerReading { covered_frame: frame, position, host_back_frame: None })
        };
        self.picker_read_hold = self.picker_reading.is_some();
    }

    fn park_picker_host_back(&mut self, frame: u64, eligible: bool, interrupted: bool) -> bool {
        let held = self.picker_reading.take();
        self.picker_read_hold = false;
        if !eligible || interrupted { return false; }
        let Some(held) = held else { return false; };
        // A repeated retained pass can witness the same closing frame, but
        // cannot extend it. Only an adjacent previously painted tray owns it.
        let adjacent = match held.host_back_frame {
            None => held.covered_frame.checked_add(1) == Some(frame),
            Some(closed) => closed == frame,
        };
        if !adjacent { return false; }
        self.picker_reading = Some(PickerReading { host_back_frame: Some(frame), ..held });
        self.picker_read_hold = true;
        true
    }

    fn repaint_picker_host_back(&mut self, frame: u64) {
        if let Some(held) = self.picker_reading && held.host_back_frame == Some(frame) {
            // Demote only this closing frame's provisional paint: keep the
            // old actually painted row until the new pass proves the same
            // close. With no retained close, the normal adjacency expires.
            self.picker_reading = Some(PickerReading { host_back_frame: None, ..held });
        }
    }

    fn picker_host_back_pending(&self) -> bool {
        self.picker_reading.is_some_and(|held| held.host_back_frame.is_some())
    }

    fn retire_unqualified_picker_host_back(&mut self) {
        // A retained secondary pass without the exact close receipt cannot
        // count as the original first-pass return or extend to another frame.
        if self.picker_host_back_pending() {
            self.picker_reading = None;
            self.picker_read_hold = false;
        }
    }

    fn take_picker_reading(&mut self, frame: u64, eligible: bool, interrupted: bool) -> Option<ReadingPosition> {
        if interrupted { self.picker_read_hold = false; }
        let held = self.picker_reading.take()?;
        let last = held.host_back_frame.unwrap_or(held.covered_frame);
        if !eligible || interrupted || last.checked_add(1) != Some(frame) {
            self.picker_read_hold = false;
            return None;
        }
        // An attempted restore can be clamped to the tail even if none of
        // the old rows survive. Do not auto-ack unread on that geometry; a
        // later explicit reader scroll/follow or new scope releases the hold.
        self.picker_read_hold = true;
        Some(held.position)
    }

    fn interrupt(&mut self, scope: Option<super::Id>, was_reading: bool) {
        let interrupted_reading = scope.is_some() && self.scope == scope
            && (self.interrupted_reading || was_reading);
        // Retire in-flight paging, not the scroll intent of this exact visit.
        *self = Self { scope, interrupted_reading, ..Self::default() };
    }

    fn take_reading_position(&mut self, scope: super::Id, opened: bool) -> bool {
        opened && self.scope == Some(scope) && std::mem::take(&mut self.interrupted_reading)
    }

    // Scope changes reset timing and cursors even if a caller misses `opened`.
    fn bind_scope(&mut self, scope: super::Id) -> bool {
        if self.scope == Some(scope) {
            return false;
        }
        *self = Self { scope: Some(scope), ..Self::default() };
        true
    }

    // Opening/reloading replaces the current page. Do not race a prepend
    // against it when we still see the same cached first message.
    fn apply_group_read(&mut self, now: Instant, fresh_view: bool, step: &mut Step,
        first: Option<(u64, client::GroupHistoryStatus)>,
        older: Option<(u64, client::GroupHistoryStatus)>, cursor: Option<Cursor>) {
        use client::GroupHistoryStatus as GroupRead;
        if let Some(first) = first {
            match first.1 {
                GroupRead::Loading => {
                    *step = Step::Wait(std::time::Duration::from_millis(250));
                    self.group_initial_seen = Some(first);
                }
                GroupRead::Ready | GroupRead::Failed if self.group_initial_seen != Some(first) => {
                    self.group_initial_seen = Some(first);
                    if !fresh_view {
                        self.requested = now.checked_sub(RETRY_AFTER);
                        *step = Step::Ready;
                    }
                }
                _ => {}
            }
        }
        if let Some((before, _)) = self.older && let Some(receipt) = older {
            match receipt.1 {
                GroupRead::Loading => {
                    // Actual admitted read keeps the existing prepend anchor
                    // alive until success, failure or scope revocation.
                    self.older = Some((before, now));
                    self.group_older_seen = Some(receipt);
                }
                GroupRead::Failed if self.group_older_seen != Some(receipt) => {
                    self.group_older_seen = Some(receipt);
                    self.older = None;
                    self.prepend = None;
                }
                GroupRead::Ready if self.group_older_seen != Some(receipt) => {
                    self.group_older_seen = Some(receipt);
                    if older_cursor_advanced(before, cursor) {
                        self.older = Some((before, now));
                    } else {
                        self.older = None;
                        self.prepend = None;
                    }
                }
                _ => {}
            }
        }
    }

    fn earlier(&mut self, now: Instant, step: &Step, cursor: Option<Cursor>, more: bool) -> Earlier {
        if matches!(step, Step::Offline | Step::Load) {
            self.initial = cursor;
            self.older = None;
            return Earlier::Hidden;
        }
        if let Some((before, start)) = self.older {
            let left = RETRY_AFTER.saturating_sub(now.saturating_duration_since(start));
            // An overlapping page or late refresh that moves the oldest
            // visible cursor forward is not evidence this prepend completed.
            // No cursor, or a replacement whose first row moved forward,
            // cannot complete the pending prepend. An explicitly exhausted
            // list at the same cursor can have returned an empty final page.
            if !older_cursor_advanced(before, cursor)
                && (more || cursor != Some(before)) && !left.is_zero()
            {
                return Earlier::Pending(left);
            }
            self.older = None;
        }
        if matches!(step, Step::Wait(_)) && cursor == self.initial {
            return Earlier::Hidden;
        }
        if more { cursor.map_or(Earlier::Hidden, Earlier::Available) } else { Earlier::Hidden }
    }

    fn step(&mut self, now: Instant, opened: bool, online: bool, retry: bool) -> Step {
        if opened || !online {
            self.requested = None;
        }
        if !online {
            return Step::Offline;
        }
        if let Some(start) = self.requested {
            let remaining = RETRY_AFTER.saturating_sub(now.saturating_duration_since(start));
            if !remaining.is_zero() {
                return Step::Wait(remaining);
            }
            if !retry {
                return Step::Ready;
            }
        }
        self.requested = Some(now);
        Step::Load
    }
}

fn older_request(state: &client::State,target: super::ChatTarget,before:Cursor)->Option<client::Command> {
    match target {
        super::ChatTarget::Friend(friend) => state.older_friend_history(friend,before),
        super::ChatTarget::Group(group_id,chat_id) => state.older_group_history(group_id,chat_id,before),
    }
}

fn request(target: super::ChatTarget) -> client::Command {
    match target {
        super::ChatTarget::Friend(friend) => client::Command::LoadHistory { friend },
        super::ChatTarget::Group(group_id, chat_id) => client::Command::LoadGroupHistory { group_id, chat_id, before: None },
    }
}

fn history_key(bp: &super::BigPicture, ctx: &egui::Context) -> super::Id {
    super::Id::unique(("bp-chat-history-request", bp.in_game(), ctx.viewport_id()))
}

fn visit_scope(bp: &super::BigPicture, f: &super::Frame, target: super::ChatTarget) -> super::Id {
    let state = &f.app.state;
    let scope = reader_scope(state.steam_id, f.app.qam_identity_epochs().0, state.launch_epoch, target);
    super::Id::unique((scope, bp.page_focus_epoch))
}

// The caller has just validated/rebuilt its layout from this exact
// projection, before any scrolling. Verify the entire row count and actual
// time/direction correspondence; never zip a shorter or stale layout.
fn laid_reader_rows(
    bp: &super::BigPicture, state: &client::State, target: super::ChatTarget, numbered:bool,
) -> Option<Vec<AnchorRow>> {
    let layout = bp.chat_layout_cache.as_ref().filter(|layout| layout.target == target)?;
    let mut laid = layout.laid.iter();
    match target {
        super::ChatTarget::Group(group, room) => {
            let mut rows = Vec::with_capacity(layout.laid.len());
            for m in state.group_messages.get(&(group, room))?.iter()
                .filter(|m| super::chat_invites::visible(m)) {
                let (top, size, mine, _, time) = laid.next()?;
                if *time != m.time || *mine != (m.from == state.steam_id) { return None; }
                let key = oldest_cursor(group, room, m)
                    .filter(|&(_, ordinal)| ordinal != 0 && m.from != 0 && m.server_msg.is_none())
                    .map(|id| (id, m.from));
                rows.push(AnchorRow { key, top: *top, height: size.y });
            }
            laid.next().is_none().then_some(rows)
        }
        super::ChatTarget::Friend(peer) => {
            let mut rows=laid_friend_reader_rows(state.steam_id,peer,state.chats.get(&peer)?,
                laid.map(|(top,size,mine,_,time)|(*top,size.y,*mine,*time)))?;
            if numbered && let Some(ordinals)=state.friend_history_anchor_ordinals(peer) {
                if rows.len()!=ordinals.len() {return None}
                for (row,ordinal) in rows.iter_mut().zip(ordinals) {
                    if let Some(ord)=ordinal {
                        // Zero stays the unnumbered/legacy namespace. Never
                        // let overflow alias a local row or persisted bookmark.
                        row.key=row.key.and_then(|((time,_),from)|Some(((time,ord.checked_add(1)?),from)));
                    }
                }
            }
            Some(rows)
        }
    }
}

// Only certified layout rows may be used by a DM restore. The anonymous
// galley is cosmetic; match the same time and sender side as the transcript.
fn laid_friend_reader_rows(
    owner: model::SteamId, peer: model::SteamId, messages: &[model::ChatMessage],
    mut laid: impl Iterator<Item = (f32, f32, bool, u64)>,
) -> Option<Vec<AnchorRow>> {
    let mut rows = Vec::with_capacity(messages.len());
    for m in messages {
        let (top, height, mine, time) = laid.next()?;
        if time != m.time || mine != (m.from == owner) { return None; }
        // A same-second same-sender twin is intentionally ambiguous;
        // unique_anchor_row will not guess using index or message text.
        rows.push(AnchorRow { key: friend_anchor_key(owner, peer, m.friend, m.from, m.time), top, height });
    }
    laid.next().is_none().then_some(rows)
}

fn friend_anchor_key(owner: model::SteamId, peer: model::SteamId, friend: model::SteamId,
    from: model::SteamId, time: u64) -> Option<RowKey> {
    if owner == 0 || peer == 0 || friend != peer || from == 0
        || (from != owner && from != peer) || time == 0 {
        return None;
    }
    Some(((u32::try_from(time).ok()?, 0), from))
}

fn transcript_clip(ui: &super::Ui, area: egui::Rect) -> Option<(f32, f32)> {
    let clip = area.shrink(2.0).intersect(ui.clip_rect());
    clip.is_positive().then(|| (clip.top() - area.top(), clip.bottom() - area.top()))
}

// Called at the root pass boundary, before any replacement cover can
// prevent a second transcript draw. No anchor/scroll is applied here.
pub(super) fn repaint_picker_host_back(bp: &super::BigPicture, app: &crate::app::SteamApp,
    ctx: &egui::Context, target: super::ChatTarget) {
    let key = history_key(bp, ctx);
    let scope = super::Id::unique((reader_scope(app.state.steam_id, app.qam_identity_epochs().0,
        app.state.launch_epoch, target), bp.page_focus_epoch));
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        if let Some(mut history) = d.get_temp::<History>(key).filter(|h| h.scope == Some(scope)) {
            history.repaint_picker_host_back(frame);
            d.insert_temp(key, history);
        }
    });
}

// Called only on a skipped history surface. The caller provides the proof
// that removing the actual ordinary tray would make this same parent paint.
pub(super) fn picker_history_gap(
    bp: &super::BigPicture, ui: &super::Ui, f: &super::Frame, target: super::ChatTarget,
    geometry_and_idle: bool, reopened: bool,
) {
    let ctx = ui.ctx();
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
    let key = history_key(bp, ctx);
    let scope = visit_scope(bp, f, target);
    let frame = ctx.cumulative_frame_nr();
    let eligible = geometry_and_idle && !f.app.demo && !f.app.exiting
        && is_signed_in(&f.app.state) && f.app.state.online() && !bp.chat_follow
        && bp.chat_visible(target, ctx) && super::super::handoff::focused(ctx)
        && ui.is_enabled() && ui.opacity() >= 0.99;
    ctx.data_mut(|d| {
        if let Some(mut history) = d.get_temp::<History>(key).filter(|h| h.scope == Some(scope)) {
            history.cover_reader_with_picker(frame, eligible, reopened);
            d.insert_temp(key, history);
        }
    });
}

pub(super) fn restore_prepend(
    bp: &super::BigPicture, ui: &super::Ui, f: &super::Frame, target: super::ChatTarget,
    area: egui::Rect, keep_input: bool, explicit_scroll: bool, picker_return: bool,
    host_picker_back: Option<bool>, new_input: bool,
) -> Option<f32> {
    if f.app.demo || !is_signed_in(&f.app.state) { return None; }
    let ctx = ui.ctx();
    let key = history_key(bp, ctx);
    let scope = visit_scope(bp, f, target);
    let frame = ctx.cumulative_frame_nr();
    let retained = !ctx.will_discard();
    let visible_surface = bp.chat_visible(target, ctx) && super::super::handoff::focused(ctx)
        && ui.opacity() >= 0.99;
    let visible = visible_surface && ui.is_enabled() && ctx.current_pass_index() == 0 && retained;
    let input_or_motion = keep_input;
    let keep_input = keep_input || !visible;
    // A parked bookmark is not an old gesture or a request. Let only a
    // current authorized transcript resolve it; explicit wheel/D-pad input
    // wins over restoration and a covered pass does not spend it.
    let current = f.app.chat_tab_restore_session.reader_position(
        &f.app.state, &f.app.prefs.chat_tab_restore, target.into());
    let first_pass = ctx.current_pass_index() == 0 && retained;
    let clip_visible = transcript_clip(ui, area).is_some();
    let picker_eligible = picker_return && visible && f.app.state.online() && clip_visible;
    let host_close_eligible = host_picker_back == Some(true) && visible_surface
        && ui.is_visible() && !ui.is_enabled() && clip_visible && f.app.state.online() && !f.app.exiting;
    let (bookmark, picker, parked) = ctx.data_mut(|d| {
        let mut history = d.get_temp::<History>(key).filter(|h| h.scope == Some(scope))?;
        let dormant = f.app.chat_tab_restore_session.has_dormant_reader(
            &f.app.state, &f.app.prefs.chat_tab_restore, target.into());
        let user_scroll = explicit_scroll && visible;
        if user_scroll {
            // Older may still be loading, but its pre-scroll anchor must
            // not move the reader back after a transient empty layout.
            history.forget_prepend_origin();
        }
        let pending = history.bookmark_candidate(current, dormant, user_scroll);
        let mut parked = false;
        let hosted = history.picker_host_back_pending();
        let interrupted = input_or_motion || !f.app.state.online() || (hosted && new_input);
        let picker = if host_picker_back.is_some() {
            // The original host disabled this exact paint. Never relocate or
            // consume here; a discarded pass cannot certify the bridge.
            if retained {
                parked = history.park_picker_host_back(frame,
                    host_close_eligible && pending.is_none() && !history.bookmark_waiting, interrupted);
            }
            None
        } else if first_pass {
            history.take_picker_reading(frame,
                picker_eligible && pending.is_none() && (!hosted || !history.bookmark_waiting),
                keep_input || interrupted)
        } else {
            if retained { history.retire_unqualified_picker_host_back(); }
            None
        };
        d.insert_temp(key, history);
        // Carry the already-qualified host provenance out of this same
        // consume transaction. A parked-but-rejected receipt yields None,
        // so it cannot widen the ordinary picker or reading branch.
        Some((pending, picker.map(|position| (position, hosted)), parked))
    })?;
    if parked { ctx.request_repaint(); }
    if let Some(bookmark) = bookmark {
        if !visible { return None; }
        let clip = transcript_clip(ui, area)?;
        let numbered=bookmark.anchors.iter().flatten().any(|a| (a.row.0).1 != 0);
        let rows = laid_reader_rows(bp, &f.app.state, target, numbered)?;
        // Older data may arrive later. Never turn an unresolved short
        // transcript into an automatic tail-read, or guess another row.
        let offset = relocated_scroll(rows.into_iter(), bookmark.anchors, clip)?;
        ctx.data_mut(|d| {
            if let Some(mut history) = d.get_temp::<History>(key).filter(|h| h.scope == Some(scope)) {
                history.bookmark = None;
                d.insert_temp(key, history);
            }
        });
        return Some(offset);
    }
    let (prepend, reading) = ctx.data_mut(|d| {
        let mut history = d.get_temp::<History>(key).filter(|h| h.scope == Some(scope))?;
        let prepend = history.take_prepend(frame, keep_input);
        let reading = history.take_reading(frame, keep_input);
        d.insert_temp(key, history);
        Some((prepend, reading))
    })?;
    if prepend.is_none() && reading.is_none() && picker.is_none() { return None; }
    let clip = transcript_clip(ui, area)?;
    let rows = laid_reader_rows(bp, &f.app.state, target, true);
    if let Some(anchors) = prepend
        && let Some(offset) = rows.as_deref()
            .and_then(|rows| relocated_scroll(rows.iter().copied(), anchors, clip))
    {
        return Some(offset);
    }
    if let Some((picker, hosted)) = picker {
        // Closed on this exact frame: the existing row key must still be
        // unique. Missing/duplicate rows are never retried as a picker return.
        return rows.as_deref().and_then(|rows|
            relocated_picker_return(rows.iter().copied(), picker, clip, hosted));
    }
    let reading = reading?;
    if let Some(offset) = rows.as_deref()
        .and_then(|rows| relocated_reading(rows.iter().copied(), reading, clip))
    {
        return offset;
    }
    // Only a currently visible same-visit transcript with a paintable clip
    // reaches this point. One incomplete/ambiguous frame can keep the hint;
    // another miss, input, a covered frame or a new visit retires it.
    let deferred = ctx.data_mut(|d| {
        let Some(mut history) = d.get_temp::<History>(key).filter(|h| h.scope == Some(scope))
        else { return false; };
        let deferred = history.defer_reading_once(frame, reading);
        d.insert_temp(key, history);
        deferred
    });
    if deferred { ctx.request_repaint(); }
    None
}

pub(super) fn reader_bookmark_pending(
    bp: &super::BigPicture, ctx: &egui::Context, f: &super::Frame, target: super::ChatTarget,
) -> bool {
    let scope = visit_scope(bp, f, target);
    let key = history_key(bp, ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<History>(key))
        .is_some_and(|history| history.scope == Some(scope)
            && (history.bookmark.is_some() || history.bookmark_waiting || history.bookmark_read_hold
                || history.picker_read_hold || history.reading_deferred(frame)))
}

pub(super) fn record_prepend(
    bp: &super::BigPicture, ui: &super::Ui, f: &super::Frame, target: super::ChatTarget,
    area: egui::Rect, pos: f32, following: bool, overflow: bool, picker_origin: bool,
) {
    if f.app.demo || !is_signed_in(&f.app.state) { return; }
    let ctx = ui.ctx();
    let key = history_key(bp, ctx);
    let scope = visit_scope(bp, f, target);
    let Some(mut history) = ctx.data(|d| d.get_temp::<History>(key)).filter(|h|
        h.scope == Some(scope))
    else { return; };
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
    let visible = bp.chat_visible(target, ctx) && super::super::handoff::focused(ctx)
        && ui.opacity() >= 0.99 && ui.is_enabled();
    let clip = transcript_clip(ui, area);
    // chat_edges tells navigation what the animation targets, not what was
    // painted. The header runs before this pass, and a covered/short viewport
    // can skip the transcript entirely. Only an actual adjacent head paint
    // is allowed to expose Older, including a first page that fits entirely.
    if matches!(target, super::ChatTarget::Group(..))
        || matches!(target,super::ChatTarget::Friend(peer) if f.app.state.friend_history_page(peer).0.is_some()) {
        let at_head = visible && ui.is_enabled() && !bp.chat_keys && !bp.chat_emoticon_picker
            && bp.chat_edges.0 && pos.is_finite() && pos.abs() <= 0.5
            && clip.is_some_and(|(top, _)| top <= 0.5);
        if history.record_head(ctx.cumulative_frame_nr(), at_head) {
            ctx.request_repaint();
        }
    }
    // Existing short-page prepend still captures a head row even when all
    // messages fit. Ordinary reading anchors, however, never own tail mode.
    let waiting = matches!(history.prepend, Some(PrependPosition::Waiting(_)));
    let anchors = if !visible || (following && (overflow || !waiting)) {
        [None; 4]
    } else {
        clip.and_then(|clip|
            Some(visible_anchors(laid_reader_rows(bp, &f.app.state, target, true)?.into_iter(), pos, clip)))
            .unwrap_or_default()
    };
    let frame = ctx.cumulative_frame_nr();
    history.remember_reading(frame, pos, anchors, following || !visible || clip.is_none());
    history.mark_picker_origin(frame, picker_origin && !following && visible
        && clip.is_some() && f.app.state.online() && !f.app.exiting);
    let deferred = history.reading_deferred(frame);
    // Do not persist a transient clamped page as the paging origin or the
    // in-session bookmark until the old reader has had its one retry.
    if !deferred {
        history.remember_prepend(anchors);
    }
    if visible && ui.is_enabled() && ctx.current_pass_index() == 0 && !deferred
        && !history.picker_read_hold && history.bookmark.is_none() && !history.bookmark_waiting {
        let position = (!following && pos.is_finite() && anchors.iter().any(Option::is_some))
            .then_some(crate::app::chat_tab_restore::ReaderPosition { pos, anchors });
        // An incomplete/non-tail projection cannot erase the last known
        // reader just because no unique anchor was painted this frame.
        if following || position.is_some() {
            f.app.chat_tab_restore_session.remember_reader(
                &f.app.state, &f.app.prefs.chat_tab_restore, target.into(), position);
        }
    }
    ctx.data_mut(|d| d.insert_temp(key, history));
}

fn retire_pending_url(ctx: &egui::Context, target: super::ChatTarget) {
    // Do not read or transfer the old message or URL out of its visit.
    ctx.data_mut(|d| d.remove::<Option<String>>(super::Id::unique(("bp-chat-pending-url", target))));
}

pub(super) fn unavailable(bp: &mut super::BigPicture, ui: &super::Ui, f: &super::Frame, top: f32) -> f32 {
    use super::{Id, compact_row, icons, pos2, vec2};
    use i18n::t;
    if !f.app.demo {
        bind_draft_view(bp, &f.app.state);
    }
    let state = &f.app.state;
    let visit_scope = if !f.app.demo && is_signed_in(state) {
        bp.page().chat_target().map(|target| visit_scope(bp, f, target))
    } else { None };
    let was_reading = bp.chat_for.is_some() && bp.chat_for == bp.page().chat_target() && !bp.chat_follow;
    let history_key = history_key(bp, ui.ctx());
    ui.ctx().data_mut(|d| {
        let mut history = d.get_temp::<History>(history_key).unwrap_or_default();
        history.interrupt(visit_scope, was_reading);
        d.insert_temp(history_key, history);
    });
    // Reading-position continuity does not authorize a previous visit's
    // pending link confirmation after the conversation became unavailable.
    if let Some(target) = bp.page().chat_target() {
        retire_pending_url(ui.ctx(), target);
    }
    bp.chat_for = None;
    bp.chat_keys = false;
    bp.chat_emoticon_picker = false;
    if !f.app.demo && bp.stack.last().is_some_and(|page| page.chat_target().is_some()) {
        bp.drafts.suspend(bp.osk.caret);
        bp.osk.reset_focus();
        bp.osk.cancel_confirm();
    } else {
        bp.drafts.cancel_confirmation();
    }
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let rect = egui::Rect::from_min_size(pos2(f.view.left() + f.pad, top + 16.0 * s), vec2(f.view.width() - 2.0 * f.pad, 64.0 * s));
    if steam_skin {
        let p = ui.painter();
        let frame_rect = rect.expand2(vec2(8.0 * s, 8.0 * s));
        let rad = super::paint::radius(zoo::CARD_RADIUS_CSS * s);
        p.rect_filled(frame_rect, rad, SpPalette::GREYNEUTRAL_3);
        p.rect_stroke(frame_rect, rad, egui::Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), egui::StrokeKind::Inside);
    }
    // A room and its parent group can disappear together. A release on the
    // old room's Back row must not also pop the group below it.
    let state = &f.app.state;
    let id = Id::unique(("bp-chat-unavailable", state.steam_id, f.app.qam_identity_epochs().0,
        state.launch_epoch, bp.page_focus_epoch, bp.page().key()));
    let group_id = match bp.page() {
        super::Page::Group(g) => Some(g),
        super::Page::Chat(super::ChatTarget::Group(g, r)) if f.app.state.chat_groups.get(&g)
            .and_then(|group| group.channel(r)).is_some_and(|room| room.voice_allowed) => Some(g),
        _ => None,
    };
    let voice = group_id.and_then(|g| f.app.state.chat_groups.get(&g))
        .and_then(crate::builtin::group_chat::voice_summary);
    let label = voice.as_deref().unwrap_or_else(|| t!("Chat unavailable"));
    let hit = if steam_skin {
        zoo::zoo_action_row(
            ui,
            &mut bp.focus,
            id,
            rect,
            ui.clip_rect(),
            Some(icons::CARET_LEFT),
            label,
            t!("Back"),
            false,
            false,
            s,
        )
    } else {
        compact_row(bp, ui, f, id, rect, icons::CARET_LEFT, label, t!("Back"))
    };
    if hit.activated && !bp.focus.moved && ui.ctx().current_pass_index() == 0 {
        bp.back(f.now);
    } else if bp.focus.current == Some(super::chat_history_id()) {
        bp.focus.current = Some(id);
        bp.focus.moved = true;
    }
    96.0 * s
}

// A room summary has seconds but no ordinal. A different known sender at
// the very same second means the cached tail cannot identify that message.
pub(super) fn group_history_current(last: Option<(u64, model::SteamId)>, summary: u32, sender: u32) -> bool {
    let Some((time, from)) = last else { return summary == 0 && sender == 0 };
    time > u64::from(summary)
        || (time == u64::from(summary) && (sender == 0 || model::steam_id_to_account(from) == sender))
}

// History text is only painted for an empty list. With existing messages
// reserve part of the header for the local connection state instead.
fn notice_width(available: f32, text: f32) -> f32 {
    if !available.is_finite() || !text.is_finite() || available <= 0.0 || text <= 0.0 {
        return 0.0;
    }
    text.min(available * 0.5)
}

// Stacked CJK notices need smaller type and wider center spacing to avoid
// vertical glyph collisions inside the 72-point header.
fn notice_layout(rejected: bool, show_link: bool, scale: f32) -> (f32, f32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    if rejected && show_link {
        (16.0 * scale, 14.0 * scale)
    } else {
        (20.0 * scale, 0.0)
    }
}

fn notice_budget(room: f32, text: f32, rejected_online: bool, scale: f32) -> f32 {
    if !room.is_finite() || !text.is_finite() || !scale.is_finite() || room <= 0.0 || text <= 0.0 {
        return 0.0;
    }
    let scale = scale.max(0.0);
    if rejected_online {
        text.min((room - 80.0 * scale).max(room * 0.5))
    } else {
        notice_width(room, text)
    }
}

// Keep the participant name visible even when both actions are translated.
fn action_width(available: f32, preferred: f32, two: bool, scale: f32) -> f32 {
    if !available.is_finite() || !preferred.is_finite() || !scale.is_finite() || available <= 0.0 || preferred <= 0.0 {
        return 0.0;
    }
    let slots = if two { 2.0 } else { 1.0 };
    let budget = available * 0.76 / slots - 16.0 * scale.max(0.0);
    // At narrow/high-scale sizes, the two short actual targets may still
    // physically fit even when the proportional preferred-width reserve
    // would otherwise hide both. Never exceed the available right-side area.
    let fit = (available / slots - 16.0 * scale.max(0.0)).max(0.0);
    let minimum = (60.0 * scale.max(0.0)).min(fit);
    preferred.max(minimum).min(budget.max(minimum).min(fit))
}

// Keep both 60-point actions reachable when the rejection notice appears.
// 200 * 0.76 leaves two buttons and their 16-point gaps.
fn action_area(total: f32, scale: f32, notice: f32) -> f32 {
    if !total.is_finite() || total <= 0.0 {
        return 0.0;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 0.0 };
    let notice = if notice.is_finite() && notice > 0.0 { notice } else { 0.0 };
    (total - notice).max(200.0 * scale).min(total)
}

fn is_signed_in(state: &client::State) -> bool {
    state.phase == client::state::Phase::LoggedIn && state.steam_id != 0
}

// A late render can coincide with logout, or a new login reusing the same peer/room.
// Bind before restoring a suspended editor or its confirmation, never afterwards.
fn bind_draft_view(bp: &mut super::BigPicture, state: &client::State) {
    bp.bind_chat_account(if is_signed_in(state) && state.account != "demo" { state.steam_id } else { 0 });
}

// Navigation normally selects the draft before input. The header must also
// bind the actual recipient before resuming an editor after a late view change.
// A stale Enter, preedit, picker, or confirmation is not a message to the new peer.
fn enter_draft_target(bp: &mut super::BigPicture, target: super::ChatTarget) {
    // Selection retires a different target's preedit. A redundant open of
    // the current target must not clear native preedit observed before paint.
    bp.drafts.select(Some(target));
    bp.chat_keys = false;
    bp.chat_emoticon_picker = false;
    bp.osk.reset_focus();
    if bp.drafts.observe_visible_target(target) {
        let caret = bp.drafts.composer_caret(target);
        bind_composer_caret(bp, target, caret);
    }
}

fn bind_composer_caret(bp: &mut super::BigPicture, target: super::ChatTarget, caret: usize) {
    // Bind the same field ID the root uses before restoring the offset, or
    // the first physical/OSK edit would sync to this target and move to end.
    let id = super::Id::unique(("bp-osk-chat", target));
    if super::super::typing_target_id(bp, &super::Page::Chat(target)) == Some(id) {
        bp.osk.sync_target(id, &bp.drafts.text);
        bp.osk.caret = caret;
    }
}

fn has_visible_messages(state: &client::State, target: super::ChatTarget) -> bool {
    match target {
        super::ChatTarget::Friend(id) => state.chats.get(&id).is_some_and(|messages| !messages.is_empty()),
        super::ChatTarget::Group(group, room) => state
            .group_messages
            .get(&(group, room))
            .is_some_and(|messages| messages.iter().any(super::chat_invites::visible)),
    }
}

fn show_connection_notice(online: bool, has_messages: bool) -> bool {
    !online && has_messages
}

fn empty_history_label(step: &Step, cached: bool, link: client::Link, signed_in: bool) -> &'static str {
    use i18n::t;
    match step {
        Step::Offline => {
            if signed_in && matches!(link, client::Link::Reconnecting { .. }) {
                t!("Reconnecting…")
            } else {
                t!("You're offline")
            }
        }
        Step::Load | Step::Wait(_) => {
            if cached {
                t!("No messages yet")
            } else {
                t!("Loading…")
            }
        }
        Step::Ready if cached => t!("No messages yet"),
        Step::Ready => t!("Still waiting for chat history"),
    }
}

pub(super) fn header(
    bp: &mut super::BigPicture,
    ui: &super::Ui,
    f: &super::Frame,
    target: super::ChatTarget,
    opened: bool,
    center: egui::Pos2,
) -> (f32, &'static str) {
    use super::{ChatTarget, Id, Kind, button, compact_row, icons, paint, pos2};
    use i18n::t;

    let state = &f.app.state;
    let login = f.app.qam_identity_epochs().0;
    let scope = reader_scope(state.steam_id, login, state.launch_epoch, target);
    let visit_scope = visit_scope(bp, f, target);
    bind_draft_view(bp, state);
    if !f.app.demo {
        // A navigation performed during the paint pass is also an input
        // boundary; never carry the old native IME packet into this visit.
        super::super::chat_drafts::fence_composer_input(bp, ui.ctx(), state, login, Some(target));
    }
    if opened {
        enter_draft_target(bp, target);
        super::chat_invites::returned_to_history(bp, ui, scope, target);
    }
    if bp.drafts.observe_visible_target(target) && let Some(caret) = bp.drafts.resume() {
        bp.osk.reset_focus();
        bind_composer_caret(bp, target, caret);
    }
    let signed_in = is_signed_in(state);
    let online = state.online() && signed_in;
    if bp.drafts.observe_reader(ui.ctx(), state, login, bp.page_focus_epoch, target, online) {
        bp.osk.cancel_confirm();
    }
    if bp.chat_visible(target, ui.ctx())
        && super::super::typing_target_id(bp, &super::Page::Chat(target))
            == Some(Id::unique(("bp-osk-chat", target)))
    {
        if !opened && let Some(caret) = bp.drafts.take_sanitized_caret(
            target, ui.ctx().viewport_id(), ui.ctx().cumulative_frame_nr(), bp.osk.caret)
        {
            bp.osk.caret = caret;
        }
        if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
            bp.drafts.remember_caret(target, bp.osk.caret);
        }
    }
    let delivery = bp.drafts.delivery_status(target, online);
    let restore_offer = bp.drafts.restore_offer(target);
    let draft_problem = bp.drafts.draft_problem(target);
    let send_guard = evaluate_send_guard(online, &bp.drafts.text);
    preserve_blocked_composer(bp, target, send_guard);
    let mut direct_failure = None;
    let mut group_first = None;
    let (cached, cursor, more) = match target {
        ChatTarget::Friend(id) => {
            let (cursor,more,failed)=state.friend_history_page(id);
            direct_failure=failed;
            (state.chats.contains_key(&id),cursor,more)
        }
        ChatTarget::Group(group, room) => {
            let messages = state.group_messages.get(&(group, room));
            let channel = state.chat_groups.get(&group).and_then(|g| g.channel(room));
            let current = messages.zip(channel).is_some_and(|(messages, ch)| {
                group_history_current(room_tail(group, room, messages), ch.time_last_message, ch.accountid_last_message)
            });
            group_first = state.group_history_status(group, room, None);
            let known = state.group_more_history.contains_key(&(group, room));
            let more = online && state.group_more_history.get(&(group, room)) == Some(&true);
            (current && known, page_cursor(state, group, room), more)
        }
    };
    let key = history_key(bp, ui.ctx());
    let now = Instant::now();
    // arrive() and bind_chat_account() clear chat_for. A new view resets
    // timing and cursor data. No raw account, room or text lives in this timer.
    let mut history = ui
        .ctx()
        .data(|d| d.get_temp::<History>(key))
        .unwrap_or_default();
    let changed_scope = history.bind_scope(visit_scope);
    // Same-target account/login/visit replacement may have missed the root's
    // opened flag. Its old reader must not keep the next visit in old history.
    if changed_scope { bp.chat_follow = true; }
    if changed_scope || opened {
        // The overlay is keyed by target outside this module, not by visit.
        // A same-target reopen after an interruption also retires its prompt.
        retire_pending_url(ui.ctx(), target);
        bp.drafts.cancel_confirmation();
    }
    if history.take_reading_position(visit_scope, opened) {
        // chat_page marks every open as tail-following. A room that only
        // disappeared temporarily on this visit still owns its scroller.
        bp.chat_follow = false;
    }
    let fresh_view = changed_scope || opened;
    if fresh_view { history.bookmark_checked = false; history.bookmark_read_hold = false; }
    if !history.bookmark_checked {
        history.bookmark = f.app.chat_tab_restore_session.reader_position(
            state, &f.app.prefs.chat_tab_restore, target.into());
        history.bookmark_waiting = history.bookmark.is_none()
            && f.app.chat_tab_restore_session.has_dormant_reader(state, &f.app.prefs.chat_tab_restore, target.into());
        history.bookmark_checked = !history.bookmark_waiting;
        if history.bookmark.is_some() || history.bookmark_waiting {
            bp.chat_follow = false;
            // Even after relocation, a smaller/clamped viewport does not
            // automatically acknowledge unread messages on a reopened tab.
            history.bookmark_read_hold = true;
        } else { history.bookmark_read_hold = false; }
    }
    let mut step = history.step(now, fresh_view, online, false);
    // An explicit failed read can be retried immediately. No automatic
    // request, resending, focus change, or acknowledgement of unread rows.
    if !fresh_view && online && direct_failure.is_some() && direct_failure!=history.handled_direct_failure {
        history.handled_direct_failure=direct_failure;
        history.older=None;
        history.prepend=None;
        history.requested=now.checked_sub(RETRY_AFTER);
        step=Step::Ready;
    }
    use client::GroupHistoryStatus as GroupRead;
    let mut group_older_failed = false;
    if online && let ChatTarget::Group(group, room) = target {
        history.apply_group_read(now, fresh_view, &mut step, group_first,
            history.older.and_then(|(before, _)| state.group_history_status(group, room, Some(before))), cursor);
        group_older_failed = history.older.is_none() && cursor.is_some_and(|before|
            state.group_history_status(group, room, Some(before)).is_some_and(|(_, s)| s == GroupRead::Failed));
    }
    let group_first_failed = online && matches!(step, Step::Ready)
        && group_first.is_some_and(|(_, s)| s == GroupRead::Failed);
    let rejected = bp.drafts.not_sent(target);
    let pending = history.older;
    let mut earlier = history.earlier(now, &step, cursor, more);
    if online && let ChatTarget::Group(group, room) = target
        && cursor.is_some_and(|before| state.group_history_status(group, room, Some(before))
            .is_some_and(|(_, status)| status == GroupRead::Loading))
    { earlier = Earlier::Pending(std::time::Duration::from_millis(250)); }
    let overlay_open = bp.chat_keys || bp.chat_emoticon_picker;
    history.reconcile_prepend(
        !fresh_view && online && !matches!(step, Step::Load | Step::Offline)
            && bp.chat_visible(target, ui.ctx()) && super::super::handoff::focused(ui.ctx()),
        pending, cursor, now, ui.ctx().cumulative_frame_nr(), overlay_open,
    );
    let mut right = f.view.right() - f.pad;
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    if steam_skin {
        let divider_y = center.y + 40.0 * s;
        ui.painter().hline(
            (f.view.left() + f.pad)..=(f.view.right() - f.pad),
            divider_y,
            egui::Stroke::new(1.0, STEAM_BORDER_SUBTLE),
        );
    }
    use super::super::chat_drafts::DraftProblem;
    use client::chat_delivery::Status as SendStatus;
    let warning = match draft_problem {
        Some(DraftProblem::Capacity) => Some(t!("Draft limit reached")),
        Some(DraftProblem::CheckpointConflict) => Some(t!("Draft changed in another window")),
        Some(DraftProblem::CheckpointUnavailable) => Some(t!("Draft could not be saved")),
        Some(DraftProblem::TooManyUnconfirmed) => Some(t!("Too many unconfirmed sends")),
        None if rejected => Some(t!("Not sent")),
        None => match delivery {
            Some(SendStatus::Pending) => Some(t!("Sending…")),
            Some(SendStatus::Accepted) => Some(t!("Send accepted")),
            Some(SendStatus::Unconfirmed) => Some(t!("Send unconfirmed")),
            None => None,
        },
    };
    if delivery == Some(SendStatus::Pending) {
        // A long-lived RPC must not depend only on input-driven frames.
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    if let Some((attempt, enabled)) = restore_offer {
        let enabled = enabled && !bp.chat_emoticon_picker;
        let label = t!("Restore draft");
        let min = 60.0 * s;
        let width = (paint::text_width(ui.painter(), label, super::w::font(16.0 * s)) + 30.0 * s)
            .max(min).min((right - center.x).max(0.0));
        if width >= min {
            let shown = if width < paint::text_width(ui.painter(), label, super::w::font(16.0 * s)) + 20.0 * s {
                t!("Restore")
            } else { label };
            let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
            let rect = egui::Rect::from_min_size(pos2(right - width, center.y - btn_h * 0.5), egui::vec2(width, btn_h));
            let id = Id::unique(("bp-chat-restore-draft", scope, bp.page_focus_epoch, attempt));
            let hit = zoo::zoo_focus_button(
                ui, &mut bp.focus, id, rect, ui.clip_rect(), None, shown,
                zoo::ZooButtonState::Idle, false, enabled, s,
            );
            if hit.activated && enabled && !fresh_view && ui.ctx().current_pass_index() == 0
                && !bp.focus.moved && !bp.chat_keys && !bp.osk.composing()
                && bp.chat_visible(target, ui.ctx()) && super::super::handoff::focused(ui.ctx())
                && bp.drafts.restore_unconfirmed(state.steam_id, target, attempt)
            {
                let input = super::chat_input_id();
                bp.osk.reset_focus();
                let caret = bp.drafts.text.chars().count();
                bind_composer_caret(bp, target, caret);
                bp.drafts.remember_caret(target, bp.osk.caret);
                bp.focus.current = Some(input);
                bp.focus.by_pointer = false;
                bp.focus.moved = true;
                bp.preferred = Some(input);
                ui.ctx().request_repaint();
            }
            right = rect.left() - 16.0 * s;
        }
    }
    let show_link = group_first_failed || group_older_failed
        || show_connection_notice(online, has_visible_messages(state, target));
    let (notice_size, notice_offset) = notice_layout(warning.is_some(), show_link, s);
    let reserved = warning.map(|text| paint::text_width(ui.painter(), text, super::w::font_semibold(notice_size)))
        .unwrap_or(0.0);
    let available = action_area(right - center.x, s, reserved);
    if let Earlier::Pending(delay) = earlier {
        ui.ctx().request_repaint_after(delay);
        let loading_font = super::w::font_medium(20.0 * s);
        let loading_width = notice_width(available, paint::text_width(ui.painter(), t!("Loading…"), loading_font.clone()));
        if loading_width > 0.0 {
            let loading_color = if steam_skin { STEAM_TEXT_SECONDARY } else { f.t.text_dim };
            let bounds = paint::line(ui.painter(), pos2(right, center.y), egui::Align2::RIGHT_CENTER,
                t!("Loading…"), loading_font, loading_color, loading_width);
            right = bounds.left() - 16.0 * s;
        }
    } else {
        if hold_prepend_head(fresh_view, online, bp.chat_edges.0,
            pending.filter(|(_, at)| now.saturating_duration_since(*at) <= RETRY_AFTER), cursor) {
            // A short first page used to fit entirely. Keep the earlier
            // messages in view instead of following the newly extended tail.
            bp.chat_follow = false;
        }
        let show_older = !fresh_view && bp.chat_edges.0 && history.head_painted(ui.ctx().cumulative_frame_nr())
            && !bp.chat_keys && !bp.chat_emoticon_picker && matches!(earlier, Earlier::Available(_));
        let refresh = step == Step::Ready;
        for (older, shown) in [(false, refresh), (true, show_older)] {
            if !shown {
                continue;
            }
            let (label, icon) = if older {
                (if group_older_failed { t!("Retry") } else { t!("Load older messages") }, icons::CARET_UP)
            } else {
                // Make it clear that retrying history cannot resend a draft.
                let label = if rejected { t!("Refresh chat history") } else if group_first_failed || !cached { t!("Retry") } else { t!("Refresh") };
                (label, icons::REFRESH)
            };
            let preferred = if steam_skin {
                let text = format!("{icon}  {label}");
                (paint::text_width(ui.painter(), &text, super::w::font(16.0 * s))
                    + zoo::BUTTON_PAD_X_CSS * 2.0 * s)
                    .max(88.0 * s)
            } else {
                paint::pill_width(ui, true, label, s)
            };
            let width = action_width(available, preferred, refresh && show_older, s);
            if width < 60.0 * s {
                continue;
            }
            let id = if older {
                let ticket=match target {
                    ChatTarget::Friend(peer)=>f.app.state.friend_history_revision(peer),
                    ChatTarget::Group(group,room)=>cursor.and_then(|c|f.app.state.group_history_status(group,room,Some(c)).map(|(revision,_)|revision)),
                };
                Id::unique(("bp-chat-older", scope, bp.page_focus_epoch, cursor, ticket))
            } else {
                Id::unique(("bp-chat-refresh", scope, bp.page_focus_epoch, cached, rejected, group_first.map(|(r,_)|r)))
            };
            let (at, hit) = if steam_skin {
                let btn_h = (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX);
                let at = pos2(right - width, center.y - btn_h * 0.5);
                let rect = egui::Rect::from_min_size(at, egui::vec2(width, btn_h));
                let shown_label = if width < preferred {
                    if older { t!("Older") } else if rejected { t!("Refresh") } else { label }
                } else {
                    label
                };
                let hit = zoo::zoo_focus_button(
                    ui,
                    &mut bp.focus,
                    id,
                    rect,
                    ui.clip_rect(),
                    Some(icon),
                    shown_label,
                    zoo::ZooButtonState::Idle,
                    false,
                    true,
                    s,
                );
                (at, hit)
            } else {
                let at = pos2(right - width, center.y - 36.0 * s);
                let hit = if width < preferred {
                    let rect = egui::Rect::from_min_size(at, egui::vec2(width, 72.0 * s));
                    let short = if older { t!("Older") } else if rejected { t!("Refresh") } else { label };
                    compact_row(bp, ui, f, id, rect, icon, short, "")
                } else {
                    button(bp, ui, f, id, at, width, Some(icon), label, Kind::Secondary, None).1
                };
                (at, hit)
            };
            right = at.x - 16.0 * s;
            if hit.activated && !fresh_view && ui.ctx().current_pass_index() == 0
                && !ui.ctx().will_discard() && ui.is_enabled()
                && !super::BigPicture::chat_back_frame(ui.ctx())
                && !bp.focus.moved && !bp.chat_keys && !bp.chat_emoticon_picker && !bp.osk.composing()
                && !f.x && !f.y && (!older || bp.chat_nudge == 0.0)
                && bp.chat_visible(target, ui.ctx()) && super::super::handoff::focused(ui.ctx())
            {
                if older {
                    if let Earlier::Available(before) = earlier
                        && let Some(command)=older_request(&f.app.state,target,before)
                    {
                        history.admit_head_prepend(
                            before, now, &mut bp.chat_follow, matches!(target, ChatTarget::Friend(_)));
                        if let ChatTarget::Group(group, room) = target {
                            history.group_older_seen = state.group_history_status(group, room, Some(before));
                        }
                        f.app.client.send(command);
                    }
                } else {
                    step = history.step(now, false, online, true);
                    history.initial = cursor;
                    history.older = None;
                    history.prepend = None;
                }
                // Retire the button press with this page, never on Send.
                bp.drafts.cancel_confirmation();
                bp.focus.current = Some(super::chat_history_id());
                ui.ctx().request_repaint();
                break;
            }
        }
    }
    match step {
        Step::Wait(delay) => ui.ctx().request_repaint_after(delay),
        Step::Load => {
            f.app.client.send(request(target));
            ui.ctx().request_repaint_after(RETRY_AFTER);
        }
        Step::Offline | Step::Ready => {}
    }
    let empty = if group_first_failed || group_older_failed { t!("Failed") }
        else { empty_history_label(&step, cached, state.link, signed_in) };
    if warning.is_some() || show_link {
        let painter = ui.painter();
        let font = super::w::font_semibold(notice_size);
        let mut used = 0.0_f32;
        let danger_col = if steam_skin { STEAM_DANGER_RED } else { f.t.danger };
        let away_col = if steam_skin { STEAM_WARNING_AMBER } else { f.t.away };
        let warning_col = if draft_problem.is_some() || rejected || delivery == Some(SendStatus::Unconfirmed) {
            danger_col
        } else if steam_skin { STEAM_TEXT_SECONDARY } else { f.t.text_dim };
        for (label, y, color, exact_width) in [
            (warning, center.y - notice_offset, warning_col, Some(reserved)),
            (show_link.then_some(empty), center.y + notice_offset, away_col, None),
        ] {
            if let Some(label) = label {
                let room = right - center.x;
                let text_width = exact_width.unwrap_or_else(|| paint::text_width(painter, label, font.clone()));
                let width = notice_budget(room, text_width, warning.is_some() && online, s);
                if width > 0.0 {
                    paint::line(painter, pos2(right, y), egui::Align2::RIGHT_CENTER, label, font.clone(), color, width);
                    used = used.max(width);
                }
            }
        }
        if used > 0.0 {
            right -= used + 16.0 * s;
        }
    }
    if warning.is_none() && !show_link && let ChatTarget::Group(g, _) = target
        && let Some(voice) = state.chat_groups.get(&g).and_then(crate::builtin::group_chat::voice_summary)
    {
        let width = notice_width(right - center.x, paint::text_width(ui.painter(), &voice, super::w::font_medium(16.0 * s)));
        if width > 0.0 {
            let voice_col = if steam_skin { SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
            let label = paint::line(ui.painter(), pos2(right, center.y), egui::Align2::RIGHT_CENTER,
                &voice, super::w::font_medium(16.0 * s), voice_col, width);
            right = label.left() - 16.0 * s;
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, history));
    (right.max(center.x), empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn w52_dm_restore_typed_roster_drives_first_open_prepend_reconnect_and_readd() {
        use crate::app::chat_tab_restore::{ReaderPosition, Saved, Session, Target, View};

        const OWNER: u64 = 0x7f10_0001_0000_000b;
        const PEER: u64 = 0x7f10_0001_0000_0063;
        let target = Target::Friend(PEER);
        let clip = (0.0, 25.0);
        let (mut session, mut saved) = (Session::default(), Saved::default());
        assert!(saved.set_enabled(OWNER, saved.revision(), true));
        let mut first_view = None;
        let mut reconnected_view = None;
        let mut checked = Vec::new();
        let rows = |state: &client::State| {
            let messages = state.chats.get(&PEER).unwrap();
            // Fixed layout measurements, actual UI row certification. A stale
            // cache with the wrong last time (or sender) must be refused.
            let mut layout: Vec<_> = messages.iter().enumerate().map(|(i, m)|
                (i as f32 * 30.0, 30.0, m.from == state.steam_id, m.time)).collect();
            let checked = laid_friend_reader_rows(OWNER, PEER, messages, layout.iter().copied()).unwrap();
            let last = layout.last_mut().unwrap();
            last.3 += 1;
            assert!(laid_friend_reader_rows(OWNER, PEER, messages, layout.iter().copied()).is_none());
            let last = layout.last_mut().unwrap();
            last.3 -= 1;
            last.2 = !last.2;
            assert!(laid_friend_reader_rows(OWNER, PEER, messages, layout.into_iter()).is_none());
            checked
        };

        client::session::desktop_chat_restore_fixture::replay(|stage, state, event| {
            let removed = session.observe(state, event, &mut saved);
            if matches!(stage, "login" | "epoch" | "online") { return; }
            checked.push(stage);
            let fresh = |s: &Session, saved: &Saved| {
                let scope = s.current(state).expect("current online login");
                let list = View::request(s, state, saved, scope, 1, 1).unwrap();
                let items = list.items(s, state, saved, scope, 1);
                (scope, list, items)
            };
            match stage {
                "first-raw" | "reconnect-raw" | "removed-typed" | "readded-raw" => {
                    let (scope, _, items) = fresh(&session, &saved);
                    assert!(items.is_empty(), "{stage}");
                    let revision = saved.revision();
                    assert!(!session.record(state, &mut saved, scope, revision, target), "{stage}");
                    assert!(session.reader_position(state, &saved, target).is_none(), "{stage}");
                    assert_eq!(session.has_dormant_reader(state, &saved, target), stage == "reconnect-raw");
                }
                "first-typed" => {
                    let (scope, _, initial) = fresh(&session, &saved);
                    assert!(initial.is_empty());
                    let revision = saved.revision();
                    assert!(session.record(state, &mut saved, scope, revision, target));
                    let (_, list, items) = fresh(&session, &saved);
                    assert_eq!(items.len(), 1);
                    assert!(items[0].target == target && list.permits(&session, state, &saved, scope, 1, items[0]));
                    first_view = Some((list, items[0]));
                }
                "first-history" => {
                    let rows = rows(state);
                    let anchors = visible_anchors(rows.iter().copied(), 5.0, clip);
                    assert_eq!(anchors[0].unwrap().row, ((20, 0), PEER));
                    assert_eq!(anchors[0].unwrap().inset, -5.0);
                    session.remember_reader(state, &saved, target, Some(ReaderPosition { pos: 5.0, anchors }));
                }
                "prepend" | "reloaded-history" => {
                    let rows = rows(state);
                    let position = session.reader_position(state, &saved, target).expect("authorized reader");
                    assert_eq!(rows.len(), 3);
                    let pos = relocated_scroll(rows.iter().copied(), position.anchors, clip).unwrap();
                    assert_eq!(pos, 35.0, "{stage}: retain the same visible row and inset");
                    session.remember_reader(state, &saved, target, Some(ReaderPosition {
                        pos, anchors: visible_anchors(rows.iter().copied(), pos, clip),
                    }));
                }
                "offline" => {
                    assert!(session.current(state).is_none());
                    assert!(session.reader_position(state, &saved, target).is_none());
                    assert!(session.has_dormant_reader(state, &saved, target));
                }
                "reconnect-typed" => {
                    let (scope, list, items) = fresh(&session, &saved);
                    let (old, item) = first_view.as_ref().unwrap();
                    assert!(!old.permits(&session, state, &saved, scope, 1, *item));
                    assert_eq!(items.len(), 1);
                    assert!(list.permits(&session, state, &saved, scope, 1, items[0]));
                    assert_eq!(session.reader_position(state, &saved, target).unwrap().pos, 35.0);
                    reconnected_view = Some((list, items[0]));
                }
                "removed-raw" => {
                    assert!(removed.as_slice() == [target]);
                    assert!(fresh(&session, &saved).2.is_empty());
                    assert!(!session.has_dormant_reader(state, &saved, target));
                    assert!(session.reader_position(state, &saved, target).is_none());
                }
                "readded-typed" => {
                    let (scope, _, items) = fresh(&session, &saved);
                    assert!(items.is_empty());
                    assert!(session.reader_position(state, &saved, target).is_none());
                    let (old, item) = reconnected_view.as_ref().unwrap();
                    assert!(!old.permits(&session, state, &saved, scope, 1, *item));
                    let revision = saved.revision();
                    assert!(session.record(state, &mut saved, scope, revision, target));
                    let (_, new, items) = fresh(&session, &saved);
                    assert_eq!(items.len(), 1);
                    assert!(new.permits(&session, state, &saved, scope, 1, items[0]));
                    assert!(!old.permits(&session, state, &saved, scope, 1, *item));
                    assert!(session.reader_position(state, &saved, target).is_none());
                }
                other => panic!("unexpected trace stage: {other}"),
            }
        });
        assert_eq!(checked, ["first-raw", "first-typed", "first-history", "prepend", "offline",
            "reconnect-raw", "reconnect-typed", "reloaded-history", "removed-raw", "removed-typed",
            "readded-raw", "readded-typed"]);
    }


    #[test]
    fn w51_retire_pending_link_is_scoped_to_the_interrupted_conversation() {
        use super::super::{ChatTarget, Id};
        let a = ChatTarget::Friend(91);
        let b = ChatTarget::Group(92, 93);
        let key = |target| Id::unique(("bp-chat-pending-url", target));
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(key(a), Some(String::from("synthetic-a")));
            d.insert_temp(key(b), Some(String::from("synthetic-b")));
        });
        retire_pending_url(&ctx, a);
        assert!(ctx.data(|d| d.get_temp::<Option<String>>(key(a))).is_none());
        assert_eq!(ctx.data(|d| d.get_temp::<Option<String>>(key(b))), Some(Some(String::from("synthetic-b"))));
    }

    #[test]
    fn c02_08_chat_drafts_and_history_isolate_strictly_across_account_switch() {
        use super::super::{BigPicture, ChatTarget};
        let target = ChatTarget::Friend(9);
        let mut bp = BigPicture::default();
        let mut state = client::State::default();
        state.steam_id = 7;
        state.phase = client::state::Phase::LoggedIn;
        bind_draft_view(&mut bp, &state);
        bp.drafts.select(Some(target));
        let mut history = History::default();
        let now = Instant::now();
        history.bind_scope(super::super::Id::unique((state.steam_id, target)));
        history.older = Some(((10, 1), now));
        bp.drafts.text = "owner seven draft".into();
        let guard = evaluate_send_guard(false, &bp.drafts.text);
        assert_eq!(guard, SendGuard::Offline);
        bp.focus.current = Some(super::super::Id::unique(("bp-chat-send", target)));
        preserve_blocked_composer(&mut bp, target, guard);
        assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
        assert_eq!(bp.drafts.text, "owner seven draft");
        assert!(!preview_text(&bp.drafts.text, true).contains("owner seven"));
        bp.drafts.rendered(target);
        bp.drafts.request(target);
        bp.drafts.suspend(3);
        state.steam_id = 8;
        assert!(history.bind_scope(super::super::Id::unique((state.steam_id, target))));
        assert!(history.older.is_none() && history.requested.is_none());
        bind_draft_view(&mut bp, &state);
        bp.drafts.select(Some(target));
        assert!(bp.drafts.resume().is_none());
        assert!(bp.drafts.text.is_empty());
        assert!(bp.drafts.take_send(8, target, true, false).is_none());
        bp.drafts.text = "owner eight draft".into();
        bp.drafts.rendered(target);
        bp.drafts.request(target);
        state.steam_id = 0;
        bind_draft_view(&mut bp, &state);
        assert!(bp.drafts.text.is_empty());
        assert!(bp.drafts.take_send(8, target, true, false).is_none());
        assert_eq!(evaluate_send_guard(true, " \t\u{202E} "), SendGuard::EmptyDraft);
    }

    #[test]
    fn opening_a_friend_revokes_old_enter_but_preserves_each_editable_draft() {
        use super::super::{BigPicture, ChatTarget};
        let (a, b) = (ChatTarget::Friend(921), ChatTarget::Friend(922));
        let mut bp = BigPicture::default();
        let mut state = client::State::default();
        state.steam_id = 19;
        state.phase = client::state::Phase::LoggedIn;
        bind_draft_view(&mut bp, &state);
        enter_draft_target(&mut bp, a);
        bp.drafts.text = "draft A".into();
        bp.drafts.rendered(a);
        bp.drafts.request(a);
        bp.chat_keys = true;
        bp.chat_emoticon_picker = true;
        bp.drafts.system_preedit(true);
        enter_draft_target(&mut bp, b);
        assert!(!bp.chat_keys && !bp.chat_emoticon_picker && bp.drafts.text.is_empty());
        assert!(bp.drafts.take_send(19, a, true, false).is_none());
        assert!(bp.drafts.take_send(19, b, true, false).is_none());
        bp.drafts.text = "draft B".into();
        bp.drafts.suspend(3);
        enter_draft_target(&mut bp, a);
        assert_eq!(bp.drafts.text, "draft A");
        assert_eq!(bp.osk.caret, 7);
        assert!(bp.drafts.resume().is_none());
        enter_draft_target(&mut bp, b);
        assert_eq!(bp.drafts.text, "draft B");
        assert!(bp.drafts.take_send(19, b, true, false).is_none());
    }

    #[test]
    fn wave9b_chat_pane_surfaces_remain_distinct() {
        assert_eq!(pane_surfaces(false),
            (egui::Color32::from_black_alpha(64), egui::Color32::from_black_alpha(90)));
        assert_eq!(pane_surfaces(true), (STEAM_ROSTER_BG, STEAM_TRANSCRIPT_BG));
    }

    #[test]
    fn w47_same_visit_unavailability_preserves_reader_position_not_page_request() {
        use super::super::ChatTarget;
        let target = ChatTarget::Group(7, 8);
        let visit = |login, epoch, target, generation|
            super::super::Id::unique((reader_scope(1, login, epoch, target), generation));
        let scope = visit(2, 3, target, 4);
        let now = Instant::now();
        let mut history = History { scope: Some(scope), requested: Some(now),
            initial: Some((10, 2)), older: Some(((10, 2), now)), ..History::default() };
        history.interrupt(Some(scope), true);
        history.interrupt(Some(scope), false);
        assert!(history.requested.is_none() && history.older.is_none() && history.initial.is_none());
        assert!(!history.take_reading_position(scope, false));
        assert!(history.take_reading_position(scope, true));
        assert!(!history.take_reading_position(scope, true));

        for other in [
            visit(9, 3, target, 4), visit(2, 9, target, 4), visit(2, 3, target, 9),
            visit(2, 3, ChatTarget::Group(7, 9), 4),
        ] {
            history.bind_scope(scope);
            history.interrupt(Some(scope), true);
            assert!(history.bind_scope(other));
            assert!(!history.take_reading_position(other, true));
        }
        history.bind_scope(scope);
        history.interrupt(Some(scope), false); // Was following the tail.
        assert!(!history.take_reading_position(scope, true));
    }

    #[test]
    fn earlier_pages_use_the_oldest_room_ordinal_even_when_deleted() {
        let mut first = model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 7, ordinal: 9,
            invite: None, group_invite: None, deleted: true, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        assert_eq!(oldest_cursor(3, 4, &first), Some((7, 9)));
        assert_eq!(oldest_cursor(3, 5, &first), None);
        let mut older = first.clone();
        older.ordinal = 7;
        let mut foreign = older.clone();
        foreign.chat_id = 8;
        foreign.time = 2;
        let mut state = client::State::default();
        state.apply(&client::Event::ChatGroups(vec![model::ChatGroup {
            id: 3, my_rank: 20, time_joined: 1, default_role_id: 7,
            role_actions: vec![model::ChatRoleActions {
                role_id: 7, can_view_history: true, ..Default::default()
            }],
            rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        }]));
        let page = |items| client::Event::GroupHistory {
            group_id: 3, chat_id: 4, prepend: false, more: true, messages: items,
        };
        state.apply(&page(vec![first.clone()]));
        assert_eq!(page_cursor(&state, 3, 4), Some((7, 9)));
        state.apply(&client::Event::GroupMessage(foreign));
        state.apply(&client::Event::GroupMessage(older.clone()));
        assert_eq!(page_cursor(&state, 3, 4), Some((7, 9)), "late live row is not a page");
        state.apply(&page(vec![older]));
        assert_eq!(page_cursor(&state, 3, 4), Some((7, 7)));
        first.time = u64::from(u32::MAX) + 1;
        assert_eq!(oldest_cursor(3, 4, &first), None);
        first.time = 0;
        assert_eq!(oldest_cursor(3, 4, &first), None);
    }

    #[test]
    fn m46u_two_group_reopen_keeps_reader_after_overlapping_and_late_history() {
        use super::super::ChatTarget;
        use crate::app::chat_tab_restore::ReaderPosition;
        use model::{ChatGroup, ChatRoleActions, ChatRoomChannel, GroupMessage};

        const A: (u64, u64) = (8, 9);
        const B: (u64, u64) = (18, 19);
        let now = Instant::now();
        let clip = (2.0, 52.0);
        let login = 6;
        let launch = 2;
        let owner = 11;
        let scope = |(group, room), visit| super::super::Id::unique((
            reader_scope(owner, login, launch, ChatTarget::Group(group, room)), visit,
        ));
        let group = |(id, room)| ChatGroup {
            id, my_rank: 20, time_joined: 1, default_role_id: 7,
            role_actions: vec![ChatRoleActions { role_id: 7, can_view_history: true, ..Default::default() }],
            rooms: vec![ChatRoomChannel { id: room, ..Default::default() }],
            ..Default::default()
        };
        let message = |(group_id, chat_id), time, ordinal| GroupMessage {
            group_id, chat_id, from: 12, time, ordinal, text: "synthetic".into(), invite: None,
            group_invite: None, deleted: false, server_msg: None, reactions: vec![],
            mentioned_me: false, media: vec![],
        };
        let page = |(group_id, chat_id), prepend, messages| client::Event::GroupHistory {
            group_id, chat_id, prepend, more: true, messages,
        };
        let laid = |state: &client::State, (g, r)| {
            state.group_messages.get(&(g, r)).unwrap().iter()
                .filter(|m| super::super::chat_invites::visible(m))
                .enumerate().map(|(index, m)| AnchorRow {
                    key: oldest_cursor(g, r, m)
                        .filter(|&(_, ordinal)| ordinal != 0 && m.from != 0 && m.server_msg.is_none())
                        .map(|cursor| (cursor, m.from)),
                    top: index as f32 * 40.0,
                    height: 40.0,
                }).collect::<Vec<_>>()
        };
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: String::new() });
        state.apply(&client::Event::ChatGroups(vec![group(A), group(B)]));
        // The two groups intentionally share server row IDs, so time/ordinal
        // alone cannot certify the scope of a pending read or paint.
        let seed = |room| vec![message(room,30,1), message(room,30,2), message(room,31,1)];
        state.apply(&page(A,false,seed(A)));
        state.apply(&page(B,false,seed(B)));
        let a_view = laid(&state,A);
        let a_anchors = visible_anchors(a_view.into_iter(),45.0,clip);
        let bookmark = ReaderPosition { pos:45.0, anchors:a_anchors };
        assert_eq!(bookmark.anchors[0].unwrap().row, ((30,2),12));

        let mut history = History::default();
        assert!(history.bind_scope(scope(A,20)));
        let before = page_cursor(&state,A.0,A.1).unwrap();
        history.begin_prepend(before,now);
        history.remember_prepend(a_anchors);
        history.remember_reading(20,45.0,a_anchors,false);
        assert!(history.bind_scope(scope(B,21)));
        assert!(history.older.is_none() && history.prepend.is_none());
        assert!(history.take_reading(21,false).is_none());

        let b_before = page_cursor(&state,B.0,B.1).unwrap();
        history.begin_prepend(b_before,now);
        history.remember_prepend(visible_anchors(laid(&state,B).into_iter(),5.0,clip));
        let pending = history.older;
        // A cached reply may become available while B is active. It only
        // advances A's frontier and must not consume B's own prepend.
        state.apply(&page(A,true,vec![message(A,20,1),message(A,30,1),message(A,30,1)]));
        assert_eq!(page_cursor(&state,A.0,A.1),Some((20,1)));
        let b_cursor = page_cursor(&state,B.0,B.1);
        assert_eq!(b_cursor,Some(b_before));
        assert_eq!(history.earlier(now,&Step::Ready,b_cursor,true),Earlier::Pending(RETRY_AFTER));
        history.reconcile_prepend(true,pending,b_cursor,now,21,false);
        assert!(history.take_prepend(21,false).is_none());
        assert_eq!(laid(&state,A).len(),4);
        assert_eq!(laid(&state,B).len(),3);

        assert!(history.bind_scope(scope(A,22)));
        assert!(history.older.is_none() && history.prepend.is_none());
        // Use the authorized tab-session candidate for the new visit, not
        // the retired request. Duplicate overlapping rows remain unique.
        history.bookmark = Some(bookmark);
        let restored = history.bookmark_candidate(Some(bookmark),false,false).unwrap();
        assert_eq!(relocated_scroll(laid(&state,A).into_iter(),restored.anchors,clip),Some(85.0));
        state.apply(&page(B,true,vec![message(B,10,1),message(B,30,1)]));
        assert_eq!(relocated_scroll(laid(&state,A).into_iter(),restored.anchors,clip),Some(85.0));
        assert!(history.bookmark_candidate(Some(bookmark),false,true).is_none());

        state.apply(&client::Event::ChatGroupRemoved(A.0));
        state.apply(&page(A,true,vec![message(A,10,1)]));
        assert!(state.group_messages.get(&A).is_none());
        assert!(page_cursor(&state,A.0,A.1).is_none());
        assert_eq!(laid(&state,B).len(),4);
    }

    #[test]
    fn w52_history_head_requires_a_recent_paint_on_the_same_visit() {
        let mut history = History::default();
        let room = super::super::Id::unique("synthetic-room");
        assert!(history.bind_scope(room));
        assert!(!history.head_painted(10));
        // The nudge can target zero while the painted viewport is still moving.
        assert!(!history.record_head(10, false));
        assert!(!history.head_painted(11));
        assert!(history.record_head(11, true));
        assert!(history.head_painted(12));
        assert!(!history.record_head(12, true));
        // No transcript after a covered frame: the previous head is stale.
        assert!(!history.head_painted(14));
        assert!(history.record_head(14, true));
        assert!(history.record_head(15, false));
        assert!(!history.head_painted(16));
        assert!(history.record_head(16, true));
        assert!(history.bind_scope(room.with("other-visit")));
        assert!(!history.head_painted(17));
    }

    #[test]
    fn earlier_page_wait_revokes_on_reopen_disconnect_and_cursor_change() {
        let mut h = History::default();
        let t = Instant::now();
        let cursor = (20, 3);
        let wait = Step::Wait(RETRY_AFTER);
        assert_eq!(h.earlier(t, &Step::Load, None, true), Earlier::Hidden);
        assert_eq!(h.earlier(t, &wait, Some(cursor), true), Earlier::Available(cursor));
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t, &wait, Some(cursor), true), Earlier::Pending(RETRY_AFTER));
        assert_eq!(h.earlier(t, &wait, Some((20, 1)), true), Earlier::Available((20, 1)));
        assert!(h.older.is_none());
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t, &Step::Offline, None, true), Earlier::Hidden);
        assert!(h.older.is_none());
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t, &Step::Load, Some(cursor), true), Earlier::Hidden);
        assert_eq!(h.earlier(t, &wait, Some(cursor), true), Earlier::Hidden);
        assert!(h.older.is_none());
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t + RETRY_AFTER, &Step::Ready, Some(cursor), true), Earlier::Available(cursor));
        assert!(h.older.is_none());
    }

    #[test]
    fn w52_prepend_keeps_the_same_partially_visible_room_row_at_its_clip_offset() {
        let row = |time, ordinal, top, height| AnchorRow {
            key: Some(((time, ordinal), 7)), top, height,
        };
        let a = row(30, 1, 10.0, 35.0);
        let b = row(30, 2, 51.0, 55.0);
        let c = row(31, 1, 112.0, 40.0);
        let unconfirmed = AnchorRow { key: None, top: 50.0, height: 39.0 };
        let anchors = visible_anchors([a, unconfirmed, b, c].into_iter(), 54.0, (2.0, 94.0));
        assert_eq!(anchors[0], Some(VisibleAnchor { row: ((30, 2), 7), inset: -5.0 }));

        // Older page, asynchronous new tail, and a new clip inset. Keep
        // the exact old identity despite a same-second sibling.
        let page = [row(29, 3, 10.0, 75.0), row(30, 1, 95.0, 54.0),
            row(30, 2, 159.0, 70.0), row(31, 1, 246.0, 40.0), row(32, 1, 300.0, 40.0)];
        let clip = (7.0, 99.0);
        assert_eq!(relocated_scroll(page.into_iter(), anchors, clip), Some(157.0));
        // If the old first row vanished or now has a duplicate, only an
        // independently identified old visible neighbor can replace it.
        assert_eq!(relocated_scroll(page.into_iter().filter(|r| r.key != b.key), anchors, clip), Some(183.0));
        assert_eq!(relocated_scroll(page.into_iter().chain([b]), anchors, clip), Some(183.0));
        assert_eq!(relocated_scroll(page.into_iter().filter(|r| r.key != b.key && r.key != c.key), anchors, clip), None);
        let collapsed = [row(30, 2, 159.0, 3.0)];
        assert_eq!(relocated_scroll(collapsed.into_iter(), anchors, clip), Some(154.0));
    }

    #[test]
    fn m57e_group_older_parks_short_head_before_live_tail_extends_it() {
        let now = Instant::now();
        let clip = (2.0, 72.0);
        let row = |time, ordinal, top| AnchorRow {
            key: Some(((time, ordinal), 7)), top, height: 28.0,
        };
        let old = [row(30, 1, 8.0), row(30, 2, 40.0)];
        let live = [old[0], old[1], row(32, 1, 77.0)];
        let final_page = [row(20, 1, 8.0), row(30, 1, 40.0), row(30, 2, 72.0), row(32, 1, 109.0)];
        let before = (30, 1);
        let older = Some((20, 1));
        let visit = super::super::Id::unique(("m57e-short-group", 1_u8));
        let other = super::super::Id::unique(("m57e-short-group", 2_u8));
        let mut history = History::default();
        history.bind_scope(visit);
        for (direct, case) in [(false, "group"), (true, "direct control")] {
            let mut follow = true;
            history.admit_head_prepend(before, now, &mut follow, direct);
            history.remember_prepend(visible_anchors(old.into_iter(), 0.0, clip));
            let pending = history.older;
            // Overlapping data has the same cursor while a live tail grows
            // the formerly fitting transcript. Caller only targets max if
            // follow was not retired by the accepted Older action.
            assert_eq!(history.earlier(now, &Step::Ready, Some(before), true), Earlier::Pending(RETRY_AFTER));
            history.reconcile_prepend(true, pending, Some(before), now, 10, false);
            assert!(history.take_prepend(10, follow).is_none());
            let max = 105.0 - (clip.1 - clip.0);
            let pos = if follow { max } else { 0.0 };
            assert_eq!(pos, 0.0, "{case}: accepted Older must not follow the new tail");
            follow = follow_after_scroll(follow, false, pos, max);
            history.remember_prepend(visible_anchors(live.into_iter(), pos, clip));
            let pending = history.older;
            assert_eq!(history.earlier(now, &Step::Ready, older, false), Earlier::Hidden);
            history.reconcile_prepend(true, pending, older, now, 11, false);
            assert_eq!(history.take_prepend(11, follow)
                .and_then(|anchors| relocated_scroll(final_page.into_iter(), anchors, clip)), Some(32.0));
            assert!(history.take_prepend(11, false).is_none());
            // Replaying the same final page cannot resurrect the request.
            history.reconcile_prepend(true, history.older, older, now, 12, false);
            assert!(history.take_prepend(12, false).is_none() && history.older.is_none());
            assert_eq!(history.bookmark_read_hold, direct);
            assert!(follow_after_scroll(false, true, max, max), "explicit tail movement remains available");
        }
        let mut follow = true;
        history.admit_head_prepend(before, now, &mut follow, false);
        history.remember_prepend(visible_anchors(old.into_iter(), 0.0, clip));
        assert!(history.bind_scope(other));
        history.reconcile_prepend(true, history.older, older, now, 13, false);
        assert!(history.older.is_none() && history.take_prepend(13, false).is_none());
    }

    #[test]
    fn w52_prepend_anchor_is_once_per_live_request_not_a_scroll_or_room_override() {
        let now = Instant::now();
        let anchor = VisibleAnchor { row: ((30, 2), 7), inset: -5.0 };
        let before = (30, 1);
        let older = Some((20, 5));
        let visit = super::super::Id::unique("synthetic-room-a-visit");
        let mut history = History::default();
        history.bind_scope(visit);
        let ready = |h: &mut History, hint| {
            h.begin_prepend(before, now);
            h.remember_prepend(hint);
            let pending = h.older;
            let _ = h.earlier(now, &Step::Ready, older, false);
            h.reconcile_prepend(true, pending, older, now, 9, false);
        };
        let anchors = [Some(anchor), None, None, None];
        ready(&mut history, anchors);
        assert_eq!(history.take_prepend(9, false), Some(anchors));
        assert_eq!(history.take_prepend(9, false), None);

        // Explicit wheel/stick movement or tail following owns this pass.
        ready(&mut history, anchors);
        assert_eq!(history.take_prepend(9, true), None);
        assert_eq!(history.take_prepend(9, false), None);
        ready(&mut history, [None; 4]);
        assert_eq!(history.take_prepend(9, false), None);

        ready(&mut history, anchors);
        assert_eq!(history.take_prepend(10, false), None);
        ready(&mut history, anchors);
        history.bind_scope(super::super::Id::unique("synthetic-room-b-visit"));
        assert_eq!(history.take_prepend(9, false), None);

        history.begin_prepend(before, now);
        history.remember_prepend(anchors);
        let pending = history.older;
        let _ = history.earlier(now, &Step::Ready, Some(before), false);
        history.reconcile_prepend(true, pending, Some(before), now, 9, false);
        assert_eq!(history.take_prepend(9, false), None);
    }

    #[test]
    fn m26a_prepend_retains_certified_rows_until_a_new_paint_or_user_scroll() {
        let now = Instant::now();
        let visit = super::super::Id::unique(("room", 10_u64, 4_u64));
        let same_name_other_room = super::super::Id::unique(("room", 11_u64, 4_u64));
        let mut history = History::default();
        history.bind_scope(visit);
        let row = |time, ordinal, top| AnchorRow {
            key: Some(((time, ordinal), 7)),
            top,
            height: 40.0,
        };
        let clip = (2.0, 80.0);
        let old = [row(30, 1, 10.0), row(30, 2, 52.0), row(31, 1, 95.0)];
        let old_view = visible_anchors(old.into_iter(), 25.0, clip);
        let new = [row(20, 1, 10.0), row(30, 2, 100.0), row(31, 1, 143.0),
            row(32, 1, 187.0)];
        let before = (30, 1);
        let cursor = Some((20, 1));
        let arrive = |h: &mut History, frame| {
            let pending = h.older;
            h.earlier(now, &Step::Ready, cursor, true);
            h.reconcile_prepend(true, pending, cursor, now, frame, false);
            h.take_prepend(frame, false)
                .and_then(|anchors| relocated_scroll(new.into_iter(), anchors, clip))
        };

        history.begin_prepend(before, now);
        history.remember_prepend(old_view);
        // A short/empty presentation or ambiguous duplicate carries no new
        // read position. The earlier page can arrive after either.
        history.remember_prepend(visible_anchors([old[0], old[0]].into_iter(), 25.0, clip));
        history.remember_prepend([None; 4]);
        assert_eq!(arrive(&mut history, 7), Some(73.0)); // first row deleted, same second row
        assert!(history.take_prepend(7, false).is_none());

        history.begin_prepend(before, now);
        history.remember_prepend(old_view);
        history.forget_prepend_origin();
        history.remember_prepend([None; 4]);
        assert_eq!(arrive(&mut history, 8), None); // input won, never use old geometry

        history.begin_prepend(before, now);
        history.remember_prepend(old_view);
        history.forget_prepend_origin();
        history.remember_prepend(visible_anchors(old.into_iter(), 62.0, clip));
        assert_eq!(arrive(&mut history, 9), Some(110.0)); // fresh paint at new position

        history.begin_prepend(before, now);
        history.remember_prepend(old_view);
        assert!(history.bind_scope(same_name_other_room));
        assert_eq!(arrive(&mut history, 10), None);
    }

    #[test]
    fn w52_restore_bookmark_waits_for_exact_relocated_row_and_user_scroll_wins() {
        let bookmark = crate::app::chat_tab_restore::ReaderPosition {pos:54.0,
            anchors:[Some(VisibleAnchor {row:((30,2),7),inset:-5.0}),None,None,None]};
        let row = |time,ordinal,top| AnchorRow {key:Some(((time,ordinal),7)),top,height:50.0};
        let mut history=History::default();
        let visit=super::super::Id::unique("synthetic-bookmarked-reader");
        assert!(history.bind_scope(visit));
        history.bookmark=Some(bookmark);
        history.bookmark_checked=true;
        history.bookmark_read_hold=true;
        assert_eq!(history.bookmark_candidate(Some(bookmark),true,false),Some(bookmark));
        let short=[row(31,1,0.0)];
        assert_eq!(relocated_scroll(short.into_iter(),bookmark.anchors,(2.0,94.0)),None);
        assert!(history.bookmark_read_hold);
        let prepend=[row(29,1,0.0),row(30,1,51.0),row(30,2,101.0),row(31,1,152.0)];
        assert_eq!(relocated_scroll(prepend.into_iter(),bookmark.anchors,(2.0,94.0)),Some(104.0));
        // Explicit user input wins even when the previously unavailable row arrives.
        assert_eq!(history.bookmark_candidate(Some(bookmark),true,true),None);
        assert!(history.bookmark_checked && !history.bookmark_waiting && !history.bookmark_read_hold);
        history.bookmark=Some(bookmark);
        assert_eq!(history.bookmark_candidate(None,true,false),None); // transient unknown
        assert!(history.bookmark_waiting && !history.bookmark_checked && history.bookmark_read_hold);
        history.bookmark=Some(bookmark);
        assert_eq!(history.bookmark_candidate(None,false,false),None); // actual retirement
        assert!(history.bookmark_checked && !history.bookmark_waiting && !history.bookmark_read_hold);
    }

    #[test]
    fn w52_chat_tail_clamp_is_not_a_tail_request_and_explicit_down_can_rearm() {
        assert!(!follow_after_scroll(false, false, 0.0, 0.0));
        assert!(!follow_after_scroll(false, false, 70.0, 70.0));
        assert!(!follow_after_scroll(false, false, 70.0, 400.0));
        assert!(!follow_after_scroll(false, true, 70.0, 400.0));
        assert!(follow_after_scroll(false, true, 400.0, 400.0));
        assert!(follow_after_scroll(true, false, 400.0, 400.0));
        assert!(!follow_after_scroll(false, true, f32::NAN, 400.0));
    }

    #[test]
    fn w52_chat_tail_adjacent_visible_reader_relocates_only_if_layout_changed() {
        let mut history = History::default();
        let scope = super::super::Id::unique("synthetic-reader-a");
        history.bind_scope(scope);
        let row = |t, o, top, height| AnchorRow { key: Some(((t, o), 7)), top, height };
        let a = row(30, 1, 10.0, 35.0);
        let b = row(30, 2, 51.0, 55.0);
        let c = row(31, 1, 112.0, 40.0);
        let clip = (2.0, 94.0);
        let anchors = visible_anchors([a, b, c].into_iter(), 54.0, clip);
        history.remember_reading(20, 54.0, anchors, false);
        assert!(history.take_reading(20, false).is_none(), "no same-frame consume");
        let reading = history.take_reading(21, false).unwrap();
        let unchanged_tail = [a, b, c, row(99, 1, 160.0, 20.0)];
        assert_eq!(relocated_reading(unchanged_tail.into_iter(), reading, clip), Some(None));
        let relaid = [row(29, 1, 5.0, 75.0), row(30, 1, 90.0, 50.0),
            row(30, 2, 150.0, 75.0), row(31, 1, 231.0, 40.0)];
        assert_eq!(relocated_reading(relaid.into_iter(), reading, clip), Some(Some(153.0)));
        assert!(history.take_reading(21, false).is_none(), "one active-frame consumption");

        history.remember_reading(21, 54.0, anchors, false);
        assert!(history.take_reading(22, true).is_none(), "explicit input/smoothing owns motion");
        assert!(history.take_reading(22, false).is_none(), "never replay a suppressed anchor");
        history.remember_reading(22, 54.0, anchors, true);
        assert!(history.take_reading(23, false).is_none(), "tail owns its scroll");
        history.remember_reading(24, 54.0, anchors, false);
        assert!(history.take_reading(26, false).is_none(), "unpainted gap retires geometry");
        history.remember_reading(26, 54.0, anchors, false);
        assert!(history.bind_scope(super::super::Id::unique("synthetic-reader-b")));
        assert!(history.take_reading(27, false).is_none(), "different friend/room/login has no old row");
    }

    #[test]
    fn m36v_picker_close_relocates_exact_dm_and_group_reader_and_keeps_opener() {
        use super::super::{BigPicture, ChatTarget, Page};
        use super::super::super::chat_drafts::ChatOverlay;
        let (owner, peer) = (1, 2);
        let clip = (2.0, 100.0);
        for target in [ChatTarget::Friend(peer), ChatTarget::Group(3, 4)] {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open(Page::Chat(target), 1.0);
            bp.chat_for = Some(target);
            bp.chat_follow = false;
            bp.drafts.bind(owner);
            bp.drafts.select(Some(target));
            let opener = super::super::Id::unique(("synthetic-picker-opener", target));
            let scope = reader_scope(owner, 5, 6, target).with(bp.page_focus_epoch);
            let row = |from, time, ordinal, top, height| AnchorRow {
                key: match target {
                    ChatTarget::Friend(_) => friend_anchor_key(owner, peer, peer, from, time),
                    ChatTarget::Group(..) => Some(((u32::try_from(time).unwrap(), ordinal), from)),
                }, top, height,
            };
            let a = row(peer, 30, 5, 10.0, 35.0);
            let b = row(owner, 31, 5, 51.0, 75.0);
            let c = row(peer, 32, 6, 140.0, 60.0);
            let old = [a, b, c];
            let anchors = visible_anchors(old.into_iter(), 63.0, clip);
            assert_eq!(anchors[0].unwrap().row, b.key.unwrap());
            let mut history = History::default();
            history.bind_scope(scope);
            history.remember_reading(10, 63.0, anchors, false);
            history.mark_picker_origin(10, true);
            bp.drafts.remember_overlay_opener(target, bp.page_focus_epoch, ChatOverlay::Emoticons, Some(opener));
            bp.chat_emoticon_picker = true;
            bp.focus.current = Some(super::super::chat_emoticons::first_item_id());
            history.cover_reader_with_picker(11, true, true);
            history.cover_reader_with_picker(12, true, false);
            assert!(history.reading.is_none() && history.picker_read_hold);
            // B and Esc use the same native Back route; only the picker closes.
            bp.back(2.0);
            assert!(!bp.chat_emoticon_picker);
            assert_eq!(bp.page(), Page::Chat(target));
            assert_eq!(bp.focus.current, Some(opener));
            assert!(!bp.chat_follow);
            // Earlier out-of-order message (or group ordinal) changes the
            // measured prefix. Restore the same actual row and viewport inset.
            let inserted = row(peer, if matches!(target, ChatTarget::Group(..)) { 30 } else { 29 },
                4, 10.0, 100.0);
            let shift = 110.0;
            let changed = [inserted, AnchorRow { top: a.top + shift, ..a },
                AnchorRow { top: b.top + shift, ..b }, AnchorRow { top: c.top + shift, ..c }];
            let held = history.take_picker_reading(13, true, false).unwrap();
            assert_eq!(held.anchors, anchors);
            let pos = relocated_reading(changed.into_iter(), held, clip).flatten().unwrap();
            assert_eq!(pos, 63.0 + shift);
            assert_eq!(visible_anchors(changed.into_iter(), pos, clip)[0], anchors[0]);
            assert!(history.picker_read_hold, "clamping is not an unread acknowledgement");
            assert!(history.take_picker_reading(13, true, false).is_none(), "one shot");
            history.take_picker_reading(14, false, true); // actual scroll/follow
            assert!(!history.picker_read_hold);
        }
    }

    // A stack Box::new(make()) can retain wide by-value constructor returns underneath
    // the entire host replay in debug builds. Store the initialized fixture across an
    // await in a pinned heap frame, as the power-page harness does. Pack the empty
    // frame in its own call before polling it; the constructor and painter never run
    // while a T-sized packing temporary is live. No executor or extra thread/stack.
    #[inline(never)]
    fn chat_fixture_frame<T, R>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T) -> R,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = R>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value)
        })
    }

    fn with_chat_fixture<T, R>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T) -> R) -> R {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};
        let mut frame = chat_fixture_frame(make, visit);
        match frame.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => result,
            Poll::Pending => unreachable!("chat fixture has no pending work"),
        }
    }

    fn with_chat_replay_app(replay: impl FnOnce(&mut crate::app::SteamApp)) {
        with_chat_fixture(
            || crate::app::SteamApp::new(
                &eframe::CreationContext::_new_kittest(egui::Context::default()), None),
            replay,
        );
    }

    fn reset_chat_replay_state(slot: &mut client::State) {
        with_chat_fixture(client::State::default, |fresh| std::mem::swap(slot, fresh));
    }

    #[test]
    fn m45l_native_chat_title_from_roster_does_not_reveal_a_stale_alias() {
        const CHILD: &str = "AURORA_M45L_CHAT_TITLE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::m45l_native_chat_title_from_roster_does_not_reveal_a_stale_alias");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &name, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let output = child.output().unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout)
                .contains("M45L_TITLE_PAINT_OK"), "{output:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        with_chat_replay_app(|app| with_chat_fixture(super::super::BigPicture::default, |bp| {
            use super::super::{ChatTarget, Frame, NativeFriendOrder, Page, Tab, chat_page,
                native_friend_sections, open_chat_reviewed_parts, open_friend_category};
            use super::super::super::steam_skin_switch::ActiveSkin;
            use egui::{Rect, pos2, vec2};
            let (owner, peer) = (76_561_000_000_000_041, 76_561_000_000_000_042);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            app.client = client::Client::from_sender(tx);
            app.demo = false;
            reset_chat_replay_state(&mut app.state);
            app.state.steam_id = owner;
            app.state.account = "synthetic-owner".into();
            app.state.launch_epoch = 17;
            app.state.phase = client::state::Phase::LoggedIn;
            app.state.link = client::Link::Offline;
            let person = model::Persona { steam_id: peer, name: "Public42".into(),
                nickname: Some("Alias42".into()), ..Default::default() };
            app.state.personas.insert(peer, person.clone());
            app.state.friends.insert(peer, model::Relationship::Friend);
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            ui::install_fonts_with(&ctx, false);
            bp.active = true;
            bp.switch_tab(Tab::Friends, 0.1, true);
            bp.drafts.bind(owner);
            let sections = native_friend_sections(&app.state, &[person.clone()], NativeFriendOrder {
                sort_status: false, ignore_away_sort: false, group_by_game: false, nickname_parens: true });
            let row = sections.iter().find(|section| section.still_live(&app.state, peer)
                && section.members.contains(&peer)).unwrap();
            open_friend_category(bp, &ctx, 0.2, row, peer);
            assert_eq!(bp.page(), Page::Friend(peer));
            let dm = ChatTarget::Friend(peer);
            let mut actions = Vec::new();
            open_chat_reviewed_parts(bp, &app.state, 0.3, &mut actions, dm);
            assert_eq!(bp.page(), Page::Chat(dm));
            assert!(actions.is_empty());
            let mut textures = crate::test_textures::FrameTextures::default();
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 680.0));
            let mut check = |bp: &mut super::super::BigPicture, app: &mut crate::app::SteamApp,
                target, parens, expected: &str, forbidden: &str| {
                app.prefs.friends_nickname_parens = parens;
                let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                let mut out = ctx.run_ui(egui::RawInput {screen_rect: Some(view), focused: true,
                    time: Some(now), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    let mut f = Frame {app, actions: &mut actions, t: ui::Theme::default(), s: 1.0,
                        view, pad: 12.0, now, x:false, y:false, lb:false, rb:false, lt:false,
                        rt:false, start:false, stick_scroll:0.0 };
                    chat_page(bp, ui, &mut f, 0.0, target);
                    bp.focus.end(&[], super::super::chat_input_id());
                });
                textures.finish(&mut out);
                let painted = |name: &str| out.shapes.iter().any(|s| matches!(&s.shape,
                    egui::Shape::Text(t) if t.galley.job.text == name && !t.galley.elided));
                assert!(painted(expected), "missing header: {expected}");
                assert!(!painted(forbidden), "unexpected header: {forbidden}");
                assert!(actions.is_empty() && rx.try_recv().is_err(), "changing a label must not send a social command");
            };
            check(bp, app, dm, false, "Alias42", "Public42 (Alias42)");
            check(bp, app, dm, true, "Public42 (Alias42)", "Alias42");
            app.state.friends.remove(&peer);
            check(bp, app, dm, true, "Public42", "Alias42");
            app.state.friends.insert(peer, model::Relationship::Friend);
            for alias in [Some("Public42"), None] {
                let mut next = person.clone();
                next.nickname = alias.map(str::to_owned);
                app.state.personas.insert(peer, next);
                check(bp, app, dm, true, "Public42", "Public42 (Public42)");
            }
            app.state.chat_groups.insert(3, model::ChatGroup { id:3, name:"Test Group".into(),
                rooms:vec![model::ChatRoomChannel { id:4, name:"Fixture room".into(),
                    ..Default::default() }], ..Default::default() });
            let group = ChatTarget::Group(3, 4);
            bp.open(Page::Chat(group), 2.0);
            check(bp, app, group, true, "Fixture room", "Public42");
        }));
        println!("M45L_TITLE_PAINT_OK");
    }

    #[test]
    fn m36v_picker_return_real_chat_page_reorders_while_parent_is_unpainted() {
        // Real painter only in an isolated synthetic profile. The fixture
        // never attaches a real client or installs a network image loader.
        const CHILD: &str = "AURORA_M36V_PICKER_RETURN_CHILD";
        const DONE: &str = "M36V_PICKER_RETURN_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::m36v_picker_return_real_chat_page_reorders_while_parent_is_unpainted");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &name, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        with_chat_replay_app(run_picker_return_cases);
        println!("{DONE}");
    }

    #[inline(never)]
    fn run_picker_return_cases(app: &mut crate::app::SteamApp) {
        use super::super::{BigPicture, ChatTarget, Frame, Page, chat_page};
        use super::super::super::{chat_drafts::ChatOverlay, steam_skin_switch::ActiveSkin};
        use egui::{Rect, pos2, vec2};
        assert!(app.demo);
        app.demo = false;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx);
        let (owner, peer) = (76_561_000_000_000_041, 76_561_000_000_000_042);
        let message = |i: u64| format!("synthetic-row-{i} {}", "synthetic words ".repeat(12));
        let dm = |time, text| model::ChatMessage { friend: peer, from: peer, time, text,
            invite: None, group_invite: None, media: vec![] };
        let group = |time, ordinal, text| model::GroupMessage { group_id: 3, chat_id: 4,
            from: peer, time, ordinal, text, invite: None, group_invite: None, deleted: false,
            server_msg: None, reactions: vec![], mentioned_me: false, media: vec![] };
        for target in [ChatTarget::Friend(peer), ChatTarget::Group(3, 4)] {
            // Geometry search over fixed short actual viewports, not timing or
            // warm-up retries. Both kinds must have a real omitted parent paint.
            let heights = [440.0, 470.0, 500.0, 530.0, 560.0, 590.0];
            let proved = heights.into_iter().any(|height| with_chat_fixture(BigPicture::default, |bp| {
                reset_chat_replay_state(&mut app.state);
                app.state.steam_id = owner;
                app.state.launch_epoch = 17;
                app.state.phase = client::state::Phase::LoggedIn;
                app.state.link = client::Link::Online;
                app.state.friends.insert(peer, model::Relationship::Friend);
                app.state.inventories.insert((owner, 753, 6), model::Inventory {
                    steam_id: owner, app_id: 753, context_id: 6, ..Default::default()
                });
                match target {
                    ChatTarget::Friend(_) => for i in 0..10 {
                        app.state.chats.get_or_default(peer).push(dm(100 + i, message(i)));
                    },
                    ChatTarget::Group(..) => {
                        app.state.chat_groups.insert(3, model::ChatGroup {
                            id: 3, my_rank: 20, time_joined: 1, default_role_id: 7,
                            role_actions: vec![model::ChatRoleActions { role_id: 7, can_view_history: true, ..Default::default() }],
                            rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
                            ..Default::default()
                        });
                        app.state.group_more_history.insert((3, 4), false);
                        for i in 0..10 {
                            app.state.group_messages.get_or_default((3, 4)).push(group(100 + i, 2, message(i)));
                        }
                    }
                }
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ctx.data_mut(|d| d.insert_temp(super::super::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                ui::install_fonts_with(&ctx, false);
                let mut textures = crate::test_textures::FrameTextures::default();
                bp.active = true;
                bp.open(Page::Chat(target), 0.0);
                bp.chat_for = Some(target);
                bp.chat_follow = false;
                bp.drafts.bind(owner);
                bp.drafts.select(Some(target));
                let opener = super::super::chat_emoticons::button_id();
                let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(760.0, height));
                let key = history_key(bp, &ctx);
                let scroll_key = format!("chat-{target:?}");
                let mut step = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, seed: bool| {
                    let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                    let mut actions = Vec::new();
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
                        time: Some(now), ..Default::default() }, |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                            s: 1.5, view, pad: 12.0, now, x: false, y: false, lb: false, rb: false,
                            lt: false, rt: false, start: false, stick_scroll: 0.0 };
                        if seed {
                            // Previously completed synthetic cache read: the
                            // normal timer is already elapsed, so Step::Ready
                            // does not dispatch a new history request.
                            let mut history = History::default();
                            history.bind_scope(visit_scope(bp, &f, target));
                            history.requested = Instant::now().checked_sub(RETRY_AFTER);
                            history.bookmark_checked = true;
                            ui.ctx().data_mut(|d| d.insert_temp(key, history));
                        }
                        chat_page(bp, ui, &mut f, 0.0, target);
                        bp.focus.end(&[], opener);
                    });
                    textures.finish(&mut output);
                    assert!(actions.is_empty());
                    assert!(rx.try_recv().is_err(), "synthetic chat frame must not issue any client request");
                    let history = Box::new(ctx.data(|d| d.get_temp::<History>(key)).unwrap());
                    history
                };
                let _ = step(bp, app, true);
                let Some(layout) = bp.chat_layout_cache.as_ref().filter(|l| l.target == target) else { return false; };
                let Some((top, ..)) = layout.laid.get(3) else { return false; };
                let old_pos = (*top - 12.0).max(0.0);
                let sc = bp.scroller(&scroll_key);
                sc.pos = old_pos;
                sc.target = old_pos;
                bp.chat_follow = false;
                let painted = step(bp, app, false);
                let Some(reading) = painted.reading.filter(|r| painted.picker_origin_frame == Some(r.frame)) else { return false; };
                assert!(reading.anchors.iter().any(Option::is_some));
                bp.drafts.remember_overlay_opener(target, bp.page_focus_epoch, ChatOverlay::Emoticons, Some(opener));
                bp.chat_emoticon_picker = true;
                bp.focus.current = Some(super::super::chat_emoticons::first_item_id());
                let covered = step(bp, app, false);
                if covered.picker_reading.is_none() { return false; }
                let covered = step(bp, app, false);
                assert!(covered.picker_reading.is_some() && covered.reading.is_none());
                assert!(bp.chat_emoticon_picker);
                bp.back(2.0); // shared B / Esc return; no synthetic send or key packet
                assert_eq!(bp.page(), Page::Chat(target));
                assert_eq!(bp.focus.current, Some(opener));
                assert!(!bp.chat_emoticon_picker);
                let long = "earlier synthetic row ".repeat(55);
                match target {
                    ChatTarget::Friend(_) => app.state.chats.get_or_default(peer).insert(0, dm(99, long)),
                    ChatTarget::Group(..) => app.state.group_messages.get_or_default((3, 4)).insert(0, group(100, 1, long)),
                }
                let returned = step(bp, app, false);
                let new = returned.reading.expect("first uncovered parent really painted");
                assert!(returned.picker_reading.is_none() && returned.picker_read_hold);
                assert!(!bp.chat_follow);
                assert!(new.pos > reading.pos + 25.0);
                let old = reading.anchors[0].unwrap();
                let restored = new.anchors.iter().flatten().find(|a| a.row == old.row)
                    .expect("same unique visible row survived the earlier arrival");
                assert!((restored.inset - old.inset).abs() <= 1.0);
                assert_eq!(bp.focus.current, Some(opener));
                true
            }));
            assert!(proved, "no actual short ordinary-picker-covered parent for {target:?}");
        }
    }

    // This pass, not last pass's cached response to the same ID.
    fn first_live_wheel_hit(ctx: &egui::Context, id: egui::Id) -> Option<egui::Rect> {
        ctx.viewport(|v| v.this_pass.widgets.get(id)
            .filter(|r| r.enabled && r.sense.senses_click()).map(|r| r.interact_rect))
    }

    fn first_live_wheel_body(output: &egui::FullOutput, hit: egui::Rect,
        fill: egui::Color32) -> Option<(egui::Rect, egui::Rect)> {
        output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == fill && r.rect.intersect(s.clip_rect) == hit => {
                let ink = r.rect.shrink(2.0).intersect(hit);
                ink.is_positive().then_some((r.rect, ink))
            }
            _ => None,
        })
    }

    // The registered row can be partially clipped. Match its own submitted bubble
    // shape, then recover the offset from the unclipped shape top and the laid row.
    fn first_live_wheel_painted(output: &egui::FullOutput, body: egui::Rect, ink: egui::Rect,
        row_hit: egui::Rect, fill: egui::Color32, row_top: f32) -> Option<f32> {
        let mut found = output.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == fill && s.clip_rect == ink
                && r.rect.intersect(body) == row_hit && r.rect.intersect(ink).is_positive() =>
                Some(body.top() + row_top - r.rect.top()),
            _ => None,
        });
        let one = found.next()?;
        found.next().is_none().then_some(one)
    }

    // Q and the smooth delta are captured independently of the product scroller;
    // painted is derived from the actual retained row shape, not the target.
    fn first_live_wheel_once(q: f32, d: f32, max: f32, target: f32, painted: f32) -> bool {
        let expected = (q - d).clamp(0.0, max);
        (target - expected).abs() <= 0.5 && (painted - expected).abs() <= 0.5
    }

    #[test]
    fn m37k_native_chat_host_back_restores_reader_after_paint_only() {
        // Real painter only in an isolated synthetic profile. The fixture
        // never attaches a real client or installs a network image loader.
        const CHILD: &str = "AURORA_M37K_NATIVE_CHAT_BACK_CHILD";
        const DONE: &str = "M37K_NATIVE_CHAT_BACK_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::m37k_native_chat_host_back_restores_reader_after_paint_only");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &name, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        with_chat_replay_app(run_native_chat_back_cases);
        println!("{DONE}");
    }

    #[inline(never)]
    fn run_native_chat_back_cases(app: &mut crate::app::SteamApp) {
        use super::super::{BigPicture, ChatTarget, Frame, Page, chat_history_id};
        use super::super::super::{input::Press, steam_skin_switch::ActiveSkin, PictureSurface};
        use crate::app::chat_tab_restore::{ReaderPosition, Saved, Session};
        use egui::{Event, Key, Modifiers, Rect, pos2, vec2};
        use crate::bigpicture::system::{
            accessibility::AccessibilityConfig, display_ergonomics::ViewScalePreference,
        };
        assert!(app.demo);
        app.demo = false;
        app.prefs.ui_nav_sounds = false;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx);
        let (owner, peer) = (76_561_000_000_000_041, 76_561_000_000_000_042);
        let message = |i: u64| format!("synthetic-row-{i} {}", "synthetic words ".repeat(12));
        let dm = |time, text| model::ChatMessage { friend: peer, from: peer, time, text,
            invite: None, group_invite: None, media: vec![] };
        let group = |time, ordinal, text| model::GroupMessage { group_id: 3, chat_id: 4,
            from: peer, time, ordinal, text, invite: None, group_invite: None, deleted: false,
            server_msg: None, reactions: vec![], mentioned_me: false, media: vec![] };
        // Preserve the original four arrival/ordinary-return cases. The
        // additional modes keep every message identical through host close;
        // only legal synthetic sticker projection changes the laid height.
        for (mode, scale) in [(0, 1.0), (1, 1.5), (2, 1.0), (3, 1.5),
            (4, 1.0), (5, 1.5), (6, 1.0), (7, 1.5), (8, 1.0), (9, 1.5),
            (10, 1.0), (11, 1.5)] {
        if mode >= 4 { app.prefs.bigpicture_instant_menus = true; }
        // Two local negative controls replay the very same raw wheel through
        // the real host, changing only its already-derived smooth y sample.
        for &wheel_copies in if matches!(mode, 6 | 7) { &[1_u8, 0, 2][..] } else { &[1_u8][..] } {
        for target in [ChatTarget::Friend(peer), ChatTarget::Group(3, 4)] {
            // The bookmark competitor uses the existing real typed group
            // membership witness. Normal clamp/scroll/precedence cases run
            // for both direct messages and group rooms.
            if mode >= 10 && matches!(target, ChatTarget::Friend(_)) { continue; }
            let mut open_parent_painted = false;
            // The preference is a multiplier, not the pixel scale of the ROOT page.
            // At width 760 the original 520..760 hosts can still paint history with
            // the ordinary tray open. Keep them as controls. The compact hosts span
            // both layouts (a DM voice row is not guaranteed for a group), including
            // the 44-point hit floor. No extra idle frames or forced parent clip.
            let heights = [760.0, 520.0, 560.0, 600.0, 640.0, 680.0, 720.0,
                400.0, 352.0, 324.0, 288.0, 240.0];
            let proved = heights.into_iter().any(|height| with_chat_fixture(BigPicture::default, |bp| {
                reset_chat_replay_state(&mut app.state);
                if mode >= 10 {
                    app.chat_tab_restore_session = Session::default();
                    app.prefs.chat_tab_restore = Saved::default();
                }
                app.state.steam_id = owner;
                app.state.account = "synthetic".into();
                app.state.launch_epoch = 17;
                app.state.phase = client::state::Phase::LoggedIn;
                app.state.link = client::Link::Online;
                app.state.friends.insert(peer, model::Relationship::Friend);
                app.state.inventories.insert((owner, 753, 6), model::Inventory {
                    steam_id: owner, app_id: 753, context_id: 6, ..Default::default()
                });
                let metadata = || model::chat::parse_message(
                    "[sticker type=FixtureClamp_A][/sticker] [sticker type=FixtureClamp_B][/sticker] [sticker type=FixtureClamp_C][/sticker] [sticker type=FixtureClamp_D][/sticker]");
                // Only the added cases qualify a real typed earlier page.
                // Reuse exactly the client reducer's synthetic Window/Read
                // path; no actor dispatch, live client, or old legacy DM page.
                let mut direct = client::friend_history_cursor::DesktopPickerTrace::default();
                match target {
                    ChatTarget::Friend(_) if mode >= 4 => {
                        let first = direct.recent();
                        app.state.apply(&client::Event::DirectHistoryStarted(first));
                        let rows = (0..10).map(|i| {
                            let mut row = dm(100 + i, message(i));
                            let parsed = metadata();
                            assert_eq!(parsed.media.len(), 4);
                            row.media = parsed.media;
                            (((100 + i) as u32, 0), row)
                        }).collect();
                        app.state.apply(&client::Event::DirectHistoryPage { read: first,
                            rows: Some(rows), more: true });
                        direct.accept_recent(first);
                        assert_eq!(app.state.friend_history_page(peer), (Some((100, 0)), true, None));
                    }
                    ChatTarget::Friend(_) => for i in 0..10 {
                        app.state.chats.get_or_default(peer).push(dm(100 + i, message(i)));
                    },
                    ChatTarget::Group(..) => {
                        let roster = model::ChatGroup {
                            id: 3, my_rank: 20, time_joined: 1, default_role_id: 7,
                            my_role_ids: if mode >= 4 { vec![7] } else { vec![] },
                            role_actions: vec![model::ChatRoleActions { role_id: 7, can_view_history: true, ..Default::default() }],
                            rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
                            ..Default::default()
                        };
                        if mode >= 4 {
                            app.state.apply(&client::Event::ChatGroups(vec![roster]));
                            let messages = (0..10).map(|i| {
                                let mut row = group(100 + i, 2, message(i));
                                let parsed = metadata();
                                assert_eq!(parsed.media.len(), 4);
                                row.media = parsed.media;
                                row
                            }).collect();
                            app.state.apply(&client::Event::GroupHistory { group_id: 3, chat_id: 4,
                                prepend: false, more: true, messages });
                            assert_eq!(page_cursor(&app.state, 3, 4), Some((100, 2)));
                        } else {
                            app.state.chat_groups.insert(3, roster);
                            app.state.group_more_history.insert((3, 4), false);
                            for i in 0..10 {
                                app.state.group_messages.get_or_default((3, 4)).push(group(100 + i, 2, message(i)));
                            }
                        }
                    }
                }
                let mut arrive_earlier = |app: &mut crate::app::SteamApp, cursor, text| {
                    match target {
                        ChatTarget::Friend(_) => {
                            let Some(client::Command::ReadOlderDirectHistory(frontier)) =
                                app.state.older_friend_history(peer, cursor) else {
                                    panic!("real direct history frontier absent");
                                };
                            let read = direct.older(frontier);
                            app.state.apply(&client::Event::DirectHistoryStarted(read));
                            app.state.apply(&client::Event::DirectHistoryPage { read,
                                rows: Some(vec![((99, 0), dm(99, text))]), more: false });
                            direct.accept_older(read);
                            assert_eq!(app.state.friend_history_page(peer), (Some((99, 0)), false, None));
                        }
                        ChatTarget::Group(..) => {
                            assert_eq!(page_cursor(&app.state, 3, 4), Some(cursor));
                            app.state.apply(&client::Event::GroupHistory { group_id: 3, chat_id: 4,
                                prepend: true, more: false, messages: vec![group(100, 1, text)] });
                            assert_eq!(page_cursor(&app.state, 3, 4), Some((100, 1)));
                        }
                    }
                };
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ctx.data_mut(|d| d.insert_temp(super::super::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
                ui::install_fonts_with(&ctx, false);
                let mut textures = crate::test_textures::FrameTextures::default();
                bp.active = true;
                bp.surface = PictureSurface::Launcher;
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.settings.publish_view_scale_config(AccessibilityConfig {
                    ui_view_scale: Some(ViewScalePreference::Manual(scale)), ..Default::default()
                });
                bp.bind_chat_account(owner);
                bp.open(Page::Chat(target), 0.0);
                bp.chat_for = Some(target);
                bp.chat_follow = false;
                bp.drafts.bind(owner);
                bp.drafts.select(Some(target));
                let opener = super::super::chat_emoticons::button_id();
                let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(760.0, height));
                let key = history_key(bp, &ctx);
                let scroll_key = format!("chat-{target:?}");
                let last_body = std::cell::Cell::new(None);
                let wheel_sample = std::cell::Cell::new(None);
                let row_paint = std::cell::Cell::new(None);
                let mut step = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, seed: bool,
                    presses: Vec<Press>, events: Vec<Event>| {
                    let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                    let mut actions = Vec::new();
                    let mut paint_only = false;
                    let raw_wheel = matches!(mode, 6 | 7)
                        && events.iter().any(|e| matches!(e, Event::MouseWheel { .. }));
                    let mut hit = None;
                    let mut sample = None;
                    bp.queued.extend(presses);
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
                        time: Some(now), events, ..Default::default() }, |ui| {
                        if raw_wheel {
                            let (at, d) = ui.input(|i| (i.pointer.hover_pos(), i.smooth_scroll_delta.y));
                            sample = at.map(|at| (at, d));
                            // Keep raw.events (including the independent wheel which retires
                            // the hosted receipt) intact even in the two negative controls.
                            if wheel_copies != 1 {
                                ui.input_mut(|i| i.smooth_scroll_delta.y = if wheel_copies == 0 { 0.0 } else { d + d });
                            }
                        }
                        if seed {
                            let f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                                s: scale, view, pad: 12.0, now, x: false, y: false, lb: false, rb: false,
                                lt: false, rt: false, start: false, stick_scroll: 0.0 };
                            let mut history = History::default();
                            history.bind_scope(visit_scope(bp, &f, target));
                            history.requested = Instant::now().checked_sub(RETRY_AFTER);
                            history.bookmark_checked = true;
                            ui.ctx().data_mut(|d| d.insert_temp(key, history));
                        }
                        // Real root host entry, not a direct bp.back, a
                        // direct chat_page draw or a manually minted receipt.
                        bp.frame(app, ui, &mut actions);
                        paint_only = bp.chat_picker_back_paint_only(app, ui.ctx(), target);
                        if bp.focus.exists(chat_history_id())
                            && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
                            hit = first_live_wheel_hit(ui.ctx(), chat_history_id());
                        }
                    });
                    textures.finish(&mut output);
                    // The same retained hit + actual submitted background distinguish an
                    // open tray with a still-visible parent from a genuine omission.
                    last_body.set(hit.and_then(|hit| first_live_wheel_body(&output, hit,
                        super::super::super::steam_skin_views::STEAM_BG_DEEP)));
                    if matches!(mode, 6 | 7) { wheel_sample.set(sample); }
                    assert!(actions.is_empty());
                    assert!(rx.try_recv().is_err(), "synthetic chat frame must not issue any client request");
                    let history = Box::new(ctx.data(|d| d.get_temp::<History>(key)).unwrap());
                    if matches!(mode, 6 | 7) {
                        row_paint.set((|| {
                            let (body, ink) = last_body.get()?;
                            let anchor = history.reading?.anchors[0]?;
                            let rows = laid_reader_rows(bp, &app.state, target, true)?;
                            let at = unique_anchor_row(rows.iter().copied(), anchor.row)?.top;
                            let laid = &bp.chat_layout_cache.as_ref()?.laid;
                            let (_, _, mine, _, time) = laid.iter().find(|(y, ..)| *y == at)?;
                            let id = egui::Id::unique(("bp-message", target, *time, at.to_bits()));
                            let row = crate::test_textures::last_pass_widget(&ctx, id).filter(|w| w.enabled)?;
                            let fill = if *mine { STEAM_BUBBLE_OUTGOING } else { STEAM_BUBBLE_INCOMING };
                            first_live_wheel_painted(&output, body, ink, row.rect, fill, at)
                        })());
                    }
                    (history, paint_only)
                };
                let (seeded, _) = step(bp, app, true, vec![], vec![]);
                assert!(ctx.viewport_id() == egui::ViewportId::ROOT && bp.active && !bp.in_game()
                    && bp.is_steam_skin() && !app.demo && is_signed_in(&app.state)
                    && crate::offline_ui::session_owner(&app.state) == Some(owner));
                assert_eq!(bp.page(), Page::Chat(target), "first real host frame left the synthetic chat");
                assert_eq!(bp.chat_for, Some(target));
                assert!(bp.chat_visible(target, &ctx) && bp.drafts.accepts_picker_owner(&app.state));
                assert!(seeded.picker_origin_frame.is_none_or(|frame| seeded.reading.is_some_and(|r| r.frame == frame))
                    && seeded.picker_reading.is_none(), "seed cannot mint a covered reader");
                let layout = bp.chat_layout_cache.as_ref().filter(|l| l.target == target)
                    .expect("first real host frame did not lay the synthetic history");
                assert_eq!(layout.laid.len(), 10, "wrong initial history projection: {target:?} {height}");
                let (top, ..) = &layout.laid[3];
                let old_pos = (*top - 12.0).max(0.0);
                let alternate = if mode >= 8 {
                    // Capture a genuinely painted different anchor, not the
                    // parked position nor a fabricated receipt from the picker.
                    let first = layout.laid[1].0;
                    let sc = bp.scroller(&scroll_key);
                    sc.pos = first;
                    sc.target = first;
                    bp.chat_follow = false;
                    let (painted, _) = step(bp, app, false, vec![], vec![]);
                    Some(painted.reading.expect("alternate actual reader before the picker"))
                } else { None };
                let sc = bp.scroller(&scroll_key);
                sc.pos = old_pos;
                sc.target = old_pos;
                bp.chat_follow = false;
                let (painted, _) = step(bp, app, false, vec![], vec![]);
                let Some(reading) = painted.reading.filter(|r| painted.picker_origin_frame == Some(r.frame)) else { return false; };
                assert!(reading.anchors.iter().any(Option::is_some));
                const WHEEL_POINTS: f32 = 6.0;
                let live_body = if matches!(mode, 6 | 7) {
                    Some(last_body.get().expect("ordinary live transcript paint and enabled history hit"))
                } else { None };
                let live_total = bp.chat_layout_cache.as_ref().unwrap().total;
                let live_fingerprint = bp.chat_layout_cache.as_ref().unwrap().fingerprint;
                if let Some(other) = alternate {
                    assert!(other.pos < reading.pos - 25.0);
                    assert_ne!(other.anchors[0].unwrap().row, reading.anchors[0].unwrap().row);
                }
                bp.focus.current = Some(opener);
                let (covered, _) = step(bp, app, false, vec![Press::Y], vec![]);
                let Some(held) = covered.picker_reading else {
                    // An open tray by itself does not prove it hid the parent.
                    if bp.chat_emoticon_picker && !bp.drafts.quick_chat_open() && last_body.get().is_some() {
                        open_parent_painted |= height >= 520.0;
                        assert!(!covered.picker_read_hold);
                    }
                    return false;
                };
                assert!(bp.chat_emoticon_picker && !bp.drafts.quick_chat_open());
                assert!(last_body.get().is_none() && covered.reading.is_none(), "covered parent still painted");
                assert_eq!(reading.frame.checked_add(1), Some(held.covered_frame));
                assert_eq!(held.position.frame, reading.frame);
                assert_eq!(held.position.pos, reading.pos);
                assert_eq!(held.position.anchors, reading.anchors);
                let (covered, _) = step(bp, app, false, vec![], vec![]);
                assert!(covered.picker_reading.is_some() && covered.reading.is_none());
                assert!(bp.chat_emoticon_picker);
                if mode < 4 {
                    let long = "earlier synthetic row ".repeat(55);
                    match target {
                        ChatTarget::Friend(_) => app.state.chats.get_or_default(peer).insert(0, dm(99, long)),
                        ChatTarget::Group(..) => app.state.group_messages.get_or_default((3, 4)).insert(0, group(100, 1, long)),
                    }
                }
                let esc = |pressed| Event::Key { key: Key::Escape, physical_key: Some(Key::Escape),
                    pressed, repeat: false, modifiers: Modifiers::NONE };
                let (presses, events) = match mode {
                    0 | 4 | 6 | 8 | 10 => (vec![Press::B], vec![]),
                    1 | 5 | 7 | 9 | 11 => (vec![], vec![esc(true)]),
                    2 => (vec![Press::Y], vec![]),
                    _ => {
                        assert!(bp.focus.exists(opener), "real enabled composer button is registered");
                        bp.focus.current = Some(opener);
                        (vec![Press::A], vec![])
                    }
                };
                let (closing, host_receipt) = step(bp, app, false, presses, events);
                assert_eq!(bp.page(), Page::Chat(target));
                assert!(!bp.chat_emoticon_picker);
                let returned = if mode < 2 || mode >= 4 {
                    assert!(host_receipt && closing.picker_host_back_pending() && closing.reading.is_none(),
                        "actual host B/Esc paints only and parks the exact last reader");
                    assert_eq!(bp.focus.current, Some(opener));
                    let mut events = if mode % 2 == 1 { vec![esc(false)] } else { vec![] };
                    let mut wheel_q = None;
                    if mode >= 4 {
                        // Real disabled pass laid the same rows without
                        // sticker previews: Q must be an actual clamp, not a
                        // synthetic assignment to the live scroller.
                        let short = bp.chat_layout_cache.as_ref().unwrap();
                        assert_ne!(short.fingerprint, live_fingerprint);
                        assert!(short.total < live_total - 100.0, "short host layout: {target:?}/{scale}");
                        let q = bp.scroller(&scroll_key).pos;
                        assert!((bp.scroller(&scroll_key).target - q).abs() <= 0.5);
                        assert!(q < reading.pos - 25.0, "Q={q} P={} {target:?}/{scale}", reading.pos);
                        if mode == 6 || mode == 7 {
                            // A small point wheel has no deferred line-smoothing tail:
                            // the next independently drawn frame can accept earlier rows.
                            let (live_area, ink) = live_body.unwrap();
                            if q <= 2.0 * WHEEL_POINTS + 1.0 || q >= live_total - live_area.height() - 1.0 {
                                return false; // choose only an interior Q from the existing geometry matrix
                            }
                            wheel_q = Some(q);
                            events.extend([Event::PointerMoved(ink.center()), Event::MouseWheel {
                                unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, WHEEL_POINTS),
                                modifiers: Modifiers::NONE, phase: egui::TouchPhase::Move,
                                source: egui::MouseWheelSource::Wheel,
                            }]);
                        }
                        if let Some(other) = alternate.filter(|_| mode < 10) {
                            // A genuine earlier cursor arrives on the first
                            // live pass. Same History owns both requests;
                            // valid ready prepend must win over parked picker.
                            let cursor = if matches!(target, ChatTarget::Friend(_)) { (100, 0) } else { (100, 2) };
                            ctx.data_mut(|d| {
                                let mut h = d.get_temp::<History>(key).unwrap();
                                h.begin_prepend(cursor, Instant::now());
                                h.remember_prepend(other.anchors);
                                d.insert_temp(key, h);
                            });
                            let long = "competing earlier synthetic row ".repeat(18);
                            arrive_earlier(app, cursor, long);
                        }
                        if mode >= 10 {
                            let other = alternate.unwrap();
                            let position = ReaderPosition { pos: other.pos, anchors: other.anchors };
                            let session = &mut app.chat_tab_restore_session;
                            let saved = &mut app.prefs.chat_tab_restore;
                            let revision = saved.revision();
                            assert!(saved.set_enabled(owner, revision, true));
                            session.observe(&app.state, &client::Event::LaunchEpoch { owner, epoch: 17 }, saved);
                            let roster = client::Event::ChatGroups(vec![app.state.chat_groups.get(&3).unwrap().clone()]);
                            session.observe(&app.state, &roster, saved);
                            let scope = session.current(&app.state).expect("same synthetic owner/epoch");
                            let revision = saved.revision();
                            assert!(session.record(&app.state, saved, scope, revision, target.into()));
                            session.remember_reader(&app.state, saved, target.into(), Some(position));
                            assert_eq!(session.reader_position(&app.state, saved, target.into()), Some(position));
                            // Let the actual header take the current
                            // bookmark from Session, not an invented pending
                            // snapshot. This competing request wins.
                            ctx.data_mut(|d| {
                                let mut h = d.get_temp::<History>(key).unwrap();
                                h.bookmark_checked = false;
                                d.insert_temp(key, h);
                            });
                        }
                    }
                    let (next, host_receipt) = step(bp, app, false, vec![], events);
                    assert!(!host_receipt);
                    if mode == 6 || mode == 7 {
                        assert!(next.picker_reading.is_none() && !next.picker_read_hold && !next.picker_host_back_pending());
                        let target_pos = bp.scroller(&scroll_key).target;
                        assert!(target_pos < reading.pos - 25.0);
                        let q = wheel_q.unwrap();
                        let (at, d) = wheel_sample.get().expect("the real first live frame received a wheel");
                        let (body, ink) = last_body.get().expect("the live transcript was painted and interactive");
                        assert!(ink.contains(at) && at == live_body.unwrap().1.center());
                        let max = (bp.chat_layout_cache.as_ref().unwrap().total - body.height()).max(0.0);
                        assert!(d.is_finite() && d > 1.0 && q > 2.0 * d + 1.0 && q < max - 1.0,
                            "ambiguous wheel at boundary: Q={q} d={d} max={max} {target:?}/{scale}");
                        let moved = next.reading.expect("first live wheel frame really painted");
                        let painted = row_paint.get().expect("actual submitted visible row with its matching widget");
                        assert!((moved.pos - painted).abs() <= 0.5, "reader receipt differs from actual bubble");
                        let once = first_live_wheel_once(q, d, max, target_pos, painted);
                        if wheel_copies != 1 {
                            let negative = if wheel_copies == 0 { q } else { q - d - d };
                            assert!((target_pos - negative).abs() <= 0.5 && (painted - negative).abs() <= 0.5);
                            assert!(!once, "swallowed/repeated wheel satisfied the one-wheel oracle");
                        } else {
                            assert!(once, "Q={q} received d={d} target={target_pos} painted={painted} max={max}");
                            let anchor = moved.anchors[0].expect("wheel landed on an identifiable visible row");
                            let cursor = if matches!(target, ChatTarget::Friend(_)) { (100, 0) } else { (100, 2) };
                            ctx.data_mut(|data| {
                                let mut h = data.get_temp::<History>(key).unwrap();
                                h.begin_prepend(cursor, Instant::now());
                                h.remember_prepend(moved.anchors);
                                data.insert_temp(key, h);
                            });
                            arrive_earlier(app, cursor, "wheel earlier synthetic row ".repeat(26));
                            let (arrived, host) = step(bp, app, false, vec![], vec![]);
                            assert!(!host && arrived.prepend.is_none() && arrived.picker_reading.is_none()
                                && !arrived.picker_read_hold && !arrived.picker_host_back_pending());
                            let after = arrived.reading.expect("the following real frame painted the earlier page");
                            assert!((after.pos - row_paint.get().expect("real row paint after prepend")).abs() <= 0.5);
                            let visible = after.anchors.iter().flatten().find(|b| b.row == anchor.row)
                                .expect("the post-wheel visible anchor survived the real earlier page");
                            assert!(after.pos > moved.pos && (visible.inset - anchor.inset).abs() <= 1.0);
                            let (body, ink) = last_body.get().expect("live body after the prepend");
                            let clip = (ink.top() - body.top(), ink.bottom() - body.top());
                            let rows = laid_reader_rows(bp, &app.state, target, true).unwrap();
                            let stale = relocated_scroll(rows.iter().copied(), reading.anchors, clip)
                                .expect("old P still independently locatable");
                            assert!((after.pos - stale).abs() > 25.0, "parked P replayed over the new reader");
                        }
                        return true;
                    }
                    next
                } else {
                    assert!(!host_receipt, "ordinary enabled Y/button needs no host bridge");
                    closing
                };
                let new = returned.reading.expect("first live uncovered parent really painted");
                assert!(returned.picker_reading.is_none());
                if mode >= 10 {
                    assert!(!returned.picker_read_hold && returned.bookmark.is_none() && returned.bookmark_read_hold);
                } else {
                    assert!(returned.picker_read_hold);
                }
                assert!(!bp.chat_follow);
                if mode < 4 {
                    assert!(new.pos > reading.pos + 25.0);
                } else if alternate.is_none() {
                    let restored = bp.chat_layout_cache.as_ref().unwrap();
                    assert_eq!(restored.fingerprint, live_fingerprint);
                    assert!((restored.total - live_total).abs() <= 0.5);
                    assert!((new.pos - reading.pos).abs() <= 0.5,
                        "first live must reassert exact P: {target:?}/{scale}");
                    assert!((bp.scroller(&scroll_key).target - reading.pos).abs() <= 0.5);
                } else {
                    assert!((new.pos - reading.pos).abs() > 25.0);
                    assert!(returned.prepend.is_none());
                    if mode >= 10 {
                        assert!((new.pos - alternate.unwrap().pos).abs() <= 0.5);
                    }
                }
                let old = alternate.unwrap_or(reading).anchors[0].unwrap();
                let restored = new.anchors.iter().flatten().find(|a| a.row == old.row)
                    .expect("same unique visible row survived the earlier arrival");
                assert!((restored.inset - old.inset).abs() <= 1.0);
                if mode < 2 || mode >= 4 { assert_eq!(bp.focus.current, Some(opener)); }
                // Aim at the actual, live parent. In a short ROOT the window
                // centre can be over a voice/header row instead of the transcript.
                let (_, ink) = last_body.get().expect("returned live transcript and enabled history hit");
                let events = vec![Event::PointerMoved(ink.center()), Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, -1.0),
                    modifiers: Modifiers::NONE, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel,
                }];
                let (scrolled, _) = if mode == 4 || mode == 5 {
                    // Use a fresh discrete gamepad movement for the new
                    // prepend witness, avoiding residual smooth-wheel packets.
                    assert!(bp.focus.exists(super::super::chat_history_id()));
                    bp.focus.current = Some(super::super::chat_history_id());
                    step(bp, app, false,
                        vec![Press::Move(super::super::super::Dir::Down)], vec![])
                } else {
                    step(bp, app, false, vec![], events)
                };
                assert!(scrolled.picker_reading.is_none() && !scrolled.picker_read_hold);
                assert!(bp.scroller(&scroll_key).target > new.pos);
                if mode == 4 || mode == 5 {
                    // With the synthetic reduced-motion preference, one
                    // independent no-input frame certifies the moved reader.
                    // Replay an eligible newly arrived earlier page against
                    // this new anchor, not the consumed picker receipt.
                    let (settled, _) = step(bp, app, false, vec![], vec![]);
                    let moved = settled.reading.expect("new independent scroll painted");
                    assert!(moved.pos > new.pos && !settled.picker_read_hold);
                    let cursor = if matches!(target, ChatTarget::Friend(_)) { (100, 0) } else { (100, 2) };
                    ctx.data_mut(|d| {
                        let mut h = d.get_temp::<History>(key).unwrap();
                        h.begin_prepend(cursor, Instant::now());
                        h.remember_prepend(moved.anchors);
                        d.insert_temp(key, h);
                    });
                    let long = "new earlier synthetic row ".repeat(26);
                    arrive_earlier(app, cursor, long);
                    let (arrived, _) = step(bp, app, false, vec![], vec![]);
                    let retained = arrived.reading.expect("new prepend retained actual reader");
                    assert!(retained.pos > moved.pos && arrived.prepend.is_none() && !arrived.picker_read_hold);
                    let a = moved.anchors[0].unwrap();
                    let b = retained.anchors.iter().flatten().find(|b| b.row == a.row).unwrap();
                    assert!((a.inset - b.inset).abs() <= 1.0);
                }
                true
            }));
            assert!(open_parent_painted, "missing ordinary open-tray / visible-parent control: {target:?} mode {mode} scale {scale}");
            assert!(proved, "no actual short ordinary-picker-covered parent for {target:?} mode {mode} scale {scale}");
        }
        }
        }
    }

    #[test]
    fn m36v_picker_reader_rejects_gap_reopen_scope_scroll_and_nonunique_row() {
        let scope = super::super::Id::unique("synthetic-picker-reader");
        let old = AnchorRow { key: Some(((30, 1), 7)), top: 25.0, height: 40.0 };
        let clip = (2.0, 75.0);
        let anchors = visible_anchors([old].into_iter(), 20.0, clip);
        let fresh = |eligible| {
            let mut h = History::default();
            h.bind_scope(scope);
            h.remember_reading(10, 20.0, anchors, false);
            h.mark_picker_origin(10, eligible);
            h
        };
        let mut held = fresh(true);
        held.cover_reader_with_picker(11, true, true);
        let reading = held.take_picker_reading(12, true, false).unwrap();
        let twin = AnchorRow { top: 95.0, ..old };
        assert!(relocated_reading([old, twin].into_iter(), reading, clip).is_none());
        assert!(relocated_reading([AnchorRow { key: None, ..old }].into_iter(), reading, clip).is_none());
        let tail = AnchorRow { key: Some(((99, 1), 7)), top: 100.0, height: 40.0 };
        assert_eq!(relocated_reading([old, tail].into_iter(), reading, clip), Some(None));
        assert!(held.take_picker_reading(13, true, false).is_none());

        for (eligible, gap, reopened, close_ok, interrupt) in [
            (false, 0, false, true, false), // never eligible origin (offline/tail/motion)
            (true, 1, false, true, false), // unpainted frame
            (true, 0, true, true, false), // different opener
            (true, 0, false, false, false), // still covered / non-picker / focus loss
            (true, 0, false, true, true), // actual scroll/follow/connection loss
        ] {
            let mut h = fresh(eligible);
            h.cover_reader_with_picker(11, true, true);
            h.cover_reader_with_picker(12 + gap, true, reopened);
            assert!(h.take_picker_reading(13 + gap, close_ok, interrupt).is_none());
            assert!(!h.picker_read_hold);
        }
        let mut h = fresh(true);
        h.cover_reader_with_picker(11, false, false); // narrow window without tray proof
        assert!(h.take_picker_reading(12, true, false).is_none());
        let mut h = fresh(true);
        h.cover_reader_with_picker(11, true, true);
        h.bind_scope(scope.with("new-login-room-visit"));
        assert!(h.take_picker_reading(12, true, false).is_none());
    }

    #[test]
    fn w53_hosted_picker_reasserts_equal_offset_once_without_broadening_reader() {
        let scope = super::super::Id::unique("synthetic-host-clamp-anchor");
        let row = AnchorRow { key: Some(((30, 1), 7)), top: 220.0, height: 40.0 };
        let clip = (2.0, 95.0);
        let anchors = visible_anchors([row].into_iter(), 208.0, clip);
        let fresh = || {
            let mut h = History::default();
            h.bind_scope(scope);
            h.remember_reading(10, 208.0, anchors, false);
            h.mark_picker_origin(10, true);
            h.cover_reader_with_picker(11, true, true);
            h.cover_reader_with_picker(12, true, false);
            h
        };
        let mut ordinary = fresh();
        let ordinary_host = ordinary.picker_host_back_pending();
        let direct = ordinary.take_picker_reading(13, true, false).unwrap();
        assert!(!ordinary_host);
        assert_eq!(relocated_picker_return([row].into_iter(), direct, clip, ordinary_host), None);
        assert_eq!(relocated_reading([row].into_iter(), direct, clip), Some(None));

        let mut parked = fresh();
        assert!(parked.park_picker_host_back(13, true, false));
        let host = parked.picker_host_back_pending();
        let held = parked.take_picker_reading(14, true, false).unwrap();
        assert!(host && !held.retried);
        assert_eq!(relocated_picker_return([row].into_iter(), held, clip, host), Some(208.0));
        assert_eq!(visible_anchors([row].into_iter(), 208.0, clip), anchors);
        assert_eq!(relocated_picker_return([row, row].into_iter(), held, clip, host), None);
        assert_eq!(relocated_picker_return(std::iter::empty(), held, clip, host), None);
        assert!(parked.take_picker_reading(14, true, false).is_none());
        assert!(!parked.picker_host_back_pending());

        let mut fresh_input = fresh();
        assert!(fresh_input.park_picker_host_back(13, true, false));
        assert!(fresh_input.take_picker_reading(14, true, true).is_none());
        assert!(!fresh_input.picker_read_hold);
        let mut expired = fresh();
        assert!(expired.park_picker_host_back(13, true, false));
        assert!(expired.take_picker_reading(15, true, false).is_none());
    }
    #[test]
    fn m37k_host_picker_back_parks_only_adjacent_painted_reader() {
        let scope = super::super::Id::unique("synthetic-host-picker-reader");
        let row = AnchorRow { key: Some(((30, 1), 7)), top: 220.0, height: 40.0 };
        let clip = (2.0, 95.0);
        let anchors = visible_anchors([row].into_iter(), 208.0, clip);
        let fresh = || {
            let mut h = History::default();
            h.bind_scope(scope);
            h.remember_reading(10, 208.0, anchors, false);
            h.mark_picker_origin(10, true);
            h.cover_reader_with_picker(11, true, true);
            h.cover_reader_with_picker(12, true, false);
            h
        };
        let mut h = fresh();
        assert!(h.park_picker_host_back(13, true, false));
        assert!(h.park_picker_host_back(13, true, false), "same retained close is idempotent");
        assert!(h.picker_read_hold && h.reading.is_none());
        let mut replay = h;
        assert!(replay.take_picker_reading(13, true, false).is_none());
        let held = h.take_picker_reading(14, true, false).unwrap();
        let moved = AnchorRow { top: 280.0, ..row };
        assert_eq!(relocated_reading([moved].into_iter(), held, clip), Some(Some(268.0)));
        assert_eq!(visible_anchors([moved].into_iter(), 268.0, clip), anchors);
        assert!(h.take_picker_reading(14, true, false).is_none());
        assert!(h.picker_read_hold);
        h.take_picker_reading(15, false, true);
        assert!(!h.picker_read_hold);
        // No receipt, nonadjacent close, real cover or fresh scroll cannot
        // create a bridge. A second close, scope replacement or unqualified
        // adjacent sizing pass cannot extend the one-shot lifetime.
        for (frame, eligible, interrupted) in [(14, true, false), (13, false, false), (13, true, true)] {
            let mut h = fresh();
            assert!(!h.park_picker_host_back(frame, eligible, interrupted));
            assert!(h.take_picker_reading(frame + 1, true, false).is_none() && !h.picker_read_hold);
        }
        for (frame, eligible, interrupted) in [(15, true, false), (14, false, false), (14, true, true)] {
            let mut h = fresh();
            assert!(h.park_picker_host_back(13, true, false));
            assert!(h.take_picker_reading(frame, eligible, interrupted).is_none());
            assert!(!h.picker_read_hold);
        }
        let mut h = fresh();
        assert!(h.park_picker_host_back(13, true, false));
        assert!(!h.park_picker_host_back(14, true, false));
        let mut h = fresh();
        assert!(h.park_picker_host_back(13, true, false));
        h.cover_reader_with_picker(14, true, true);
        assert!(h.take_picker_reading(15, true, false).is_none());
        let mut h = fresh();
        assert!(h.park_picker_host_back(13, true, false));
        h.bind_scope(scope.with("new-visit"));
        assert!(h.take_picker_reading(14, true, false).is_none());
        let mut h = fresh();
        assert!(h.park_picker_host_back(13, true, false));
        h.retire_unqualified_picker_host_back();
        assert!(h.take_picker_reading(15, true, false).is_none());
        let mut h = fresh();
        assert!(h.park_picker_host_back(13, true, false));
        h.repaint_picker_host_back(13);
        assert!(!h.picker_host_back_pending());
        assert!(h.take_picker_reading(14, true, false).is_none(), "discarded close without retained proof expires");
        let mut h = fresh();
        assert!(h.park_picker_host_back(13, true, false));
        h.repaint_picker_host_back(13);
        assert!(h.park_picker_host_back(13, true, false));
        assert!(h.take_picker_reading(14, true, false).is_some());
    }

    #[test]
    fn m37k_host_picker_back_retained_pass_reflows_measured_anchor() {
        use egui::{Color32, FontId, Pos2, Rect, Vec2};
        for late_discard in [false, true] {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(260.0, 180.0));
        let body = Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::new(180.0, 100.0));
        let clip = (2.0, 98.0);
        let mut h = History::default();
        h.bind_scope(super::super::Id::unique("synthetic-egui-picker-reader"));
        let mut old = None;
        let mut restored = None;
        let mut park_passes = Vec::new();
        let mut pass_reads = 0;
        for stage in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                time: Some(stage as f64 + 1.0), ..Default::default() }, |ui| {
                let frame = ctx.cumulative_frame_nr();
                let pass = ctx.current_pass_index();
                if stage == 1 {
                    // A genuinely painted synthetic tray replaces the reader.
                    ui.painter().rect_filled(body, 0.0, Color32::DARK_GRAY);
                    h.cover_reader_with_picker(frame, true, true);
                    return;
                }
                if stage == 2 {
                    if pass != 0 { h.repaint_picker_host_back(frame); }
                    if pass == 0 && !late_discard { ctx.request_discard("synthetic exact host close sizing"); }
                    ui.disable();
                    ui.painter().rect_filled(body, 0.0, Color32::GRAY);
                    if !ctx.will_discard() {
                        park_passes.push((pass, h.park_picker_host_back(frame, !ui.is_enabled(), false)));
                    }
                    if pass == 0 && late_discard { ctx.request_discard("synthetic late close discard"); }
                    return;
                }
                // Actual galley metrics and clipped row ink, not fixed row
                // heights. Only the synthetic prefix's wrap changes.
                let prefix = ui.painter().layout("synthetic prefix ".repeat(if stage == 0 { 2 } else { 16 }),
                    FontId::proportional(16.0), Color32::WHITE, 148.0);
                let anchor = ui.painter().layout("synthetic anchor row".into(), FontId::proportional(16.0),
                    Color32::WHITE, 148.0);
                let row = AnchorRow { key: Some(((31, 1), 7)), top: prefix.size().y + 12.0, height: anchor.size().y };
                let first = AnchorRow { key: Some(((30, 1), 7)), top: 0.0, height: prefix.size().y };
                let rows = [first, row];
                let pos = if stage == 0 { row.top - 12.0 } else {
                    let Some(pos) = h.take_picker_reading(frame, pass == 0 && !ctx.will_discard(), false)
                        .and_then(|reading| relocated_reading(rows.into_iter(), reading, clip)).flatten() else { return; };
                    pass_reads += 1;
                    pos
                };
                let painter = ui.painter().with_clip_rect(body.shrink(2.0));
                painter.galley(Pos2::new(body.left(), body.top() - pos), prefix, Color32::WHITE);
                painter.galley(Pos2::new(body.left(), body.top() + row.top - pos), anchor, Color32::WHITE);
                let anchors = visible_anchors(rows.into_iter(), pos, clip);
                if stage == 0 {
                    old = Some((pos, anchors));
                    h.remember_reading(frame, pos, anchors, false);
                    h.mark_picker_origin(frame, true);
                } else { restored = Some((pos, anchors)); }
            });
            textures.finish(&mut out);
        }
        assert_eq!(park_passes, if late_discard { vec![(0, true), (1, true)] } else { vec![(1, true)] });
        assert_eq!(pass_reads, 1);
        let (old_pos, old_anchors) = old.unwrap();
        let (new_pos, new_anchors) = restored.unwrap();
        assert!(new_pos > old_pos + 25.0);
        assert_eq!(new_anchors[0], old_anchors[0]);
        assert!(h.picker_reading.is_none() && h.picker_read_hold);
        }
    }

    #[test]
    fn m26a_direct_reader_recovers_one_incomplete_paint_without_replaying_input() {
        let mut history = History::default();
        let owner = 1;
        let peer = 2;
        let visit = super::super::Id::unique(("direct", owner, peer, 4_u64));
        let other = super::super::Id::unique(("direct", owner, peer, 5_u64));
        history.bind_scope(visit);
        let row = |from, time, top| AnchorRow {
            key: friend_anchor_key(owner, peer, peer, from, time),
            top,
            height: 40.0,
        };
        let clip = (2.0, 75.0);
        let old = [row(peer, 30, 10.0), row(owner, 31, 52.0)];
        let anchors = visible_anchors(old.into_iter(), 25.0, clip);
        history.remember_reading(6, 25.0, anchors, false);
        let first = history.take_reading(7, false).unwrap();
        let twins = [old[0], old[0]];
        assert_eq!(relocated_reading(twins.into_iter(), first, clip), None);
        assert!(history.defer_reading_once(7, first));
        history.remember_reading(7, 0.0, [None; 4], false);
        let retry = history.take_reading(8, false).unwrap();
        assert!(!history.defer_reading_once(8, retry));
        let new = [row(peer, 20, 10.0), row(owner, 31, 100.0), row(peer, 32, 150.0)];
        assert_eq!(relocated_reading(new.into_iter(), retry, clip), Some(Some(73.0)));
        assert!(history.take_reading(8, false).is_none());

        history.remember_reading(8, 25.0, anchors, false);
        let first = history.take_reading(9, false).unwrap();
        assert!(history.defer_reading_once(9, first));
        assert!(history.take_reading(10, true).is_none()); // current wheel/controller wins

        history.remember_reading(10, 25.0, anchors, false);
        let first = history.take_reading(11, false).unwrap();
        assert!(history.defer_reading_once(11, first));
        history.remember_reading(11, 0.0, [None; 4], true); // covered/disabled
        assert!(history.take_reading(12, false).is_none());

        history.remember_reading(12, 25.0, anchors, false);
        let first = history.take_reading(13, false).unwrap();
        assert!(history.defer_reading_once(13, first));
        history.bind_scope(other);
        assert!(history.take_reading(14, false).is_none()); // re-login/new visit
    }

    #[test]
    fn m26w_disjoint_interim_history_does_not_replace_the_visible_reader() {
        use super::super::ChatTarget;
        let (owner, peer) = (1, 2);
        let clip = (2.0, 75.0);
        for target in [ChatTarget::Friend(peer), ChatTarget::Group(3, 4)] {
            let mut history = History::default();
            history.bind_scope(reader_scope(owner, 5, 6, target));
            let row = |from, time, top| AnchorRow {
                key: match target {
                    ChatTarget::Friend(_) => friend_anchor_key(owner, peer, peer, from, time),
                    ChatTarget::Group(..) => Some(((u32::try_from(time).unwrap(), 1), from)),
                },
                top,
                height: 40.0,
            };
            let old = [row(peer, 30, 10.0), row(owner, 31, 52.0)];
            let old_view = visible_anchors(old.into_iter(), 25.0, clip);
            history.remember_reading(10, 25.0, old_view, false);
            let reading = history.take_reading(11, false).unwrap();

            // A valid short snapshot arrives before the earlier page or
            // echo merge. It paints an unrelated row and clamps pos to zero.
            let interim = [row(peer, 99, 10.0)];
            let unrelated = visible_anchors(interim.into_iter(), 0.0, clip);
            assert!(unrelated[0].is_some());
            assert_eq!(relocated_reading(interim.into_iter(), reading, clip), None);
            assert!(history.defer_reading_once(11, reading));
            history.remember_reading(11, 0.0, unrelated, false);
            assert!(history.reading_deferred(11));
            assert!(history.take_reading(11, false).is_none());

            // The first row was withdrawn or did not survive echo merging;
            // restore the next certified row, not the temporary new tail.
            let page = [row(peer, 20, 10.0), row(owner, 31, 100.0), row(peer, 99, 150.0)];
            let retry = history.take_reading(12, false).unwrap();
            assert_eq!(retry.anchors, old_view);
            assert_eq!(relocated_reading(page.into_iter(), retry, clip), Some(Some(73.0)));
            assert!(history.take_reading(12, false).is_none());
        }
    }

    #[test]
    fn m26w_deferred_reader_reasserts_same_offset_after_short_page_clamp() {
        let mut history = History::default();
        let clip = (2.0, 75.0);
        let old = [AnchorRow { key: Some(((30, 1), 7)), top: 10.0, height: 40.0 }];
        let anchors = visible_anchors(old.into_iter(), 25.0, clip);
        history.remember_reading(20, 25.0, anchors, false);
        let reader = history.take_reading(21, false).unwrap();
        assert_eq!(relocated_reading(old.into_iter(), reader, clip), Some(None));
        assert!(history.defer_reading_once(21, reader));
        let retry = history.take_reading(22, false).unwrap();
        assert_eq!(relocated_reading(old.into_iter(), retry, clip), Some(Some(25.0)));
        assert!(!history.defer_reading_once(22, retry));
        assert!(!follow_after_scroll(false, false, 0.0, 0.0));

        history.remember_reading(22, 25.0, anchors, false);
        let reader = history.take_reading(23, false).unwrap();
        assert!(history.defer_reading_once(23, reader));
        assert!(history.take_reading(24, true).is_none(), "new scroll still wins");
        assert!(history.take_reading(24, false).is_none());
    }

    #[test]
    fn w52_chat_tail_friend_identity_rejects_same_second_twins_and_foreign_messages() {
        let key = friend_anchor_key(1, 2, 2, 2, 30).unwrap();
        assert_eq!(key, ((30, 0), 2));
        assert_ne!(Some(key), friend_anchor_key(1, 2, 2, 1, 30));
        for (friend, from, time) in [(3, 2, 30), (2, 3, 30), (2, 0, 30),
            (2, 2, 0), (2, 2, u64::from(u32::MAX) + 1)] {
            assert!(friend_anchor_key(1, 2, friend, from, time).is_none());
        }
        let twin_a = AnchorRow { key: Some(key), top: 30.0, height: 40.0 };
        let twin_b = AnchorRow { key: Some(key), top: 75.0, height: 40.0 };
        let neighbor = AnchorRow {
            key: friend_anchor_key(1, 2, 2, 1, 31), top: 120.0, height: 40.0,
        };
        let anchors = visible_anchors([twin_a, twin_b, neighbor].into_iter(), 55.0, (2.0, 110.0));
        assert_eq!(anchors[0].unwrap().row, neighbor.key.unwrap());
        assert!(anchors[1..].iter().all(Option::is_none));
        assert!(unique_anchor_row([twin_a, twin_b].into_iter(), key).is_none());
    }

    #[test]
    fn w52_chat_font_density_is_bounded_independent_and_reflows_the_same_reader() {
        use crate::app::ChatFontSize as Size;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            for scale in [1.0,1.25,1.5] {
                let plain=ChatDensity::new(Size::Default,false,scale,true);
                assert_eq!(plain.body_font(),22.0*scale);
                assert_eq!(plain.input_font(),18.0*scale);
                assert_eq!(plain.placeholder_font(),17.0*scale);
                assert_eq!(plain.outer_pad(),22.0*scale);
                assert_eq!(plain.bubble_inset(),egui::vec2(18.0,12.0)*scale);
                assert_eq!(plain.wrap_width(600.0*scale),transcript_wrap_width(600.0*scale,plain.outer_pad(),scale));
                let mut previous=0.0;
                for size in Size::ALL {
                    let dense=ChatDensity::new(size,true,scale,true);
                    let normal=ChatDensity::new(size,false,scale,true);
                    assert!(normal.body_font()>previous);previous=normal.body_font();
                    assert_eq!(dense.body_font(),normal.body_font());
                    assert_eq!(dense.input_font(),normal.input_font());
                    assert!(dense.bubble_inset().x<normal.bubble_inset().x && dense.editor_inset().y<normal.editor_inset().y);
                    assert_ne!(dense.cache_identity(),normal.cache_identity());
                    if size!=Size::Default { assert_ne!(normal.cache_identity(),plain.cache_identity()); }
                    for density in [normal,dense] {
                        let width=235.0*scale;
                        let wrap=density.wrap_width(width);
                        assert!(wrap+2.0*density.outer_pad()+2.0*density.bubble_inset().x<=width+0.01);
                        let text=format!("合成消息 🙂 https://example.invalid/{}", "a".repeat(98));
                        let job=transcript_layout_job(&text,egui::FontId::proportional(density.body_font()),egui::Color32::WHITE,wrap);
                        let g=ui.fonts_mut(|fonts|fonts.layout_job(job));
                        assert_eq!(g.job.text,text);assert!(!g.elided && g.rows.len()>1);
                        assert!(g.size().x<=wrap+1.0);
                    }
                }
            }
            let measured=|d:ChatDensity| {
                let wrap=d.wrap_width(260.0);
                let job=transcript_layout_job(&"合成 message ".repeat(12),egui::FontId::proportional(d.body_font()),
                    egui::Color32::WHITE,wrap);
                ui.fonts_mut(|fonts|fonts.layout_job(job)).size().y+2.0*d.bubble_inset().y
            };
            let small=measured(ChatDensity::new(Size::Small,false,1.0,true));
            let large=measured(ChatDensity::new(Size::Large,false,1.0,true));
            assert!(large>small);
            let row=|ordinal,top,height| AnchorRow{key:Some(((40,ordinal),7)),top,height};
            let old=[row(1,0.0,small),row(2,small+6.0,small)];
            let clip=(0.0,100.0);
            let pos=old[1].top+3.0;
            let anchors=visible_anchors(old.into_iter(),pos,clip);
            let changed=[row(0,0.0,large),row(1,large+6.0,large),row(2,2.0*large+12.0,large)];
            let restored=relocated_scroll(changed.into_iter(),anchors,clip).unwrap();
            assert!((restored-(changed[2].top+3.0)).abs()<0.01);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_chat_tail_narrow_bubble_reserves_actual_horizontal_insets_at_scale() {
        for scale in [1.0_f32, 1.25, 1.5] {
            let pad = 22.0 * scale;
            let normal = 600.0 * scale;
            assert_eq!(transcript_wrap_width(normal, pad, scale), normal * 0.68);
            let narrow = 235.0 * scale;
            let wrap = transcript_wrap_width(narrow, pad, scale);
            assert!(wrap > 0.0);
            assert!(wrap + 36.0 * scale + 2.0 * pad <= narrow + 0.01);
            assert!(wrap < 200.0 * scale);
        }
    }

    #[test]
    fn w39_final_prepend_keeps_the_head_without_exposing_another_load() {
        let now = Instant::now();
        let requested = (20, 5);
        let final_cursor = Some((20, 4));
        let mut history = History { older: Some((requested, now)), ..History::default() };
        let pending = history.older;
        assert_eq!(history.earlier(now, &Step::Ready, final_cursor, false), Earlier::Hidden);
        assert!(history.older.is_none());
        assert!(hold_prepend_head(false, true, true, pending, final_cursor));
        assert!(!hold_prepend_head(true, true, true, pending, final_cursor));
        assert!(!hold_prepend_head(false, false, true, pending, final_cursor));
        assert!(!hold_prepend_head(false, true, false, pending, final_cursor));
        assert!(!hold_prepend_head(false, true, true, pending, Some(requested)));
        assert!(!hold_prepend_head(false, true, true, pending, None));
    }

    #[test]
    fn w39_displaced_cursor_is_not_a_prepend_and_a_new_visit_retires_it() {
        let now = Instant::now();
        let target = super::super::ChatTarget::Group(3, 4);
        let reader = reader_scope(1, 2, 3, target);
        let mut history = History::default();
        history.bind_scope(super::super::Id::unique((reader, 20)));
        history.older = Some(((20, 5), now));
        for cursor in [None, Some((20, 6)), Some((21, 0))] {
            assert_eq!(history.earlier(now, &Step::Ready, cursor, false), Earlier::Pending(RETRY_AFTER));
            assert!(!hold_prepend_head(false, true, true, history.older, cursor));
        }
        assert!(history.bind_scope(super::super::Id::unique((reader, 21))));
        assert!(history.older.is_none());
        assert_eq!(history.earlier(now, &Step::Ready, Some((20, 4)), false), Earlier::Hidden);
        assert!(!hold_prepend_head(false, true, true, history.older, Some((20, 4))));
    }

    #[test]
    fn m29l_group_failure_immediate_retry_keeps_new_prepend_anchor() {
        use client::GroupHistoryStatus as S;
        let now = Instant::now();
        let before = (20, 4);
        let earlier = (19, 4);
        let mut history = History::default();
        let mut step = Step::Wait(RETRY_AFTER);
        history.apply_group_read(now, false, &mut step, Some((1, S::Failed)), None, Some(before));
        assert_eq!(step, Step::Ready);
        assert_eq!(history.step(now, false, true, true), Step::Load);
        step = Step::Wait(RETRY_AFTER);
        history.apply_group_read(now, false, &mut step, Some((1, S::Failed)), None, Some(before));
        assert!(matches!(step, Step::Wait(_))); // previous failure cannot cancel retry

        history.begin_prepend(before, now);
        history.group_older_seen = Some((2, S::Loading));
        history.apply_group_read(now, false, &mut step, None, Some((2, S::Failed)), Some(before));
        assert!(history.older.is_none() && history.prepend.is_none());
        history.begin_prepend(before, now);
        history.apply_group_read(now, false, &mut step, None, Some((2, S::Failed)), Some(before));
        assert_eq!(history.older.map(|p|p.0), Some(before));
        assert!(matches!(history.prepend, Some(PrependPosition::Waiting(_))));
        history.apply_group_read(now, false, &mut step, None, Some((3, S::Ready)), Some(earlier));
        assert_eq!(history.older.map(|p|p.0), Some(before));
        // Existing reconciliation owns the actual anchor restoration.
        assert!(matches!(history.prepend, Some(PrependPosition::Waiting(_))));
    }

    #[test]
    fn m27b_dm_older_needs_a_server_ticket_and_an_actual_head_paint() {
        use super::super::ChatTarget;
        let s=client::State::default();
        assert!(older_request(&s,ChatTarget::Friend(7),(20,4)).is_none());
        assert!(older_request(&s,ChatTarget::Group(3,4),(20,4)).is_none()); // no authorized server frontier
        let mut h=History::default();
        assert!(!h.head_painted(1));
        h.record_head(1,true);
        assert!(h.head_painted(2));
        assert!(!h.head_painted(3));
    }

    #[test]
    fn w36_history_scope_cursor_and_narrow_actions_remain_bound() {
        use super::super::ChatTarget;
        let target = ChatTarget::Group(3, 4);
        let a = reader_scope(7, 11, 20, target);
        assert_ne!(a, reader_scope(7, 12, 20, target));
        assert_ne!(a, reader_scope(7, 11, 21, target));
        assert_ne!(a, reader_scope(7, 11, 20, ChatTarget::Group(3, 5)));
        let mut h = History::default();
        let now = Instant::now();
        assert!(h.bind_scope(a));
        let old = (20, 3);
        h.older = Some((old, now));
        for overlap in [old, (20, 4), (21, 1)] {
            assert!(!older_cursor_advanced(old, Some(overlap)));
            assert_eq!(h.earlier(now, &Step::Ready, Some(overlap), true), Earlier::Pending(RETRY_AFTER));
            assert_eq!(h.older, Some((old, now)));
        }
        assert!(!older_cursor_advanced(old, None));
        assert_eq!(h.earlier(now, &Step::Ready, Some((20, 2)), true), Earlier::Available((20, 2)));
        assert!(h.older.is_none());
        h.older = Some((old, now));
        assert!(h.bind_scope(reader_scope(7, 11, 21, target)));
        assert!(h.requested.is_none() && h.initial.is_none() && h.older.is_none());
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let available = 160.0 * scale;
            let width = action_width(available, 900.0 * scale, true, scale);
            assert!(width >= 60.0 * scale);
            assert!((width + 16.0 * scale) * 2.0 <= available + 0.01);
        }
    }

    #[test]
    fn rejected_draft_leaves_both_history_actions_reachable() {
        let s = 1.25;
        let small = action_area(350.0, s, 210.0);
        assert!(action_width(small, 450.0, true, s) >= 60.0 * s);
        let available = action_area(620.0, s, 190.0);
        let used = (action_width(available, 450.0, true, s) + 16.0 * s) * 2.0;
        assert!(620.0 - used >= 190.0 + 80.0 * s);
    }

    #[test]
    fn long_translated_actions_still_leave_name_space() {
        let width = action_width(620.0, 540.0, true, 1.25);
        assert!(width > 100.0 && (width + 20.0) * 2.0 < 500.0);
        assert_eq!(action_width(900.0, 180.0, false, 1.0), 180.0);
    }

    #[test]
    fn offline_notice_leaves_room_for_the_chat_name() {
        assert_eq!(notice_width(580.0, 144.0), 144.0);
        assert_eq!(notice_width(220.0, 380.0), 110.0);
        assert_eq!(notice_width(-1.0, 380.0), 0.0);
    }

    #[test]
    fn newer_summary_keeps_history_retry_available() {
        assert!(group_history_current(None, 0, 0));
        assert!(!group_history_current(None, 9, 0));
        assert!(!group_history_current(Some((8, 2)), 9, 2));
        assert!(group_history_current(Some((9, 2)), 9, 0));
        let from = (1_u64 << 32) | 2;
        assert!(group_history_current(Some((9, from)), 9, 2));
        assert!(!group_history_current(Some((9, from)), 9, 3));
        assert!(group_history_current(Some((10, from)), 9, 3));
    }

    #[test]
    fn group_retry_targets_only_the_current_channel() {
        use super::super::ChatTarget;
        assert!(matches!(request(ChatTarget::Group(8, 9)),
            client::Command::LoadGroupHistory { group_id: 8, chat_id: 9, before: None }));
        assert!(matches!(request(ChatTarget::Friend(7)), client::Command::LoadHistory { friend: 7 }));
    }

    #[test]
    fn timeout_offers_manual_retry_without_a_poll_loop() {
        let mut h = History::default();
        let t = Instant::now();
        assert_eq!(h.step(t, true, true, false), Step::Load);
        assert_eq!(h.step(t, false, true, true), Step::Wait(RETRY_AFTER));
        let due = t + RETRY_AFTER;
        let tick = Duration::from_millis(1);
        assert_eq!(h.step(due - tick, false, true, true), Step::Wait(tick));
        for _ in 0..100 {
            assert_eq!(h.step(due, false, true, false), Step::Ready);
        }
        assert_eq!(h.step(due, false, true, true), Step::Load);
        assert_eq!(h.step(due, false, true, true), Step::Wait(RETRY_AFTER));
    }

    #[test]
    fn disconnected_open_and_reconnect_load_once_per_online_period() {
        let mut h = History::default();
        let t = Instant::now();
        for opened in [true, false] {
            assert_eq!(h.step(t, opened, false, true), Step::Offline);
            assert_eq!(h.step(t, false, false, false), Step::Offline);
            assert_eq!(h.step(t, false, true, false), Step::Load);
            assert_eq!(h.step(t, false, true, false), Step::Wait(RETRY_AFTER));
        }
    }

    #[test]
    fn another_friend_or_reopened_view_never_inherits_timeout() {
        let mut h = History::default();
        let t = Instant::now();
        assert_eq!(h.step(t, true, true, false), Step::Load);
        let due = t + RETRY_AFTER;
        assert_eq!(h.step(due, false, true, false), Step::Ready);
        assert_eq!(h.step(due, true, true, true), Step::Load);
        assert_eq!(h.step(due, false, true, false), Step::Wait(RETRY_AFTER));
    }

    #[test]
    fn switching_account_or_target_scope_resets_history_timer_and_cursor() {
        use super::super::{ChatTarget, Id};
        let mut h = History::default();
        let t = Instant::now();
        let scope_a = Id::unique((7_u64, ChatTarget::Group(1, 2)));
        let scope_b = Id::unique((7_u64, ChatTarget::Group(1, 3)));
        let scope_c = Id::unique((8_u64, ChatTarget::Group(1, 3)));
        assert!(h.bind_scope(scope_a));
        assert_eq!(h.step(t, true, true, false), Step::Load);
        h.initial = Some((10, 1));
        h.older = Some(((10, 1), t));
        assert!(!h.bind_scope(scope_a));
        assert!(h.older.is_some());

        assert!(h.bind_scope(scope_b));
        assert!(h.requested.is_none() && h.initial.is_none() && h.older.is_none());
        assert_eq!(h.step(t, true, true, false), Step::Load);

        assert!(h.bind_scope(scope_c));
        assert!(h.requested.is_none() && h.initial.is_none() && h.older.is_none());
    }

    #[test]
    fn room_tail_ignores_foreign_room_messages() {
        let msg = |group_id, chat_id, from, time| model::GroupMessage {
            group_id, chat_id, from, text: String::new(), time, ordinal: 1,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        assert_eq!(room_tail(3, 4, &[msg(3, 4, 2, 20), msg(3, 5, 9, 50)]), Some((20, 2)));
        assert_eq!(room_tail(3, 4, &[msg(3, 5, 9, 50)]), None);
        let mut latest = msg(3, 4, 8, 20);
        latest.ordinal = 2;
        assert_eq!(room_tail(3, 4, &[latest, msg(3, 4, 2, 20), msg(3, 4, 3, 19)]), Some((20, 8)));
    }

    #[test]
    fn stacked_cjk_notices_separate_lines_and_respect_zero_room() {
        let (single_font, single_offset) = notice_layout(true, false, 1.25);
        assert_eq!((single_font, single_offset), (25.0, 0.0));
        let (stacked_font, stacked_offset) = notice_layout(true, true, 1.25);
        assert!(stacked_font < single_font);
        assert!(stacked_offset * 2.0 > stacked_font * 1.5);
        assert_eq!(notice_budget(0.0, 160.0, true, 1.0), 0.0);
        assert_eq!(notice_budget(-12.0, 160.0, false, 1.0), 0.0);
        assert_eq!(notice_budget(200.0, 300.0, false, 1.0), 100.0);
        assert_eq!(notice_width(f32::NAN, 100.0), 0.0);
        assert_eq!(notice_budget(f32::INFINITY, 100.0, true, 1.0), 0.0);
        assert_eq!(action_area(-50.0, 1.0, 20.0), 0.0);
        assert_eq!(action_area(f32::NAN, 1.0, 20.0), 0.0);
        assert_eq!(action_width(f32::NAN, 120.0, true, 1.0), 0.0);
    }

    #[test]
    fn empty_offline_and_reconnect_history_labels_are_clear() {
        use i18n::t;
        let reconnecting = client::Link::Reconnecting { attempt: 1, retry_in: 5 };
        assert_eq!(empty_history_label(&Step::Offline, false, client::Link::Offline, true), t!("You're offline"));
        assert_eq!(empty_history_label(&Step::Offline, true, reconnecting, true), t!("Reconnecting…"));
        // Signed-out session never claims to be reconnecting.
        assert_eq!(empty_history_label(&Step::Offline, false, reconnecting, false), t!("You're offline"));
        assert_eq!(empty_history_label(&Step::Load, false, client::Link::Online, true), t!("Loading…"));
        assert_eq!(empty_history_label(&Step::Wait(RETRY_AFTER), true, client::Link::Online, true), t!("No messages yet"));
        assert_eq!(empty_history_label(&Step::Ready, true, client::Link::Online, true), t!("No messages yet"));
        assert_eq!(empty_history_label(&Step::Ready, false, client::Link::Online, true), t!("Still waiting for chat history"));
    }

    #[test]
    fn connection_notice_only_appears_offline_with_visible_messages() {
        use super::super::ChatTarget;
        let mut state = client::State::default();
        let friend = ChatTarget::Friend(2);
        let group = ChatTarget::Group(3, 4);
        assert!(!has_visible_messages(&state, friend));
        assert!(!show_connection_notice(false, has_visible_messages(&state, friend)));
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 10, text: "hi".into(),
            invite: None, group_invite: None, media: vec![],
        });
        assert!(has_visible_messages(&state, friend));
        assert!(show_connection_notice(false, has_visible_messages(&state, friend)));
        assert!(!show_connection_notice(true, has_visible_messages(&state, friend)));

        // Deleted or control-only group messages do not count as visible history.
        state.group_messages.get_or_default((3, 4)).push(model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: "\0\x07\x1b".into(), time: 10, ordinal: 1,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        });
        assert!(!has_visible_messages(&state, group));
    }

    #[test]
    fn display_text_strips_controls_normalizes_newlines_and_clamps_utf8() {
        assert!(!has_display_text("\0\x07\x1b\u{FEFF}\u{202E}"));
        assert!(has_display_text("a"));
        assert_eq!(sanitize_display_text("hello\r\n\0\x1bworld\r\t\u{202E}ok"), "hello\nworld\n\tok");
        let huge = "星🌙".repeat(MAX_DISPLAY_CHARS);
        let clamped = sanitize_display_text(&huge);
        assert_eq!(clamped.chars().count(), MAX_DISPLAY_CHARS + 1);
        assert!(clamped.ends_with('…'));
    }

    #[test]
    fn plain_display_borrows_exact_bytes_within_the_scalar_budget() {
        let edge = "中".repeat(MAX_DISPLAY_CHARS);
        for raw in ["", "ordinary text\n\t line", "组合 e\u{0301} 👩\u{200D}💻", edge.as_str()] {
            let Cow::Borrowed(shown) = sanitize_display_cow(Cow::Borrowed(raw)) else {
                panic!("unchanged text must borrow its input");
            };
            assert_eq!(shown, raw);
            assert_eq!(shown.as_ptr(), raw.as_ptr());
        }

        let owned = String::from("already projected");
        let ptr = owned.as_ptr();
        let Cow::Owned(shown) = sanitize_display_cow(Cow::Owned(owned)) else {
            panic!("owned input must not be copied into a new buffer");
        };
        assert_eq!(shown.as_ptr(), ptr);
    }

    #[test]
    fn display_cow_retains_cleaning_and_rendered_scalar_limit() {
        let dirty = "开\r\n\x1b\u{0085}\u{202e}始\u{2029}\t行\u{2066}";
        let result = sanitize_display_cow(Cow::Borrowed(dirty));
        assert!(matches!(&result, Cow::Owned(_)));
        assert_eq!(result.as_ref(), "开\n始\n\t行");

        let edge = "星".repeat(MAX_DISPLAY_CHARS);
        let invisible_tail = format!("{edge}\u{2067}\x1b");
        let next_line = format!("{edge}\r\n后");
        assert_eq!(sanitize_display_cow(Cow::Borrowed(&invisible_tail)).as_ref(), edge);
        assert_eq!(sanitize_display_cow(Cow::Borrowed(&next_line)).as_ref(), format!("{edge}…"));
    }

    #[test]
    fn wave24_shared_transcript_groups_local_days_and_wraps_without_changing_copy() {
        let day = 25_000 * 86_400;
        let messages = [(1, day - 1), (1, day), (1, day + 1), (2, day + 2), (2, 0)];
        let row = transcript_rows(&messages, day + 900, 0, i18n::Lang::English);
        assert_eq!(row[0].1.as_deref(), Some("Yesterday"));
        assert_eq!(row[1].1.as_deref(), Some("Today"));
        assert_eq!(row[1].0.position, BubblePosition::First);
        assert_eq!(row[2].0.position, BubblePosition::Last);
        assert!(row[2..].iter().all(|(_, day)| day.is_none()));
        let long = "星🌙".repeat(80);
        let raw = format!("{long}\u{2029}x\u{200f}\u{061c}");
        let job = transcript_layout_job(&raw, egui::FontId::default(), egui::Color32::WHITE, f32::NAN);
        assert_eq!(job.wrap.max_width, 1.0);
        assert!(job.wrap.break_anywhere);
        assert_eq!(job.text, format!("{long}\nx"));
        assert_eq!(preview_text(&raw, false).chars().count(), MAX_PREVIEW_CHARS);
        assert!(preview_text(&raw, false).ends_with('…'));
        assert!(preview_text("\u{2067}\u{200E}\t ", true).is_empty());
    }

    #[test]
    fn w52_chat_quote_preview_preserves_whole_emoticons_without_touching_copy() {
        let prefix = "a".repeat(MAX_PREVIEW_CHARS - 3);
        for token in ["👩‍💻", "👍🏽", "ːfixtureː", ":fixture:"] {
            let message = format!("{prefix} {token} suffix");
            assert_eq!(preview_text(&message, false), format!("{prefix}…"));
            assert_eq!(crate::builtin::chat_render::copy_text(&message, &[]), message);
            assert_eq!(preview_text(&message, true), i18n::t!("Message preview hidden"));
        }

        let fits = format!("{} 👩‍💻", "a".repeat(MAX_PREVIEW_CHARS - 4));
        assert_eq!(fits.chars().count(), MAX_PREVIEW_CHARS);
        assert_eq!(preview_text(&fits, false), fits);
        assert_eq!(preview_text("/quote is literal here", false), "/quote is literal here");
        assert_eq!(preview_text("[quote]literal[/quote]", false), "[quote]literal[/quote]");
    }

    #[test]
    fn steam_skin_presence_colors_and_bubbles_match_spec() {
        let theme = ui::Theme::default();
        let in_game = model::Persona {
            steam_id: 10,
            state: model::PersonaState::Online,
            game_app_id: Some(730),
            ..Default::default()
        };
        let online = model::Persona {
            steam_id: 11,
            state: model::PersonaState::Online,
            ..Default::default()
        };
        let away = model::Persona {
            steam_id: 12,
            state: model::PersonaState::Away,
            ..Default::default()
        };
        let offline = model::Persona {
            steam_id: 13,
            state: model::PersonaState::Offline,
            ..Default::default()
        };
        let invisible = model::Persona {
            steam_id: 14,
            state: model::PersonaState::Invisible,
            ..Default::default()
        };

        // SteamGameMode exact presence accents (#90ba3c / #57cbde / #898989).
        assert_eq!(presence_accent_color(&in_game, &theme, true), STEAM_FRIEND_IN_GAME);
        assert_eq!(presence_accent_color(&online, &theme, true), STEAM_FRIEND_ONLINE);
        assert_eq!(presence_accent_color(&away, &theme, true), STEAM_FRIEND_ONLINE);
        assert_eq!(presence_accent_color(&offline, &theme, true), STEAM_FRIEND_OFFLINE);
        assert_eq!(presence_accent_color(&invisible, &theme, true), STEAM_FRIEND_OFFLINE);

        // AuroraDefault preserves existing shell::status_color identically.
        assert_eq!(presence_accent_color(&in_game, &theme, false), crate::shell::status_color(&theme, &in_game));
        assert_eq!(presence_accent_color(&online, &theme, false), crate::shell::status_color(&theme, &online));
        assert_eq!(presence_accent_color(&offline, &theme, false), crate::shell::status_color(&theme, &offline));

        // SteamGameMode bubbles (#242a34 incoming, #1a4b73 outgoing) & panes (#171d25 / #141a21).
        assert_eq!(bubble_fill(false, &theme, true), STEAM_BUBBLE_INCOMING);
        assert_eq!(bubble_fill(true, &theme, true), STEAM_BUBBLE_OUTGOING);
        assert_eq!(bubble_fill(false, &theme, false), theme.raised);
        assert_eq!(bubble_fill(true, &theme, false), theme.accent.gamma_multiply(0.55));
        assert_eq!(pane_surfaces(true), (STEAM_ROSTER_BG, STEAM_TRANSCRIPT_BG));

        // Explicit per-frame contexts use the shared resolver.
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        assert!(is_steam_skin(&ctx));
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault,
            );
        });
        assert!(!is_steam_skin(&ctx));
    }

    #[test]
    fn empty_send_guard_privacy_redaction_caret_and_default_friend_focus() {
        // Empty-send guard blocks blank/control-only drafts and offline state with clear feedback.
        assert_eq!(evaluate_send_guard(false, "hello"), SendGuard::Offline);
        assert_eq!(send_guard_feedback(SendGuard::Offline), Some(i18n::t!("You're offline")));
        assert_eq!(evaluate_send_guard(true, ""), SendGuard::EmptyDraft);
        assert_eq!(evaluate_send_guard(true, "   \n\t "), SendGuard::EmptyDraft);
        assert_eq!(evaluate_send_guard(true, "\0\x07\u{202E}"), SendGuard::EmptyDraft);
        assert_eq!(send_guard_feedback(SendGuard::EmptyDraft), Some(i18n::t!("Type a message before sending")));
        assert_eq!(evaluate_send_guard(true, "hi"), SendGuard::Ready);
        assert_eq!(send_guard_feedback(SendGuard::Ready), None);

        // N05.08 privacy-redacted preview never leaks message content when enabled.
        let redacted = preview_text("Secret invite code 1234", true);
        assert!(!redacted.contains("Secret"));
        assert!(!redacted.contains("1234"));
        assert_eq!(redacted, i18n::t!("Message preview hidden"));
        assert!(preview_text("   ", true).is_empty());
        assert_eq!(preview_text("hello\0world", false), "helloworld");

        // Reduced-motion caret: hidden unfocused, steady 1.0 under reduced motion.
        assert_eq!(caret_alpha(1.25, false, false), 0.0);
        assert_eq!(caret_alpha(1.25, false, true), 0.0);
        assert_eq!(caret_alpha(1.25, true, true), 1.0);
        assert_eq!(caret_alpha(99.9, true, true), 1.0);
        let animated = caret_alpha(0.5, true, false);
        assert!((0.0..=1.0).contains(&animated));

        // Friends default focus lands on first online/in-game friend over offline/headers.
        let friends = vec![
            model::Persona { steam_id: 100, state: model::PersonaState::Offline, ..Default::default() },
            model::Persona { steam_id: 200, state: model::PersonaState::Online, ..Default::default() },
            model::Persona { steam_id: 300, state: model::PersonaState::Online, game_app_id: Some(570), ..Default::default() },
        ];
        let mut collapsed = std::collections::BTreeSet::new();
        assert_eq!(default_friend_focus_target(&friends, &collapsed), Some(300));
        collapsed.insert(0);
        assert_eq!(default_friend_focus_target(&friends, &collapsed), Some(200));
        collapsed.insert(1);
        assert_eq!(default_friend_focus_target(&friends, &collapsed), Some(100));
        collapsed.insert(2);
        assert_eq!(default_friend_focus_target(&friends, &collapsed), None);
    }

    #[test]
    fn bubble_grouping_splits_on_sender_window_midnight_clock_skew_and_zero_time() {
        // 2026-12-17 23:58:00 UTC = 1_797_551_880
        // Check: 2026-12-17 is day 20804 -> 20804 * 86400 = 1_797_465_600.
        let day_start = 20_804_u64 * 86_400;
        let t_2358 = day_start + 23 * 3600 + 58 * 60;
        let t_2359 = day_start + 23 * 3600 + 59 * 60;
        let t_0001_next = day_start + 86_400 + 60; // Only 2 min later, but next calendar day!
        let t_0004_next = t_0001_next + 180;
        let t_0010_next = t_0004_next + 360; // > 5 min gap

        let msgs = [
            (10, t_2358),
            (10, t_2359),       // grouped with prev (same day, 1 min)
            (10, t_0001_next),  // midnight splits group + day_changed = true
            (10, t_0004_next),  // grouped with prev (same day, 3 min)
            (10, t_0010_next),  // > 5 min gap -> new Solo
            (20, t_0010_next),  // different sender -> Solo
            (20, t_0004_next),  // out-of-order / clock skew -> never merges backward
            (20, 0),            // zero timestamp -> never merges, no day_changed
        ];
        let meta = group_message_bubbles(&msgs, 0);
        assert_eq!(meta.len(), msgs.len());
        assert_eq!(meta[0], BubbleGroupMeta { position: BubblePosition::First, show_sender: true, show_timestamp: false, day_changed: true });
        assert_eq!(meta[1], BubbleGroupMeta { position: BubblePosition::Last, show_sender: false, show_timestamp: true, day_changed: false });
        assert_eq!(meta[2], BubbleGroupMeta { position: BubblePosition::First, show_sender: true, show_timestamp: false, day_changed: true });
        assert_eq!(meta[3], BubbleGroupMeta { position: BubblePosition::Last, show_sender: false, show_timestamp: true, day_changed: false });
        assert_eq!(meta[4], BubbleGroupMeta { position: BubblePosition::Solo, show_sender: true, show_timestamp: true, day_changed: false });
        assert_eq!(meta[5], BubbleGroupMeta { position: BubblePosition::Solo, show_sender: true, show_timestamp: true, day_changed: false });
        assert_eq!(meta[6], BubbleGroupMeta { position: BubblePosition::Solo, show_sender: true, show_timestamp: true, day_changed: false });
        assert_eq!(meta[7], BubbleGroupMeta { position: BubblePosition::Solo, show_sender: true, show_timestamp: true, day_changed: false });

        // 3+ message run produces First -> Middle -> Last.
        let run = [(42, day_start + 60), (42, day_start + 120), (42, day_start + 180)];
        let run_meta = group_message_bubbles(&run, 0);
        assert_eq!(run_meta[0].position, BubblePosition::First);
        assert_eq!(run_meta[1].position, BubblePosition::Middle);
        assert_eq!(run_meta[2].position, BubblePosition::Last);
        assert!(run_meta[0].show_sender && !run_meta[1].show_sender && !run_meta[2].show_sender);
        assert!(!run_meta[0].show_timestamp && !run_meta[1].show_timestamp && run_meta[2].show_timestamp);

        // Zero sender never groups.
        assert!(!should_group_messages(0, day_start + 60, 0, day_start + 70, 0));
        // Empty transcript is safe.
        assert!(group_message_bubbles(&[], 0).is_empty());

        // Bubble corner radii tighten only inner edges on the speaker's side and guard NaN/negatives.
        assert_eq!(bubble_corner_radius(BubblePosition::Solo, true, 12.0), egui::CornerRadius::same(12));
        assert_eq!(bubble_corner_radius(BubblePosition::First, true, 12.0), egui::CornerRadius { nw: 12, ne: 12, sw: 12, se: 4 });
        assert_eq!(bubble_corner_radius(BubblePosition::Middle, false, 12.0), egui::CornerRadius { nw: 4, ne: 12, sw: 4, se: 12 });
        assert_eq!(bubble_corner_radius(BubblePosition::Solo, true, f32::NAN), egui::CornerRadius::same(0));
        assert_eq!(bubble_corner_radius(BubblePosition::Solo, false, -5.0), egui::CornerRadius::same(0));
    }

    #[test]
    fn chat_dates_use_the_requested_month_names_and_word_order() {
        use i18n::Lang::*;
        let now = 19_783_u64 * 86_400 + 12 * 3600; // 2024-03-01 12:00 UTC
        let prev = 19_782_u64 * 86_400 + 16 * 3600; // leap day; next day in UTC+8
        let jan = 19_737_u64 * 86_400; // 2024-01-15
        let dec = 19_722_u64 * 86_400; // 2023-12-31
        for (lang, today, yesterday, short, full) in [
            (Spanish, "Hoy", "Ayer", "15 ene", "31 dic 2023"),
            (French, "Aujourd'hui", "Hier", "15 janv.", "31 déc. 2023"),
            (Russian, "Сегодня", "Вчера", "15 янв.", "31 дек. 2023 г."),
        ] {
            let label = |ts, offset| format_day_separator_for_lang(ts, now, offset, lang);
            assert_eq!(label(0, 0), None);
            assert_eq!(label(prev, 8 * 3600).as_deref(), Some(today));
            assert_eq!(label(prev, 0).as_deref(), Some(yesterday));
            assert_eq!(label(jan, 0).as_deref(), Some(short));
            assert_eq!(label(dec, 0).as_deref(), Some(full));
            assert_eq!(format_day_separator_for_lang(dec, 0, 0, lang).as_deref(), Some(full));
        }
    }

    #[test]
    fn timestamp_and_day_separator_formatting_handles_leap_years_timezones_and_locales() {
        // Known Gregorian dates including leap days (2000-02-29, 2024-02-29).
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(19_783), (2024, 3, 1));

        // 2024-02-29 16:05 UTC -> 2024-03-01 00:05 in UTC+8 (+28800s).
        let leap_evening_utc = 19_782_u64 * 86_400 + 16 * 3600 + 5 * 60;
        assert_eq!(format_message_timestamp(0, 0), "");
        assert_eq!(format_message_timestamp(leap_evening_utc, 0), "16:05");
        assert_eq!(format_message_timestamp(leap_evening_utc, 8 * 3600), "00:05");
        assert_eq!(format_message_timestamp(leap_evening_utc, -5 * 3600), "11:05");

        // Day separators relative to `now` (2024-03-01 12:00 UTC).
        let now_utc = 19_783_u64 * 86_400 + 12 * 3600;
        assert_eq!(format_day_separator_for_lang(0, now_utc, 0, i18n::Lang::English), None);
        assert_eq!(format_day_separator_for_lang(now_utc - 3600, now_utc, 0, i18n::Lang::English).as_deref(), Some("Today"));
        assert_eq!(format_day_separator_for_lang(now_utc - 3600, now_utc, 0, i18n::Lang::SimplifiedChinese).as_deref(), Some("今天"));
        assert_eq!(format_day_separator_for_lang(leap_evening_utc, now_utc, 0, i18n::Lang::English).as_deref(), Some("Yesterday"));
        assert_eq!(format_day_separator_for_lang(leap_evening_utc, now_utc, 0, i18n::Lang::SimplifiedChinese).as_deref(), Some("昨天"));
        // Same UTC instant in UTC+8 is already 2024-03-01 ("Today" / "今天")!
        assert_eq!(format_day_separator_for_lang(leap_evening_utc, now_utc, 8 * 3600, i18n::Lang::English).as_deref(), Some("Today"));
        assert_eq!(format_day_separator_for_lang(leap_evening_utc, now_utc, 8 * 3600, i18n::Lang::SimplifiedChinese).as_deref(), Some("今天"));

        // Earlier in the same year (2024-01-15) omits year; previous year (2023-12-31) includes year.
        let jan_15_2024 = (19_723_u64 + 14) * 86_400 + 3600;
        assert_eq!(format_day_separator_for_lang(jan_15_2024, now_utc, 0, i18n::Lang::English).as_deref(), Some("Jan 15"));
        assert_eq!(format_day_separator_for_lang(jan_15_2024, now_utc, 0, i18n::Lang::SimplifiedChinese).as_deref(), Some("1月15日"));

        let dec_31_2023 = (19_723_u64 - 1) * 86_400 + 3600;
        assert_eq!(format_day_separator_for_lang(dec_31_2023, now_utc, 0, i18n::Lang::English).as_deref(), Some("Dec 31, 2023"));
        assert_eq!(format_day_separator_for_lang(dec_31_2023, now_utc, 0, i18n::Lang::SimplifiedChinese).as_deref(), Some("2023年12月31日"));

        // Extreme timestamps and offsets never panic.
        assert!(format_day_separator_for_lang(u64::MAX, now_utc, i64::MAX, i18n::Lang::English).is_some());
        assert_eq!(format_message_timestamp(10, i64::MIN).len(), 5);
    }

    #[test]
    fn w95_chat_history_tokens_and_zoo_controls_match_sp_palette_with_zero_cyan_ring() {
        assert_eq!(STEAM_ROSTER_BG, SpPalette::GREYNEUTRAL_4);
        assert_eq!(STEAM_TRANSCRIPT_BG, SpPalette::GREYNEUTRAL_3);
        assert_eq!(STEAM_FRIEND_IN_GAME, SpPalette::FRIEND_IN_GAME);
        assert_eq!(STEAM_FRIEND_ONLINE, SpPalette::FRIEND_ONLINE);
        assert_eq!(STEAM_FRIEND_OFFLINE, SpPalette::FRIEND_OFFLINE);
        assert_eq!(STEAM_BORDER_SUBTLE, SpPalette::GREYNEUTRAL_8);
        assert_eq!(STEAM_TEXT_SECONDARY, SpPalette::GREYNEUTRAL_12);
        assert_eq!(STEAM_WARNING_AMBER, SpPalette::AMBER);
        assert_eq!(STEAM_ACCENT_BLUE, SpPalette::BLUE_8);

        let screen = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(640.0, 240.0));
        let theme = ui::Theme::daylight();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        let btn_id = egui::Id::unique("w95-chat-history-btn");
        let row_id = egui::Id::unique("w95-chat-history-row");

        for (focus_id, is_row) in [(btn_id, false), (row_id, true)] {
            let mut bp = super::super::BigPicture::default();
            bp.focus.current = Some(focus_id);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    if is_row {
                        let r = egui::Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(480.0, 64.0));
                        let hit = zoo::zoo_action_row(ui, &mut bp.focus, row_id, r, screen, Some(super::super::icons::CARET_LEFT), "Chat unavailable", "Back", false, false, 1.0);
                        assert!(hit.focused);
                    } else {
                        let r = egui::Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(160.0, 44.0));
                        let hit = zoo::zoo_focus_button(ui, &mut bp.focus, btn_id, r, screen, Some(super::super::icons::REFRESH), "Refresh", zoo::ZooButtonState::Idle, false, true, 1.0);
                        assert!(hit.focused);
                    }
                    bp.focus.paint_ring(ui, &theme, 1.0, 4.0, screen);
                },
            );
            textures.with_frame(&mut out, |_, output| {
                let ring_strokes = output.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0)).count();
                assert_eq!(ring_strokes, 0, "SteamGameMode chat_history zoo control must suppress cyan ring");
                let has_white_fill = output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG));
                assert!(has_white_fill, "SteamGameMode chat_history zoo control must use SpPalette::FOCUS_BG inversion");
            });
        }
    }

    #[test]
    fn m53z_late_cross_day_history_preserves_the_same_second_reader() {
        use super::super::{ChatTarget, chat_density_row_gaps};
        let ctx = egui::Context::default();
        let (owner, peer) = (11, 22);
        let tz = 8 * 3600;
        let midnight = 25_000 * 86_400 - tz as u64;
        let stamp = midnight + 3;
        let make = |from, time, text: &str| model::ChatMessage {
            friend: peer, from, text: text.into(), time,
            invite: None, group_invite: None, media: vec![],
        };
        let measure = |messages: &[model::ChatMessage], width| {
            let clocks = messages.iter().map(|m| (m.from, m.time)).collect::<Vec<_>>();
            let plan = transcript_rows(&clocks, stamp + 800, tz, i18n::Lang::English);
            let density = ChatDensity::new(crate::app::ChatFontSize::Default, false, 1.0, true);
            let wrap = density.wrap_width(width);
            let mut laid = Vec::new();
            let mut shapes = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                laid.clear();
                shapes.clear();
                let mut y = density.outer_pad();
                for (m, (meta, day)) in messages.iter().zip(&plan) {
                    let (day_h, sender, footer) = chat_density_row_gaps(false, *meta, day.is_some(), density);
                    y += day_h + sender;
                    let job = transcript_layout_job(&m.text, egui::FontId::proportional(density.body_font()),
                        egui::Color32::WHITE, wrap);
                    let g = ui.fonts_mut(|fonts| fonts.layout_job(job));
                    let height = g.size().y + 2.0 * density.bubble_inset().y;
                    shapes.push((g.rows.len(), g.size().x, g.job.text.clone(), g.elided));
                    ui.painter().galley(egui::pos2(22.0, y), g, egui::Color32::WHITE);
                    laid.push((y, height, m.from == owner, m.time));
                    y += height + footer;
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(!out.shapes.is_empty() && out.textures_delta.is_empty());
            let rows = laid_friend_reader_rows(owner, peer, messages, laid.into_iter()).unwrap();
            (plan, rows, shapes, wrap)
        };

        let self_body = "A".repeat(72);
        let peer_row = make(peer, stamp, "Already visible");
        let self_row = make(owner, stamp, &self_body);
        let prior = [peer_row.clone(), self_row.clone()];
        let (_, before, old_galleys, _) = measure(&prior, 480.0);
        let clip = (2.0, before[1].top - before[0].top + 25.0);
        let pos = before[0].top + 7.0 - clip.0;
        let anchors = visible_anchors(before.iter().copied(), pos, clip);
        assert_eq!(anchors[0].unwrap().row, ((stamp as u32, 0), peer));
        let self_anchor = anchors[1].unwrap();
        assert_eq!(self_anchor.row, ((stamp as u32, 0), owner));
        assert!(self_anchor.inset > 0.0 && self_anchor.inset < clip.1 - clip.0 - 1.0);

        let scope = reader_scope(owner, 1, 2, ChatTarget::Friend(peer));
        let other = reader_scope(owner, 1, 2, ChatTarget::Friend(33));
        let mut history = History::default();
        assert!(history.bind_scope(scope));
        history.remember_reading(10, pos, anchors, false);
        let reading = history.take_reading(11, false).unwrap();
        let (_, short, _, _) = measure(&[make(peer, stamp + 45, "Disjoint cache")], 230.0);
        assert!(relocated_reading(short.iter().copied(), reading, clip).is_none());
        assert!(history.defer_reading_once(11, reading));
        history.remember_reading(11, 0.0, visible_anchors(short.iter().copied(), 0.0, clip), false);

        let after = [
            make(peer, midnight - 1, &"earlier synthetic words ".repeat(12)),
            make(peer, stamp, "Late twin without a confirmed ordinal"),
            peer_row, self_row,
            make(0, stamp, "Synthetic system marker"),
            make(owner, stamp + 1, "Separate self message"),
        ];
        let (plan, rows, new_galleys, wrap) = measure(&after, 230.0);
        assert_eq!(plan[0].1.as_deref(), Some("Yesterday"));
        assert_eq!(plan[1].1.as_deref(), Some("Today"));
        assert!(plan[2..].iter().all(|(_, day)| day.is_none()));
        assert_eq!(plan.iter().map(|(meta, _)| meta.position).collect::<Vec<_>>(),
            [BubblePosition::Solo, BubblePosition::First, BubblePosition::Last,
             BubblePosition::Solo, BubblePosition::Solo, BubblePosition::Solo]);
        assert_eq!(rows[4].key, None);
        assert!(new_galleys[3].0 > old_galleys[1].0 && new_galleys[3].1 <= wrap + 1.0);
        assert_eq!(new_galleys[3].2, self_body);
        assert!(!new_galleys[3].3);

        // Replaying a now-ambiguous incoming identity would jump by the
        // entire newly inserted content. Preserve the next certified row.
        let retry = history.take_reading(12, false).unwrap();
        assert_eq!(retry.anchors, anchors);
        let restored = relocated_reading(rows.iter().copied(), retry, clip).unwrap().unwrap();
        assert!((rows[3].top - restored - clip.0 - self_anchor.inset).abs() <= 0.5,
            "late ambiguous twin must fall back to the same-second self row");
        assert!(restored > pos && !follow_after_scroll(false, false, 0.0, 0.0));
        assert!(history.take_reading(12, false).is_none());

        // Neither a friend visit nor a reconnect may spend old row geometry.
        history.remember_reading(12, restored, visible_anchors(rows.iter().copied(), restored, clip), false);
        assert!(history.bind_scope(other));
        assert!(history.take_reading(13, false).is_none());
        assert!(history.bind_scope(scope));
        history.remember_reading(13, restored, visible_anchors(rows.iter().copied(), restored, clip), false);
        assert!(history.reading.is_some());
        history.interrupt(Some(scope), true);
        assert!(history.take_reading(14, false).is_none());
        assert!(!history.take_reading_position(other, true));
        assert!(history.take_reading_position(scope, true));
        assert!(!history.take_reading_position(scope, true));
    }

    #[test]
    fn m28e_prepend_survives_composer_overlay_frames_without_stealing_reading_position() {
        let now = Instant::now();
        let before = (30, 1);
        let older = Some((20, 5));
        let row = |time, ordinal, top| AnchorRow {
            key: Some(((time, ordinal), 7)),
            top,
            height: 40.0,
        };
        let clip = (2.0, 80.0);
        let old = [row(30, 1, 10.0), row(30, 2, 52.0), row(31, 1, 95.0)];
        let new = [row(20, 5, 10.0), row(30, 1, 60.0), row(30, 2, 102.0), row(31, 1, 145.0)];
        let anchors = visible_anchors(old.into_iter(), 25.0, clip);
        for target_tag in ["friend", "group"] {
            let mut history = History::default();
            history.bind_scope(super::super::Id::unique(("m28e-prepend-overlay", target_tag)));
            history.begin_prepend(before, now);
            history.remember_prepend(anchors);
            let pending = history.older;
            let _ = history.earlier(now, &Step::Ready, older, true);
            // Frame 9: older page arrives while OSK / emoticon picker hides transcript.
            history.reconcile_prepend(true, pending, older, now, 9, true);
            // Frame 10: overlay still open -> anchor stays held.
            history.reconcile_prepend(true, None, older, now, 10, true);
            // Frame 11: overlay closes -> first uncovered frame gets the exact anchor once.
            history.reconcile_prepend(true, None, older, now, 11, false);
            let taken = history.take_prepend(11, false).expect("prepend anchor must survive overlay");
            assert_eq!(relocated_scroll(new.into_iter(), taken, clip), Some(75.0));
            assert!(history.take_prepend(11, false).is_none());

            // Switching chats while held by overlay revokes the anchor immediately.
            history.begin_prepend(before, now);
            history.remember_prepend(anchors);
            let pending = history.older;
            let _ = history.earlier(now, &Step::Ready, older, true);
            history.reconcile_prepend(true, pending, older, now, 12, true);
            assert!(history.bind_scope(super::super::Id::unique(("m28e-other-chat", target_tag))));
            assert!(history.take_prepend(12, false).is_none());

            // Explicit user scroll on the uncovered frame wins over the held prepend.
            history.begin_prepend(before, now);
            history.remember_prepend(anchors);
            let pending = history.older;
            let _ = history.earlier(now, &Step::Ready, older, true);
            history.reconcile_prepend(true, pending, older, now, 13, true);
            history.reconcile_prepend(true, None, older, now, 14, false);
            assert!(history.take_prepend(14, true).is_none());
            assert!(history.take_prepend(14, false).is_none());
        }
    }
}

#[cfg(test)]
mod m55b_room_revoke_history {
    use super::*;

    #[test]
    fn rejected_composer_and_reopened_reader_are_separate_for_same_named_group_and_room() {
        use super::super::{BigPicture, ChatTarget};
        let mut bp = BigPicture::default();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 25, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 25, epoch: 2 });
        state.apply(&client::Event::Link(client::Link::Online));
        let make_group = |id| model::ChatGroup { id, name: "same synthetic name".into(), time_joined: 1,
            my_rank: 50, rooms: vec![model::ChatRoomChannel { id: 2, ..Default::default() }],
            ..Default::default() };
        state.apply(&client::Event::ChatGroups(vec![make_group(4), make_group(9)]));
        let a = ChatTarget::Group(4, 2);
        let b = ChatTarget::Group(9, 2);
        bind_draft_view(&mut bp, &state);
        enter_draft_target(&mut bp, a);
        bp.drafts.text = "synthetic recoverable draft".into();
        bp.drafts.render_connected(a, true);
        bp.drafts.request(a);
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let local_only = client::Client::from_sender(tx);
        assert!(!bp.drafts.queue_send(25, a, true, false, &local_only));
        assert!(commands.try_recv().is_err());
        assert!(bp.drafts.not_sent(a));
        let mut h = History::default();
        assert!(h.bind_scope(reader_scope(25, 1, 2, a)));
        h.begin_prepend((31, 1), Instant::now());
        state.apply(&client::Event::ChatGroupRemoved(4));
        assert!(state.group_history_cursor(4, 2).is_none());
        enter_draft_target(&mut bp, b);
        assert!(h.bind_scope(reader_scope(25, 1, 2, b)));
        assert!(h.older.is_none());
        assert!(bp.drafts.text.is_empty());
        assert!(!bp.drafts.not_sent(b));
        state.apply(&client::Event::ChatGroups(vec![make_group(4), make_group(9)]));
        enter_draft_target(&mut bp, a);
        assert!(h.bind_scope(reader_scope(25, 1, 2, a)));
        assert!(h.older.is_none());
        assert!(bp.drafts.not_sent(a));
        assert_eq!(bp.drafts.text, "synthetic recoverable draft");
        assert!(commands.try_recv().is_err());
    }
}
