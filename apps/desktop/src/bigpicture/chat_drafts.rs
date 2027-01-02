//! Controller, pointer and keyboard drafts. Session-only by default. Explicit
//! AURORA_SAVE_CHAT_DRAFTS=1 enables user-private, local plaintext recovery
//! of unsent text. Never persist commands, confirmations, credentials or VDF.
use super::{ChatTarget, SteamId};
use super::osk_prefs::quick_chat::QuickSet;
use super::osk::ActivityCursor;
use client::chat_delivery::{Receipt, Status as SendStatus, Target as ReceiptTarget};

const PARKED: usize = 16;
const MAX_UNRESOLVED_SENDS: usize = 16;
pub(super) const MAX_DRAFT_CHARS: usize = 4096;

fn is_disallowed_control(ch: char) -> bool {
    (ch.is_control() && ch != '\n' && ch != '\t')
        || matches!(ch, '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{FEFF}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}' | '\u{2066}'..='\u{206F}' | '\u{FFF9}'..='\u{FFFB}')
}

fn needs_sanitize(text: &str) -> bool {
    let mut count = 0usize;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\u{2028}' | '\u{2029}') || is_disallowed_control(ch) {
            return true;
        }
        count += 1;
        if count > MAX_DRAFT_CHARS {
            return true;
        }
    }
    false
}

/// Strip unsafe control / bidi-override characters, normalize line endings,
/// and cap at `MAX_DRAFT_CHARS` scalars without splitting a shared OSK cluster.
fn sanitize_draft(text: &str) -> std::borrow::Cow<'_, str> {
    if !needs_sanitize(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len().min(MAX_DRAFT_CHARS.saturating_mul(4)));
    out.extend(normalized_draft_chars(text).map(|(_, ch)| ch));
    std::borrow::Cow::Owned(out)
}

/// Emit each retained scalar with the raw caret offset just after it. CRLF
/// contributes once at CR, so a caret on either side of LF maps to one break.
/// A normalized lookahead proves whether the cap falls inside a cluster.
fn normalized_draft_chars(text: &str) -> impl Iterator<Item = (usize, char)> {
    use super::steam_ui::chrome::launcher_caret::osk_cluster;
    let mut retained: Vec<_> = draft_scalars(text).take(MAX_DRAFT_CHARS + 1).collect();
    if retained.len() > MAX_DRAFT_CHARS {
        // Only segment the bounded prefix, using the same boundaries as the
        // composer. If the lookahead starts a new cluster, keep the full cap.
        let prefix: String = retained.iter().map(|&(_, ch)| ch).collect();
        let cutoff = osk_cluster(&prefix, MAX_DRAFT_CHARS, false)
            .map_or(MAX_DRAFT_CHARS, |(start, _)| start);
        retained.truncate(cutoff);
    }
    retained.into_iter()
}

// Retain one lookahead scalar so the OSK sees a continuation at the
// limit and can reject the entire last cluster. Preserve its tab filter.
pub(super) fn chat_paste_literal(text: &str) -> String {
    draft_scalars(text).map(|(_, ch)| ch).filter(|&ch| ch != '\t')
        .take(MAX_DRAFT_CHARS + 1).collect()
}

fn draft_scalars(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut chars = text.chars().enumerate().peekable();
    std::iter::from_fn(move || {
        while let Some((index, ch)) = chars.next() {
            if matches!(ch, '\r' | '\u{2028}' | '\u{2029}') {
                if ch == '\r' && chars.peek().is_some_and(|&(_, next)| next == '\n') {
                    chars.next();
                }
                return Some((index + 1, '\n'));
            }
            if !is_disallowed_control(ch) {
                return Some((index + 1, ch));
            }
        }
        None
    })
}

fn normalized_draft_caret(text: &str, caret: usize) -> usize {
    normalized_draft_chars(text).take_while(|&(end, _)| end <= caret).count()
}

/// The composer and the picker share the OSK scalar/cluster boundaries, while
/// treating a complete Steam token as one unit as well.
pub(super) fn snap_draft_caret(text: &str, caret: usize) -> usize {
    use super::steam_ui::chrome::launcher_caret::osk_snap_caret;
    let caret = osk_snap_caret(text, caret);
    let mut pos = 0;
    let mut rest = text;
    while pos < caret {
        let Some(ch) = rest.chars().next() else { break };
        let n = crate::builtin::chat_render::chat_token_len(rest).unwrap_or(ch.len_utf8());
        pos += rest[..n].chars().count();
        rest = &rest[n..];
    }
    osk_snap_caret(text, pos)
}

#[derive(Clone, Copy)]
struct DraftCaret {
    scalar: usize,
    revision: u64,
}

impl DraftCaret {
    fn revision(text: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hash);
        hash.finish()
    }

    fn new(text: &str, scalar: usize) -> Self {
        Self { scalar, revision: Self::revision(text) }
    }

    // This is only an in-memory editing hint, never a send or disk witness.
    fn for_text(self, text: &str) -> Option<usize> {
        (self.revision == Self::revision(text)).then(|| snap_draft_caret(text, self.scalar))
    }
}

fn sanitize_in_place(text: &mut String) {
    if let std::borrow::Cow::Owned(clean) = sanitize_draft(text) {
        *text = clean;
    }
}

pub(super) fn has_visible_content(text: &str) -> bool {
    // Joining and presentation selectors are meaningful inside visible text,
    // but on their own they do not make an empty body sendable. Keep them in
    // the draft so a valid emoji, ideograph or joined script is not rewritten.
    text.chars().any(|ch| !ch.is_whitespace() && !is_disallowed_control(ch)
        && !matches!(ch, '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}'
            | '\u{E0020}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}'))
}

/// Optional local recovery. A file belongs to one signed-in owner and one target.
/// Two simultaneous editors must not overwrite an unseen newer checkpoint.
struct DraftDisk {
    dir: std::path::PathBuf,
    generation: u64,
    // A prior readable checkpoint is still the CAS witness for a parked
    // edit when the current file temporarily cannot be read.
    seen: Option<String>,
    read_failed: bool,
    checked: Option<std::time::Instant>,
}

impl DraftDisk {
    fn for_owner(owner: SteamId) -> std::io::Result<Option<Self>> {
        if cfg!(test) || owner == 0 || std::env::var_os("AURORA_SAVE_CHAT_DRAFTS").as_deref()
            != Some(std::ffi::OsStr::new("1")) {
            return Ok(None);
        }
        Self::at(&client::store::config_dir(), owner).map(Some)
    }

    fn at(base: &std::path::Path, owner: SteamId) -> std::io::Result<Self> {
        if owner == 0 { return Err(std::io::ErrorKind::InvalidInput.into()); }
        let dir = base.join(format!("chat-drafts-v1-{owner}"));
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut unix = builder;
            unix.mode(0o700);
            unix
        };
        match builder.create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let meta = std::fs::symlink_metadata(&dir)?;
        if !meta.is_dir() { return Err(std::io::ErrorKind::PermissionDenied.into()); }
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
        }
        let generation = Self::current_generation(&dir)?;
        Ok(Self { dir, generation, seen: None, read_failed: false, checked: None })
    }

    // Generation zero keeps the previous opt-in recovery format. Switching
    // accounts atomically retires that generation without deleting user files.
    fn current_generation(dir: &std::path::Path) -> std::io::Result<u64> {
        use std::io::{ErrorKind, Read as _};
        let path = dir.join("generation-v1");
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(0),
            Ok(m) if m.is_file() && m.len() <= 20 => {}
            Err(e) => return Err(e),
            _ => return Err(ErrorKind::InvalidData.into()),
        }
        let mut raw = String::new();
        std::fs::File::open(path)?.take(21).read_to_string(&mut raw)?;
        if raw.is_empty() || raw.len() > 20 || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ErrorKind::InvalidData.into());
        }
        raw.parse::<u64>().ok().filter(|n| *n != 0).ok_or_else(|| ErrorKind::InvalidData.into())
    }

    fn retire(&self) -> std::io::Result<()> {
        use std::io::{ErrorKind, Write as _};
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(self.dir.join("checkpoint.lock"))?;
        if lock.try_lock().is_err() { return Err(ErrorKind::WouldBlock.into()); }
        let current = Self::current_generation(&self.dir)?;
        // Another surface already retired this exact generation. Never retire
        // its replacement, which may contain newly typed drafts.
        if current != self.generation { return Ok(()); }
        let next = current.checked_add(1).ok_or(ErrorKind::InvalidData)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
        write!(temp, "{next}")?;
        temp.as_file().sync_all()?;
        temp.persist(self.dir.join("generation-v1")).map_err(|err| err.error)?;
        Ok(())
    }

    fn file(&self, target: ChatTarget) -> std::path::PathBuf {
        let name = match target {
            ChatTarget::Friend(id) => format!("friend-{id}.draft"),
            ChatTarget::Group(group, room) => format!("group-{group}-{room}.draft"),
        };
        if self.generation == 0 { self.dir.join(name) }
        else { self.dir.join(format!("g{}-{name}", self.generation)) }
    }

    fn read(&self, target: ChatTarget) -> std::io::Result<String> {
        use std::io::Read as _;
        if Self::current_generation(&self.dir)? != self.generation {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let path = self.file(target);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Ok(m) if m.is_file() && m.len() <= (MAX_DRAFT_CHARS * 4) as u64 => {}
            Err(e) => return Err(e),
            _ => return Err(std::io::ErrorKind::InvalidData.into()),
        }
        let limit = MAX_DRAFT_CHARS * 4;
        let mut text = String::new();
        std::fs::File::open(path)?.take((limit + 1) as u64).read_to_string(&mut text)?;
        if text.len() > limit { return Err(std::io::ErrorKind::InvalidData.into()); }
        sanitize_in_place(&mut text);
        Ok(text)
    }

    fn open(&mut self, target: ChatTarget) -> String {
        self.checked = None;
        match self.read(target) {
            Ok(text) => {
                self.read_failed = false;
                self.seen = Some(text);
            }
            Err(_) => {
                // An unreadable checkpoint cannot be treated as missing/empty
                // for a later compare-and-swap.
                self.read_failed = true;
                self.seen = None;
            }
        }
        self.seen.clone().unwrap_or_default()
    }

    fn checkpoint(&mut self, target: ChatTarget, text: &str, force: bool) -> std::io::Result<()> {
        use std::io::Write as _;
        let Some(seen) = self.seen.as_deref() else {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        };
        if seen == text {
            if (self.read_failed || (force && has_visible_content(text))) && self.read(target)? != text {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            self.read_failed = false;
            return Ok(());
        }
        if !force && self.checked.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(1)) {
            return Ok(());
        }
        self.checked = Some(std::time::Instant::now());
        // Never wait on another view while rendering. Navigation/next frame
        // can retry, and a conflict leaves the local edit in session memory.
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(self.dir.join("checkpoint.lock"))?;
        if lock.try_lock().is_err() { return Err(std::io::ErrorKind::WouldBlock.into()); }
        if self.read(target)? != seen { return Err(std::io::ErrorKind::AlreadyExists.into()); }
        if has_visible_content(text) {
            let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
            temp.write_all(sanitize_draft(text).as_bytes())?;
            temp.flush()?;
            temp.persist(self.file(target)).map_err(|e| e.error)?;
            self.seen = Some(sanitize_draft(text).into_owned());
        } else {
            match std::fs::remove_file(self.file(target)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            self.seen = Some(String::new());
        }
        self.read_failed = false;
        Ok(())
    }
}

// Room numbers and friend IDs are not identities across sign-ins. Carry the
// account on every retained draft/confirmation, not just on the live editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DraftKey {
    owner: SteamId,
    target: ChatTarget,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChatOverlay {
    Keyboard,
    Emoticons,
}

struct ChatOverlayOpener {
    key: DraftKey,
    visit: u64,
    overlay: ChatOverlay,
    focus: egui::Id,
}

pub(super) fn restore_overlay_focus(bp: &mut super::BigPicture, target: ChatTarget, overlay: ChatOverlay) {
    if overlay == ChatOverlay::Emoticons {
        bp.drafts.emoticon_variants = None;
        bp.drafts.emoticon_search = Default::default();
    }
    let focus = bp.drafts.take_overlay_opener(target, bp.page_focus_epoch, overlay)
        .unwrap_or_else(super::screens::chat_input_id);
    // Retire the input owner as well as the focus row. Back can run
    // before the reader paints; the old Enter/release must not send on the
    // same conversation after the restored composer becomes visible.
    bp.drafts.retire_chat_handoff();
    let _ = bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(focus);
    bp.preferred = Some(focus);
}

fn receipt_target(target: ChatTarget) -> ReceiptTarget {
    match target {
        ChatTarget::Friend(friend) => ReceiptTarget::Friend(friend),
        ChatTarget::Group(group, room) => ReceiptTarget::Group { group, room },
    }
}

// One real reader visit, not merely an account and a recycled room number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReaderView {
    target: ChatTarget,
    owner: SteamId,
    login: u64,
    epoch: u64,
    visit: u64,
    online: bool,
}

// An input admission, not a history cursor. Keep only identities and a Boolean
// IME retirement marker across an account bind; never retain candidate text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ComposerScope {
    owner: SteamId,
    target: Option<ChatTarget>,
    login: u64,
    epoch: u64,
    visit: u64,
    wake: u64,
    viewport: egui::ViewportId,
    online: bool,
    focused: bool,
    keyboard_open: bool,
    keyboard_epoch: u64,
}

type ComposerFrame = (egui::ViewportId, u64);

#[derive(Default)]
struct ComposerInput {
    scope: Option<ComposerScope>,
    frame: Option<ComposerFrame>,
    observed: Option<ComposerFrame>,
    next_paste: Option<ComposerFrame>,
    retired_ime: bool,
}

fn chat_paste_frame_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("bp-chat-physical-paste-frame", ctx.viewport_id()))
}

pub(super) fn mark_chat_paste_frame(ctx: &egui::Context, target: ChatTarget) {
    let id = chat_paste_frame_id(ctx);
    let mark = (ctx.cumulative_frame_nr(), target);
    ctx.data_mut(|d| d.insert_temp(id, mark));
}

fn composer_wake_epoch() -> u64 {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    { crate::odin_resume::recovery::global_wake_epoch() }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    { 0 }
}

pub(super) fn fence_composer_input(
    bp: &mut super::BigPicture,
    ctx: &egui::Context,
    state: &client::State,
    login: u64,
    target: Option<ChatTarget>,
) {
    if !bp.is_steam_skin() || bp.in_game() {
        return;
    }
    let target = target.filter(|_| state.steam_id != 0
        && state.phase == client::state::Phase::LoggedIn && state.account != "demo");
    let scope = ComposerScope {
        owner: state.steam_id,
        target,
        login,
        epoch: state.launch_epoch,
        visit: bp.page_focus_epoch,
        wake: composer_wake_epoch(),
        viewport: ctx.viewport_id(),
        online: state.online(),
        focused: super::handoff::focused(ctx),
        keyboard_open: target.is_some() && bp.chat_keys,
        keyboard_epoch: bp.osk.chat_keyboard_epoch(),
    };
    let chat_editor = target.map_or_else(
        || bp.page().chat_target().is_some(),
        |target| super::typing_target_id(bp, &super::Page::Chat(target))
            == Some(egui::Id::unique(("bp-osk-chat", target))),
    );
    if bp.drafts.observe_composer_input(ctx, scope) && chat_editor {
        // Clear the uncommitted Pinyin word, not the committed draft, mark, or
        // selection. The edit frame cannot be reinterpreted by overlay caps.
        bp.osk.retire_for_physical_text();
        bp.osk.clear_chat_selection_surface();
        bp.osk.reserve_physical_draft_frame(ctx);
    }
}

// Same-frame editing hint only. Keep bounded scalar offsets, not an extra
// copy of the draft, and never hand them to another reader or text revision.
struct SanitizedCaret {
    reader: ReaderView,
    viewport: egui::ViewportId,
    frame: u64,
    revision: u64,
    raw_ends: Vec<usize>,
}

// Kept only in the authenticated, visit-local editor; never persisted as a
// preference, exposed via Debug, or used as a Send receipt.
#[derive(Clone, Copy)]
struct QuickEntryCursor {
    reader: ReaderView,
    viewport: egui::ViewportId,
    frame: u64,
    cursor: ActivityCursor,
}

struct QuickPicker {
    reader: ReaderView,
    viewport: egui::ViewportId,
    set: QuickSet,
    before: String,
    cursor: ActivityCursor,
    seen: u64,
    armed_after: Option<u64>,
}

struct QuickUndo {
    reader: ReaderView,
    viewport: egui::ViewportId,
    before: String,
    after: String,
    cursor: ActivityCursor,
}

fn quick_cursor(text: &str, cursor: ActivityCursor) -> ActivityCursor {
    ActivityCursor::capture(text, snap_draft_caret(text, cursor.caret),
        cursor.anchor.map(|i| snap_draft_caret(text, i)), cursor.all)
}

fn quick_phrase_fits(text: &str, cursor: ActivityCursor, phrase: &str) -> bool {
    if !cursor.current(text) { return false; }
    let selected = if cursor.all { text.chars().count() }
        else { cursor.anchor.map_or(0, |anchor| anchor.abs_diff(cursor.caret)) };
    has_visible_content(phrase) && phrase.chars().count() <= 256 && phrase.len() <= 1024
        && !phrase.chars().any(|ch| ch.is_control()
            || is_disallowed_control(ch) || matches!(ch, '\u{2028}' | '\u{2029}'))
        && text.chars().count().saturating_sub(selected)
            .saturating_add(phrase.chars().count()) <= MAX_DRAFT_CHARS
}

fn insert_quick_phrase(osk: &mut super::osk::OskState, text: &mut String,
    cursor: ActivityCursor, phrase: &str) -> bool
{
    if !cursor.current(text) { return false; }
    let cursor = quick_cursor(text, cursor);
    if !quick_phrase_fits(text, cursor, phrase) { return false; }
    let anchor = osk.chat_selection_range(text).map(|range|
        if range.end == osk.caret { range.start } else { range.end });
    let prior = ActivityCursor::capture(text, osk.caret, anchor, osk.selected_all);
    osk.restore_activity_cursor(text, cursor);
    if !super::osk::insert_text_at_caret(osk, text, phrase, Some(MAX_DRAFT_CHARS), false) {
        osk.restore_activity_cursor(text, prior);
        return false;
    }
    true
}

fn quick_neutral_after(armed: &mut Option<u64>, frame: u64, held: bool) -> bool {
    // The opening edge and the first neutral frame cannot select anything.
    if armed.is_none() && !held {
        *armed = Some(frame);
    }
    armed.is_some_and(|seen| frame > seen)
}

struct TrackedSend {
    key: DraftKey,
    id: u64,
    original: String,
    status: SendStatus,
    receipt: Option<Receipt>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DraftProblem {
    Capacity,
    CheckpointConflict,
    CheckpointUnavailable,
    TooManyUnconfirmed,
}

/// The picker filters a visit-local projection. Neither its query nor its
/// keyboard state is reachable from DraftDisk or a Send confirmation.
#[derive(Default)]
pub(super) struct EmoticonSearch {
    visit: Option<(egui::Id, u64)>,
    pub(super) query: String,
    pub(super) editing: bool,
    pub(super) keyboard: super::osk::OskState,
    last_token: Option<egui::Id>,
    restore: Option<Option<egui::Id>>,
    back: bool,
    // TextEdit can temporarily put platform preedit in its buffer. Keep only
    // the committed private query so cancellation never leaves the candidate.
    native_baseline: Option<String>,
    native_cancel: Option<u64>,
}

impl EmoticonSearch {
    pub(super) fn scope(owner: SteamId, login: u64, session: u64, target: ChatTarget,
        visit: u64, steam: bool) -> egui::Id {
        egui::Id::unique(("bp-chat-emoticon-search", owner, login, session, target, visit, steam))
    }

    pub(super) fn observe(&mut self, scope: egui::Id, frame: u64, reopened: bool) {
        if reopened || !self.current(scope, frame) {
            *self = Self::default();
        }
        self.visit = Some((scope, frame));
    }

    pub(super) fn current(&self, scope: egui::Id, frame: u64) -> bool {
        self.visit.is_some_and(|(previous, seen)| previous == scope
            && frame.checked_sub(seen).is_some_and(|gap| gap <= 1))
    }

    pub(super) fn retire(&mut self, ctx: &egui::Context) {
        if let Some((scope, _)) = self.visit {
            let query = scope.with("emoticon-search").with("query");
            ctx.memory_mut(|memory| memory.surrender_focus(query));
        }
        *self = Self::default();
    }

    pub(super) fn remember_token(&mut self, token: egui::Id) {
        self.last_token = Some(token);
    }

    pub(super) fn begin_edit(&mut self) {
        self.editing = true;
        self.restore = None;
    }

    pub(super) fn queue_back(&mut self) {
        self.back = true;
    }

    pub(super) fn take_back(&mut self) -> bool {
        std::mem::take(&mut self.back)
    }

    pub(super) fn observe_native_ime(&mut self, ime: &egui::ImeEvent) {
        match ime {
            egui::ImeEvent::Preedit { text, .. } if !text.is_empty() => {
                if self.native_baseline.is_none() {
                    self.native_baseline = Some(self.query.clone());
                }
            }
            egui::ImeEvent::Preedit { .. } | egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled => {
                self.native_baseline = None;
            }
            _ => {}
        }
    }

    pub(super) fn native_preedit_active(&self) -> bool {
        self.native_baseline.is_some()
    }

    pub(super) fn cancel_native_preedit(&mut self) -> bool {
        if let Some(committed) = self.native_baseline.take() {
            self.query = committed;
            true
        } else {
            false
        }
    }

    pub(super) fn fence_native_cancel(&mut self, frame: u64) {
        self.native_cancel = Some(frame);
    }

    pub(super) fn native_cancel_fenced(&self, frame: u64) -> bool {
        self.native_cancel.and_then(|seen| frame.checked_sub(seen)).is_some_and(|gap| gap <= 1)
    }

    pub(super) fn finish_edit(&mut self) {
        if self.editing {
            self.restore = Some(self.last_token);
        }
        self.editing = false;
        self.back = false;
        self.cancel_native_preedit();
        self.native_cancel = None;
        self.keyboard = Default::default();
    }

