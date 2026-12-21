//! Controller, pointer and keyboard drafts. Session-only by default. Explicit
//! AURORA_SAVE_CHAT_DRAFTS=1 enables user-private, local plaintext recovery
//! of unsent text. Never persist commands, confirmations, credentials or VDF.
use super::{ChatTarget, SteamId};

const PARKED: usize = 16;
const MAX_DRAFT_CHARS: usize = 4096;

fn is_disallowed_control(ch: char) -> bool {
    (ch.is_control() && ch != '\n' && ch != '\t')
        || matches!(ch, '\u{FEFF}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn needs_sanitize(text: &str) -> bool {
    let mut count = 0usize;
    for ch in text.chars() {
        if ch == '\r' || is_disallowed_control(ch) {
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
/// and clamp to `MAX_DRAFT_CHARS` Unicode scalar values without splitting UTF-8.
fn sanitize_draft(text: &str) -> std::borrow::Cow<'_, str> {
    if !needs_sanitize(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len().min(MAX_DRAFT_CHARS.saturating_mul(4)));
    let mut count = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if count >= MAX_DRAFT_CHARS {
            break;
        }
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
            count += 1;
        } else if !is_disallowed_control(ch) {
            out.push(ch);
            count += 1;
        }
    }
    std::borrow::Cow::Owned(out)
}

fn sanitize_in_place(text: &mut String) {
    if let std::borrow::Cow::Owned(clean) = sanitize_draft(text) {
        *text = clean;
    }
}

fn has_visible_content(text: &str) -> bool {
    text.chars().any(|ch| !ch.is_whitespace() && !is_disallowed_control(ch))
}

/// Optional local recovery. A file belongs to one signed-in owner and one target.
/// Two simultaneous editors must not overwrite an unseen newer checkpoint.
struct DraftDisk {
    dir: std::path::PathBuf,
    seen: String,
    checked: Option<std::time::Instant>,
}

impl DraftDisk {
    fn for_owner(owner: SteamId) -> Option<Self> {
        if cfg!(test) || owner == 0 || std::env::var_os("AURORA_SAVE_CHAT_DRAFTS").as_deref()
            != Some(std::ffi::OsStr::new("1")) {
            return None;
        }
        Self::at(&client::store::config_dir(), owner).ok()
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
        Ok(Self { dir, seen: String::new(), checked: None })
    }

    fn file(&self, target: ChatTarget) -> std::path::PathBuf {
        self.dir.join(match target {
            ChatTarget::Friend(id) => format!("friend-{id}.draft"),
            ChatTarget::Group(group, room) => format!("group-{group}-{room}.draft"),
        })
    }

    fn read(&self, target: ChatTarget) -> std::io::Result<String> {
        use std::io::Read as _;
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
        self.seen = self.read(target).unwrap_or_default();
        self.seen.clone()
    }

    fn checkpoint(&mut self, target: ChatTarget, text: &str, force: bool) -> std::io::Result<()> {
        use std::io::Write as _;
        if self.seen == text { return Ok(()); }
        if !force && self.checked.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(1)) {
            return Ok(());
        }
        self.checked = Some(std::time::Instant::now());
        // Never wait on another view while rendering. Navigation/next frame
        // can retry, and a conflict leaves the local edit in session memory.
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
            .open(self.dir.join("checkpoint.lock"))?;
        if lock.try_lock().is_err() { return Err(std::io::ErrorKind::WouldBlock.into()); }
        if self.read(target)? != self.seen { return Err(std::io::ErrorKind::AlreadyExists.into()); }
        if has_visible_content(text) {
            let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
            temp.write_all(sanitize_draft(text).as_bytes())?;
            temp.flush()?;
            temp.persist(self.file(target)).map_err(|e| e.error)?;
            self.seen = sanitize_draft(text).into_owned();
        } else {
            match std::fs::remove_file(self.file(target)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            self.seen.clear();
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Drafts {
    owner: SteamId,
    disk: Option<DraftDisk>,
    target: Option<ChatTarget>,
    pub(super) text: String,
    // A local queue rejection belongs to the editable draft, never to a
    // different room or to a later sign-in. No extra text snapshot is kept.
    rejected: bool,
    saved: Vec<(ChatTarget, String, bool, Option<String>)>,
    // No editor is shown for a missing room. Keep its committed draft
    // separate from the physical input buffer until the room returns.
    suspended: Option<(String, usize)>,
    rendered: Option<ChatTarget>,
    pending: Option<(ChatTarget, String)>,
    system_preedit: bool,
}

impl Drafts {
    /// True when an existing identity lost the view. No old scope or send confirmation is restored.
    pub(super) fn bind(&mut self, owner: SteamId) -> bool {
        if self.owner == owner {
            if owner == 0 {
                *self = Self::default();
            }
            return false;
        }
        let switched = self.owner != 0;
        self.checkpoint(true);
        *self = Self {
            owner,
            disk: DraftDisk::for_owner(owner),
            ..Self::default()
        };
        switched
    }

    fn checkpoint(&mut self, force: bool) {
        if let (Some(disk), Some(target)) = (self.disk.as_mut(), self.target) {
            let text = self.suspended.as_ref().map_or(self.text.as_str(), |(draft, _)| draft.as_str());
            let _ = disk.checkpoint(target, text, force);
        }
    }

    pub(super) fn cancel_confirmation(&mut self) {
        self.pending = None;
        self.rendered = None;
    }

    pub(super) fn system_preedit(&mut self, active: bool) {
        self.system_preedit = active;
    }

    // Physical edits run before painting. The first unavailable frame must
    // not modify or copy the draft that belonged to the previous view.
    pub(super) fn accepts_editor_input(&self, state: &client::State) -> bool {
        self.owner != 0 && self.owner == state.steam_id && self.suspended.is_none() && match self.target {
            Some(ChatTarget::Group(group, room)) => state.chat_groups.get(&group)
                .and_then(|g| g.channel(room)).is_some_and(|ch| !ch.voice_allowed),
            Some(ChatTarget::Friend(_)) => true,
            None => false,
        }
    }

    pub(super) fn suspend(&mut self, caret: usize) {
        self.cancel_confirmation();
        self.system_preedit = false;
        if self.owner != 0 && self.target.is_some() && self.suspended.is_none() {
            sanitize_in_place(&mut self.text);
            let clamped = caret.min(self.text.chars().count());
            self.suspended = Some((std::mem::take(&mut self.text), clamped));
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
        Some(caret.min(self.text.chars().count()))
    }

    /// Run before processing input and on every navigation, even Back.
    /// A confirmation can never survive a frame or a trip away and back.
    pub(super) fn select(&mut self, next: Option<ChatTarget>) {
        self.cancel_confirmation();
        if self.owner == 0 {
            self.target = None;
            self.text.clear();
            self.rejected = false;
            self.saved.clear();
            self.suspended = None;
            self.system_preedit = false;
            return;
        }
        if next == self.target {
            return;
        }
        let _ = self.resume();
        self.system_preedit = false;
        self.checkpoint(true);
        let prior_seen = self.disk.as_ref().map(|disk| disk.seen.clone());
        let recovered = next.and_then(|target| self.disk.as_mut().map(|disk| disk.open(target)));
        let (restored, rejected) = next.and_then(|target| {
            let index = self.saved.iter().position(|(key, ..)| *key == target)?;
            let (_, mut text, rejected, expected) = self.saved.remove(index);
            sanitize_in_place(&mut text);
            if let (Some(expected), Some(disk)) = (expected, self.disk.as_mut()) {
                if expected == text && !rejected {
                    // An unchanged parked copy must not replace another surface's edit.
                    return Some((disk.seen.clone(), false));
                }
                disk.seen = expected;
            }
            Some((text, rejected))
        }).unwrap_or_else(|| (recovered.unwrap_or_default(), false));
        let mut old = std::mem::replace(&mut self.text, restored);
        let was_rejected = std::mem::replace(&mut self.rejected, rejected);
        sanitize_in_place(&mut old);
        if let Some(key) = self.target
            && has_visible_content(&old)
        {
            if self.saved.len() == PARKED {
                self.saved.remove(0);
            }
            self.saved.push((key, old, was_rejected, prior_seen));
        }
        self.target = next;
    }

    pub(super) fn has(&self, target: ChatTarget) -> bool {
        if self.owner == 0 {
            return false;
        }
        if self.target == Some(target) {
            let text = self.suspended.as_ref().map_or(&self.text, |(draft, _)| draft);
            has_visible_content(text)
        } else {
            self.saved.iter().any(|(key, text, ..)| *key == target && has_visible_content(text))
        }
    }

    pub(super) fn not_sent(&self, target: ChatTarget) -> bool {
        self.owner != 0 && self.target == Some(target) && self.rejected && self.has(target)
    }

    pub(super) fn rendered(&mut self, target: ChatTarget) {
        if self.owner != 0 {
            self.rendered = Some(target);
        }
    }

    /// Physical Enter arrives before painting, OSK submit can arrive after it.
    /// Neither may consume a draft while the session is disconnected.
    pub(super) fn render_connected(&mut self, target: ChatTarget, online: bool) {
        if self.suspended.is_none() {
            sanitize_in_place(&mut self.text);
        }
        if !self.system_preedit { self.checkpoint(false); }
        if self.rejected && self.suspended.is_none() && !has_visible_content(&self.text) {
            self.rejected = false;
        }
        if online {
            self.rendered(target);
        } else {
            self.cancel_confirmation();
        }
    }

    pub(super) fn request(&mut self, target: ChatTarget) {
        if self.owner != 0 && self.target == Some(target) && self.suspended.is_none() && self.pending.is_none() {
            sanitize_in_place(&mut self.text);
            if has_visible_content(&self.text) {
                self.pending = Some((target, self.text.clone()));
            }
        }
    }

    pub(super) fn queue_send(
        &mut self, owner: SteamId, target: ChatTarget, unblocked: bool, composing: bool, client: &client::Client,
    ) -> bool {
        let Some((command, original)) = self.take_send(owner, target, unblocked, composing) else { return false };
        // An accepted enqueue has no delivery guarantee. Any later RPC
        // uncertainty is already handled by Event::ChatTextUnconfirmed.
        let queued = client.queue_chat_text(owner, command);
        self.rejected = !queued;
        if !queued {
            self.text = original;
        }
        self.checkpoint(true);
        queued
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
        if confirmed_target != target
            || confirmed_text != self.text
            || self.system_preedit
            || self.suspended.is_some()
            || owner == 0
            || owner != self.owner
            || self.target != Some(target)
            || self.rendered != Some(target)
            || !unblocked
            || composing
            || !has_visible_content(&self.text)
        {
            return None;
        }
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
    fn only_fresh_manual_confirmation_can_clear_queue_rejection() {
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
        assert!(d.queue_send(1, target, true, false, &local));
        assert!(!d.not_sent(target) && d.text.is_empty());
        assert!(matches!(rx.try_recv(), Ok(client::Command::SendMessage { to: 2, text }) if text == "你好 A"));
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
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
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
                d.select(Some(to));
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
    fn parked_drafts_are_bounded() {
        let mut d = ready();
        for id in 10..=10 + PARKED as u64 {
            d.select(Some(Friend(id)));
            d.text = "draft".into();
        }
        d.select(None);
        assert_eq!(d.saved.len(), PARKED);
        assert!(!d.has(Friend(2)));
        assert!(d.has(Friend(10 + PARKED as u64)));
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