    pub(super) fn take_restore(&mut self, scope: egui::Id, frame: u64,
        visible: &[egui::Id], search: egui::Id) -> Option<egui::Id> {
        if !self.current(scope, frame) || self.editing {
            return None;
        }
        // Never reinterpret the old index if filtering removed the token.
        self.restore.take().map(|token| token.filter(|id| visible.contains(id)).unwrap_or(search))
    }
}

#[derive(Clone, Copy)]
pub(super) struct EmoticonVariants {
    pub target: ChatTarget,
    pub visit: u64,
    pub scope: egui::Id,
    pub composition: egui::Id,
    pub frame: u64,
    pub base: &'static str,
    pub returning: bool,
}

impl EmoticonVariants {
    pub(super) fn is_current(self, scope: egui::Id, composition: egui::Id, frame: u64) -> bool {
        self.scope == scope && self.composition == composition
            && frame.checked_sub(self.frame).is_some_and(|gap| gap <= 1)
    }
}

#[derive(Default)]
pub(super) struct Drafts {
    pub(super) emoticon_search: EmoticonSearch,
    pub(super) emoticon_variants: Option<EmoticonVariants>,
    overlay_opener: Option<ChatOverlayOpener>,
    // Last visible picker pass; retain a one-frame tail to swallow the
    // release or IME batch when an overlay closes before it can repaint.
    emoticon_input: Option<(egui::Context, u64)>,
    quick_entry_cursor: Option<QuickEntryCursor>,
    quick_restore_cursor: Option<QuickEntryCursor>,
    quick_picker: Option<QuickPicker>,
    quick_undo: Option<QuickUndo>,
    owner: SteamId,
    disk: Option<DraftDisk>,
    // If a private recovery directory is locked/unwritable during sign-out,
    // never reopen that prior account's unretired data within this process.
    blocked_recovery: std::collections::BTreeSet<SteamId>,
    // A proven membership/friend loss retires only this remembered target.
    // Its independently opted-in old disk checkpoint is left untouched and
    // must never be reloaded/overwritten by a re-added room in this process.
    retired_restore_targets: std::collections::HashSet<ChatTarget>,
    target: Option<ChatTarget>,
    pub(super) text: String,
    // A local queue rejection belongs to the editable draft, never to a
    // different room or to a later sign-in. No extra text snapshot is kept.
    rejected: bool,
    saved: Vec<(DraftKey, String, bool, Option<String>, Option<DraftProblem>, Option<DraftCaret>)>,
    caret: Option<DraftCaret>,
    sanitized_caret: Option<SanitizedCaret>,
    tracked: Vec<TrackedSend>,
    wake: Option<egui::Context>,
    navigation_blocked: bool,
    draft_limit_reached: bool,
    send_limit_reached: bool,
    recovery_unavailable: bool,
    checkpoint_problem: Option<DraftProblem>,
    // No editor is shown for a missing room. Keep its committed draft
    // separate from the physical input buffer until the room returns.
    suspended: Option<(String, usize)>,
    rendered: Option<DraftKey>,
    pending: Option<(DraftKey, String)>,
    // A late OSK Enter on an offline frame must not become the first online send.
    offline: bool,
    system_preedit: bool,
    reader: Option<ReaderView>,
    composer_input: ComposerInput,
    reader_needs_paint: bool,
    retired_reader_frame: Option<u64>,
    reader_wait_for_neutral: bool,
}

impl Drafts {
    fn key(&self, target: ChatTarget) -> DraftKey { DraftKey { owner: self.owner, target } }

    // The existing actor/bookmark reducer supplies only confirmed access
    // loss for an exact opt-in owner/target; unknown or reconnect is not loss.
    // Drop volatile old content and restore authority, not user disk files
    // or existing delivery receipts (which cannot be unsent).
    pub(super) fn retire_restored_target(&mut self, owner: SteamId, target: ChatTarget) -> bool {
        if owner == 0 || self.owner != owner { return false; }
        self.retired_restore_targets.insert(target);
        let key = self.key(target);
        self.saved.retain(|(saved, ..)| *saved != key);
        for entry in &mut self.tracked {
            if entry.key == key { entry.original.clear(); }
        }
        if self.target != Some(target) { return false; }
        self.text.clear();
        self.suspended = None;
        self.caret = None;
        self.rejected = false;
        self.sanitized_caret = None;
        self.overlay_opener = None;
        self.emoticon_search = Default::default();
        self.emoticon_variants = None;
        self.quick_entry_cursor = None;
        self.quick_restore_cursor = None;
        self.quick_picker = None;
        self.quick_undo = None;
        self.composer_input.retired_ime |= self.system_preedit;
        self.system_preedit = false;
        self.reader = None;
        self.reader_needs_paint = true;
        self.navigation_blocked = true;
        self.retire_chat_handoff();
        if let Some(disk) = self.disk.as_mut() {
            disk.read_failed = true;
            disk.seen = None;
            disk.checked = None;
            self.checkpoint_problem = Some(DraftProblem::CheckpointUnavailable);
        }
        true
    }

    pub(super) fn remember_overlay_opener(
        &mut self, target: ChatTarget, visit: u64, overlay: ChatOverlay, focus: Option<egui::Id>,
    ) {
        let key = self.key(target);
        self.overlay_opener = focus.map(|focus| ChatOverlayOpener { key, visit, overlay, focus });
    }

    pub(super) fn take_overlay_opener(
        &mut self, target: ChatTarget, visit: u64, overlay: ChatOverlay,
    ) -> Option<egui::Id> {
        let opener = self.overlay_opener.take()?;
        (opener.key == self.key(target) && opener.visit == visit && opener.overlay == overlay
            && self.suspended.is_none()).then_some(opener.focus)
    }

    /// B closes one picker child only, and owns that entire input edge.
    /// The painter resolves the original cell in the exact parent visit.
    pub(super) fn back_from_emoticon_variants(&mut self, target: ChatTarget, visit: u64) -> bool {
        let Some(layer) = self.emoticon_variants.as_mut() else { return false; };
        if self.target != Some(target) || layer.target != target || layer.visit != visit || layer.returning {
            self.emoticon_variants = None;
            return false;
        }
        layer.returning = true;
        self.retire_chat_handoff();
        true
    }

    /// True when an existing identity lost the view. No old scope or send confirmation is restored.
    pub(super) fn bind(&mut self, owner: SteamId) -> bool {
        if self.owner == owner {
            if owner == 0 {
                let blocked_recovery = std::mem::take(&mut self.blocked_recovery);
                let emoticon_input = self.emoticon_input.take();
                let composer_input = std::mem::take(&mut self.composer_input);
                *self = Self { blocked_recovery, emoticon_input, composer_input, ..Self::default() };
            }
            return false;
        }
        let switched = self.owner != 0;
        let mut blocked_recovery = std::mem::take(&mut self.blocked_recovery);
        if switched && self.disk.as_ref().is_some_and(|disk| disk.retire().is_err()) {
            blocked_recovery.insert(self.owner);
        }
        for entry in &self.tracked {
            if let Some(receipt) = &entry.receipt { receipt.disconnect(); }
        }
        let (disk, recovery_unavailable) = if blocked_recovery.contains(&owner) {
            (None, true)
        } else {
            match DraftDisk::for_owner(owner) {
                Ok(disk) => (disk, false),
                Err(_) => (None, true),
            }
        };
        let emoticon_input = self.emoticon_input.take();
        let mut composer_input = std::mem::take(&mut self.composer_input);
        composer_input.retired_ime |= self.system_preedit;
        *self = Self {
            owner, disk, blocked_recovery, recovery_unavailable, emoticon_input, composer_input,
            ..Self::default()
        };
        switched
    }

    fn checkpoint(&mut self, force: bool) {
        if self.target.is_some_and(|target| self.retired_restore_targets.contains(&target)) { return; }
        if let (Some(disk), Some(target)) = (self.disk.as_mut(), self.target) {
            let text = self.suspended.as_ref().map_or(self.text.as_str(), |(draft, _)| draft.as_str());
            match disk.checkpoint(target, text, force) {
                Ok(()) if disk.seen.as_deref() == Some(text)
                    || (!has_visible_content(text) && disk.seen.as_deref() == Some("")) => {
                    self.checkpoint_problem = None;
                }
                Ok(()) => {} // Throttled, not a successful new checkpoint.
                Err(err) => {
                    self.checkpoint_problem = Some(if err.kind() == std::io::ErrorKind::AlreadyExists {
                        DraftProblem::CheckpointConflict
                    } else {
                        DraftProblem::CheckpointUnavailable
                    });
                }
            }
        }
    }

    // If a clear did not reach the opt-in store, its known old checkpoint
    // can revive on reopen. Treat the empty edit as unresolved, like a
    // nonempty edit that failed to checkpoint; it is not a fresh empty room.
    fn clear_waiting_for_checkpoint(&self, has_text: bool) -> bool {
        !has_text
            && self.target.is_some_and(|target| !self.retired_restore_targets.contains(&target))
            && self.disk.as_ref().and_then(|disk| disk.seen.as_deref())
                .is_some_and(has_visible_content)
    }

    fn observe_composer_input(&mut self, ctx: &egui::Context, scope: ComposerScope) -> bool {
        let old = self.composer_input.scope.replace(scope);
        let frame = (scope.viewport, ctx.cumulative_frame_nr());
        let observed_this_frame = self.composer_input.observed.replace(frame) == Some(frame);
        let changed = old.filter(|old| *old != scope
            && (old.target.is_some() || scope.target.is_some()));
        if let Some(old) = changed {
            self.composer_input.retired_ime |= self.system_preedit;
            // Keep the opener when just the same chat's keyboard changed.
            // Its committed draft and caret must survive a keyboard-only Back.
            let old_owner = ComposerScope { keyboard_open: scope.keyboard_open,
                keyboard_epoch: scope.keyboard_epoch, ..old };
            if old_owner != scope {
                self.reader_needs_paint = true;
                self.overlay_opener = None;
                self.emoticon_search = Default::default();
                self.emoticon_variants = None;
                self.quick_entry_cursor = None;
                self.quick_restore_cursor = None;
                self.quick_picker = None;
                self.quick_undo = None;
                self.sanitized_caret = None;
            }
            self.composer_input.frame = Some(frame);
            if observed_this_frame && old.keyboard_open {
                // eframe puts an already-requested Paste into the next raw
                // input, after painting. A second observation this frame
                // must not let that old clipboard result escape the fence.
                self.composer_input.next_paste = frame.1.checked_add(1).map(|next| (frame.0, next));
            }
        }

        let boundary = self.composer_input.frame == Some(frame);
        let retired = scope.target.is_some() && self.composer_input.retired_ime;
        let late_paste = self.composer_input.next_paste == Some(frame) && ctx.input_mut(|input| {
            let before = input.events.len();
            input.events.retain(|event| !matches!(event, egui::Event::Paste(_) | egui::Event::PasteImage(_)));
            before != input.events.len()
        });
        if !boundary && !retired && !late_paste { return false; }
        // The compositor may deliver the terminal event on a later frame,
        // even after the draft object has been rebound. Retire that packet
        // together with its text and confirmation, not just the painted box.
        let late = ctx.input_mut(|input| {
            let mut late = false;
            input.events.retain(|event| {
                let egui::Event::Ime(ime) = event else { return true; };
                if !boundary && !late && !self.composer_input.retired_ime { return true; }
                // An enabled lifecycle at the front of a settled packet
                // explicitly starts the next IME session, including preedit
                // delivered alongside it. A packet with any stale prefix
                // stays quarantined even if it also contains a new lifecycle.
                if !boundary && !late && matches!(ime, egui::ImeEvent::Enabled) {
                    self.composer_input.retired_ime = false;
                    return true;
                }
                late = true;
                match ime {
                    egui::ImeEvent::Preedit { text, .. } if !text.is_empty() => {
                        self.composer_input.retired_ime = true;
                    }
                    egui::ImeEvent::Commit(_) => {
                        self.composer_input.retired_ime = false;
                    }
                    // Disabled reports a lifecycle transition, not delivery
                    // of the old composition. A delayed Commit and its Text
                    // echo may still follow, including after reopening chat.
                    egui::ImeEvent::Disabled => {}
                    // Only a fresh enabled lifecycle on a settled frame may
                    // end retirement without an old terminal packet.
                    egui::ImeEvent::Enabled if !boundary => {
                        self.composer_input.retired_ime = false;
                    }
                    _ => {}
                }
                false
            });
            if boundary || late || late_paste {
                input.events.retain(|event| !matches!(event,
                    egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::PasteImage(_)
                    | egui::Event::Copy | egui::Event::Cut | egui::Event::Key {
                        key: egui::Key::Enter | egui::Key::Space | egui::Key::Backspace
                            | egui::Key::Delete | egui::Key::Home | egui::Key::End,
                        ..
                    }
                ));
            }
            late
        });
        if !(boundary || late || late_paste) { return false; }
        self.system_preedit = false;
        self.composer_input.frame = Some(frame);
        self.wake = Some(ctx.clone());
        self.cancel_confirmation();
        ctx.request_repaint();
        true
    }

    fn composer_edge_retired(&self) -> bool {
        let input = &self.composer_input;
        input.scope.is_some_and(|scope| scope.target.is_some()
            && scope.wake != composer_wake_epoch())
            || input.frame.zip(self.wake.as_ref()).is_some_and(|((viewport, frame), ctx)|
                viewport == ctx.viewport_id() && frame == ctx.cumulative_frame_nr())
    }

    pub(super) fn observe_reader(
        &mut self,
        ctx: &egui::Context,
        state: &client::State,
        login: u64,
        visit: u64,
        target: ChatTarget,
        online: bool,
    ) -> bool {
        self.wake = Some(ctx.clone());
        let confirm_held = ctx.input(|i| i.pointer.any_down()
            || i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space));
        let frame = ctx.cumulative_frame_nr();
        let changed = self.observe_reader_frame(
            ReaderView { target, owner: self.owner, login, epoch: state.launch_epoch, visit, online },
            frame,
            confirm_held,
        );
        // Settle a released reader/overlay fence promptly so Pinyin candidate
        // admission does not stall on idle/reduced-motion frames until another
        // input event arrives. Never spin while a physical confirm key is held.
        if !confirm_held && !self.reader_wait_for_neutral && self.retired_reader_frame == Some(frame) {
            ctx.request_repaint();
        }
        changed
    }

    fn observe_reader_frame(&mut self, view: ReaderView, frame: u64, confirm_held: bool) -> bool {
        let old = self.reader.replace(view);
        let needs_paint = std::mem::take(&mut self.reader_needs_paint);
        if !needs_paint && old == Some(view) {
            if self.reader_wait_for_neutral && !confirm_held {
                // This can be the late release itself. Retire the complete
                // neutral frame, including a second egui pass.
                self.reader_wait_for_neutral = false;
                self.retired_reader_frame = Some(frame);
            }
            return false;
        }
        self.quick_entry_cursor = None;
        self.quick_restore_cursor = None;
        self.quick_picker = None;
        self.quick_undo = None;
        self.sanitized_caret = None;
        // Pre-paint input and a late release from the old reader can both
        // land in the boundary frame. Neither is a fresh send or restore.
        self.cancel_confirmation();
        self.retired_reader_frame = Some(frame);
        self.reader_wait_for_neutral = confirm_held;
        if !view.online || old.is_some_and(|old|
            (old.owner, old.login, old.epoch) != (view.owner, view.login, view.epoch))
        {
            self.refresh_receipts(true);
        }
        // The committed draft belongs to its owner/target; the transient
        // confirmation does not. Do not clear text or a live native preedit.
        true
    }

    pub(super) fn reader_edge_retired(&self) -> bool {
        self.composer_edge_retired() || self.reader_needs_paint || self.reader_wait_for_neutral
            || self.retired_reader_frame.zip(self.wake.as_ref())
            .is_some_and(|(frame, ctx)| frame == ctx.cumulative_frame_nr())
    }

    fn refresh_receipts(&mut self, disconnected: bool) {
        for entry in &mut self.tracked {
            if let Some(receipt) = entry.receipt.as_ref() {
                if disconnected { receipt.disconnect(); }
                entry.status = receipt.status();
                if entry.status != SendStatus::Pending { entry.receipt = None; }
                if entry.status == SendStatus::Accepted {
                    // Never retain or expose accepted text as a retryable draft.
                    entry.original = String::new();
                }
            }
        }
        let mut accepted_count = 0;
        self.tracked.reverse();
        self.tracked.retain(|entry| {
            if entry.status != SendStatus::Accepted { return true; }
            accepted_count += 1;
            accepted_count <= PARKED
        });
        self.tracked.reverse();
        if self.tracked.iter().filter(|e| e.status != SendStatus::Accepted).count() < MAX_UNRESOLVED_SENDS {
            self.send_limit_reached = false;
        }
    }

    pub(super) fn delivery_status(&mut self, target: ChatTarget, online: bool) -> Option<SendStatus> {
        self.refresh_receipts(!online);
        if self.owner == 0 || self.target != Some(target) {
            return None;
        }
        let key = self.key(target);
        let entries = || self.tracked.iter().filter(|entry| entry.key == key);
        if entries().any(|entry| entry.status == SendStatus::Unconfirmed) {
            Some(SendStatus::Unconfirmed)
        } else if entries().any(|entry| entry.status == SendStatus::Pending) {
            Some(SendStatus::Pending)
        } else {
            entries().last().map(|entry| entry.status)
        }
    }

    pub(super) fn restore_offer(&self, target: ChatTarget) -> Option<(u64, bool)> {
        if self.owner == 0 || self.target != Some(target) {
            return None;
        }
        let key = self.key(target);
        self.tracked.iter().find(|entry| entry.key == key && entry.status == SendStatus::Unconfirmed
            && has_visible_content(&entry.original)).map(|entry| (
            entry.id,
            self.text.is_empty() && self.suspended.is_none() && !self.system_preedit
                && !self.navigation_blocked && !self.reader_edge_retired() && !self.emoticon_input_recent(),
        ))
    }

    pub(super) fn restore_unconfirmed(&mut self, owner: SteamId, target: ChatTarget, id: u64) -> bool {
        if self.owner != owner || self.restore_offer(target) != Some((id, true)) {
            return false;
        }
        let key = self.key(target);
        let Some(index) = self.tracked.iter().position(|entry| entry.key == key && entry.id == id
            && entry.status == SendStatus::Unconfirmed) else { return false };
        // The Restore press is an edit, never confirmation of its new text.
        self.retire_action_frame();
        self.text = self.tracked.remove(index).original;
        self.rejected = false;
        self.checkpoint(true);
        self.refresh_receipts(false);
        true
    }

    pub(super) fn draft_problem(&self, visible_target: ChatTarget) -> Option<DraftProblem> {
        if self.owner == 0 { return None; }
        if self.draft_limit_reached { return Some(DraftProblem::Capacity); }
        if self.target != Some(visible_target) { return None; }
        let current = self.suspended.as_ref().map_or(self.text.as_str(), |(draft, _)| draft.as_str());
        let has_text = has_visible_content(&sanitize_draft(current));
        if self.saved.len() >= PARKED && (has_text || self.clear_waiting_for_checkpoint(has_text)) {
            return Some(DraftProblem::Capacity);
        }
        if self.send_limit_reached { return Some(DraftProblem::TooManyUnconfirmed); }
        self.checkpoint_problem.or(self.recovery_unavailable.then_some(DraftProblem::CheckpointUnavailable))
    }

    /// The close owner must ask before throwing away unresolved local text.
    /// Do not persist or reissue receipts to make a close succeed.
    pub(super) fn exit_blocked(&mut self) -> bool {
        self.refresh_receipts(false);
        if !self.system_preedit { self.checkpoint(true); }
        let current = self.suspended.as_ref().map_or(self.text.as_str(), |(draft, _)| draft.as_str());
        let has_text = has_visible_content(current);
        let current_unsaved = has_text && (self.system_preedit
            || self.checkpoint_problem.is_some()
            || self.disk.as_ref().is_none_or(|disk| disk.read_failed || disk.seen.as_deref() != Some(current)));
        current_unsaved || self.clear_waiting_for_checkpoint(has_text)
            || self.saved.iter().any(|(_, text, _, expected, problem, _)| {
                if has_visible_content(text) {
                    problem.is_some() || expected.as_ref() != Some(text)
                } else {
                    expected.as_deref().is_some_and(has_visible_content)
                }
            })
            || self.tracked.iter().any(|entry| entry.status != SendStatus::Accepted)
    }

    pub(super) fn cancel_confirmation(&mut self) {
        self.pending = None;
        self.rendered = None;
    }

    fn retire_action_frame(&mut self) {
        self.cancel_confirmation();
        if let Some(ctx) = &self.wake {
            self.retired_reader_frame = Some(ctx.cumulative_frame_nr());
        }
    }

    /// Transferring a visible chat action back to the reader is not a new
    /// confirmation. Reuse the existing reader fence until a neutral
    /// presentation has retired the old physical gesture, even on the same
    /// owner/room/visit. The draft and its cursor are not edited.
    pub(super) fn retire_chat_handoff(&mut self) {
        self.retire_action_frame();
        self.reader_wait_for_neutral = true;
    }

    /// Physical edit/IME routes are evaluated before the picker paints.
    fn emoticon_input_recent(&self) -> bool {
        self.quick_picker.is_some() || self.emoticon_input.as_ref().is_some_and(|(ctx, seen)| {
            ctx.cumulative_frame_nr().checked_sub(*seen).is_some_and(|gap| gap <= 1)
        })
    }

    pub(super) fn observe_emoticon_input(&mut self, ctx: &egui::Context) {
        // The tray owns the complete input batch even without a search field.
        // A Send edge may already be pending from the composer under it.
        self.emoticon_input = Some((ctx.clone(), ctx.cumulative_frame_nr()));
        self.system_preedit = false;
        self.cancel_confirmation();
    }

    /// The quick-chat chooser shares the existing picker input owner and
    /// physical editor/Send fence. It never generates an input or send event.
    pub(super) fn quick_chat_open(&self) -> bool {
        self.quick_picker.is_some()
    }

    pub(super) fn quick_chat_owner(&self, state: &client::State, target: ChatTarget) -> bool {
        state.phase == client::state::Phase::LoggedIn
            && state.steam_id != 0 && state.launch_epoch != 0
            && self.target == Some(target) && self.accepts_picker_owner(state)
            && self.reader.is_some_and(|view| view.target == target
                && view.online == state.online() && view.epoch == state.launch_epoch)
            && match target {
                ChatTarget::Friend(peer) => peer != state.steam_id && peer != 0
                    && state.friends.get(&peer) == Some(&model::Relationship::Friend),
                ChatTarget::Group(group, room) => state.chat_groups.get(&group)
                    .and_then(|g| g.channel(room)).is_some_and(|c| !c.voice_allowed),
            }
    }

    /// Carry the last committed selection only along the adjacent field to
    /// Quick Chat entry focus route. The physical editor deliberately clears
    /// its selection surface when arrows become navigation instead of edits.
    /// No gesture, draft text or send permission is cached here.
    pub(super) fn observe_quick_entry_cursor(
        &mut self, ctx: &egui::Context, state: &client::State, target: ChatTarget,
        candidate: Option<ActivityCursor>, near: bool, entry_focused: bool,
    ) -> Option<ActivityCursor> {
        let previous = self.quick_entry_cursor.take();
        if !near || !self.quick_chat_owner(state, target) || self.system_preedit
            || self.quick_picker.is_some() || !super::handoff::focused(ctx)
        {
            return candidate.filter(|c| c.current(&self.text));
        }
        let reader = self.reader?;
        let frame = ctx.cumulative_frame_nr();
        let viewport = ctx.viewport_id();
        let mut cursor = candidate.filter(|c| c.current(&self.text))?;
        if entry_focused && !cursor.all && cursor.anchor.is_none()
            && let Some(old) = previous
            && old.reader == reader && old.viewport == viewport
            && frame.checked_sub(old.frame).is_some_and(|age| age <= 1)
            && old.cursor.current(&self.text) && old.cursor.caret == cursor.caret
        {
            cursor = old.cursor;
        }
        self.quick_entry_cursor = Some(QuickEntryCursor { reader, viewport, frame, cursor });
        Some(cursor)
    }

    pub(super) fn begin_quick_chat(
        &mut self, ctx: &egui::Context, state: &client::State, target: ChatTarget,
        set: QuickSet, cursor: ActivityCursor, composing: bool,
    ) -> bool {
        let frame = ctx.cumulative_frame_nr();
        if self.quick_picker.is_some() || self.system_preedit || composing || !cursor.current(&self.text)
            || !self.quick_chat_owner(state, target) || !self.accepts_picker_edge(target, frame)
        {
            return false;
        }
        let Some(reader) = self.reader else { return false; };
        self.quick_entry_cursor = None;
        self.quick_restore_cursor = None;
        self.quick_picker = Some(QuickPicker {
            reader, viewport: ctx.viewport_id(), set, before: self.text.clone(),
            cursor: quick_cursor(&self.text, cursor),
            seen: frame, armed_after: None,
        });
        self.observe_emoticon_input(ctx);
        self.retire_action_frame();
        true
    }

    pub(super) fn observe_quick_chat(
        &mut self, ctx: &egui::Context, state: &client::State, target: ChatTarget, set: &QuickSet,
    ) -> bool {
        let frame = ctx.cumulative_frame_nr();
        // Read the viewport/physical state outside all Context data locks.
        let viewport = ctx.viewport_id();
        let held = ctx.input(|i| i.pointer.any_down() || i.key_down(egui::Key::Enter)
            || i.key_down(egui::Key::Space));
        if self.system_preedit || !self.quick_chat_owner(state, target) {
            return false;
        }
        let Some(picker) = self.quick_picker.as_mut() else { return false; };
        if Some(picker.reader) != self.reader || picker.viewport != viewport
            || &picker.set != set || picker.before != self.text
            || !frame.checked_sub(picker.seen).is_some_and(|gap| gap <= 1)
        {
            return false;
        }
        picker.seen = frame;
        quick_neutral_after(&mut picker.armed_after, frame, held);
        self.observe_emoticon_input(ctx);
        true
    }

    pub(super) fn quick_chat_armed(&self, frame: u64) -> bool {
        self.quick_picker.as_ref().is_some_and(|picker| picker.seen == frame
            && picker.armed_after.is_some_and(|neutral| frame > neutral))
    }

    pub(super) fn quick_chat_fits(&self, index: usize) -> bool {
        self.quick_picker.as_ref().is_some_and(|picker| picker.before == self.text
            && picker.set.slots.get(index).is_some_and(|phrase|
                quick_phrase_fits(&self.text, picker.cursor, phrase)))
    }

    pub(super) fn quick_chat_can_undo(&self, ctx: &egui::Context) -> bool {
        self.quick_undo.as_ref().is_some_and(|undo| Some(undo.reader) == self.reader
            && undo.viewport == ctx.viewport_id() && undo.after == self.text)
    }

    pub(super) fn close_quick_chat(&mut self, ctx: &egui::Context) {
        if self.quick_picker.take().is_some() {
            self.observe_emoticon_input(ctx);
            self.retire_chat_handoff();
        }
    }

    /// Restore only this same reader's unchanged committed cursor when the
    /// picker is dismissed. Never revive a cancelled owner or a live preedit.
    pub(super) fn cancel_quick_chat(&mut self, ctx: &egui::Context, state: &client::State,
        target: ChatTarget, osk: &mut super::osk::OskState)
    {
        if !self.system_preedit && !osk.composing() && self.quick_chat_owner(state, target)
            && super::handoff::focused(ctx)
            && let Some(picker) = self.quick_picker.as_ref()
            && Some(picker.reader) == self.reader && picker.viewport == ctx.viewport_id()
            && picker.before == self.text
            && osk.activity_cursor(egui::Id::unique(("bp-osk-chat", target)), &self.text).is_some()
        {
            osk.observe_chat_selection_surface(ctx, target);
            osk.restore_activity_cursor(&self.text, picker.cursor);
            self.quick_restore_cursor = Some(QuickEntryCursor {
                reader: picker.reader, viewport: picker.viewport, frame: ctx.cumulative_frame_nr(), cursor: picker.cursor,
            });
        }
        self.close_quick_chat(ctx);
    }

    /// The neutral release fence lasts beyond the paint that closes the
    /// tray. Carry the restored selection only over that fence, not over a
    /// new editor input frame or a different reader/viewport.
    pub(super) fn retain_quick_chat_cursor(&mut self, ctx: &egui::Context, state: &client::State,
        target: ChatTarget, osk: &mut super::osk::OskState, composer_focused: bool) -> bool
    {
        let Some(mut saved) = self.quick_restore_cursor.take() else { return false; };
        let frame = ctx.cumulative_frame_nr();
        if !composer_focused || self.system_preedit || osk.composing()
            || !super::handoff::focused(ctx) || !self.quick_chat_owner(state, target)
            || Some(saved.reader) != self.reader || saved.viewport != ctx.viewport_id()
            || !frame.checked_sub(saved.frame).is_some_and(|age| age <= 1)
            || !saved.cursor.current(&self.text)
            || osk.activity_cursor(egui::Id::unique(("bp-osk-chat", target)), &self.text).is_none()
            || self.accepts_editor_input_for(state, target)
        {
            return false;
        }
        osk.observe_chat_selection_surface(ctx, target);
        osk.restore_activity_cursor(&self.text, saved.cursor);
        saved.frame = frame;
        self.quick_restore_cursor = Some(saved);
        true
    }

    pub(super) fn apply_quick_chat(
        &mut self, ctx: &egui::Context, state: &client::State, target: ChatTarget,
        set: &QuickSet, index: usize, osk: &mut super::osk::OskState,
    ) -> bool {
        // Re-obtain the account-local revision at the accepting edge.
        if !self.quick_chat_owner(state, target) { return false; }
        let current = super::osk_prefs::quick_chat::snapshot(state.steam_id);
        self.apply_quick_chat_current(ctx, state, target, set, current.as_ref(), index, osk)
    }

    fn apply_quick_chat_current(
        &mut self, ctx: &egui::Context, state: &client::State, target: ChatTarget,
        set: &QuickSet, current: Option<&QuickSet>, index: usize, osk: &mut super::osk::OskState,
    ) -> bool {
        let frame = ctx.cumulative_frame_nr();
        if !self.quick_chat_owner(state, target) || current != Some(set)
            || osk.activity_cursor(egui::Id::unique(("bp-osk-chat", target)), &self.text).is_none()
            || !self.observe_quick_chat(ctx, state, target, set)
            || !self.quick_chat_armed(frame) || !self.accepts_picker_edge(target, frame)
            || osk.composing()
        {
            return false;
        }
        // The sole undo offer is for the exact still-current post-insert draft.
        if index == 8 {
            if !self.quick_chat_can_undo(ctx) { return false; }
            let Some(undo) = self.quick_undo.take() else { return false; };
            self.text = undo.before;
            osk.observe_chat_selection_surface(ctx, target);
            osk.restore_activity_cursor(&self.text, undo.cursor);
            self.quick_restore_cursor = Some(QuickEntryCursor {
                reader: undo.reader, viewport: undo.viewport, frame, cursor: undo.cursor,
            });
        } else {
            if !self.quick_chat_fits(index) { return false; }
            let Some(picker) = self.quick_picker.as_ref() else { return false; };
            let Some(phrase) = picker.set.slots.get(index) else { return false; };
            if !insert_quick_phrase(osk, &mut self.text, picker.cursor, phrase) {
                return false;
            }
            self.quick_undo = Some(QuickUndo {
                reader: picker.reader, viewport: picker.viewport,
                before: picker.before.clone(), after: self.text.clone(),
                cursor: picker.cursor,
            });
        }
        osk.cancel_confirm();
        self.remember_caret(target, osk.caret);
        self.close_quick_chat(ctx);
        true
    }

    pub(super) fn can_open_emoticons(&self) -> bool {
        !self.system_preedit
    }

    pub(super) fn system_preedit(&mut self, active: bool) {
        self.system_preedit = active && !self.emoticon_input_recent();
    }

    // Physical edits run before painting. The first unavailable frame must
    // not modify or copy the draft that belonged to the previous view.
    pub(super) fn accepts_editor_input(&self, state: &client::State) -> bool {
        !self.emoticon_input_recent()
            && !self.reader_edge_retired()
            && self.reader.is_none_or(|view| view.online == state.online())
            && self.accepts_picker_owner(state)
    }

    pub(super) fn accepts_editor_input_for(&self, state: &client::State, target: ChatTarget) -> bool {
        self.target == Some(target) && self.accepts_editor_input(state)
    }

    pub(super) fn accepts_picker_edge(&self, target: ChatTarget, frame: u64) -> bool {
        self.owner != 0
            && self.target == Some(target)
            && self.reader.is_some_and(|view| view.target == target && view.owner == self.owner)
            && !self.composer_edge_retired()
            && !self.reader_needs_paint
            && !self.reader_wait_for_neutral
            && self.retired_reader_frame != Some(frame)
    }

    pub(super) fn accepts_emoticon_visit(
        &self, state: &client::State, target: ChatTarget, login: u64, visit: u64, frame: u64,
    ) -> bool {
        self.accepts_picker_owner(state) && self.accepts_picker_edge(target, frame)
            && self.reader.is_some_and(|r| r.login == login && r.visit == visit && r.online == state.online())
    }

    fn remember_caret_mark(&mut self, target: ChatTarget, mark: DraftCaret) {
        if self.owner != 0 && self.target == Some(target) && self.suspended.is_none()
            && !self.navigation_blocked && !self.system_preedit
        {
            self.caret = Some(mark);
        }
    }

    pub(super) fn remember_caret(&mut self, target: ChatTarget, caret: usize) {
        let mark = DraftCaret::new(&self.text, caret);
        self.remember_caret_mark(target, mark);
    }

    // Record only the committed edit. The concrete release/Enter that chose
    // a token must go neutral before the restored composer can confirm Send.
    pub(super) fn finish_emoticon_pick(&mut self, target: ChatTarget, visit: u64, caret: usize) {
        self.quick_undo = None;
        self.remember_caret(target, caret);
        let _ = self.take_overlay_opener(target, visit, ChatOverlay::Emoticons);
        self.retire_chat_handoff();
    }

    /// Before remembering the visible caret, translate the physical editor's
    /// pre-sanitization offset exactly once in the same live reader and frame.
    pub(super) fn take_sanitized_caret(
        &mut self, target: ChatTarget, viewport: egui::ViewportId, frame: u64, raw_caret: usize,
    ) -> Option<usize> {
        let map = self.sanitized_caret.take()?;
        if self.owner == 0 || self.target != Some(target) || map.reader.target != target
            || map.reader.owner != self.owner || self.reader != Some(map.reader)
            || map.viewport != viewport || map.frame != frame || self.suspended.is_some() || self.navigation_blocked
            || self.system_preedit || map.revision != DraftCaret::revision(&self.text)
        {
            return None;
        }
        let caret = map.raw_ends.partition_point(|&end| end <= raw_caret);
        Some(snap_draft_caret(&self.text, caret))
    }

    pub(super) fn composer_caret(&self, target: ChatTarget) -> usize {
        self.caret.filter(|_| self.owner != 0 && self.target == Some(target))
            .and_then(|mark| mark.for_text(&self.text))
            .unwrap_or_else(|| self.text.chars().count())
    }

    // The picker may own text input without making its authenticated draft
    // unavailable. This does not authorize physical edits to the composer.
    pub(super) fn accepts_picker_owner(&self, state: &client::State) -> bool {
        self.owner != 0 && self.owner == state.steam_id && self.suspended.is_none()
            && self.target.is_none_or(|target| !self.retired_restore_targets.contains(&target)
                || state.phase == client::state::Phase::LoggedIn && state.online()
                    && match target {
                        ChatTarget::Friend(peer) => state.friends.get(&peer) == Some(&model::Relationship::Friend),
                        ChatTarget::Group(group, room) => crate::builtin::group_chat::visible_text_history(state, group, room),
                    })
            && self.reader.is_none_or(|view| view.owner == state.steam_id && self.target == Some(view.target)
                && state.phase == client::state::Phase::LoggedIn && view.epoch == state.launch_epoch)
            && !self.navigation_blocked && match self.target {
            Some(ChatTarget::Group(group, room)) => group != 0 && room != 0
                && state.chat_groups.get(&group).filter(|g| g.id == group).is_some_and(|g| {
                    // During a roster refresh duplicate/conflicting channel IDs
                    // are not one authenticated text draft. Never use first-row
                    // wins while the picker or physical editor owns input.
                    let mut live = g.rooms.iter().filter(|ch| ch.id == room);
                    live.next().is_some_and(|ch| !ch.voice_allowed) && live.next().is_none()
                }),
            Some(ChatTarget::Friend(_)) => true,
            None => false,
        }
    }

    pub(super) fn suspend(&mut self, caret: usize) {
        // A newly selected conversation can go straight to the unavailable
        // view before its composer binds the shared OSK caret. In that case
        // the raw offset still belongs to the previous editor (or its reset).
        let caret = if self.reader_needs_paint || self.navigation_blocked
            || self.reader.is_some_and(|reader| {
                reader.owner != self.owner || Some(reader.target) != self.target
            })
        {
            self.caret
                .filter(|mark| mark.revision == DraftCaret::revision(&self.text))
                .map_or_else(|| self.text.chars().count(), |mark| mark.scalar)
        } else {
            caret
        };
        self.cancel_confirmation();
        self.sanitized_caret = None;
        self.reader_needs_paint |= self.reader.take().is_some(); // A reappearing room needs a new visible reader.
        self.overlay_opener = None;
        self.emoticon_search = Default::default();
        self.emoticon_variants = None;
        self.quick_entry_cursor = None;
        self.quick_restore_cursor = None;
        self.quick_picker = None;
        self.quick_undo = None;
        self.composer_input.retired_ime |= self.system_preedit;
        self.system_preedit = false;
        if self.owner != 0 && self.target.is_some() && self.suspended.is_none() {
            // Measure the same prefix after normalization (e.g., CRLF becomes
            // one scalar) before snapping to the committed token/cluster.
            let normalized = normalized_draft_caret(&self.text, caret);
            sanitize_in_place(&mut self.text);
            let caret = snap_draft_caret(&self.text, normalized);
            self.suspended = Some((std::mem::take(&mut self.text), caret));
        } else {
            self.text.clear();
        }
    }

    pub(super) fn resume(&mut self) -> Option<usize> {
        let (mut draft, caret) = self.suspended.take()?;
        // Discard edits and Enter received while the only visible control was Back.
        self.cancel_confirmation();
        sanitize_in_place(&mut draft);
        self.text = draft;
        let caret = snap_draft_caret(&self.text, caret);
        self.caret = Some(DraftCaret::new(&self.text, caret));
        Some(caret)
    }

    /// Compatibility for callers that already selected a page. A refused
    /// selection preserves the old scope and blocks input until it is revisited.
    pub(super) fn select(&mut self, next: Option<ChatTarget>) {
        if !self.try_select(next) {
            self.navigation_blocked = true;
            let caret = self.target.map_or(0, |target| self.composer_caret(target));
            self.suspend(caret);
        }
    }

    pub(super) fn observe_visible_target(&mut self, target: ChatTarget) -> bool {
        // A compatibility caller may have already changed the page when
        // parking was denied. Input is safe again only on the old owner/target.
        let current = self.target == Some(target);
        if current {
            self.navigation_blocked = false;
        }
        current
    }

    /// Call before committing navigation. False leaves the text and page
    /// scope in place; the caller must not publish the destination.
    pub(super) fn try_select(&mut self, next: Option<ChatTarget>) -> bool {
        if self.owner == 0 {
            self.cancel_confirmation();
            self.target = None;
            self.quick_entry_cursor = None;
            self.quick_restore_cursor = None;
            self.quick_picker = None;
            self.quick_undo = None;
            self.text.clear();
            self.rejected = false;
            self.saved.clear();
            self.caret = None;
            self.suspended = None;
            self.system_preedit = false;
            return true;
        }
        if next == self.target {
            if self.navigation_blocked {
                self.cancel_confirmation();
            }
            self.navigation_blocked = false;
            return true;
        }
        // Repeated render/select of the current target is not navigation.
        // Any actual transition (even a refused one) retires old confirmation.
        self.sanitized_caret = None;
        self.quick_entry_cursor = None;
        self.quick_restore_cursor = None;
        self.quick_picker = None;
        self.quick_undo = None;
        self.cancel_confirmation();
        let current = self.suspended.as_ref().map_or(self.text.as_str(), |(draft, _)| draft.as_str());
        let will_unpark = next.is_some_and(|dest| self.saved.iter().any(|(key, ..)| *key == self.key(dest)));
        let has_text = has_visible_content(&sanitize_draft(current));
        let mut tried_clear = false;
        if self.target.is_some()
            && self.saved.len().saturating_sub(if will_unpark { 1 } else { 0 }) >= PARKED
        {
            if self.clear_waiting_for_checkpoint(has_text) {
                // A completed clear need not use one of the bounded slots.
                self.checkpoint(true);
                tried_clear = true;
            }
            if has_text || self.clear_waiting_for_checkpoint(has_text) {
                self.draft_limit_reached = true;
                return false;
            }
        }
        self.navigation_blocked = false;
        self.draft_limit_reached = false;
        self.send_limit_reached = false;
        let _ = self.resume();
        self.reader_needs_paint |= self.reader.is_some();
        self.composer_input.retired_ime |= self.system_preedit;
        self.system_preedit = false;
        if !tried_clear { self.checkpoint(true); }
        let retain_clear = self.clear_waiting_for_checkpoint(has_text);
        let prior_seen = self.disk.as_ref().and_then(|disk| disk.seen.clone());
        let prior_problem = self.checkpoint_problem.take();
        let retired_destination = next.is_some_and(|target| self.retired_restore_targets.contains(&target));
        let recovered = next.and_then(|target| self.disk.as_mut().and_then(|disk| {
            if retired_destination {
                disk.read_failed = true;
                disk.seen = None;
                disk.checked = None;
                None
            } else { Some(disk.open(target)) }
        }));
        let load_problem = self.disk.as_ref().is_some_and(|disk| disk.read_failed)
            .then_some(DraftProblem::CheckpointUnavailable);
        let (restored, rejected, problem, caret) = next.and_then(|target| {
            let scope = self.key(target);
            let index = self.saved.iter().position(|(key, ..)| *key == scope)?;
            let (_, mut text, rejected, expected, problem, caret) = self.saved.remove(index);
            sanitize_in_place(&mut text);
            if let (Some(expected), Some(disk)) = (expected, self.disk.as_mut()) {
                if !disk.read_failed && expected == text && !rejected && problem.is_none() {
                    // An unchanged parked copy must not replace another surface's edit.
                    let observed = disk.seen.clone().unwrap_or_default();
                    let caret = caret.filter(|_| observed == text);
                    return Some((observed, false, None, caret));
                }
                if !disk.read_failed && disk.seen.as_deref() != Some(expected.as_str()) {
                    // Keep the divergent text, but preserve its original CAS
                    // expectation. Never overwrite the other window's draft.
                    disk.seen = Some(expected);
                    return Some((text, rejected, Some(DraftProblem::CheckpointConflict), caret));
                }
                disk.seen = Some(expected);
            } else if problem.is_some() {
                // No readable old checkpoint can authorize an overwrite.
                if let Some(disk) = self.disk.as_mut() {
                    disk.read_failed = true;
                    disk.seen = None;
                }
            }
            Some((text, rejected, problem.or(load_problem), caret))
        }).unwrap_or_else(|| (recovered.unwrap_or_default(), false, load_problem, None));
        let mut old = std::mem::replace(&mut self.text, restored);
        let mut prior_caret = std::mem::replace(&mut self.caret, caret);
        let was_rejected = std::mem::replace(&mut self.rejected, rejected);
        if let std::borrow::Cow::Owned(clean) = sanitize_draft(&old) {
            prior_caret = prior_caret.filter(|mark| mark.revision == DraftCaret::revision(&old))
                .map(|mark| DraftCaret::new(&clean, snap_draft_caret(
                    &clean, normalized_draft_caret(&old, mark.scalar))));
            old = clean;
        }
        if let Some(key) = self.target
            && (has_visible_content(&old) || retain_clear)
        {
            self.saved.push((self.key(key), old, was_rejected, prior_seen, prior_problem, prior_caret));
        }
        self.target = next;
        self.overlay_opener = None;
        self.emoticon_search = Default::default();
        self.emoticon_variants = None;
        self.checkpoint_problem = problem;
        true
    }

    pub(super) fn has(&self, target: ChatTarget) -> bool {
        if self.owner == 0 {
            return false;
        }
        if self.target == Some(target) {
            let text = self.suspended.as_ref().map_or(&self.text, |(draft, _)| draft);
            has_visible_content(text)
        } else {
            self.saved.iter().any(|(key, text, ..)| *key == self.key(target) && has_visible_content(text))
        }
    }

    pub(super) fn not_sent(&self, target: ChatTarget) -> bool {
        self.owner != 0 && self.target == Some(target) && self.rejected && self.has(target)
    }

    pub(super) fn rendered(&mut self, target: ChatTarget) {
        if self.owner != 0 && !self.offline && self.target == Some(target) {
            self.rendered = Some(self.key(target));
        }
    }

    /// Physical Enter arrives before painting, OSK submit can arrive after it.
    /// Neither may consume a draft while the session is disconnected.
    pub(super) fn render_connected(&mut self, target: ChatTarget, online: bool) {
        self.offline = !online;
        self.refresh_receipts(!online);
        self.observe_visible_target(target);
        if self.navigation_blocked || self.target != Some(target) {
            self.cancel_confirmation();
            return;
        }
        if self.suspended.is_none()
            && let std::borrow::Cow::Owned(clean) = sanitize_draft(&self.text)
        {
            self.sanitized_caret = self.reader.zip(self.wake.as_ref())
                .filter(|(view, _)| view.target == target && view.owner == self.owner && view.online == online)
                .map(|(reader, ctx)| SanitizedCaret {
                    reader,
                    viewport: ctx.viewport_id(),
                    frame: ctx.cumulative_frame_nr(),
                    revision: DraftCaret::revision(&clean),
                    raw_ends: normalized_draft_chars(&self.text).map(|(end, _)| end).collect(),
                });
            // An intervening edit can normalize back to the confirmed text;
            // equality after truncation cannot authorize that old press.
            self.pending = None;
            self.text = clean;
        }
        if self.quick_undo.as_ref().is_some_and(|undo| undo.after != self.text) {
            self.quick_undo = None;
        }
        if !self.system_preedit { self.checkpoint(false); }
        if !has_visible_content(&self.text) && self.suspended.is_none() {
            self.draft_limit_reached = false;
        }
        if self.rejected && self.suspended.is_none() && !has_visible_content(&self.text) {
            self.rejected = false;
        }
        if online {
            self.rendered(target);
        } else {
            self.cancel_confirmation();
        }
    }

    fn pasted_this_frame(&self, target: ChatTarget) -> bool {
        self.wake.as_ref().is_some_and(|ctx| {
            let id = chat_paste_frame_id(ctx);
            ctx.data(|d| d.get_temp::<(u64, ChatTarget)>(id))
                == Some((ctx.cumulative_frame_nr(), target))
        })
    }

    pub(super) fn request(&mut self, target: ChatTarget) {
        if !self.emoticon_input_recent() && !self.pasted_this_frame(target)
            && !self.offline && self.owner != 0 && self.target == Some(target)
            && self.suspended.is_none() && self.pending.is_none() && !self.navigation_blocked
            && !self.system_preedit && !self.reader_edge_retired()
        {
            self.refresh_receipts(false);
            if self.tracked.iter().filter(|entry| entry.status != SendStatus::Accepted).count() >= MAX_UNRESOLVED_SENDS {
                self.send_limit_reached = true;
                return;
            }
            sanitize_in_place(&mut self.text);
            if has_visible_content(&self.text) {
                self.pending = Some((self.key(target), self.text.clone()));
            }
        }
    }

    pub(super) fn queue_send(
        &mut self, owner: SteamId, target: ChatTarget, unblocked: bool, composing: bool, client: &client::Client,
    ) -> bool {
        let Some((command, original)) = self.take_send(owner, target, unblocked, composing) else { return false };
        let wake = self.wake.clone();
        let receipt = client.send_chat_tracked(owner, command, move || {
            if let Some(ctx) = &wake { ctx.request_repaint(); }
        });
        let admitted = receipt.admitted() && receipt.matches(owner, receipt_target(target));
        self.rejected = !admitted;
        if admitted {
            self.tracked.push(TrackedSend {
                key: self.key(target), id: receipt.attempt_id(), original,
                status: SendStatus::Pending, receipt: Some(receipt),
            });
            self.refresh_receipts(false);
        } else {
            // A closed or unsupported local queue never consumed this draft.
            self.text = original;
        }
        self.checkpoint(true);
        admitted
    }

    /// Pair the command with the exact editable draft for a rejected queue.
    /// Neither text is copied before validating the target and confirmation.
    pub(super) fn take_send(
        &mut self,
        owner: SteamId,
        target: ChatTarget,
        unblocked: bool,
        composing: bool,
    ) -> Option<(client::Command, String)> {
        let (confirmed_target, confirmed_text) = self.pending.take()?;
        let scope = DraftKey { owner, target };
        if self.emoticon_input_recent() || self.pasted_this_frame(target)
            || self.offline || self.navigation_blocked || self.reader_edge_retired() || confirmed_target != scope
            || confirmed_text != self.text
            || self.system_preedit
            || self.suspended.is_some()
            || owner == 0
            || owner != self.owner
            || self.target != Some(target)
            || self.rendered != Some(scope)
            || !unblocked
            || composing
            || !has_visible_content(&self.text)
        {
            return None;
        }
        self.quick_undo = None;
        let mut original = std::mem::take(&mut self.text);
        let clean_reuse = !needs_sanitize(&original) && original.trim().len() == original.len();
        let text = if clean_reuse {
            confirmed_text
        } else {
            sanitize_in_place(&mut original);
            let trimmed = original.trim();
            if trimmed.is_empty() {
                return None;
            }
            trimmed.to_owned()
        };
        let command = match target {
            ChatTarget::Friend(to) => client::Command::SendMessage { to, text },
            ChatTarget::Group(group_id, chat_id) => client::Command::SendGroupMessage {
                group_id,
                chat_id,
                text,
            },
        };
        // A repaint/pass in this frame cannot mint a second attempt, even
        // if the local queue rejects this one and immediately restores text.
        self.retire_action_frame();
        Some((command, original))
    }
}

/// Do not acknowledge unloaded history or a newer channel summary.
pub(super) fn caught_up(
    visible: bool,
    distance_to_bottom: f32,
    last_visible_time: Option<u64>,
    latest: u64,
) -> bool {
    visible
        && distance_to_bottom.is_finite()
        && distance_to_bottom.abs() <= 1.0
        && last_visible_time.is_some_and(|time| time >= latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChatTarget::{Friend, Group};

    #[test]
    fn w52_chat_overlay_back_restores_opener_without_editing_or_sending() {
        use super::super::{BigPicture, Page, screens};
        for target in [Friend(2), Group(3, 4)] {
            let mut bp = BigPicture::default();
            bp.stack.push(Page::Chat(target));
            bp.drafts.owner = 1;
            bp.drafts.target = Some(target);
            let draft = "合成中文 English 👩‍👩‍👧‍👧";
            let editor = egui::Id::unique(("bp-osk-chat", target));
            bp.drafts.text = draft.into();
            bp.osk.sync_target(editor, draft);
            bp.osk.caret = 2;
            bp.osk.selected_all = true;
            let history = screens::chat_history_id();
            bp.focus.current = Some(history);
            assert!(bp.toggle_osk());
            assert!(bp.chat_keys && bp.osk.selected_all);
            assert!(bp.close_osk());
            assert!(!bp.chat_keys);
            assert_eq!(bp.focus.current, Some(history));

            let picker = egui::Id::unique("synthetic-picker-opener");
            bp.drafts.remember_overlay_opener(target, bp.page_focus_epoch, ChatOverlay::Emoticons, Some(picker));
            bp.chat_emoticon_picker = true;
            bp.back(2.0);
            assert_eq!(bp.page(), Page::Chat(target));
            assert!(!bp.chat_emoticon_picker);
            assert_eq!(bp.focus.current, Some(picker));
            assert_eq!(bp.drafts.text, draft);
            assert_eq!(bp.osk.caret, 2);
            assert!(bp.osk.selected_all);
            assert!(bp.drafts.pending.is_none());
        }
    }

    #[test]
    fn w52_quick_voice_output_overlay_close_retires_old_enter_through_neutral_reader() {
        use super::super::{BigPicture, Page, screens};
        for (target, overlay) in [(Friend(2), ChatOverlay::Keyboard),
            (Group(3, 4), ChatOverlay::Emoticons)]
        {
            let mut bp = BigPicture::default();
            bp.stack.push(Page::Chat(target));
            bp.drafts.owner = 1;
            bp.drafts.target = Some(target);
            bp.drafts.text = "合成 English 日本語 👩‍👩‍👧‍👧".into();
            let original = bp.drafts.text.clone();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut state = client::State::default();
            state.steam_id = 1;
            state.phase = client::state::Phase::LoggedIn;
            state.launch_epoch = 7;
            state.link = client::Link::Online;
            let history = screens::chat_history_id();
            let visit = bp.page_focus_epoch;
            let key = |pressed, repeat| egui::Event::Key {
                key: egui::Key::Enter, physical_key: None, pressed, repeat,
                modifiers: egui::Modifiers::NONE,
            };
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                bp.drafts.observe_reader(ui.ctx(), &state, 10, visit, target, true);
                bp.drafts.remember_overlay_opener(target, visit, overlay, Some(history));
            });
            textures.finish(&mut out);
            for (step, events) in [(0, vec![key(true, false)]),
                (1, vec![key(true, true)]), (2, vec![key(false, false)])]
            {
                let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                    // Group fixture also changes authenticated generation
                    // while the old Enter is still held. The parked text
                    // remains scoped; the old event cannot authorize either.
                    let login = if matches!(target, Group(..)) && step > 0 { 11 } else { 10 };
                    bp.drafts.observe_reader(ui.ctx(), &state, login, visit, target, true);
                    bp.drafts.render_connected(target, true);
                    if step == 0 {
                        bp.drafts.request(target);
                        assert!(bp.drafts.pending.is_some(), "synthetic prepaint old edge");
                        restore_overlay_focus(&mut bp, target, overlay);
                        assert_eq!(bp.focus.current, Some(history));
                    }
                    bp.drafts.request(target);
                    assert!(bp.drafts.take_send(1, target, true, false).is_none());
                    assert_eq!(bp.drafts.text, original);
                    assert_eq!(bp.focus.current, Some(history));
                });
                textures.finish(&mut out);
            }
            let mut out = ctx.run_ui(egui::RawInput { events: vec![key(true, false)], ..Default::default() }, |ui| {
                let login = if matches!(target, Group(..)) { 11 } else { 10 };
                bp.drafts.observe_reader(ui.ctx(), &state, login, visit, target, true);
                bp.drafts.render_connected(target, true);
                bp.drafts.request(target);
                let (command, restored) = bp.drafts.take_send(1, target, true, false)
                    .expect("fresh explicit edge after neutral frame");
                assert_eq!(restored, original);
                match target {
                    Friend(id) => assert!(matches!(command, client::Command::SendMessage { to, .. } if to == id)),
                    Group(group, room) => assert!(matches!(command, client::Command::SendGroupMessage { group_id, chat_id, .. }
                        if group_id == group && chat_id == room)),
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_chat_overlay_focus_cannot_escape_its_account_target_kind_or_visit() {
        let origin = egui::Id::unique("synthetic-origin");
        let mut draft = Drafts { owner: 1, ..Default::default() };
        for (owner, target, visit, overlay) in [
            (2, Friend(2), 7, ChatOverlay::Emoticons),
            (1, Group(3, 4), 7, ChatOverlay::Emoticons),
            (1, Friend(2), 8, ChatOverlay::Emoticons),
            (1, Friend(2), 7, ChatOverlay::Keyboard),
        ] {
            draft.owner = 1;
            draft.remember_overlay_opener(Friend(2), 7, ChatOverlay::Emoticons, Some(origin));
            draft.owner = owner;
            assert_eq!(draft.take_overlay_opener(target, visit, overlay), None);
        }
        draft.remember_overlay_opener(Friend(2), 7, ChatOverlay::Emoticons, Some(origin));
        assert_eq!(draft.take_overlay_opener(Friend(2), 7, ChatOverlay::Emoticons), Some(origin));
        assert_eq!(draft.take_overlay_opener(Friend(2), 7, ChatOverlay::Emoticons), None);
    }

    #[test]
    fn w52_chat_physical_paste_respects_conversation_caret_and_submit_fence() {
        use super::super::osk::{OskState, edit_chat_physical};
        use egui::{Event, Id, Key, Modifiers};
        let mut state = client::State::default();
        state.steam_id = 1;
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        });
        for target in [Friend(2), Group(3, 4)] {
            let mut d = Drafts { owner: 1, ..Drafts::default() };
            d.select(Some(target));
            assert!(d.accepts_editor_input_for(&state, target));
            assert!(!d.accepts_editor_input_for(&state, Friend(5)));
            state.steam_id = 9;
            assert!(!d.accepts_editor_input_for(&state, target));
            state.steam_id = 1;
            let ctx = egui::Context::default();
            let mut keyboard = OskState::default();
            d.text = "甲乙".into();
            keyboard.sync_target(Id::unique(("bp-osk-chat", &target)), &d.text);
            keyboard.caret = 1;
            ctx.input_mut(|i| i.events.extend([
                Event::Paste("一\r\n二\n三\r四\u{200b}\u{202e}\u{2028}🙂".into()),
                Event::Key { key: Key::Enter, physical_key: None, pressed: true,
                    repeat: false, modifiers: Modifiers::NONE },
            ]));
            assert_eq!(edit_chat_physical(&mut keyboard, &mut d.text, &ctx, false, target), (true, 0));
            assert!(ctx.input(|i| i.events.is_empty()));
            assert_eq!(d.text, "甲一\n二\n三\n四\n🙂乙");
            assert_eq!(keyboard.caret, 10);
            ctx.input_mut(|i| i.events.push(Event::Text("续\n".into())));
            edit_chat_physical(&mut keyboard, &mut d.text, &ctx, true, target);
            assert_eq!(d.text, "甲一\n二\n三\n四\n🙂续乙");
            assert_eq!(keyboard.caret, 11);
        }
    }

    #[test]
    fn w52_chat_sanitizes_paste_before_remembering_the_visible_caret() {
        let target = Friend(2);
        let room = Group(3, 4);
        let mut d = Drafts::default();
        d.bind(1);
        assert!(d.try_select(Some(target)));
        let ctx = egui::Context::default();
        let frame = ctx.cumulative_frame_nr();
        let view = ReaderView { target, owner: 1, login: 5, epoch: 6, visit: 7, online: true };
        d.wake = Some(ctx);
        d.observe_reader_frame(view, frame, false);
        d.text = "甲乙丙".into();
        let mut keyboard = super::super::osk::OskState::default();
        keyboard.caret = 1;
        assert!(super::super::osk::insert_text_at_caret(
            &mut keyboard, &mut d.text, "中\u{200b}", None, false));
        assert_eq!(keyboard.caret, 3);
        d.render_connected(target, true);
        assert_eq!(d.text, "甲中乙丙");
        let caret = d.take_sanitized_caret(target, egui::ViewportId::ROOT, frame, keyboard.caret).unwrap();
        assert_eq!(caret, 2);
        assert_eq!(d.take_sanitized_caret(target, egui::ViewportId::ROOT, frame, caret), None);
        keyboard.caret = caret;
        assert!(super::super::osk::insert_text_at_caret(&mut keyboard, &mut d.text, "🎮", None, false));
        assert_eq!(d.text, "甲中🎮乙丙");
        d.remember_caret(target, keyboard.caret);
        assert!(d.try_select(Some(room)));
        assert!(d.text.is_empty());
        assert!(d.try_select(Some(target)));
        assert_eq!((d.text.as_str(), d.composer_caret(target)), ("甲中🎮乙丙", 3));
    }

    #[test]
    fn w52_chat_caret_map_cannot_cross_visit_frame_or_revision() {
        let target = Group(3, 4);
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(target));
        let ctx = egui::Context::default();
        let frame = ctx.cumulative_frame_nr();
        let view = ReaderView { target, owner: 1, login: 5, epoch: 6, visit: 7, online: true };
        d.wake = Some(ctx);
        d.observe_reader_frame(view, frame, false);
        d.text = "甲\u{202e}中乙".into();
        d.render_connected(target, true);
        assert_eq!(d.take_sanitized_caret(target, egui::ViewportId::ROOT, frame + 1, 3), None);

        d.text = "甲\u{202e}中乙".into();
        d.render_connected(target, true);
        d.text = "甲同乙".into();
        assert_eq!(d.take_sanitized_caret(target, egui::ViewportId::ROOT, frame, 3), None);

        d.text = "甲\u{202e}中乙".into();
        d.render_connected(target, true);
        d.observe_reader_frame(ReaderView { visit: 8, ..view }, frame, false);
        assert_eq!(d.take_sanitized_caret(target, egui::ViewportId::ROOT, frame, 3), None);
        assert_eq!(d.text, "甲中乙");
    }

    #[test]
    fn w52_restore_access_loss_retires_only_matching_parked_and_live_drafts() {
        let (room,dm,other)=(Group(3,4),Friend(4),Group(3,5));
        let mut d=Drafts::default();
        d.bind(1);
        assert!(d.try_select(Some(room)));
        d.text="synthetic room".into();
        d.remember_caret(room,2);
        assert!(d.try_select(Some(other)));
        d.text="synthetic other".into();
        assert!(d.try_select(Some(dm)));
        d.text="synthetic dm".into();
        assert!(!d.retire_restored_target(2,room)); // different owner
        assert!(d.has(room));
        assert!(!d.retire_restored_target(1,room)); // parked; no current view reset
        assert!(!d.has(room));
        assert_eq!(d.text,"synthetic dm");
        assert!(d.has(other));
        assert!(d.try_select(Some(room)));
        assert!(d.text.is_empty()); // re-add does not revive old draft
        d.text="fresh room".into();
        assert!(d.try_select(Some(dm)));
        assert_eq!(d.text,"synthetic dm");
        assert!(d.try_select(Some(room)));
        assert_eq!(d.text,"fresh room");
        d.suspend(2);
        assert!(d.retire_restored_target(1,room));
        assert!(d.text.is_empty() && d.suspended.is_none() && d.caret.is_none());
        assert!(d.reader_edge_retired());
        assert!(d.has(dm) && d.has(other));
    }

    #[test]
    fn m49u_home_park_and_hidden_group_rebind_preserve_only_exact_committed_caret() {
        use crate::test_textures::finish_frame;
        let ctx = egui::Context::default();

        let state = client::State::default();
        let dm = Friend(21);
        let room = Group(50, 21); // A numeric room ID is not a DM.
        let sibling = Group(60, 21); // Nor the same room number in another group.
        let owner = 11;
        let dm_text = "DM\r\n\u{200b}\u{02d0}aurora\u{02d0}!\nkeep";
        let clean_dm = "DM\n\u{02d0}aurora\u{02d0}!\nkeep";
        let group_text = "Group\n\u{1f469}\u{200d}\u{1f4bb} tail";
        let mut d = Drafts::default();
        d.bind(owner);
        assert!(d.disk.is_none()); // Tests cannot reach the opt-in store.
        d.select(Some(dm));
        let visit = |d: &mut Drafts, ctx: &egui::Context, target, visit| {
            d.observe_reader(ctx, &state, 7, visit, target, true);
        };
        let frame = |d: &mut Drafts, target, page, edge: Option<bool>| {
            let mut input = egui::RawInput::default();
            if let Some(pressed) = edge {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Enter, physical_key: Some(egui::Key::Enter),
                    pressed, repeat: false, modifiers: egui::Modifiers::NONE,
                });
            }
            let mut output = ctx.run_ui(input, |ui| {
                visit(d, ui.ctx(), target, page);
                if target == room && page == 4 && edge == Some(false) {
                    assert!(!d.accepts_picker_edge(room, ui.ctx().cumulative_frame_nr()));
                    d.render_connected(room, true);
                    d.request(room);
                    assert!(d.pending.is_none());
                }
            });
            finish_frame(&ctx, &mut output);
        };
        frame(&mut d, dm, 1, None);
        d.text = dm_text.into();
        d.remember_caret(dm, 8); // Within a completed Steam emoticon token.
        d.emoticon_search.query = "synthetic transient query".into();
        d.remember_overlay_opener(dm, 1, ChatOverlay::Emoticons, Some(egui::Id::unique("old opener")));

        // Same transition used by Home navigation, without recreating the draft store.
        assert!(d.try_select(None));
        assert!(d.text.is_empty() && d.emoticon_search.query.is_empty());
        assert!(d.take_overlay_opener(dm, 1, ChatOverlay::Emoticons).is_none());
        assert!(d.has(dm));
        assert!(d.try_select(Some(room)));
        assert!(d.text.is_empty());
        frame(&mut d, room, 2, None);
        d.text = group_text.into();
        d.remember_caret(room, 8); // Inside the ZWJ sequence.
        assert!(d.try_select(Some(sibling)));
        d.text = "Sibling\ntext".into();
        d.remember_caret(sibling, 2);
        frame(&mut d, sibling, 3, Some(true));
        assert!(d.try_select(None));
        assert!(d.try_select(Some(room)));
        // Re-entry goes through an unavailable roster before the reader paints.
        // The shared offset now belongs to the prior view and must not replace the mark.
        d.suspend(0);
        assert!(d.has(room) && d.text.is_empty());
        d.text = "ignored hidden input".into();
        d.suspend(1);
        assert_eq!(d.resume(), Some(9));
        frame(&mut d, room, 4, Some(false));
        assert_eq!((&*d.text, d.composer_caret(room)), (group_text, 9));
        assert!(d.pending.is_none());
        assert!(d.try_select(Some(dm)));
        frame(&mut d, dm, 5, None);
        assert_eq!((&*d.text, d.composer_caret(dm)), (clean_dm, 11));
        assert!(d.try_select(Some(sibling)));
        assert_eq!((&*d.text, d.composer_caret(sibling)), ("Sibling\ntext", 2));

        assert!(d.try_select(None));
        assert!(d.bind(12));
        for target in [dm, room, sibling] {
            assert!(d.try_select(Some(target)));
            assert!(!d.has(target));
            assert!(d.text.is_empty());
            assert_eq!(d.composer_caret(target), 0);
        }
        assert!(d.bind(owner));
        assert!(d.try_select(Some(dm)));
        assert!(d.text.is_empty() && d.pending.is_none()); // Sign-out discarded volatile drafts.
    }

    #[test]
    fn w52_park_keeps_normalized_multiline_group_draft_caret() {
        let room = Group(3, 4);
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(room));
        d.text = "甲\r\n\u{200b}乙丙".into();
        d.remember_caret(room, 4);
        assert!(d.try_select(Some(Friend(2))));
        assert!(d.try_select(Some(room)));
        assert_eq!((d.text.as_str(), d.composer_caret(room)), ("甲\n乙丙", 2));
    }

    #[test]
    fn w47_parked_caret_tracks_exact_friend_group_and_draft_revision() {
        let friend = Friend(12);
        let room = Group(12, 34);
        let mut d = Drafts::default();
        d.bind(1);
        assert!(d.try_select(Some(friend)));
        d.text = "e\u{301} \u{2764}\u{fe0f}Z".into();
        d.remember_caret(friend, 1); // Inside a combining sequence.
        assert!(d.try_select(Some(room)));
        assert!(d.text.is_empty());
        d.text = "甲乙丙丁".into();
        d.remember_caret(room, 1);

        assert!(d.try_select(Some(friend)));
        assert_eq!(d.composer_caret(friend), 2);
        // The picker records the caret of its already committed edit.
        let picked = "e\u{301}⭐ \u{2764}\u{fe0f}Z";
        d.text = picked.into();
        d.finish_emoticon_pick(friend, 10, 3);
        assert!(d.try_select(Some(room)));
        assert_eq!(d.composer_caret(room), 1);
        assert!(d.try_select(Some(friend)));
        assert_eq!((&*d.text, d.composer_caret(friend)), (picked, 3));

        // A same-length replacement cannot inherit another draft revision.
        d.text = "a\u{301}⭐ \u{2764}\u{fe0f}Z".into();
        assert_eq!(d.composer_caret(friend), d.text.chars().count());
        assert!(d.bind(2));
        assert!(d.try_select(Some(friend)));
        assert!(d.text.is_empty());
        assert_eq!(d.composer_caret(friend), 0);
    }

    #[test]
    fn w47_reader_edge_cannot_move_an_old_picker_token_into_reopened_draft() {
        let target = Friend(2);
        let other = Group(3, 4);
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(target));
        d.text = "synthetic draft".into();
        let before = ReaderView { target, owner: 1, login: 8, epoch: 2, visit: 10, online: false };
        assert!(d.observe_reader_frame(before, 20, false));
        assert!(!d.accepts_picker_edge(target, 20));
        assert!(d.accepts_picker_edge(target, 21)); // Same offline editor remains usable.

        let online = ReaderView { online: true, ..before };
        assert!(d.observe_reader_frame(online, 21, true));
        assert!(!d.accepts_picker_edge(target, 21));
        assert!(!d.accepts_picker_edge(target, 22));
        assert!(!d.observe_reader_frame(online, 22, false));
        assert!(!d.accepts_picker_edge(target, 22)); // The old release is not a pick.
        assert!(d.accepts_picker_edge(target, 23));

        assert!(d.try_select(Some(other)));
        assert!(!d.accepts_picker_edge(target, 23));
        assert!(d.try_select(Some(target)));
        assert!(!d.accepts_picker_edge(target, 23)); // A -> B -> A before paint.
        assert!(d.observe_reader_frame(ReaderView { visit: 11, ..online }, 23, false));
        assert!(!d.accepts_picker_edge(target, 23));
        assert!(d.accepts_picker_edge(target, 24));
        assert_eq!(d.text, "synthetic draft");
        assert!(d.pending.is_none());
    }

    #[test]
    fn m43f_unavailable_return_keeps_only_the_exact_parked_editor_offset() {
        let friend = Friend(12);
        let first = Group(12, 34);
        let second = Group(13, 34); // Same room number in another group.
        let mut d = Drafts::default();
        d.bind(1);
        for (target, text, caret) in [
            (first, "甲\r\n乙丙丁", 3),
            (second, "另一个频道", 4),
            (friend, "私聊", 1),
        ] {
            assert!(d.try_select(Some(target)));
            d.text = text.into();
            d.remember_caret(target, caret);
        }
        d.observe_reader_frame(ReaderView {
            target: friend, owner: 1, login: 5, epoch: 10, visit: 7, online: true,
        }, 10, false);

        // Navigation restores the exact text/mark, but the old editor is
        // still the latest painted reader when the destination is absent.
        assert!(d.try_select(Some(first)));
        assert_eq!(d.text, "甲\n乙丙丁");
        d.suspend(0); // Shared OSK was reset before the room could paint.
        assert!(d.has(first));
        assert!(d.text.is_empty());
        d.text = "隐藏输入".into();
        d.suspend(3);
        assert_eq!(d.resume(), Some(2));
        assert_eq!(d.text, "甲\n乙丙丁");
        assert!(d.pending.is_none());

        assert!(d.try_select(Some(second)));
        d.suspend(0);
        assert_eq!(d.resume(), Some(4));
        assert_eq!(d.text, "另一个频道");
        assert!(d.try_select(Some(friend)));
        assert_eq!(d.composer_caret(friend), 1);
        assert_eq!(d.text, "私聊");
    }

    #[test]
    fn m43f_unavailable_live_editor_uses_fresh_offset_not_parked_hint() {
        let room = Group(12, 34);
        let mut d = Drafts::default();
        d.bind(1);
        assert!(d.try_select(Some(room)));
        d.text = "同一频道".into();
        d.remember_caret(room, 3);
        d.observe_reader_frame(ReaderView {
            target: room, owner: 1, login: 5, epoch: 10, visit: 8, online: true,
        }, 10, false);
        d.suspend(1);
        assert_eq!(d.resume(), Some(1));
        assert_eq!(d.text, "同一频道");
    }

    #[test]
    fn w47_unavailable_draft_recovers_normalized_cluster_caret() {
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(Group(3, 4)));
        d.text = "a\r\ne\u{301}Z".into();
        d.suspend(4); // Before the combining mark, with CRLF in the prefix.
        assert!(d.text.is_empty());
        assert_eq!(d.resume(), Some(4)); // After e + mark, before Z.
        assert_eq!(d.text, "a\ne\u{301}Z");
    }

    #[test]
    fn ui_w41_chat_search_restores_exact_token_in_friend_and_group() {
        for room in [Friend(2), Group(3, 4)] {
            let scope = EmoticonSearch::scope(1, 10, 11, room, 12, true);
            let search = scope.with("search");
            let token = scope.with("exact");
            let other = scope.with("other");
            let mut state = EmoticonSearch::default();
            state.observe(scope, 5, true);
            state.remember_token(token);
            state.begin_edit();
            state.query = "synthetic filter".into();
            state.queue_back();
            state.queue_back();
            assert!(state.take_back());
            assert!(!state.take_back());
            state.finish_edit();
            assert_eq!(state.take_restore(scope, 6, &[other, token], search), Some(token));
            assert_eq!(state.take_restore(scope, 6, &[other, token], search), None);
            assert_eq!(state.query, "synthetic filter");

            state.begin_edit();
            state.finish_edit();
            assert_eq!(state.take_restore(scope, 6, &[], search), Some(search));
            assert_eq!(state.query, "synthetic filter");
            state.query.clear();
            assert!(state.query.is_empty());
        }
    }

    #[test]
    fn ui_w41_chat_search_back_discards_only_private_preedit_and_retires_scope() {
        let old = EmoticonSearch::scope(1, 10, 11, Friend(2), 12, true);
        for new in [
            EmoticonSearch::scope(99, 10, 11, Friend(2), 12, true),
            EmoticonSearch::scope(1, 11, 11, Friend(2), 12, true),
            EmoticonSearch::scope(1, 10, 12, Friend(2), 12, true),
            EmoticonSearch::scope(1, 10, 11, Friend(2), 13, true),
            EmoticonSearch::scope(1, 10, 11, Group(3, 4), 12, true),
        ] {
            let mut d = Drafts { text: "local composer draft".into(), ..Default::default() };
            let state = &mut d.emoticon_search;
            state.observe(old, 8, false);
            state.remember_token(old.with("exact"));
            state.begin_edit();
            state.query = "private query".into();
            state.observe_native_ime(&egui::ImeEvent::Preedit {
                text: "candidate".into(), active_range_chars: None,
            });
            state.query.push_str("candidate");
            assert!(state.cancel_native_preedit());
            assert!(state.editing);
            assert_eq!(state.query, "private query");
            state.fence_native_cancel(8);
            assert!(state.native_cancel_fenced(9));
            assert!(!state.native_cancel_fenced(10));
            state.finish_edit();
            assert_eq!(state.take_restore(new, 9, &[old.with("exact")], new.with("search")), None);
            state.observe(new, 9, false);
            assert_eq!(state.take_restore(new, 9, &[], new.with("search")), None);
            assert!(state.query.is_empty() && !state.editing);
            assert_eq!(d.text, "local composer draft");
            assert!(d.pending.is_none());
        }
    }

    fn ready() -> Drafts {
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(Friend(2)));
        d.text = "  你好 A  ".into();
        d.rendered(Friend(2));
        d.request(Friend(2));
        d
    }

    #[test]
    fn w39_relogin_same_room_fences_prepaint_and_late_release_without_replacing_text() {
        let target = Friend(2);
        let mut d = ready();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut state = client::State::default();
        state.steam_id = 1;
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 7;
        state.link = client::Link::Online;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(d.observe_reader(ui.ctx(), &state, 10, 3, target, true));
            assert!(d.pending.is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.render_connected(target, true);
            d.request(target);
            assert!(d.pending.is_some());
            // In production LoggedIn can advance the authenticated generation
            // before the new LaunchEpoch arrives, even for the same account.
            assert!(d.observe_reader(ui.ctx(), &state, 11, 3, target, true));
            d.render_connected(target, true);
            d.request(target);
            assert!(d.take_send(1, target, true, false).is_none());
            assert_eq!(d.text, "  \u{4f60}\u{597d} A  ");
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.render_connected(target, true);
            assert!(!d.observe_reader(ui.ctx(), &state, 11, 3, target, true));
            d.request(target);
            let (command, _) = d.take_send(1, target, true, false).expect("fresh confirmation");
            assert!(matches!(command, client::Command::SendMessage { to: 2, .. }));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w39_new_visit_and_reconnect_keep_composition_and_do_not_restore_over_it() {
        let target = Group(3, 4);
        let mut d = Drafts::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut state = client::State::default();
        state.steam_id = 1;
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 7;
        d.bind(1);
        d.select(Some(target));
        d.text = "\u{7532}\u{4e59}".into();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.render_connected(target, false);
            assert!(d.observe_reader(ui.ctx(), &state, 5, 20, target, false));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.render_connected(target, true);
            d.system_preedit(true);
            assert!(d.observe_reader(ui.ctx(), &state, 5, 21, target, true));
            d.request(target);
            assert!(d.pending.is_none());
            assert!(d.system_preedit);
            assert_eq!(d.text, "\u{7532}\u{4e59}");
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.render_connected(target, true);
            assert!(!d.observe_reader(ui.ctx(), &state, 5, 21, target, true));
            d.request(target);
            assert!(d.pending.is_none());
            assert!(d.take_send(1, target, true, false).is_none());
            assert!(d.system_preedit);
            assert_eq!(d.text, "\u{7532}\u{4e59}");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_chat_paste_cannot_request_or_confirm_send_on_the_edit_frame() {
        use super::super::osk::{OskState, edit_chat_physical};
        for target in [Friend(2), Group(3, 4)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut d = Drafts::default();
            d.bind(1);
            d.select(Some(target));
            d.text = "甲👩‍💻\n乙".into();
            d.rendered(target);
            d.request(target);
            assert!(d.pending.is_some());
            let mut osk = OskState::default();
            osk.sync_target(egui::Id::unique(("bp-osk-chat", target)), &d.text);

            // Even an entirely filtered paste must not confirm a previously
            // prepared, byte-identical draft. Never call the outbound API.
            let mut receipt = None;
            let mut out = ctx.run_ui(egui::RawInput {
                events: vec![egui::Event::Paste("\u{200b}\t".into())],
                ..Default::default()
            }, |ui| {
                if receipt.is_some() { return; }
                d.wake = Some(ui.ctx().clone());
                edit_chat_physical(&mut osk, &mut d.text, ui.ctx(), false, target);
                let no_confirm = d.take_send(1, target, true, false).is_none();
                d.request(target);
                receipt = Some((no_confirm, d.pending.is_none(), d.tracked.is_empty()));
            });
            textures.finish(&mut out);

            assert_eq!(receipt, Some((true, true, true)));
            assert_eq!(d.text, "甲👩‍💻\n乙");

            // A clean later request is possible, but it is not sent here.
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                d.wake = Some(ui.ctx().clone());
                d.request(target);
            });
            textures.finish(&mut out);
            assert!(d.pending.is_some());
        }
    }

    #[test]
    fn w52_chat_os_key_close_retires_same_pass_paste_and_next_clipboard_and_ime() {
        use super::super::osk::{OskState, edit_chat_physical};
        use egui::{Event, ImeEvent, Key, Modifiers, RawInput, ViewportId};
        for (switch_room, native_preedit) in [(false, false), (false, true), (true, false), (true, true)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let old = Friend(2);
            let target = if switch_room { Group(3, 4) } else { old };
            let origin = egui::Id::unique("synthetic-keyboard-opener");
            let mut d = Drafts::default();
            d.bind(1);
            d.select(Some(old));
            d.text = "甲👨‍👩‍👧‍👦乙".into();
            d.remember_overlay_opener(old, 2, ChatOverlay::Keyboard, Some(origin));
            let mut scope = ComposerScope {
                owner: 1, target: Some(old), login: 10, epoch: 3, visit: 2,
                wake: composer_wake_epoch(), viewport: ViewportId::ROOT,
                online: true, focused: true, keyboard_open: true, keyboard_epoch: 1,
            };
            let mut input = OskState::default();
            let mut boundary = None;
            let mut out = ctx.run_ui(RawInput {
                events: vec![Event::Paste("phase-boundary".into())],
                ..Default::default()
            }, |ui| {
                if boundary.is_some() { return; }
                let first = d.observe_composer_input(ui.ctx(), scope);
                d.system_preedit(native_preedit);
                scope.keyboard_open = false;
                scope.keyboard_epoch += 1;
                if switch_room {
                    scope.target = Some(target);
                    scope.visit += 1;
                    d.select(Some(target));
                    d.text = "另一频道".into();
                }
                input.sync_target(egui::Id::unique(("bp-osk-chat", target)), &d.text);
                let retired = d.observe_composer_input(ui.ctx(), scope);
                let events_empty = ui.ctx().input(|i| i.events.is_empty());
                boundary = Some((first, retired, events_empty, d.composer_input.retired_ime));
            });
            textures.finish(&mut out);
            assert_eq!(boundary, Some((false, true, true, native_preedit)));
            if !switch_room {
                assert_eq!(d.take_overlay_opener(target, 2, ChatOverlay::Keyboard), Some(origin));
            }
            let draft = d.text.clone();

            let mut late = None;
            // Cases without any IME event exercise the viewport paste fence
            // itself rather than passing by the separate IME quarantine.
            let mut events = vec![Event::Paste("late\r\nclipboard".into())];
            if native_preedit {
                events.push(Event::Ime(ImeEvent::Commit("old-composition".into())));
                events.push(Event::Text("old-tail".into()));
            }
            events.push(Event::Key { key: Key::Enter, physical_key: None, pressed: true,
                repeat: false, modifiers: Modifiers::NONE });
            let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                if late.is_some() { return; }
                let retired = d.observe_composer_input(ui.ctx(), scope);
                let edited = edit_chat_physical(&mut input, &mut d.text, ui.ctx(), false, target);
                d.request(target);
                late = Some((retired, edited, ui.ctx().input(|i| i.events.is_empty()),
                    d.pending.is_none(), d.composer_input.retired_ime));
            });
            textures.finish(&mut out);
            assert_eq!(late, Some((true, (false, 0), true, true, false)));
            assert_eq!(d.text, draft);

            let mut fresh = None;
            let mut out = ctx.run_ui(RawInput {
                events: vec![Event::Paste("新\r\n行\n🎮".into())],
                ..Default::default()
            }, |ui| {
                if fresh.is_some() { return; }
                let blocked = d.observe_composer_input(ui.ctx(), scope);
                let edited = edit_chat_physical(&mut input, &mut d.text, ui.ctx(), false, target);
                fresh = Some((blocked, edited));
            });
            textures.finish(&mut out);
            assert_eq!(fresh, Some((false, (true, 0))));
            assert_eq!(d.text, format!("{draft}新\n行\n🎮"));
        }
    }

    #[test]
    fn m53s_cancelled_chat_ime_disabled_does_not_admit_late_text_or_drop_fresh_repeats() {
        use super::super::osk::{OskState, edit_chat_physical};
        use egui::{Event, ImeEvent, RawInput, ViewportId};

        for switch_room in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let old = Friend(2);
            let target = if switch_room { Group(3, 4) } else { old };
            let base = "A👩‍💻Z";
            let repeated = "你e\u{301}";
            let mut d = Drafts::default();
            d.bind(1);
            d.select(Some(old));
            d.text = base.into();
            d.remember_caret(old, 4);
            let mut scope = ComposerScope {
                owner: 1, target: Some(old), login: 10, epoch: 3, visit: 2,
                wake: composer_wake_epoch(), viewport: ViewportId::ROOT,
                online: true, focused: true, keyboard_open: true, keyboard_epoch: 1,
            };
            let mut out = ctx.run_ui(RawInput {
                events: vec![Event::Ime(ImeEvent::Preedit {
                    text: "ni".into(), active_range_chars: None,
                })],
                ..Default::default()
            }, |ui| {
                d.observe_composer_input(ui.ctx(), scope);
                d.system_preedit(ui.input(|i| i.events.iter().any(|event| {
                    matches!(event, Event::Ime(ImeEvent::Preedit { text, .. }) if !text.is_empty())
                })));
            });
            textures.finish(&mut out);

            // The real composer has already observed the old keyboard owner.
            // B closes that keyboard; a navigation may also swap the target.
            scope.keyboard_open = false;
            scope.keyboard_epoch += 1;
            if switch_room {
                scope.target = Some(target);
                scope.visit += 1;
                d.select(Some(target));
                d.text = base.into();
                d.remember_caret(target, 4);
            }
            let mut out = ctx.run_ui(RawInput::default(), |ui| {
                d.observe_composer_input(ui.ctx(), scope);
            });
            textures.finish(&mut out);

            let mut osk = OskState::default();
            osk.sync_target(egui::Id::unique(("bp-osk-chat", target)), &d.text);
            osk.caret = 4;
            let mut step = |events: Vec<Event>| {
                let mut observation = None;
                let mut out = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
                    if observation.is_some() { return; }
                    let fenced = d.observe_composer_input(ui.ctx(), scope);
                    let edited = edit_chat_physical(&mut osk, &mut d.text, ui.ctx(), false, target).0;
                    d.remember_caret(target, osk.caret);
                    observation = Some((fenced, edited, d.text.clone(), d.composer_caret(target)));
                });
                textures.finish(&mut out);
                observation.unwrap()
            };
            assert_eq!(step(vec![Event::Ime(ImeEvent::Disabled)]),
                (true, false, base.into(), 4));
            // Disabled is lifecycle, not a receipt that the IME's outstanding
            // payload (including its Text echo) already arrived.
            assert_eq!(step(vec![
                Event::Ime(ImeEvent::Commit(repeated.into())),
                Event::Text(repeated.into()),
            ]), (true, false, base.into(), 4));
            // Same glyphs deliberately typed again are not the retired packet;
            // retain both clusters and the insertion caret, not merely length.
            assert_eq!(step(vec![
                Event::Text(repeated.into()),
                Event::Text(repeated.into()),
            ]), (false, true, format!("A👩‍💻{repeated}{repeated}Z"), 10));
        }
    }

    #[test]
    fn w52_composer_suspend_room_and_login_retire_only_the_old_input() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut d = Drafts::default();
        let first = Group(3, 4);
        let next = Group(3, 5);
        d.bind(1);
        d.select(Some(first));
        d.text = "原草稿 🎮".into();
        d.remember_caret(first, 2);
        let mut scope = ComposerScope {
            owner: 1, target: Some(first), login: 10, epoch: 3, visit: 2,
            wake: composer_wake_epoch(), viewport: egui::ViewportId::ROOT,
            online: true, focused: true, keyboard_open: true, keyboard_epoch: 0,
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!d.observe_composer_input(ui.ctx(), scope));
            d.system_preedit(true);
        });
        textures.finish(&mut out);

        let enter = egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true,
            repeat: false, modifiers: egui::Modifiers::NONE,
        };
        // A wake with the same login/room can retire the edit independently
        // from the connected flag. The next batch is still not a fresh send.
        scope.wake = scope.wake.wrapping_add(1);
        let mut out = ctx.run_ui(egui::RawInput { events: vec![enter.clone()], ..Default::default() }, |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
            assert!(ui.input(|i| i.events.is_empty()));
            d.render_connected(first, true);
            d.request(first);
            assert!(d.pending.is_none() && d.composer_input.retired_ime);
            assert_eq!((&*d.text, d.composer_caret(first)), ("原草稿 🎮", 2));
        });
        textures.finish(&mut out);

        scope.target = Some(next);
        scope.visit += 1;
        scope.wake = composer_wake_epoch();
        scope.online = false;
        d.select(Some(next));
        d.text = "另一频道".into();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
            assert_eq!(d.text, "另一频道");
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![
                egui::Event::Ime(egui::ImeEvent::Commit("迟到的旧组合".into())),
                egui::Event::Text("旧组合尾巴".into()), enter,
            ], ..Default::default()
        }, |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
            assert!(ui.input(|i| i.events.is_empty()));
            assert_eq!(d.text, "另一频道");
            assert!(!d.composer_input.retired_ime);
        });
        textures.finish(&mut out);

        scope.target = Some(first);
        scope.visit += 1;
        d.select(Some(first));
        assert_eq!((&*d.text, d.composer_caret(first)), ("原草稿 🎮", 2));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
            d.system_preedit(true);
        });
        textures.finish(&mut out);
        scope.owner = 0;
        scope.target = None;
        scope.login += 1;
        d.bind(0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
        });
        textures.finish(&mut out);

        scope.owner = 2;
        scope.target = Some(first);
        scope.online = true;
        scope.login += 1;
        d.bind(2);
        d.select(Some(first));
        assert!(d.text.is_empty() && !d.has(next));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::Ime(egui::ImeEvent::Commit("前账号".into()))],
            ..Default::default()
        }, |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
            assert!(ui.input(|i| i.events.is_empty()));
            assert!(d.text.is_empty() && d.pending.is_none());
        });
        textures.finish(&mut out);

        let fresh = egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "xin".into(), active_range_chars: None,
        });
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::Ime(egui::ImeEvent::Enabled), fresh],
            ..Default::default()
        }, |ui| {
            assert!(!d.observe_composer_input(ui.ctx(), scope));
            assert!(ui.input(|i| i.events.len() == 2));
            assert!(d.text.is_empty() && d.pending.is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w40_emoticon_search_never_turns_editor_input_into_a_send() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut state = client::State::default();
        state.steam_id = 1;
        let mut d = Drafts { owner: 1, target: Some(Friend(2)), text: "  保留 draft  ".into(),
            ..Default::default() };
        let original = d.text.clone();
        d.rendered(Friend(2));
        d.request(Friend(2));
        assert!(d.pending.is_some());

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.observe_emoticon_input(ui.ctx());
            d.emoticon_search.query = "机甲 CAT".into();
            d.system_preedit(true);
            d.request(Friend(2));
            assert!(!d.system_preedit && d.pending.is_none());
            assert!(!d.accepts_editor_input(&state));
            assert!(d.take_send(1, Friend(2), true, false).is_none());
            assert_eq!(d.text, original);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            assert!(!d.accepts_editor_input(&state), "close edge still owns the old frame");
            d.request(Friend(2));
            assert!(d.take_send(1, Friend(2), true, false).is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            assert!(d.accepts_editor_input(&state));
            assert_eq!(d.text, original);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w43_picker_browse_owns_send_edge_and_its_close_tail() {
        for target in [Friend(2), Group(3, 4)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let original = "长草稿：你好🎮\n第二行 ".repeat(48);
            let mut d = Drafts { owner: 1, target: Some(target), text: original.clone(),
                ..Default::default() };
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                d.rendered(target);
                d.request(target);
                assert!(d.pending.is_some());
                // Even the narrow browse-only tray that registers no Search
                // control must revoke an already-captured underlying send.
                d.observe_emoticon_input(ui.ctx());
                assert!(!d.emoticon_search.editing);
                d.request(target);
                assert!(d.take_send(1, target, true, false).is_none());
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
                d.rendered(target);
                d.request(target);
                assert!(d.take_send(1, target, true, false).is_none());
                assert_eq!(d.text, original);
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
                d.rendered(target);
                d.request(target);
                assert!(d.take_send(1, target, true, false).is_some());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w43_restore_and_rejected_send_require_a_new_confirm_frame() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let target = Friend(2);
        let original = "未确认：你好🌙\n下一行 ".repeat(48);
        let mut d = Drafts { owner: 1, target: Some(target), ..Default::default() };
        d.tracked.push(TrackedSend { key: d.key(target), id: 9, original: original.clone(),
            status: SendStatus::Unconfirmed, receipt: None });
        let mut model = client::State::default();
        model.steam_id = 1;
        model.phase = client::state::Phase::LoggedIn;
        model.launch_epoch = 7;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let closed = client::Client::from_sender(tx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.observe_reader(ui.ctx(), &model, 1, 1, target, true);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            assert!(d.restore_unconfirmed(1, target, 9));
            d.rendered(target);
            d.request(target);
            assert!(d.take_send(1, target, true, false).is_none());
            assert_eq!(d.text, original);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            d.rendered(target);
            d.request(target);
            assert!(!d.queue_send(1, target, true, false, &closed));
            assert_eq!(d.text, original);
            assert!(d.not_sent(target));
            d.rendered(target);
            d.request(target);
            assert!(d.pending.is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            d.rendered(target);
            d.request(target);
            assert!(d.take_send(1, target, true, false).is_some());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w39_held_confirm_retires_through_the_late_neutral_frame() {
        let target = Friend(2);
        let mut d = ready();
        let old = ReaderView { target, owner: 1, login: 10, epoch: 7, visit: 4, online: true };
        let now = ReaderView { login: 11, ..old };
        assert!(d.observe_reader_frame(old, 1, false));
        assert!(d.observe_reader_frame(now, 2, true));
        assert!(d.reader_wait_for_neutral);
        assert!(!d.observe_reader_frame(now, 3, true));
        d.rendered(target);
        d.request(target);
        assert!(d.pending.is_none());
        assert!(!d.observe_reader_frame(now, 4, false));
        assert!(!d.reader_wait_for_neutral);
        assert_eq!(d.retired_reader_frame, Some(4));
        assert!(!d.observe_reader_frame(now, 4, false));
        assert_eq!(d.retired_reader_frame, Some(4));
        assert!(!d.observe_reader_frame(now, 5, false));
        assert_eq!(d.retired_reader_frame, Some(4));
    }

    #[test]
    fn w40_emoticon_search_retires_scope_without_parking_the_query() {
        let mut d = Drafts { owner: 4, target: Some(Friend(2)), text: "友人草稿".into(),
            ..Default::default() };
        let friend = egui::Id::unique((4, 10, Friend(2)));
        let group = egui::Id::unique((4, 11, Group(3, 5)));
        let new_login = egui::Id::unique((6, 12, Group(3, 5)));
        d.emoticon_search.observe(friend, 7, true);
        d.emoticon_search.query = "机甲".into();
        d.emoticon_search.editing = true;
        d.emoticon_search.observe(friend, 8, false);
        assert_eq!(d.emoticon_search.query, "机甲");
        d.emoticon_search.finish_edit();
        assert!(!d.emoticon_search.editing);
        assert_eq!(d.emoticon_search.query, "机甲");

        assert!(d.try_select(Some(Group(3, 5))));
        assert!(d.emoticon_search.query.is_empty() && d.text.is_empty());
        d.emoticon_search.observe(group, 9, false);
        d.emoticon_search.query = "room scope".into();
        d.emoticon_search.observe(new_login, 10, false);
        assert!(d.emoticon_search.query.is_empty());
        d.emoticon_search.query = "same visit reopened".into();
        d.emoticon_search.observe(new_login, 11, true);
        assert!(d.emoticon_search.query.is_empty());
        assert!(d.try_select(Some(Friend(2))));
        assert_eq!(d.text, "友人草稿");
    }

    #[test]
    fn w11_same_target_render_preserves_exact_confirmation_without_authorizing_a_new_target() {
        let mut d = ready();
        assert!(d.try_select(Some(Friend(2))));
        d.select(Some(Friend(2)));
        let (command, _) = d.take_send(1, Friend(2), true, false).expect("same-target render is not navigation");
        assert!(matches!(command, client::Command::SendMessage { to: 2, .. }));

        let mut switched = ready();
        assert!(switched.try_select(Some(Friend(3))));
        assert!(switched.try_select(Some(Friend(2))));
        switched.rendered(Friend(2));
        assert!(switched.take_send(1, Friend(2), true, false).is_none());
        assert!(switched.has(Friend(2)));
    }

    #[test]
    fn enter_and_back_in_one_frame_do_not_retarget() {
        let mut d = ready();
        d.select(Some(Friend(3)));
        d.text = "B".into();
        d.request(Friend(3));
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        assert_eq!(d.text, "  你好 A  ");
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert!(d.has(Friend(3)));
        d.select(Some(Friend(3)));
        assert_eq!(d.text, "B");
    }

    #[test]
    fn distinct_group_room_and_friend_drafts() {
        let mut d = ready();
        for (target, text) in [
            (Group(2, 2), "甲"),
            (Group(2, 3), "乙"),
            (Group(4, 2), "丙"),
        ] {
            d.select(Some(target));
            assert!(d.text.is_empty());
            d.text = text.into();
        }
        d.select(None);
        for (target, text) in [
            (Group(2, 2), "甲"),
            (Group(2, 3), "乙"),
            (Group(4, 2), "丙"),
        ] {
            assert!(d.has(target));
            d.select(Some(target));
            assert_eq!(d.text, text);
        }
        assert!(d.has(Friend(2)));
    }

    #[test]
    fn logout_and_direct_switch_remove_all_drafts() {
        for next in [0, 9] {
            let mut d = ready();
            d.select(Some(Group(4, 2)));
            d.text = "draft".into();
            d.request(Group(4, 2));
            assert!(d.bind(next));
            assert!(!d.has(Friend(2)) && !d.has(Group(4, 2)));
            assert!(d.text.is_empty());
            d.bind(1);
            d.select(Some(Group(4, 2)));
            d.rendered(Group(4, 2));
            assert!(d.take_send(1, Group(4, 2), true, false).is_none());
            assert!(d.text.is_empty());
        }
    }

    #[test]
    fn stale_or_obscured_confirmation_is_consumed_without_sending() {
        for (owner, target, visible, composing) in [
            (0, Friend(2), true, false),
            (9, Friend(2), true, false),
            (1, Friend(3), true, false),
            (1, Friend(2), false, false),
            (1, Friend(2), true, true),
        ] {
            let mut d = ready();
            assert!(d.take_send(owner, target, visible, composing).is_none());
            assert!(d.take_send(1, Friend(2), true, false).is_none());
            assert!(d.has(Friend(2)));
        }
    }

    #[test]
    fn invalidating_input_preserves_draft_but_revokes_confirmation() {
        let mut d = ready();
        d.cancel_confirmation();
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert!(d.has(Friend(2)));
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
    }

    #[test]
    fn same_frame_edit_after_confirmation_requires_new_confirmation() {
        let mut d = ready();
        d.text.push('!');
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert_eq!(d.text, "  你好 A  !");
    }

    #[test]
    fn system_preedit_survives_quiet_frames_but_not_navigation() {
        let mut d = ready();
        d.system_preedit(true);
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        d.select(Some(Friend(3)));
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_some());
    }

    #[test]
    fn wave24_offline_osk_request_is_not_promoted_by_reconnect_without_navigation() {
        for target in [Friend(2), Group(2, 2)] {
            let mut d = Drafts::default();
            d.bind(42);
            d.select(Some(target));
            d.text = "  keep 离线\\nline  ".into();
            let original = d.text.clone();
            d.render_connected(target, false);
            d.request(target);
            d.render_connected(target, true); // no select()/navigation between frames
            assert!(d.take_send(42, target, true, false).is_none());
            assert_eq!(d.text, original);
            d.request(target);
            assert!(d.take_send(42, target, true, false).is_some());
        }
    }

    #[test]
    fn wave24_parked_and_confirmed_keys_include_owner_even_for_the_same_room() {
        for room in [Friend(2), Group(2, 2)] {
            let mut d = Drafts::default();
            d.bind(11);
            d.select(Some(room));
            d.text = "private synthetic draft".into();
            d.render_connected(room, true);
            d.request(room);
            let stale = d.pending.clone().unwrap();
            d.select(None);
            assert_eq!(d.saved[0].0, DraftKey { owner: 11, target: room });
            assert!(d.bind(22));
            d.select(Some(room));
            assert!(d.saved.is_empty() && d.pending.is_none() && d.text.is_empty());
            d.text = stale.1.clone();
            d.render_connected(room, true);
            d.pending = Some(stale); // simulate an out-of-order callback from 11
            assert!(d.take_send(22, room, true, false).is_none());
            assert_eq!(d.text, "private synthetic draft");
        }
    }

    #[test]
    fn disconnected_enter_button_and_osk_never_replay_after_reconnect() {
        for target in [Friend(2), Group(2, 4)] {
            let mut d = Drafts::default();
            d.bind(1);
            d.select(Some(target));
            d.text = " 重连后再发🌙 ".into();
            d.request(target);
            d.render_connected(target, false);
            d.request(target);
            assert!(d.take_send(1, target, true, false).is_none());
            assert_eq!(d.text, " 重连后再发🌙 ");
            d.select(Some(target));
            d.render_connected(target, true);
            assert!(d.take_send(1, target, true, false).is_none());
            d.request(target);
            d.request(target);
            assert!(d.take_send(1, target, true, false).is_some());
            assert!(d.take_send(1, target, true, false).is_none());
            assert!(d.text.is_empty());
        }
    }

    #[test]
    fn closed_queue_preserves_exact_multiline_drafts_without_replay() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let closed = client::Client::from_sender(tx);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let connected = client::Client::from_sender(tx);
        let mut drafts = Drafts::default();
        drafts.bind(1);
        let samples = [(Friend(2), "  私聊🌙\n第二行  "), (Group(2, 3), "群聊\n🙂 ")];
        for (target, text) in samples {
            drafts.select(Some(target));
            drafts.text = text.into();
            drafts.render_connected(target, true);
            drafts.request(target);
            assert!(!drafts.not_sent(target));
            assert!(!drafts.queue_send(1, target, true, false, &closed));
            assert!(drafts.not_sent(target));
            assert_eq!(drafts.text, text);
            drafts.select(None);
            assert!(!drafts.not_sent(target));
        }
        for (target, text) in samples {
            drafts.select(Some(target));
            drafts.render_connected(target, false);
            assert!(drafts.not_sent(target));
            drafts.render_connected(target, true);
            assert!(!drafts.queue_send(1, target, true, false, &connected));
            assert!(drafts.not_sent(target));
            assert_eq!(drafts.text, text);
            drafts.select(None);
        }
        assert!(drafts.bind(9));
        for (target, _) in samples {
            drafts.select(Some(target));
            assert!(drafts.text.is_empty());
            assert!(!drafts.not_sent(target));
            assert!(!drafts.queue_send(9, target, true, false, &connected));
        }
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    }

    #[test]
    fn untracked_custom_transport_cannot_clear_queue_rejection_or_send() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let closed = client::Client::from_sender(tx);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let local = client::Client::from_sender(tx);
        let mut d = ready();
        let target = Friend(2);
        assert!(!d.queue_send(1, target, true, false, &closed));
        assert!(d.not_sent(target));
        d.select(Some(target));
        d.render_connected(target, true);
        assert!(!d.queue_send(1, target, true, false, &local));
        assert!(d.not_sent(target));
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
        d.request(target);
        assert!(!d.queue_send(1, target, true, false, &local));
        assert!(d.not_sent(target));
        assert_eq!(d.text, "  你好 A  ");
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    }

    #[test]
    fn rejected_draft_warning_never_moves_to_another_room_or_new_text_after_clear() {
        let room = Group(8, 3);
        let other = Group(8, 4);
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(room));
        d.text = "测试草稿".into();
        d.rejected = true;
        d.suspend(2);
        d.render_connected(room, false);
        assert!(d.not_sent(room));
        d.select(Some(other));
        d.text = "另一个频道".into();
        assert!(!d.not_sent(other) && !d.not_sent(room));
        d.select(Some(room));
        assert!(d.not_sent(room));
        d.text.clear();
        d.render_connected(room, true);
        d.text = "新草稿".into();
        assert!(!d.not_sent(room));
    }

    #[test]
    fn valid_explicit_submit_only_once() {
        let mut d = ready();
        assert!(!d.bind(1));
        d.request(Friend(2));
        assert!(matches!(d.take_send(1, Friend(2), true, false),
            Some((client::Command::SendMessage { to: 2, text }, original)) if text == "你好 A" && original == "  你好 A  "));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert!(!d.has(Friend(2)));
        d.select(Some(Group(4, 2)));
        d.text = "test".into();
        d.request(Group(4, 2));
        assert!(d.take_send(1, Group(4, 2), true, false).is_none());
        d.rendered(Group(4, 2));
        d.request(Group(4, 2));
        assert!(matches!(d.take_send(1, Group(4, 2), true, false),
            Some((client::Command::SendGroupMessage { group_id: 4, chat_id: 2, text }, _)) if text == "test"));
    }

    #[test]
    fn long_multiline_submit_reuses_confirmed_text_and_preserves_original() {
        let mut d = Drafts::default();
        d.bind(1);
        let target = Group(2, 4);
        d.select(Some(target));
        d.text = "第一行🙂\n第二行".repeat(512);
        d.render_connected(target, true);
        d.request(target);
        let field = d.text.as_ptr();
        let confirmed = d.pending.as_ref().unwrap().1.as_ptr();
        let (client::Command::SendGroupMessage { text, .. }, original) =
            d.take_send(1, target, true, false).unwrap() else { panic!("expected a group command") };
        assert_eq!(original.as_ptr(), field);
        assert_eq!(text.as_ptr(), confirmed);
        assert_eq!(text, original);
        assert!(d.text.is_empty());
        assert!(d.take_send(1, target, true, false).is_none());
    }

    #[test]
    fn no_delayed_dispatch_or_whitespace_draft() {
        let mut d = ready();
        let original = d.text.clone();
        assert!(d.pending.is_some());
        // Leaving the editor is a real boundary, even when returning to the
        // same peer. A redundant same-peer render is not a navigation event.
        assert!(d.try_select(None));
        assert!(d.has(Friend(2)));
        assert!(d.try_select(Some(Friend(2))));
        d.rendered(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert_eq!(d.text, original);
        d.text = " \n ".into();
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        d.select(None);
        assert!(!d.has(Friend(2)));
    }

    #[test]
    fn navigation_matrix_never_retargets_an_in_flight_command() {
        let targets = [Friend(2), Friend(3), Group(2, 2), Group(2, 3), Group(3, 2)];
        for from in targets {
            for to in targets {
                let mut d = Drafts::default();
                d.bind(7);
                d.select(Some(to));
                d.text = "A".into();
                d.select(Some(from));
                d.text = "B".into();
                d.rendered(from);
                d.request(from);
                assert!(d.pending.is_some());
                if from == to {
                    // Revisit through the actual close/back boundary, not
                    // the ordinary same-target selection on every render.
                    assert!(d.try_select(None));
                    assert!(d.has(from));
                }
                assert!(d.try_select(Some(to)));
                d.rendered(to);
                assert!(d.take_send(7, to, true, false).is_none());
                assert!(d.has(from));
                assert_eq!(d.text, if from == to { "B" } else { "A" });
            }
        }
    }

    #[test]
    fn chinese_candidates_survive_back_without_moving_preedit_or_confirmation() {
        use super::super::{osk, pinyin::Pinyin};
        let mut keyboard = osk::OskState::default();
        let mut ime = Pinyin::default();
        let mut d = Drafts::default();
        d.bind(1);
        let (a, b) = (Friend(2), Friend(3));
        d.select(Some(a));
        d.text = "甲🎮乙".into();
        keyboard.sync_target(egui::Id::unique(("bp-osk-chat", a)), &d.text);
        keyboard.caret = 1;
        for ch in "nihaoyouxi".chars() {
            assert!(ime.push(ch));
        }
        for ch in ime.commit(0).unwrap().chars() {
            let edit = osk::apply_overlay_action(&mut keyboard, &mut d.text, osk::OverlayAction::Char(ch), None, false);
            assert!(edit.changed && !edit.submitted);
        }
        assert_eq!((&*d.text, keyboard.caret, ime.preedit()), ("甲你好🎮乙", 3, "youxi"));
        d.rendered(a);
        d.request(a);
        assert!(d.take_send(1, a, true, !ime.is_empty()).is_none());
        ime.clear();
        d.select(None);
        d.select(Some(b));
        assert!(d.text.is_empty());
        keyboard.sync_target(egui::Id::unique(("bp-osk-chat", b)), &d.text);
        assert_eq!(keyboard.caret, 0);
        assert!(osk::insert_text_at_caret(&mut keyboard, &mut d.text, "好友乙", None, false));
        d.request(b);
        d.select(None);
        d.select(Some(a));
        keyboard.sync_target(egui::Id::unique(("bp-osk-chat", a)), &d.text);
        assert_eq!(keyboard.caret, 5);
        assert!(osk::insert_text_at_caret(&mut keyboard, &mut d.text, "游戏", None, false));
        assert_eq!(d.text, "甲你好🎮乙游戏");
        d.rendered(a);
        assert!(d.take_send(1, a, true, false).is_none());
        d.select(Some(b));
        assert_eq!(d.text, "好友乙");
        d.select(None);
        assert!(d.bind(0));
        d.bind(9);
        for target in [a, b] {
            d.select(Some(target));
            assert!(d.text.is_empty() && !d.has(target));
        }
    }

    #[test]
    fn physical_editor_requires_the_same_visible_text_room_and_owner() {
        let mut state = client::State::default();
        state.steam_id = 1;
        let mut d = ready();
        assert!(d.accepts_editor_input(&state));
        d.select(Some(Group(3, 4)));
        assert!(!d.accepts_editor_input(&state));
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        });
        assert!(d.accepts_editor_input(&state));
        // An exact group ID and only one matching text channel are required
        // for the same captured draft, including picker insert/caret edits.
        state.chat_groups.get_mut(&3).unwrap().rooms.push(model::ChatRoomChannel {
            id: 4, voice_allowed: true, ..Default::default()
        });
        assert!(!d.accepts_picker_owner(&state));
        assert!(!d.accepts_editor_input(&state));
        state.chat_groups.get_mut(&3).unwrap().rooms[1].voice_allowed = false;
        assert!(!d.accepts_picker_owner(&state));
        state.chat_groups.get_mut(&3).unwrap().rooms.pop();
        state.chat_groups.get_mut(&3).unwrap().id = 6;
        assert!(!d.accepts_picker_owner(&state));
        state.chat_groups.get_mut(&3).unwrap().id = 3;
        assert!(d.accepts_picker_owner(&state));
        state.chat_groups.get_mut(&3).unwrap().rooms[0].voice_allowed = true;
        assert!(!d.accepts_editor_input(&state));
        d.suspend(0);
        state.chat_groups.get_mut(&3).unwrap().rooms[0].voice_allowed = false;
        assert!(!d.accepts_editor_input(&state));
        assert_eq!(d.resume(), Some(0));
        assert!(d.accepts_editor_input(&state));
        state.steam_id = 2;
        assert!(!d.accepts_editor_input(&state));
    }

    #[test]
    fn unavailable_room_preserves_long_chinese_draft_and_discards_hidden_input() {
        let room = Group(8, 9);
        let draft = "  第一行🌙\n第二行  ".repeat(256);
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(room));
        d.text = draft.clone();
        d.request(room);
        d.suspend(5);
        assert!(d.has(room) && d.text.is_empty());
        d.select(Some(room));
        d.text.push_str("误输入");
        d.suspend(0);
        d.text.push_str("仍未显示");
        d.request(room);
        d.render_connected(room, true);
        assert_eq!(d.resume(), Some(5));
        assert_eq!(d.text, draft);
        assert!(d.take_send(1, room, true, false).is_none());
        d.suspend(5);
        d.select(Some(Friend(3)));
        assert!(d.text.is_empty());
        d.select(Some(room));
        assert_eq!(d.text, draft);
        d.suspend(5);
        assert!(d.bind(2));
        assert_eq!(d.resume(), None);
        assert!(!d.has(room) && d.text.is_empty());
    }

    #[test]
    fn m46j_locked_clear_survives_close_reopen_and_reconnect() {
        let temp = tempfile::tempdir().unwrap();
        let room = Group(2, 3);
        let same_room_number = Group(9, 3);
        let mut session = Drafts::default();
        session.bind(11);
        let mut seed = DraftDisk::at(temp.path(), 11).unwrap();
        let mut other_owner = DraftDisk::at(temp.path(), 22).unwrap();
        assert!(seed.open(room).is_empty());
        seed.checkpoint(room, "原 👩🏽‍🚀 e\u{301}", true).unwrap();
        assert!(seed.open(same_room_number).is_empty());
        seed.checkpoint(same_room_number, "同名房间", true).unwrap();
        assert!(other_owner.open(room).is_empty());
        other_owner.checkpoint(room, "另一账号 👋", true).unwrap();
        session.disk = Some(DraftDisk::at(temp.path(), 11).unwrap());
        assert!(session.try_select(Some(room)));
        assert_eq!(session.text, "原 👩🏽‍🚀 e\u{301}");
        session.render_connected(room, true);
        let mut late = DraftDisk::at(temp.path(), 11).unwrap();
        assert_eq!(late.open(room), "原 👩🏽‍🚀 e\u{301}");

        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(seed.dir.join("checkpoint.lock")).unwrap();
        lock.try_lock().unwrap();
        session.text.clear();
        session.render_connected(room, false);
        assert!(session.try_select(None)); // close the chat, not the process
        assert!(session.try_select(Some(same_room_number)));
        assert_eq!(session.text, "同名房间");
        assert!(session.try_select(Some(room)));
        assert!(session.text.is_empty(), "reopen resurrected the explicitly cleared draft");
        assert!(!session.has(room));
        assert_eq!(session.draft_problem(room), Some(DraftProblem::CheckpointUnavailable));
        assert_eq!(seed.read(room).unwrap(), "原 👩🏽‍🚀 e\u{301}");
        drop(lock);

        session.render_connected(room, true);
        assert!(session.text.is_empty() && !session.has(room));
        assert_eq!(session.draft_problem(room), None);
        assert_eq!(late.checkpoint(room, "延迟写回", true).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists);
        assert!(seed.read(room).unwrap().is_empty());
        assert_eq!(seed.read(same_room_number).unwrap(), "同名房间");
        assert_eq!(other_owner.read(room).unwrap(), "另一账号 👋");
    }


    #[test]
    fn m48h_unreadable_reopen_keeps_parked_clear_until_readable_cas() {
        let temp = tempfile::tempdir().unwrap();
        let dm = Friend(3);
        let room = Group(2, 3);
        for (owner, changed) in [(11, false), (22, true)] {
            let mut session = Drafts::default();
            session.bind(owner);
            let mut seed = DraftDisk::at(temp.path(), owner).unwrap();
            seed.open(room);
            seed.checkpoint(room, "old room e\u{301}", true).unwrap();
            seed.open(dm);
            seed.checkpoint(dm, "private to dm", true).unwrap();
            session.disk = Some(DraftDisk::at(temp.path(), owner).unwrap());
            assert!(session.try_select(Some(room)));
            assert_eq!(session.text, "old room e\u{301}");

            let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
                .open(seed.dir.join("checkpoint.lock")).unwrap();
            lock.try_lock().unwrap();
            session.text.clear();
            session.cancel_confirmation();
            session.render_connected(room, false);
            assert!(session.try_select(Some(dm)));
            assert_eq!(session.text, "private to dm");
            drop(lock);

            // Corrupt only this synthetic room checkpoint. The earlier readable
            // value is still the sole witness of what the user actually cleared.
            let room_path = seed.file(room);
            std::fs::write(&room_path, [0xff]).unwrap();
            assert!(session.try_select(Some(room)));
            assert!(session.text.is_empty());
            assert_eq!(session.draft_problem(room), Some(DraftProblem::CheckpointUnavailable));
            assert!(session.exit_blocked(), "an unreadable reopen must not make a pending clear safe to exit");
            assert_eq!(std::fs::read(&room_path).unwrap(), [0xff]);
            assert!(session.try_select(Some(dm)));
            assert_eq!(session.text, "private to dm");
            assert!(session.exit_blocked(), "a second navigation must still park the pending clear");

            let readable = if changed { "newer peer edit" } else { "old room e\u{301}" };
            std::fs::write(&room_path, readable).unwrap();
            assert!(session.try_select(Some(room)));
            assert!(session.text.is_empty(), "a recovered checkpoint must not undo a local clear");
            session.render_connected(room, true);
            assert_eq!(seed.read(dm).unwrap(), "private to dm");
            if changed {
                assert_eq!(session.draft_problem(room), Some(DraftProblem::CheckpointConflict));
                assert_eq!(seed.read(room).unwrap(), readable);
                assert!(session.exit_blocked());
            } else {
                assert_eq!(session.draft_problem(room), None);
                assert!(seed.read(room).unwrap().is_empty());
                assert!(!session.exit_blocked());
            }
        }
    }

    #[test]
    fn m46j_pending_clear_counts_at_exit_without_deleting_a_newer_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let room = Group(2, 3);
        let mut session = Drafts::default();
        session.bind(11);
        let mut peer = DraftDisk::at(temp.path(), 11).unwrap();
        peer.open(room);
        peer.checkpoint(room, "已保存 👋", true).unwrap();
        session.disk = Some(DraftDisk::at(temp.path(), 11).unwrap());
        assert!(session.try_select(Some(room)));
        session.text.clear();
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(peer.dir.join("checkpoint.lock")).unwrap();
        lock.try_lock().unwrap();
        assert!(session.exit_blocked(), "failed clear must not be discarded silently by exit");
        assert!(session.try_select(None));
        assert!(session.exit_blocked(), "parked clear still needs recovery");
        drop(lock);

        peer.checkpoint(room, "来自另一编辑面的新草稿", true).unwrap();
        assert!(session.try_select(Some(room)));
        assert!(session.text.is_empty());
        session.render_connected(room, true);
        assert_eq!(session.draft_problem(room), Some(DraftProblem::CheckpointConflict));
        assert_eq!(peer.read(room).unwrap(), "来自另一编辑面的新草稿");
        assert!(session.exit_blocked());
    }

    #[test]
    fn m46j_unconfirmed_clear_respects_the_park_limit_without_trapping_a_confirmed_clear() {
        let temp = tempfile::tempdir().unwrap();
        let room = Group(2, 3);
        let mut seed = DraftDisk::at(temp.path(), 11).unwrap();
        seed.open(room);
        seed.checkpoint(room, "仍在磁盘的草稿", true).unwrap();

        let mut session = Drafts::default();
        session.bind(11);
        session.disk = Some(DraftDisk::at(temp.path(), 11).unwrap());
        for id in 1..=PARKED as u64 {
            assert!(session.try_select(Some(Friend(id))));
            session.text = format!("停车草稿{id}");
        }
        assert!(session.try_select(Some(room)));
        assert_eq!(session.saved.len(), PARKED);
        assert_eq!(session.text, "仍在磁盘的草稿");

        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(seed.dir.join("checkpoint.lock")).unwrap();
        lock.try_lock().unwrap();
        session.text.clear();
        assert!(!session.try_select(None));
        assert_eq!(session.target, Some(room));
        assert!(session.text.is_empty());
        assert_eq!(session.saved.len(), PARKED);
        drop(lock);

        assert!(session.try_select(None));
        assert_eq!(session.saved.len(), PARKED);
        assert!(seed.read(room).unwrap().is_empty());
    }

    #[test]
    fn wave3_opt_in_recovery_is_account_room_scoped_and_never_restores_a_send() {
        let temp = tempfile::tempdir().unwrap();
        let a = Friend(2);
        let b = Group(2, 2);
        let mut first = DraftDisk::at(temp.path(), 1).unwrap();
        assert!(first.open(a).is_empty());
        first.checkpoint(a, "中文 draft", true).unwrap();
        let mut second = DraftDisk::at(temp.path(), 1).unwrap();
        assert_eq!(second.open(a), "中文 draft");
        first.checkpoint(a, "new edit", true).unwrap();
        assert!(second.checkpoint(a, "stale", true).is_err());
        assert_eq!(second.open(a), "new edit");
        assert!(second.open(b).is_empty());
        assert!(DraftDisk::at(temp.path(), 9).unwrap().open(a).is_empty());
        let mut session = Drafts::default();
        session.bind(1);
        session.disk = Some(DraftDisk::at(temp.path(), 1).unwrap());
        session.select(Some(a));
        assert_eq!(session.text, "new edit");
        assert!(session.take_send(1, a, true, false).is_none());
        session.select(Some(b));
        let _ = first.open(a);
        first.checkpoint(a, "other surface", true).unwrap();
        session.select(Some(a));
        assert_eq!(session.text, "other surface");
        session.text.clear();
        session.select(None);
        assert!(first.open(a).is_empty());
    }

    #[test]
    fn wave24_switch_retires_opt_in_recovery_without_deleting_files_or_another_owners_draft() {
        let temp = tempfile::tempdir().unwrap();
        let room = Group(2, 3);
        let mut first = DraftDisk::at(temp.path(), 11).unwrap();
        first.open(room);
        first.checkpoint(room, "old private fixture", true).unwrap();
        let old_file = first.file(room);
        let mut other = DraftDisk::at(temp.path(), 22).unwrap();
        other.open(room);
        other.checkpoint(room, "other owner", true).unwrap();
        let mut d = Drafts::default();
        d.bind(11);
        d.disk = Some(DraftDisk::at(temp.path(), 11).unwrap());
        d.select(Some(room));
        assert_eq!(d.text, "old private fixture");
        d.render_connected(room, true);
        d.request(room);
        assert!(d.bind(22));
        assert!(d.text.is_empty() && d.saved.is_empty() && d.pending.is_none());
        assert!(old_file.is_file()); // no removal or recursive cleanup
        let mut fresh = DraftDisk::at(temp.path(), 11).unwrap();
        assert!(fresh.open(room).is_empty());
        assert!(first.checkpoint(room, "stale writer", true).is_err());
        fresh.checkpoint(room, "new edit", true).unwrap();
        first.retire().unwrap(); // delayed old window cannot invalidate the new generation
        assert_eq!(DraftDisk::at(temp.path(), 11).unwrap().open(room), "new edit");
        assert_eq!(other.open(room), "other owner");
    }

    #[test]
    fn wave24_locked_or_corrupt_recovery_never_revives_a_draft_implicitly() {
        let temp = tempfile::tempdir().unwrap();
        let disk = DraftDisk::at(temp.path(), 9).unwrap();
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(disk.dir.join("checkpoint.lock")).unwrap();
        lock.try_lock().unwrap();
        let mut session = Drafts::default();
        session.bind(9);
        session.disk = Some(disk);
        assert!(session.bind(0));
        session.bind(0);
        assert!(session.blocked_recovery.contains(&9));
        session.bind(9);
        assert!(session.disk.is_none() && session.text.is_empty());
        drop(lock);
        let disk = DraftDisk::at(temp.path(), 9).unwrap();
        std::fs::write(disk.dir.join("generation-v1"), "broken").unwrap();
        assert!(DraftDisk::at(temp.path(), 9).is_err());
    }

    #[test]
    fn w44_multiline_picker_switch_never_reuses_the_previous_conversation_confirmation() {
        let owner = 71;
        let friend = Friend(20);
        let group = Group(3, 9);
        for (before, after) in [(friend, group), (group, friend)] {
            // No account binding, recovery directory, client or transport.
            let mut d = Drafts { owner, ..Default::default() };
            let old_text = "第一行\n第二行 😀";
            let new_text = "另一个会话\n多行草稿";
            d.select(Some(before));
            d.text = old_text.into();
            d.rendered(before);
            d.request(before);
            assert!(d.pending.is_some());

            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                d.select(Some(after));
                d.text = new_text.into();
                d.rendered(after);
                assert!(d.pending.is_none());
                d.observe_emoticon_input(ui.ctx()); // Signed C45's whole-tray witness.
                d.request(before); // Late old A release.
                d.request(after); // Same input is still owned by the picker.
                assert!(d.take_send(owner, before, true, false).is_none());
                assert!(d.take_send(owner, after, true, false).is_none());
                assert_eq!(d.text, new_text);
            });
            // Consume the font atlas even for an input-only fixture.
            textures.finish(&mut output);
            d.select(Some(before));
            d.rendered(before);
            assert!(d.take_send(owner, before, true, false).is_none());
            assert_eq!(d.text, old_text);
        }
    }


    #[test]
    fn w11_seventeenth_draft_refuses_eviction_and_existing_room_can_be_revisited() {
        let mut d = ready();
        let last = Friend(9 + PARKED as u64);
        for id in 10..=9 + PARKED as u64 {
            assert!(d.try_select(Some(Friend(id))));
            d.text = format!("draft-{id}");
        }
        assert!(!d.try_select(None));
        assert_eq!(d.saved.len(), PARKED);
        assert!(d.has(Friend(2)) && d.has(last));
        assert_eq!(d.draft_problem(last), Some(DraftProblem::Capacity));
        assert!(d.exit_blocked());
        assert!(d.try_select(Some(Friend(2))));
        assert_eq!(d.text, "  你好 A  ");
        assert!(d.has(last));
    }

    #[test]
    fn w11_legacy_navigation_cannot_expose_the_full_cache_draft_to_a_different_room() {
        let mut d = ready();
        let current = Friend(9 + PARKED as u64);
        for id in 10..=9 + PARKED as u64 {
            assert!(d.try_select(Some(Friend(id))));
            d.text = "retain current".into();
        }
        let other = Group(55, 44);
        d.select(Some(other)); // old router may already have changed the page
        assert!(d.text.is_empty());
        assert!(d.has(current) && !d.has(other));
        assert!(!d.observe_visible_target(other));
        d.render_connected(other, true);
        d.request(other);
        assert!(d.take_send(1, other, true, false).is_none());
        assert!(d.observe_visible_target(current));
        assert!(d.resume().is_some());
        assert_eq!(d.text, "retain current");
    }

    #[test]
    fn w11_explicit_restore_is_scoped_single_use_and_never_overwrites_newer_text() {
        let mut d = ready();
        let target = Friend(2);
        let key = d.key(target);
        d.tracked.push(TrackedSend {
            key, id: 42, original: "旧稿\n🙂".into(),
            status: SendStatus::Unconfirmed, receipt: None,
        });
        assert_eq!(d.restore_offer(target), Some((42, false)));
        assert!(!d.restore_unconfirmed(1, target, 42));
        assert_eq!(d.text, "  你好 A  ");
        d.text.clear();
        assert!(!d.restore_unconfirmed(9, target, 42));
        assert!(!d.restore_unconfirmed(1, Group(2, 2), 42));
        assert!(!d.restore_unconfirmed(1, target, 43));
        assert!(d.restore_unconfirmed(1, target, 42));
        assert_eq!(d.text, "旧稿\n🙂");
        assert!(d.take_send(1, target, true, false).is_none());
        assert!(!d.restore_unconfirmed(1, target, 42));
        d.tracked.push(TrackedSend {
            key, id: 44, original: String::new(), status: SendStatus::Accepted, receipt: None,
        });
        assert_eq!(d.delivery_status(target, true), Some(SendStatus::Accepted));
        d.bind(9);
        d.select(Some(target));
        assert_eq!(d.delivery_status(target, true), None);
    }

    #[test]
    fn w11_cas_and_lock_failure_keep_both_real_checkpoints_and_session_edits() {
        let temp = tempfile::tempdir().unwrap();
        let target = Friend(2);
        let mut d = ready();
        let mut first = DraftDisk::at(temp.path(), 1).unwrap();
        first.open(target);
        d.disk = Some(first);
        d.text = "local".into();
        d.checkpoint(true);
        let mut second = DraftDisk::at(temp.path(), 1).unwrap();
        assert_eq!(second.open(target), "local");
        second.checkpoint(target, "other editor", true).unwrap();
        d.text = "new unsaved local".into();
        d.checkpoint(true);
        assert_eq!(d.draft_problem(target), Some(DraftProblem::CheckpointConflict));
        assert_eq!(d.text, "new unsaved local");
        assert_eq!(second.open(target), "other editor");
        assert!(d.exit_blocked());
        assert!(d.try_select(Some(Friend(3))));
        assert!(d.try_select(Some(target)));
        assert_eq!(d.text, "new unsaved local");
        assert_eq!(d.draft_problem(target), Some(DraftProblem::CheckpointConflict));

        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(second.dir.join("checkpoint.lock")).unwrap();
        lock.try_lock().unwrap();
        d.checkpoint(true);
        assert_eq!(d.draft_problem(target), Some(DraftProblem::CheckpointUnavailable));
        assert_eq!(d.text, "new unsaved local");
        assert_eq!(second.open(target), "other editor");
    }

    #[test]
    fn read_requires_visible_tail_and_current_history() {
        assert!(caught_up(true, 0.5, Some(20), 20));
        assert!(!caught_up(true, 10.0, Some(20), 20));
        assert!(!caught_up(true, -10.0, Some(20), 20));
        assert!(!caught_up(true, f32::NAN, Some(20), 20));
        assert!(!caught_up(true, f32::INFINITY, Some(20), 20));
        assert!(!caught_up(false, 0.0, Some(20), 20));
        assert!(!caught_up(true, 0.0, None, 0));
        assert!(!caught_up(true, 0.0, Some(19), 20));
    }

    #[test]
    fn oversized_and_control_char_drafts_are_sanitized_and_clamped_safely() {
        let mut d = Drafts::default();
        d.bind(1);
        let target = Friend(2);
        d.select(Some(target));

        // Control chars and bidi overrides are stripped; CRLF/CR normalize to LF.
        d.text = "hi\0\x07\x1b\u{202E}there\r\nline2\rline3\t!".into();
        d.render_connected(target, true);
        assert_eq!(d.text, "hithere\nline2\nline3\t!");

        // Control-only draft is treated as empty and never parked or sent.
        d.text = "\0\x07\x1b\u{FEFF}\u{202E}   ".into();
        assert!(!d.has(target));
        d.request(target);
        assert!(d.take_send(1, target, true, false).is_none());
        d.select(Some(Friend(3)));
        assert!(!d.has(target));

        // Oversized multibyte UTF-8 draft is clamped to MAX_DRAFT_CHARS without panic.
        let oversized = "你好🌙".repeat(MAX_DRAFT_CHARS);
        d.select(Some(target));
        d.text = oversized;
        d.render_connected(target, true);
        assert_eq!(d.text.chars().count(), MAX_DRAFT_CHARS);
        d.request(target);
        let (client::Command::SendMessage { to, text }, original) =
            d.take_send(1, target, true, false).expect("clamped message should send") else {
                panic!("expected SendMessage");
            };
        assert_eq!(to, 2);
        assert_eq!(text.chars().count(), MAX_DRAFT_CHARS);
        assert_eq!(original.chars().count(), MAX_DRAFT_CHARS);
    }

    #[test]
    fn w52_chat_budget_retains_only_complete_composer_clusters() {
        for cluster in ["e\u{301}", "か\u{3099}", "甲\u{302a}", "🇨🇳", "💪🏽", "👩🏽‍💻"] {
            let width = cluster.chars().count();
            for kept in 1..width {
                let prefix = "甲".repeat(MAX_DRAFT_CHARS - kept);
                let raw = format!("{prefix}\0{cluster}余");
                assert_eq!(sanitize_draft(&raw).as_ref(), prefix.as_str(), "{cluster:?}, {kept}");
                assert_eq!(normalized_draft_caret(&raw, raw.chars().count()), MAX_DRAFT_CHARS - kept);
            }
            let exact = format!("{}{cluster}", "甲".repeat(MAX_DRAFT_CHARS - width));
            assert_eq!(sanitize_draft(&exact).as_ref(), exact.as_str());
            assert_eq!(sanitize_draft(&format!("{exact}\0余")).as_ref(), exact.as_str());
        }
    }

    #[test]
    fn m43q_chat_black_bird_keeps_one_edit_boundary_across_paste_backspace_and_room_switch() {
        use super::super::osk::{OskState, edit_chat_physical};
        use egui::{Event, Id, Key, Modifiers};

        const BIRD: &str = "\u{1f426}\u{200d}\u{2b1b}";
        let dm = Friend(2);
        let room = Group(3, 4);
        let mut d = Drafts::default();
        d.bind(1);
        assert!(d.try_select(Some(dm)));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut osk = OskState::default();
        let editor = |target| Id::unique(("bp-osk-chat", target));
        let mut edit = |d: &mut Drafts, osk: &mut OskState, target, event| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                events: vec![event],
                ..Default::default()
            }, |ui| {
                result = Some(edit_chat_physical(osk, &mut d.text, ui.ctx(), false, target));
            });
            textures.finish(&mut out);
            result.unwrap()
        };

        let full_prefix = "甲".repeat(MAX_DRAFT_CHARS - 2);
        let raw = format!("{full_prefix}{BIRD}余");
        assert_eq!(sanitize_draft(&raw).as_ref(), full_prefix);
        assert_eq!(normalized_draft_caret(&raw, raw.chars().count()), MAX_DRAFT_CHARS - 2);
        assert_eq!(crate::builtin::chat_render::chat_token_len(BIRD), Some(BIRD.len()));

        // Only two scalar slots are free, with the existing suffix to the right.
        let tight_prefix = "甲".repeat(MAX_DRAFT_CHARS - 3);
        let tight = format!("{tight_prefix}乙");
        d.text = tight.clone();
        osk.sync_target(editor(dm), &d.text);
        osk.caret = MAX_DRAFT_CHARS - 3;
        assert_eq!(edit(&mut d, &mut osk, dm, Event::Paste(BIRD.into())), (false, 0));
        assert_eq!(d.text, tight);
        assert_eq!(osk.caret, MAX_DRAFT_CHARS - 3);

        // Exactly three scalars are now available. The pasted overflow must
        // leave the renderer-visible sequence and the existing suffix intact.
        let prefix = "甲".repeat(MAX_DRAFT_CHARS - 4);
        d.text = format!("{prefix}乙");
        osk.sync_target(editor(dm), &d.text);
        osk.caret = MAX_DRAFT_CHARS - 4;
        assert_eq!(edit(&mut d, &mut osk, dm, Event::Paste(format!("{BIRD}余"))), (true, 0));
        let composed = format!("{prefix}{BIRD}乙");
        assert_eq!(d.text, composed);
        assert_eq!(osk.caret, MAX_DRAFT_CHARS - 1);
        d.render_connected(dm, true);
        d.remember_caret(dm, osk.caret);

        assert!(d.try_select(Some(room)));
        assert!(d.text.is_empty());
        osk.sync_target(editor(room), &d.text);
        assert_eq!(edit(&mut d, &mut osk, room, Event::Text("新频道e\u{301}".into())), (true, 0));
        d.render_connected(room, true);
        d.remember_caret(room, 4); // inside e + combining acute, not a valid stop
        assert!(d.try_select(Some(dm)));
        assert_eq!(d.text, composed);
        osk.sync_target(editor(dm), &d.text);
        osk.caret = d.composer_caret(dm);
        assert_eq!(osk.caret, MAX_DRAFT_CHARS - 1);
        let backspace = Event::Key { key: Key::Backspace, physical_key: None,
            pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(edit(&mut d, &mut osk, dm, backspace), (true, 0));
        assert_eq!(d.text, format!("{prefix}乙"));
        assert_eq!(osk.caret, MAX_DRAFT_CHARS - 4);
        assert!(d.try_select(Some(room)));
        assert_eq!(d.text, "新频道e\u{301}");
        assert_eq!(d.composer_caret(room), 5);
    }

    #[test]
    fn w52_over_budget_edit_cannot_revive_a_same_text_confirmation() {
        let target = Group(2, 2);
        let mut d = Drafts { owner: 1, ..Default::default() };
        d.select(Some(target));
        let exact = "甲".repeat(MAX_DRAFT_CHARS);
        d.text = exact.clone();
        d.render_connected(target, true);
        d.request(target);
        assert!(d.pending.is_some());
        d.text.push('乙');
        d.render_connected(target, true);
        assert_eq!(d.text, exact);
        assert!(d.take_send(1, target, true, false).is_none());

        // Only a new press after the edit could arm this text.
        d.request(target);
        assert!(d.pending.is_some());
    }

    #[test]
    fn w52_discarded_overflow_cannot_take_a_draft_parking_slot() {
        let mut d = Drafts { owner: 1, ..Default::default() };
        d.select(Some(Friend(2)));
        for dest in 3..=2 + PARKED as u64 {
            d.text = format!("保留{dest}");
            assert!(d.try_select(Some(Friend(dest))));
        }
        let full_cache_room = Friend(2 + PARKED as u64);
        assert_eq!(d.saved.len(), PARKED);
        d.text = format!("{}中", " ".repeat(MAX_DRAFT_CHARS));
        assert_eq!(d.draft_problem(full_cache_room), None);
        assert!(d.try_select(Some(Group(2, 2))));
        assert!(d.text.is_empty() && !d.has(full_cache_room));
        assert_eq!(d.saved.len(), PARKED);

        assert!(d.try_select(Some(Friend(2))));
        assert_eq!(d.text, "保留3");
    }

    #[test]
    fn w52_overflow_caret_clear_and_recovery_stay_in_the_exact_draft_scope() {
        let friend = Friend(2);
        let channel = Group(2, 2);
        let mut d = Drafts::default();
        d.bind(1); // Unit test only: the opt-in store is disabled in tests.
        d.select(Some(friend));
        let prefix = "甲".repeat(MAX_DRAFT_CHARS - 1);
        let raw = format!("{prefix}e\u{301}余");
        d.text = raw.clone();
        d.suspend(raw.chars().count());
        assert_eq!(d.resume(), Some(MAX_DRAFT_CHARS - 1));
        assert_eq!(d.text, prefix);
        d.text = raw.clone();
        d.remember_caret(friend, raw.chars().count());

        assert!(d.try_select(Some(channel)));
        assert!(d.text.is_empty());
        d.text = "频道草稿".into();
        assert!(d.try_select(Some(friend)));
        assert_eq!(d.text, prefix);
        assert_eq!(d.composer_caret(friend), MAX_DRAFT_CHARS - 1);
        d.text.clear();
        d.render_connected(friend, true);
        assert!(d.try_select(Some(channel)));
        assert_eq!(d.text, "频道草稿");
        assert!(d.try_select(Some(friend)));
        assert!(d.text.is_empty() && !d.has(friend));

        assert!(d.bind(9));
        assert!(d.try_select(Some(channel)));
        assert!(d.text.is_empty());
        assert!(d.bind(1));
        assert!(d.try_select(Some(channel)));
        assert!(d.text.is_empty());
    }

    #[test]
    fn signed_out_state_never_retains_or_accepts_drafts() {
        let mut d = Drafts::default();
        let state = client::State::default();
        d.text = "leaked".into();
        d.select(Some(Friend(2)));
        assert!(d.text.is_empty());
        assert!(!d.has(Friend(2)));
        assert!(!d.accepts_editor_input(&state));
        d.text = "residual".into();
        assert!(!d.bind(0));
        assert!(d.text.is_empty());
        d.bind(7);
        d.select(Some(Friend(2)));
        assert!(d.text.is_empty());
        assert!(!d.has(Friend(2)));
    }
}


#[cfg(test)]
mod quick_chat_regressions {
    use super::*;

    fn fits(text: &str, all: bool, phrase: &str) -> bool {
        quick_phrase_fits(text, ActivityCursor::capture(text, 0, None, all), phrase)
    }

    fn insert(osk: &mut super::super::osk::OskState, text: &mut String,
        caret: usize, all: bool, phrase: &str) -> bool
    {
        let cursor = ActivityCursor::capture(text, caret, None, all);
        insert_quick_phrase(osk, text, cursor, phrase)
    }

    #[test]
    fn quick_phrase_preserves_unicode_and_rejects_partial_or_unsafe_insert() {
        assert!(fits("甲🙂乙", false, "e\u{301}"));
        assert!(!fits("draft", false, "x\u{202e}y"));
        assert!(!fits("draft", false, "x\ny"));
        assert!(!fits("draft", false, " \t "));
        let full = "甲".repeat(MAX_DRAFT_CHARS);
        assert!(!fits(&full, false, "🙂"));
        assert!(fits(&full, true, "🙂"));
        assert!(!fits("", true, &"x".repeat(257)));
        assert!(fits("", true, &"🙂".repeat(256)));
    }

    #[test]
    fn quick_phrase_edit_is_atomic_at_caret_selection_and_capacity() {
        let mut osk = super::super::osk::OskState::default();
        let mut text = "甲🙂乙".to_owned();
        assert!(insert(&mut osk, &mut text, 1, false, "e\u{301}"));
        assert_eq!(text, "甲e\u{301}🙂乙");
        assert_eq!(osk.caret, 3);
        let mut full = "甲".repeat(MAX_DRAFT_CHARS);
        let before = full.clone();
        assert!(!insert(&mut osk, &mut full, 2, false, "🙂"));
        assert_eq!(full, before);
        assert!(insert(&mut osk, &mut full, 2, true, "🙂"));
        assert_eq!(full, "🙂");
        assert!(!osk.selected_all);
        assert_eq!(osk.caret, 1);
    }


    #[test]
    fn quick_chat_multiframe_selection_undo_back_and_target_fence() {
        use super::super::{BigPicture, Page, screens};
        use super::super::osk_prefs::quick_chat::synthetic_snapshot;
        let friend = ChatTarget::Friend(2);
        let channel = ChatTarget::Group(3, 4);
        let mut state = client::State::default();
        state.steam_id = 1;
        state.launch_epoch = 7;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.friends.insert(2, model::Relationship::Friend);
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        });
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Chat(friend));
        bp.drafts.owner = 1;
        bp.drafts.target = Some(friend);
        let text = "甲🙂e\u{301}乙";
        bp.drafts.text = text.into();
        let editor = egui::Id::unique(("bp-osk-chat", friend));
        bp.osk.sync_target(editor, text);
        let cursor = ActivityCursor::capture(text, 1, Some(4), false);
        bp.osk.restore_activity_cursor(text, cursor);
        let set = synthetic_snapshot(1, 1, "好");
        let stale = synthetic_snapshot(1, 2, "不同");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let visit = bp.page_focus_epoch;
        let mut target = friend;
        for step in 0..16 {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                if step == 13 {
                    // Simulate the changed authenticated reader and new field.
                    bp.drafts.target = Some(channel);
                    bp.drafts.text = "新频道".into();
                    bp.osk.sync_target(egui::Id::unique(("bp-osk-chat", channel)), &bp.drafts.text);
                    target = channel;
                }
                bp.drafts.observe_reader(ctx, &state, 10, visit + u64::from(step >= 13), target, true);
                bp.drafts.render_connected(target, true);
                match step {
                    0 => {
                        let live = bp.osk.activity_cursor(editor, text);
                        assert_eq!(bp.drafts.observe_quick_entry_cursor(ctx, &state, target, live, true, false), Some(cursor));
                    }
                    1 => {
                        bp.osk.clear_chat_selection_surface();
                        let live = bp.osk.activity_cursor(editor, text);
                        assert_eq!(live.unwrap().anchor, None);
                        let cursor = bp.drafts.observe_quick_entry_cursor(ctx, &state, target, live, true, true).unwrap();
                        assert_eq!(cursor.anchor, Some(4));
                        // A Pinyin candidate or native preedit owns this opening edge.
                        assert!(!bp.drafts.begin_quick_chat(ctx, &state, target, set.clone(), cursor, true));
                        bp.drafts.system_preedit(true);
                        assert!(!bp.drafts.begin_quick_chat(ctx, &state, target, set.clone(), cursor, false));
                        bp.drafts.system_preedit(false);
                        assert!(bp.drafts.begin_quick_chat(ctx, &state, target, set.clone(), cursor, false));
                        bp.chat_emoticon_picker = true;
                        bp.osk.clear_chat_selection_surface();
                        assert!(!bp.drafts.apply_quick_chat_current(ctx, &state, target, &set, Some(&set), 0, &mut bp.osk));
                    }
                    2 | 6 | 12 => { assert!(bp.drafts.observe_quick_chat(ctx, &state, target, &set)); }
                    3 => {
                        assert!(!bp.drafts.apply_quick_chat_current(ctx, &state, target, &set, Some(&stale), 0, &mut bp.osk));
                        assert!(bp.drafts.apply_quick_chat_current(ctx, &state, target, &set, Some(&set), 0, &mut bp.osk));
                        assert_eq!(bp.drafts.text, "甲好乙");
                        assert_eq!(bp.osk.caret, 2);
                        assert!(bp.osk.chat_selection_range(&bp.drafts.text).is_none());
                        bp.chat_emoticon_picker = false;
                    }
                    5 | 11 => {
                        let saved = bp.osk.activity_cursor(editor, &bp.drafts.text).unwrap();
                        assert!(bp.drafts.begin_quick_chat(ctx, &state, target, set.clone(), saved, false));
                        bp.chat_emoticon_picker = true;
                    }
                    7 => {
                        assert!(bp.drafts.apply_quick_chat_current(ctx, &state, target, &set, Some(&set), 8, &mut bp.osk));
                        assert_eq!(bp.drafts.text, text);
                        assert_eq!(bp.osk.caret, 1);
                        assert_eq!(bp.osk.chat_selection_range(text), Some(1..4));
                        bp.chat_emoticon_picker = false;
                    }
                    8 => {
                        // The first restored paint is still fenced from physical edits.
                        bp.osk.clear_chat_selection_surface();
                        assert!(bp.drafts.retain_quick_chat_cursor(ctx, &state, target, &mut bp.osk, true));
                        assert_eq!(bp.osk.chat_selection_range(text), Some(1..4));
                    }
                    9 => {
                        let saved = bp.osk.activity_cursor(editor, text).unwrap();
                        assert!(bp.drafts.begin_quick_chat(ctx, &state, target, set.clone(), saved, false));
                        bp.chat_emoticon_picker = true;
                        bp.osk.clear_chat_selection_surface();
                        bp.back(10.0);
                        assert_eq!(bp.page(), Page::Chat(friend));
                        assert!(!bp.chat_emoticon_picker);
                        bp.drafts.cancel_quick_chat(ctx, &state, target, &mut bp.osk);
                        assert_eq!(bp.drafts.text, text);
                        assert_eq!(bp.focus.current, Some(screens::chat_input_id()));
                        assert_eq!(bp.osk.chat_selection_range(text), Some(1..4));
                    }
                    10 => {
                        bp.osk.clear_chat_selection_surface();
                        assert!(bp.drafts.retain_quick_chat_cursor(ctx, &state, target, &mut bp.osk, true));
                        assert_eq!(bp.osk.chat_selection_range(text), Some(1..4));
                    }
                    13 | 14 => {
                        assert!(!bp.drafts.apply_quick_chat_current(ctx, &state, target, &set, Some(&set), 0, &mut bp.osk));
                        assert_eq!(bp.drafts.text, "新频道");
                        assert!(!bp.drafts.quick_chat_open());
                    }
                    _ => {}
                }
                if matches!(step, 1 | 2 | 3 | 6 | 7 | 9 | 10 | 11 | 12 | 13) {
                    bp.drafts.request(target);
                    assert!(bp.drafts.take_send(1, target, true, false).is_none());
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn quick_chat_replaces_partial_selection_at_limit_without_truncation() {
        let mut osk = super::super::osk::OskState::default();
        let mut text = "甲".repeat(MAX_DRAFT_CHARS);
        let partial = ActivityCursor::capture(&text, 2, Some(0), false);
        assert!(quick_phrase_fits(&text, partial, "🙂🙂"));
        assert!(!quick_phrase_fits(&text, partial, "🙂🙂🙂"));
        assert!(insert_quick_phrase(&mut osk, &mut text, partial, "🙂🙂"));
        assert!(text.starts_with("🙂🙂甲"));
        assert_eq!(text.chars().count(), MAX_DRAFT_CHARS);
        assert_eq!(osk.caret, 2);
    }

    #[test]
    fn quick_chat_opener_and_release_are_not_selection_edges() {
        let mut armed = None;
        assert!(!quick_neutral_after(&mut armed, 10, true));
        assert!(!quick_neutral_after(&mut armed, 11, true));
        assert!(!quick_neutral_after(&mut armed, 12, false));
        assert!(!quick_neutral_after(&mut armed, 12, true));
        assert!(quick_neutral_after(&mut armed, 13, true));
    }

    #[test]
    fn m28e_pinyin_chat_switch_and_signout_isolate_drafts_and_settle_candidate_reachability() {
        use super::super::{BigPicture, Page};
        let friend = ChatTarget::Friend(2);
        let group = ChatTarget::Group(3, 4);
        let mut state = client::State::default();
        state.steam_id = 1;
        state.launch_epoch = 9;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.friends.insert(2, model::Relationship::Friend);
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        });
        for (origin, other) in [(friend, group), (group, friend)] {
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.drafts.bind(1);
            bp.open(Page::Chat(origin), 1.0);
            bp.chat_for = Some(origin);
            bp.chat_follow = false;
            bp.drafts.select(Some(origin));
            bp.drafts.text = "合成草稿".into();
            bp.osk.sync_target(egui::Id::unique(("bp-osk-chat", origin)), &bp.drafts.text);
            bp.osk.configure_launcher_pinyin(true, false, true);
            bp.chat_keys = true;
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            // Frame 0: establish reader and start Pinyin preedit on origin.
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                fence_composer_input(&mut bp, ui.ctx(), &state, 10, Some(origin));
                bp.drafts.observe_reader(ui.ctx(), &state, 10, bp.page_focus_epoch, origin, true);
                bp.drafts.render_connected(origin, true);
                bp.drafts.system_preedit(true);
            });
            textures.finish(&mut out);
            // Frame 1: switch to other chat while composing; late IME commit must not leak.
            assert!(bp.drafts.try_select(Some(other)));
            bp.stack.push(Page::Chat(other));
            bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
            bp.chat_for = Some(other);
            bp.chat_keys = false;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                events: vec![egui::Event::Ime(egui::ImeEvent::Commit("泄漏".into()))],
                ..Default::default()
            }, |ui| {
                fence_composer_input(&mut bp, ui.ctx(), &state, 10, Some(other));
                assert!(ui.ctx().input(|i| i.events.is_empty()));
                bp.drafts.observe_reader(ui.ctx(), &state, 10, bp.page_focus_epoch, other, true);
                bp.drafts.render_connected(other, true);
                assert!(bp.drafts.text.is_empty());
            });
            textures.finish(&mut out);
            assert!(
                out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.repaint_delay.is_zero()),
                "neutral boundary frame must request settle repaint"
            );
            // Frame 2: settled on other chat -> editor input and candidate bar are reachable.
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                fence_composer_input(&mut bp, ui.ctx(), &state, 10, Some(other));
                bp.drafts.observe_reader(ui.ctx(), &state, 10, bp.page_focus_epoch, other, true);
                bp.drafts.render_connected(other, true);
                assert!(bp.drafts.accepts_editor_input_for(&state, other));
                assert!(!bp.drafts.has(other));
            });
            textures.finish(&mut out);
            // Return to origin: original committed draft is intact, reading mode preserved.
            assert!(bp.drafts.try_select(Some(origin)));
            bp.stack.pop();
            bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
            bp.chat_for = Some(origin);
            assert_eq!(bp.drafts.text, "合成草稿");
            assert!(!bp.chat_follow);
            // Phase loss while on chat page retires OSK preedit even when target filters to None.
            bp.osk.sync_target(egui::Id::unique(("bp-osk-chat", origin)), &bp.drafts.text);
            bp.osk.configure_launcher_pinyin(true, false, true);
            bp.chat_keys = true;
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                fence_composer_input(&mut bp, ui.ctx(), &state, 10, Some(origin));
                state.phase = client::state::Phase::LoggedOut;
                fence_composer_input(&mut bp, ui.ctx(), &state, 10, Some(origin));
                state.phase = client::state::Phase::LoggedIn;
                assert!(!bp.osk.composing());
            });
            textures.finish(&mut out);
        }
    }
}

#[cfg(test)]
mod m55k_draft_target_regression {
    use super::*;
    use ChatTarget::{Friend, Group};

    #[test]
    fn m55k_format_fragments_alone_cannot_arm_or_park_a_send() {
        for target in [Friend(7), Group(7, 7)] {
            let other = if target == Friend(7) { Group(7, 7) } else { Friend(7) };
            let mut d = Drafts::default();
            d.bind(99);
            d.select(Some(target));
            for body in ["", " \t\n", "\u{200d}", "\u{200c}\u{fe0f}",
                " \u{e0067}\u{e007f}\n", "\u{e0101} \u{fe00}"] {
                d.text = body.into();
                d.render_connected(target, true);
                d.request(target);
                assert!(d.pending.is_none(), "format-only body armed: {body:?}");
                assert!(d.take_send(99, target, true, false).is_none());
                assert!(!d.has(target));
                assert!(d.try_select(Some(other)));
                assert!(d.text.is_empty() && !d.has(target));
                assert!(d.try_select(Some(target)));
                assert!(d.text.is_empty());
            }
        }
    }

    #[test]
    fn m55k_complete_emoji_and_joined_text_keep_every_scalar_and_target() {
        for target in [Friend(7), Group(7, 7)] {
            for body in ["\u{1f469}\u{200d}\u{1f4bb}",
                "\u{2764}\u{fe0f}", "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
                "\u{5c71}\u{e0101}", "\u{628}\u{200c}\u{627}", "\u{1f3fb}"] {
                let mut d = Drafts::default();
                d.bind(99);
                d.select(Some(target));
                d.text = body.into();
                d.render_connected(target, true);
                d.request(target);
                let (cmd, original) = d.take_send(99, target, true, false).expect("visible body");
                match (target, cmd) {
                    (Friend(id), client::Command::SendMessage { to, text }) => {
                        assert_eq!(to, id); assert_eq!(text, body);
                    }
                    (Group(group, room), client::Command::SendGroupMessage { group_id, chat_id, text }) => {
                        assert_eq!((group_id, chat_id), (group, room)); assert_eq!(text, body);
                    }
                    _ => panic!("wrong target command"),
                }
                assert_eq!(original, body);
                assert!(d.take_send(99, target, true, false).is_none());
            }
        }
    }

    #[test]
    fn m55k_back_and_late_ime_reconnect_do_not_move_draft_or_old_send() {
        let first = Friend(7);
        // Identical numeric IDs deliberately stress identity, not labels.
        let next = Group(7, 7);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut d = Drafts::default();
        d.bind(99);
        d.select(Some(first));
        let mut scope = ComposerScope {
            owner: 99, target: Some(first), login: 10, epoch: 3, visit: 2,
            wake: composer_wake_epoch(), viewport: egui::ViewportId::ROOT,
            online: true, focused: true, keyboard_open: true, keyboard_epoch: 0,
        };
        let reader = |s: ComposerScope| ReaderView { target: s.target.unwrap(), owner: s.owner,
            login: s.login, epoch: s.epoch, visit: s.visit, online: s.online };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!d.observe_composer_input(ui.ctx(), scope));
            d.wake = Some(ui.ctx().clone());
            d.observe_reader_frame(reader(scope), ui.ctx().cumulative_frame_nr(), false);
            d.text = "\u{4f60}\u{1f469}\u{200d}\u{1f4bb}".into();
            d.render_connected(first, true);
        });
        textures.finish(&mut out);
        let original = d.text.clone();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.observe_composer_input(ui.ctx(), scope);
            d.observe_reader_frame(reader(scope), ui.ctx().cumulative_frame_nr(), false);
            d.render_connected(first, true);
            d.request(first);
            assert!(d.pending.is_some());
            d.system_preedit(true);
            // The caller's real close_osk -> restore_overlay_focus invokes
            // retire_chat_handoff before the next scope observation.
            d.retire_chat_handoff();
            scope.keyboard_open = false;
            scope.keyboard_epoch += 1;
            assert!(d.observe_composer_input(ui.ctx(), scope));
            assert!(d.take_send(99, first, true, false).is_none());
            assert!(d.composer_input.retired_ime);
            assert_eq!(d.text, original);
        });
        textures.finish(&mut out);
        d.tracked.push(TrackedSend { key: d.key(first), id: 44,
            original: "unconfirmed synthetic".into(), status: SendStatus::Unconfirmed, receipt: None });
        assert!(d.try_select(Some(next)));
        scope.target = Some(next); scope.visit += 1; scope.online = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
            d.observe_reader_frame(reader(scope), ui.ctx().cumulative_frame_nr(), false);
            d.text = "\u{1f642}".into();
            d.render_connected(next, false);
            d.request(next);
            assert!(d.pending.is_none());
            assert!(d.restore_offer(next).is_none());
        });
        textures.finish(&mut out);
        scope.online = true;
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![egui::Event::Ime(egui::ImeEvent::Commit("stale".into())),
                egui::Event::Text("stale echo".into())],
            ..Default::default()
        }, |ui| {
            assert!(d.observe_composer_input(ui.ctx(), scope));
            assert!(ui.input(|i| i.events.is_empty()));
            d.observe_reader_frame(reader(scope), ui.ctx().cumulative_frame_nr(), false);
            d.render_connected(next, true);
            d.request(next);
            assert!(d.take_send(99, next, true, false).is_none());
            assert_eq!(d.text, "\u{1f642}");
            assert!(d.restore_offer(next).is_none());
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            d.observe_composer_input(ui.ctx(), scope);
            d.observe_reader_frame(reader(scope), ui.ctx().cumulative_frame_nr(), false);
            d.render_connected(next, true);
            assert!(d.take_send(99, next, true, false).is_none());
            d.request(next);
            assert!(matches!(d.take_send(99, next, true, false),
                Some((client::Command::SendGroupMessage { group_id: 7, chat_id: 7, text }, _))
                if text == "\u{1f642}"));
        });
        textures.finish(&mut out);
        assert!(d.try_select(Some(first)));
        assert_eq!(d.text, original);
        assert_eq!(d.delivery_status(first, true), Some(SendStatus::Unconfirmed));
        assert_eq!(d.restore_offer(first), Some((44, false)));
        assert!(!d.restore_unconfirmed(99, first, 44));
        assert!(d.pending.is_none());
    }
}
