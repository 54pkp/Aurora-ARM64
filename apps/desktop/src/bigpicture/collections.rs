//! Aurora-only groups, separate from the Steam collection merge.
use super::screens::library_search::{copy_titles, usable_title, LibraryFilterState, LibraryInstallScope, Query};
use super::steam_skin::SpPalette;
use super::steam_ui::modals::zoo;
use super::{BigPicture, Frame, Page, screens::{compact_row, heading}};
use client::collections::local::{self, Edit, Error, RenameError, RenameReadback, RenameReceipt, RenameTarget, Shelf, TitleRule, Member};
use egui::{Align2, Color32, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{AppId, SteamId};
use std::collections::{BTreeMap, BTreeSet};
use ui::icons;

mod hidden_preview;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Browse,
    Options(u64),
    Rename(u64),
    Rules(u64),
    Delete(u64),
}

// These are transient UI edges, not a collection draft. Arm only after
// the opening frame and the whole inherited pointer gesture have passed.
// Repaint/re-layout within the same egui frame cannot arm a second time.
#[derive(Default)]
struct PreviewInput {
    last_frame: Option<u64>,
    armed: bool,
    accept: bool,
}

impl PreviewInput {
    fn begin(&mut self, frame: u64, pointer_down: bool) -> bool {
        if self.last_frame != Some(frame) {
            self.last_frame = Some(frame);
            self.accept = self.armed;
            if !pointer_down {
                self.armed = true;
            }
        }
        self.accept
    }

    // A foreground loss (including an overlay-disabled paint) wins even
    // another pass in the same frame. Resume only after a fresh neutral frame.
    fn suspend(&mut self, frame: u64) {
        self.last_frame = Some(frame);
        self.armed = false;
        self.accept = false;
    }
}

pub(super) fn preview_ui_active(ui: &Ui) -> bool {
    ui.is_enabled() && super::handoff::focused(ui.ctx())
}

fn preview_input_ready(input: &mut PreviewInput, focus: &mut super::focus::Focus, ui: &Ui, default: Id) -> bool {
    let frame = ui.ctx().cumulative_frame_nr();
    if !preview_ui_active(ui) {
        input.suspend(frame);
        // This frame belongs to the overlay or another window. Do not
        // steal global focus, not even to set the default Cancel control.
        return false;
    }
    let ready = input.begin(frame, ui.input(|i| i.pointer.any_down()));
    if !ready {
        // This is the current foreground preview, not a covered parent.
        // Drain inherited A/pointer edges without pausing its live geometry:
        // pause_frame would impose an additional restore-only pass and stop
        // the newly armed Cancel from receiving its genuine press origin.
        let _ = focus.take_press();
        focus.suppress_drawer_pointer();
        focus.current = Some(default);
        focus.by_pointer = false;
    }
    ready
}

/// The original owner, key and shelf generation are independent of the
/// editable display name. Keep the ticket until resolved or explicitly closed.
struct RenameEditor {
    target: RenameTarget,
    visit: u64,
    receipt: Option<RenameReceipt>,
    needs_review: bool,
    feedback: Option<&'static str>,
}

impl RenameEditor {
    fn bound(&self, owner: SteamId, key: u64, visit: u64) -> bool {
        self.target.owner == owner && self.target.key == key && self.visit == visit
    }

    fn read_only_step(&self) -> bool { self.receipt.is_some() || self.needs_review }
}

enum RenameStep {
    Confirmed,
    Review,
    Rejected(Error),
    Pending,
    Superseded { return_to: GroupReturn, removed: bool },
}

// A mutation ticket belongs to one login, page visit and original Shelf card.
// Keep the optimistic Shelf snapshot's generation and original value; the
// existing locked Shelf::apply still compares the full on-disk snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CollectionEditOrigin {
    Root { key: u64, generation: u64, login: u64 },
    Shortcut { group: u64, key: Id, member: Member, generation: u64, login: u64 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum EditSubject { Steam(AppId), Root(u64), Shortcut(Id) }
impl EditSubject {
    fn valid(self) -> bool { !matches!(self, Self::Steam(0) | Self::Root(0)) }
    fn permits_delete(self,key:u64)->bool { match self { Self::Steam(id)=>id!=0,Self::Root(root)=>root==key,Self::Shortcut(_)=>false } }
}
impl CollectionEditOrigin {
    fn subject(&self)->EditSubject {
        match self { Self::Root{key,..}=>EditSubject::Root(*key),Self::Shortcut{key,..}=>EditSubject::Shortcut(*key) }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MembershipVisit {
    owner: SteamId,
    login: u64,
    subject: EditSubject,
    visit: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MembershipTarget {
    visit: MembershipVisit,
    key: u64,
    member: bool,
    generation: u64,
}

impl MembershipTarget {
    #[cfg(test)]
    fn confirmed_edit(self, live: MembershipVisit, shelf: &Shelf) -> Option<Edit<'static>> {
        self.confirmed_subject(live,shelf,None)
    }
    fn confirmed_subject(self, live: MembershipVisit, shelf: &Shelf, shortcut: Option<&Member>) -> Option<Edit<'static>> {
        if self.visit != live || live.owner == 0 || live.login == 0 || !live.subject.valid()
            || self.generation != shelf.generation() || shelf.title_rule(self.key).is_some() || shelf.facet_rule(self.key).is_some()
        { return None; }
        let (_, group) = shelf.groups().iter().enumerate().find(|(i, _)| shelf.id(*i) == self.key)?;
        match live.subject {
            EditSubject::Steam(app) => (group.games.contains(&app) == self.member).then_some(Edit::Set(self.key,app,!self.member)),
            EditSubject::Shortcut(_) => {
                let member=shortcut.filter(|m|matches!(m,Member::Shortcut{..}) && m.valid(live.owner))?;
                (shelf.members(self.key).ok()?.contains(member)==self.member)
                    .then_some(Edit::SetShortcut(self.key,member.clone(),!self.member))
            }
            EditSubject::Root(_) => None,
        }
    }

}

// A destructive confirmation owns the exact collection snapshot which opened
// it, not merely a numeric key that could be encountered in another visit.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeletionTarget {
    visit: MembershipVisit,
    key: u64,
    generation: u64,
    name: String,
    members: BTreeSet<Member>,
}

impl DeletionTarget {
    fn capture(visit: MembershipVisit, key: u64, shelf: &Shelf) -> Option<Self> {
        if visit.login == 0 || !visit.subject.permits_delete(key) { return None; }
        shelf.rename_target(visit.owner, key).ok()?;
        let (_, group) = shelf.groups().iter().enumerate().find(|(i, _)| shelf.id(*i) == key)?;
        Some(Self {
            visit, key, generation: shelf.generation(), name: group.name.clone(),
            members: shelf.members(key).ok()?,
        })
    }

    fn confirmed_edit(&self, visit: MembershipVisit, shelf: &Shelf) -> Option<Edit<'static>> {
        (Self::capture(visit, self.key, shelf).as_ref() == Some(self))
            .then_some(Edit::Delete(self.key))
    }

    fn confirm_id(&self, base: Id) -> Id {
        // egui's pointer capture and the controller focus share this identity.
        // Include the actual snapshot/visit so a late release cannot confirm
        // even if the same numeric group key occupies the same rectangle.
        base.with((self.visit.owner, self.visit.login, self.visit.subject, self.visit.visit,
            self.key, self.generation, &self.name, &self.members))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MembershipCard {
    target: MembershipTarget,
    rect: Rect,
    clip: Rect,
}

#[derive(Clone, Copy)]
struct MembershipSeen {
    card: MembershipCard,
    frame: u64,
    focused: bool,
    down: Option<super::RecordingContactDown>,
}

#[derive(Default)]
struct MembershipInput {
    frame: Option<u64>,
    painted: BTreeMap<u64, MembershipSeen>,
    menus: BTreeMap<u64, MembershipSeen>,
}

// The menu can be a physical secondary button or egui's synthesized long
// touch. Keep it separate from primary membership toggles: only the exact
// original contact on the exact presented card may open Options.
pub(crate) fn membership_menu_contact(
    events: &[egui::Event], rect: Rect, prior: Option<super::RecordingContactDown>,
) -> (Option<super::RecordingContactDown>, bool) {
    use egui::{Event, PointerButton};
    let touch = events.iter().any(|event| matches!(event, Event::Touch { .. }))
        || prior.is_some_and(|p| matches!(p.contact, super::RecordingContact::Touch(..)));
    if touch {
        return super::recording_contact_edges(events, rect, prior, true);
    }
    // A primary mouse press is a different action. Never carry it into a
    // right-click review or treat it as the menu's starting contact.
    if events.iter().any(|event| matches!(event, Event::PointerButton {
        button: PointerButton::Primary, .. }))
    { return (None, false); }
    if prior.is_none() && !events.iter().any(|event| matches!(event, Event::PointerButton {
        button: PointerButton::Secondary, pressed: true, .. }))
    { return (None, false); }
    let mapped: Vec<_> = events.iter().map(|event| match event {
        Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers } =>
            Event::PointerButton { pos: *pos, button: PointerButton::Primary,
                pressed: *pressed, modifiers: *modifiers },
        _ => event.clone(),
    }).collect();
    super::recording_contact_edges(&mapped, rect, prior, true)
}

impl MembershipInput {
    fn begin(&mut self, frame: u64) -> bool {
        if self.frame == Some(frame) {
            return false;
        }
        self.frame = Some(frame);
        true
    }

    fn clear(&mut self) {
        self.painted.clear();
        self.menus.clear();
    }

    fn retain_frame(&mut self, frame: u64) {
        self.painted.retain(|_, old| old.frame == frame);
        self.menus.retain(|_, old| old.frame == frame);
    }

    fn options(
        &mut self, frame: u64, card: MembershipCard, shown: bool, focused: bool,
        controller: bool, secondary: bool, events: &[egui::Event],
    ) -> bool {
        let key = card.target.key;
        if !shown || !super::recording_full_rect(card.rect, card.clip) {
            self.menus.remove(&key);
            return false;
        }
        let previous = self.menus.get(&key).copied().filter(|old|
            old.frame.checked_add(1) == Some(frame) && old.card == card);
        let (down, released) = previous.map_or((None, false), |old|
            membership_menu_contact(events, card.rect, old.down));
        let touch_held = down.is_some_and(|p| matches!(p.contact, super::RecordingContact::Touch(..)));
        self.menus.insert(key, MembershipSeen { card, frame, focused, down });
        previous.is_some_and(|old| (controller && focused && old.focused)
            || (secondary && (released || touch_held)))
    }

    fn card(
        &mut self, frame: u64, card: MembershipCard, shown: bool,
        hit: MembershipHit, events: &[egui::Event],
    ) -> bool {
        let key = card.target.key;
        if !shown || !super::recording_full_rect(card.rect, card.clip) {
            self.painted.remove(&key);
            return false;
        }
        let previous = self.painted.get(&key).copied().filter(|old| {
            old.frame.checked_add(1) == Some(frame) && old.card == card
        });
        let (down, released) = if hit.allow_contact {
            super::recording_contact_edges(events, card.rect, previous.and_then(|old| old.down),
                previous.is_some())
        } else {
            (None, false)
        };
        self.painted.insert(key, MembershipSeen { card, frame, focused: hit.focused, down });
        hit.activated && previous.is_some_and(|old| {
            (old.focused && hit.focused && hit.fresh_a) || (released && hit.primary_click)
        })
    }
}

#[derive(Default)]
struct MembershipHit {
    focused: bool,
    activated: bool,
    fresh_a: bool,
    allow_contact: bool,
    primary_click: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GroupReturn {
    Group(u64),
    Around(u64, Vec<u64>),
    Create,
}

impl GroupReturn {
    fn from_observed_shelf(key: u64, shelf: Option<&Shelf>) -> Self {
        let order: Vec<_> = shelf.map(|s|
            (0..s.groups().len()).map(|i| s.id(i)).collect()).unwrap_or_default();
        if order.len() > 1 && order.contains(&key) { Self::Around(key, order) }
        else { Self::Group(key) }
    }

    fn resolve(self, keys: impl IntoIterator<Item = u64>) -> Option<u64> {
        match self {
            Self::Group(key) => keys.into_iter().any(|id| id == key).then_some(key),
            Self::Around(key, prior) => crate::bigpicture::screens::library_search::Gap16Facets::retained_neighbor(&prior, key, keys),
            Self::Create => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Local {
    mode: Mode,
    owner: SteamId,
    revision: u64,
    reveal_group: Option<GroupReturn>,
    edit_visit: Option<MembershipVisit>,
    recovered_group_frame: Option<(u64, GroupReturn)>,
    shelf: Option<Shelf>,
    membership_input: MembershipInput,
    modal_scroll: Option<(Id, super::focus::Scroller)>,
    preview_input: PreviewInput,
    hidden_preview: hidden_preview::View,
    preview_visit: Option<PreviewVisit>,
    preview_return: Option<PreviewReturn>,
    preview_recovery: Option<ManagerPreviewFrame>,
    library_preview_recovery: Option<ManagerPreviewFrame>,
    create_editor: Option<AccountCreateEditor>,
    rule_editor: Option<RuleEditor>,
    rename_editor: Option<RenameEditor>,
    delete_target: Option<DeletionTarget>,
    pub(super) draft: String,
}

impl Local {
    pub(super) fn discard_editor(&mut self) {
        self.modal_scroll = None;
        self.draft.clear();
        self.create_editor = None;
        self.rule_editor = None;
        self.rename_editor = None;
        self.delete_target = None;
        self.membership_input.clear();
        self.preview_input = PreviewInput::default();
        self.hidden_preview = Default::default();
        // Only the page transition retiring a real visit gets a one-shot
        // return marker. Any later navigation discards an unconsumed marker.
        self.preview_return = self.preview_visit.take().map(PreviewReturn::from_visit);
        self.preview_recovery = None;
        self.library_preview_recovery = None;
        self.reveal_group = None;
        self.recovered_group_frame = None;
        self.mode = Mode::Browse;
        self.revision = 0; // Re-read once on page transitions, including changes from another process.
    }

    pub(super) fn deleting(&self) -> bool { matches!(self.mode, Mode::Delete(_)) }
    pub(super) fn typed_keyboard_allowed(&self)->bool {
        matches!(self.mode,Mode::Rules(_)) || matches!(self.mode,Mode::Rename(_)) && !self.rename_pending()
    }

    pub(crate) fn group_generation(&self, owner: SteamId, key: u64) -> Option<u64> {
        if owner == 0 || self.owner != owner { return None; }
        let shelf = self.shelf.as_ref()?;
        shelf.members(key).ok()?;
        Some(shelf.generation())
    }

    pub(crate) fn manual_group_generation(&self, owner: SteamId, key: u64) -> Option<u64> {
        let generation = self.group_generation(owner,key)?;
        let shelf = self.shelf.as_ref()?;
        (shelf.title_rule(key).is_none() && shelf.facet_rule(key).is_none()).then_some(generation)
    }

    pub(super) const fn revision(&self) -> u64 { self.revision }

    // Reject UI state from the same account's earlier login as well as from
    // another account, game or page visit. This never writes the shelf.
    fn bind_edit_visit(&mut self, visit: MembershipVisit) -> bool {
        let changed = self.edit_visit.replace(visit).is_some_and(|old| old != visit);
        if changed {
            self.discard_editor();
        }
        changed
    }

    // Outer Some means the return was consumed. Inner None falls back to
    // the create tile if no observed prior identity survives (never by index).
    fn take_group_return(
        &mut self,
        ready: bool,
        keys: impl IntoIterator<Item = u64>,
    ) -> Option<Option<u64>> {
        if !ready {
            return None;
        }
        Some(self.reveal_group.take()?.resolve(keys))
    }

    // The compact caller has no groups projection when the shelf read
    // failed. Missing data is not an observed empty list.
    fn take_compact_group_return(&mut self, ready: bool) -> Option<Option<u64>> {
        let shelf = self.shelf.as_ref()?;
        let keys: Vec<_> = (0..shelf.groups().len()).map(|i| shelf.id(i)).collect();
        self.take_group_return(ready, keys)
    }

    // Repeated layout passes must resolve against the current ordered keys,
    // not reuse a pixel/focus Id from an earlier projection of this frame.
    // Preserve the original observed order, never adopt newly inserted keys.
    fn recover_group_frame(
        &mut self,
        frame: u64,
        ready: bool,
        keys: impl IntoIterator<Item = u64>,
    ) -> Option<Option<u64>> {
        let target = if let Some((_, target)) = self.recovered_group_frame.as_ref()
            .filter(|(seen, _)| *seen == frame)
        {
            target.clone()
        } else {
            if !ready { return None; }
            let target = self.reveal_group.take()?;
            self.recovered_group_frame = Some((frame, target.clone()));
            target
        };
        Some(target.resolve(keys))
    }

    // Only a current, foreground, non-discarded renderer can consume or
    // re-resolve a return. A later pass that lost the surface must repark
    // the original observed order; it cannot spend the first pass's
    // receipt or redirect focus over the cover.
    fn recover_group_visible_frame(
        &mut self,
        frame: u64,
        surface: bool,
        ready: bool,
        keys: impl IntoIterator<Item = u64>,
    ) -> Option<Option<u64>> {
        if !surface {
            self.repark_group_frame(frame);
            return None;
        }
        self.recover_group_frame(frame, ready, keys)
    }

    // A later pass may have lost its shelf or input surface. Preserve the return
    // for a real retry, rather than consuming it against unavailable data.
    fn repark_group_frame(&mut self, frame: u64) {
        if self.recovered_group_frame.as_ref().is_some_and(|(seen, _)| *seen == frame) {
            let (_, target) = self.recovered_group_frame.take().expect("same frame");
            self.reveal_group = Some(target);
        }
    }

    fn retry(&mut self) {
        self.revision = 0;
    }

    fn editing(&self) -> bool { self.mode != Mode::Browse || !self.draft.is_empty() }

    pub(super) fn cancel(&mut self) -> bool {
        if !self.editing() { return false; }
        let mode = self.mode;
        // The editor freezes its shelf while open. Capture the actual old
        // order before discard triggers a fresh read; never infer from a new
        // slot or create a positive action while restoring focus.
        let target = match mode {
            Mode::Options(id) | Mode::Rename(id) | Mode::Rules(id) | Mode::Delete(id) =>
                Some(GroupReturn::from_observed_shelf(id, self.shelf.as_ref())),
            _ => None,
        };
        self.discard_editor();
        self.reveal_group = target;
        true
    }

    fn begin_rename(&mut self, owner: SteamId, visit: u64, key: u64, name: &str) -> bool {
        if self.owner != owner || self.edit_visit.is_some_and(|v|matches!(v.subject,EditSubject::Root(root) if root!=key)|matches!(v.subject,EditSubject::Shortcut(_))) { return false; }
        let Some(target) = self.shelf.as_ref().and_then(|shelf| shelf.rename_target(owner, key).ok())
            else { return false; };
        self.rename_editor = Some(RenameEditor {
            target, visit, receipt: None, needs_review: false, feedback: None,
        });
        self.mode = Mode::Rename(key);
        self.draft = name.to_owned();
        true
    }

    fn begin_delete(&mut self, visit: MembershipVisit, key: u64) -> bool {
        if self.owner != visit.owner || self.edit_visit != Some(visit) { return false; }
        let Some(target) = self.shelf.as_ref().and_then(|shelf| DeletionTarget::capture(visit, key, shelf)) else {
            return false;
        };
        self.delete_target = Some(target);
        self.mode = Mode::Delete(key);
        true
    }

    fn deletion_edit(&self, visit: MembershipVisit, key: u64) -> Option<Edit<'static>> {
        if self.owner != visit.owner || self.edit_visit != Some(visit) || self.mode != Mode::Delete(key) {
            return None;
        }
        let target = self.delete_target.as_ref().filter(|target| target.key == key)?;
        target.confirmed_edit(visit, self.shelf.as_ref()?)
    }

    fn finish_confirmed_rename(&mut self, key: u64) {
        // A verified rename keeps its durable key. If a newer shelf removes it
        // before the browse paint, use only neighbors from this readback.
        let target = GroupReturn::from_observed_shelf(key, self.shelf.as_ref());
        self.finish_rename_return(target);
    }

    fn finish_rename_return(&mut self, target: GroupReturn) {
        self.discard_editor();
        self.reveal_group = Some(target);
    }

    fn rename_exit_label(&self) -> &'static str {
        // Close only dismisses the original receipt; it cannot undo a write.
        if self.rename_pending() { t!("Close") } else { t!("Cancel") }
    }

    fn rename_pending(&self) -> bool {
        self.rename_editor.as_ref().is_some_and(|editor| editor.receipt.is_some())
    }

    fn rename_label(&self) -> &'static str {
        if self.rename_editor.as_ref().is_some_and(RenameEditor::read_only_step) {
            t!("Refresh")
        } else { t!("Save collection name") }
    }

    fn submit_rename(&mut self, owner: SteamId, visit: u64, key: u64, draft: &str) -> RenameStep {
        if self.owner != owner { return RenameStep::Rejected(Error::Account); }
        if self.mode != Mode::Rename(key) || self.draft != draft {
            return RenameStep::Rejected(Error::Stale);
        }
        let (Some(editor), Some(shelf)) = (&mut self.rename_editor, &mut self.shelf) else {
            return RenameStep::Rejected(Error::Stale);
        };
        if !editor.bound(owner, key, visit) { return RenameStep::Rejected(Error::Stale); }
        let result = if let Some(receipt) = &editor.receipt {
            // Keep the pre-refresh order for a disappearing key. A same-name
            // replacement is never an observed neighbor or a new rename target.
            let before = GroupReturn::from_observed_shelf(key, Some(shelf));
            match shelf.recheck_rename(owner, receipt) {
                Ok(RenameReadback::Confirmed) => RenameStep::Confirmed,
                Ok(RenameReadback::Superseded { removed }) => RenameStep::Superseded {
                    return_to: if removed { before } else {
                        GroupReturn::from_observed_shelf(key, Some(shelf))
                    },
                    removed,
                },
                Ok(RenameReadback::Undetermined) | Err(_) => RenameStep::Pending,
            }
        } else if editor.needs_review {
            // A stale pre-write ticket can be re-reviewed only by an explicit
            // read-only refresh of the *same* key. Never find by title. Save
            // remains a separate gesture on the newly shown generation.
            match Shelf::load(owner).and_then(|fresh| {
                let target = fresh.rename_target(owner, key)?;
                // An unexplained equal or regressed persistent generation
                // cannot establish a newer reviewed snapshot.
                if target.generation <= editor.target.generation { return Err(Error::Stale); }
                Ok((fresh, target))
            }) {
                Ok((fresh, target)) => {
                    *shelf = fresh;
                    editor.target = target;
                    editor.needs_review = false;
                    self.revision = local::revision();
                    RenameStep::Review
                }
                Err(error) => RenameStep::Rejected(error),
            }
        } else {
            match shelf.rename_checked(owner, editor.target, draft) {
                Ok(()) => RenameStep::Confirmed,
                Err(RenameError::BeforeWrite(error)) => {
                    if error == Error::Stale { editor.needs_review = true; }
                    RenameStep::Rejected(error)
                }
                Err(RenameError::WrittenUnconfirmed(receipt)) => {
                    editor.receipt = Some(receipt);
                    RenameStep::Pending
                }
            }
        };
        editor.feedback = match &result {
            RenameStep::Confirmed | RenameStep::Superseded { .. } => None,
            RenameStep::Review => Some(message(Error::Stale)),
            RenameStep::Rejected(error) => Some(message(match error {
                Error::Account => Error::Account,
                Error::Name => Error::Name,
                Error::Duplicate => Error::Duplicate,
                Error::Limit => Error::Limit,
                Error::Stale => Error::Stale,
                Error::Busy => Error::Busy,
                Error::Storage => Error::Storage,
            })),
            RenameStep::Pending => Some(t!("Not confirmed")),
        };
        result
    }

    fn rebind_shelf_owner(&mut self, owner: SteamId) {
        if self.owner != owner {
            // Preview routes are bound to the signed-in owner, independently
            // of the lazily loaded Shelf. A background root model may first
            // bind that owner while a verified return is awaiting foreground.
            // Preserve only that matching, one-shot UI marker from an
            // uninitialized cache, never the Shelf, draft or active input.
            let preview_return = if self.owner == 0 && owner != 0 {
                self.preview_return.filter(|marker| marker.owner == owner)
            } else { None };
            *self = Self { owner, preview_return, ..Self::default() };
        } else if self.preview_return.is_some_and(|marker| owner == 0 || marker.owner != owner) {
            self.preview_return = None;
        }
    }

    fn refresh(&mut self, owner: SteamId) {
        let revision = local::revision();
        self.rebind_shelf_owner(owner);
        if owner != 0 && self.mode == Mode::Browse && self.revision != revision {
            self.revision = revision;
            self.shelf = Shelf::load(owner).ok();
        }
    }

    fn key(&self, index: u64) -> String {
        format!("\0aurora/{}/{index}", self.owner)
    }

    pub(super) fn label(&self, key: &str) -> Option<String> {
        if !key.starts_with('\0') { return None; }
        let id: u64 = key.rsplit('/').next()?.parse().ok()?;
        if self.key(id) != key { return None; }
        let shelf = self.shelf.as_ref()?;
        let index = (0..shelf.groups().len()).find(|&i| shelf.id(i) == id)?;
        let name = &shelf.groups()[index].name;
        let short: String = name.chars().take(20).collect();
        let tail = if short.len() < name.len() { "…" } else { "" };
        Some(format!("{} {} · {short}{tail}", t!("Local"), index + 1))
    }

    pub(super) fn append(&mut self, owner: SteamId, groups: &mut Vec<(String, BTreeSet<AppId>)>) {
        self.refresh(owner);
        // Clear every private projection before reusing this vector for the current account.
        groups.retain(|(key, _)| !key.starts_with('\0'));
        if let Some(shelf) = &self.shelf {
            for (i, _) in shelf.groups().iter().enumerate() {
                let id = shelf.id(i);
                // This compatibility list has no current catalog. Never
                // publish an empty membership cache as observed membership.
                if shelf.facet_rule(id).is_some() { continue; }
                groups.push((self.key(id), shelf.native_member_ids(id).unwrap_or_default()));
            }
        }
    }

    /// Aggregate/drill/filter from a single current, current-owner catalog.
    /// Persisted membership is not proof that the row is still available.
    pub(crate) fn resolve_members(&mut self, owner: SteamId, key: &str, catalog: &[CollectionCatalogRow])
        -> Option<CollectionResolution> {
        self.refresh(owner);
        if owner == 0 || self.owner != owner || catalog.iter().any(|row| row.owner != owner) { return None; }
        let id = key.rsplit('/').next()?.parse().ok()?;
        if self.key(id) != key { return None; }
        let shelf = self.shelf.as_ref()?;
        if let Some(rule) = shelf.facet_rule(id) {
            // No write/Steam backfill on open: re-evaluate against this owner's
            // current catalog. Retained old IDs, titles or counts are not proof.
            let members = project_catalog(owner, rule, catalog).ok()?;
            let mut rows: Vec<_> = catalog.iter().filter(|r| members.contains(&r.member)).cloned().collect();
            rows.sort_by(|a,b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then(a.member.cmp(&b.member)));
            return Some(CollectionResolution { rows, missing: 0 });
        }
        let members = shelf.members(id).ok()?;
        Some(resolve_collection_set(owner, &members, catalog))
    }

    /// Snapshot Aurora-local Shelf collections for `(owner, app)` (`(group_key, name, count, is_member)`).
    /// Reads strictly from Aurora local `Shelf` JSON — NEVER touches Steam VDFs.
    pub(crate) fn local_collection_entries(
        &mut self,
        owner: SteamId,
        app: AppId,
    ) -> Vec<(u64, String, usize, bool)> {
        self.refresh(owner);
        let Some(shelf) = &self.shelf else {
            return Vec::new();
        };
        shelf
            .groups()
            .iter()
            .enumerate()
            .filter_map(|(i, group)| {
                let key = shelf.id(i);
                // app==0 enumerates identities only: the SteamGameMode index
                // obtains counts/contents from resolve_members. Per-app manual
                // membership editors cannot edit or guess a rule's contents.
                if app != 0 && shelf.facet_rule(key).is_some() { return None; }
                Some((key, group.name.clone(), shelf.member_count(key).unwrap_or(0),
                    app != 0 && shelf.native_member_ids(key).is_ok_and(|ids| ids.contains(&app))))
            })
            .collect()
    }

    /// Toggle `app` membership in Aurora-local collection `key` (`Shelf` JSON ONLY — ZERO Steam VDF writes).
    pub(crate) fn toggle_local_membership(
        &mut self,
        owner: SteamId,
        key: u64,
        app: AppId,
        member: bool,
    ) -> Result<(), &'static str> {
        // Shelf IDs are only unique within one account. Never apply a stale UI
        // event to a same-numbered shelf after sign-out or a switch.
        if owner != self.owner || owner == 0 || app == 0 {
            self.refresh(owner);
            return Err(message(Error::Account));
        }
        self.refresh(owner);
        let Some(shelf) = &mut self.shelf else {
            return Err(message(Error::Storage));
        };
        match shelf.apply(owner, Edit::Set(key, app, member)) {
            Ok(()) => {
                self.revision = local::revision();
                Ok(())
            }
            Err(err) => {
                self.retry();
                Err(message(err))
            }
        }
    }
}

pub(super) fn reset(bp: &mut BigPicture) {
    // A canceled/retired login must not leave the private preview's opener
    // or child highlight behind. Ordinary collection/game focus is unrelated.
    let active = bp.local_groups.preview_visit;
    let pending = bp.local_groups.preview_return;
    for marker in [active.map(PreviewReturn::from_visit), pending].into_iter().flatten() {
        let parent_key = marker.parent_page().key();
        if bp.memory.get(&parent_key) == Some(&marker.target()) {
            bp.memory.remove(&parent_key);
        }
    }
    if let Some(visit) = active {
        bp.memory.remove(&visit.child_page().key());
    }
    if active.is_some() || pending.is_some() {
        bp.focus.pause_frame();
        bp.focus.current = None;
        bp.focus.by_pointer = false;
        bp.preferred = None;
    }
    bp.local_groups = Local::default();
    bp.osk.reset_focus();
    bp.library_filter = None;
    bp.library_cache = None;
    bp.library_query.clear();
    bp.library_search_open = false;
    if bp.stack.iter().any(|p| matches!(p, Page::LocalCollections(..) | Page::LocalCollectionEdit(..) | Page::DeviceCollections(..))) {
        bp.stack.clear();
        bp.tab = super::Tab::Library;
    }
}

// A device snapshot has AppIDs, not titles. Build the fallback once per
// open detail frame, only if the current account lacks a usable title.
// Never infer membership or choose a launch path from a local name.
fn collection_titles<'a>(app: &'a crate::app::SteamApp) -> impl Fn(AppId) -> &'a str {
    let installed = std::cell::LazyCell::new(move || {
        let rows = app.local.games.iter().chain(app.local.installations.iter());
        copy_titles(rows.map(|game| (game.app_id, game.name.as_str())))
    });
    move |id| {
        app.state.app_name(id).filter(|name| usable_title(name))
            .or_else(|| installed.get(&id).and_then(|copies| copies.first().copied()))
            .unwrap_or_else(|| t!("Game"))
    }
}

fn steam_collection_row_colors(
    focused: bool,
) -> (egui::Color32, egui::Color32, egui::Color32, egui::Color32, egui::Color32) {
    if focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
        )
    } else {
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::HIGH_EMPHASIS,
            SpPalette::GREYNEUTRAL_11,
            SpPalette::GREYNEUTRAL_8,
            SpPalette::BLUE_8,
        )
    }
}

fn suppress_outer_ring_if_steam(bp: &mut BigPicture, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        bp.focus.hide_ring();
    }
}

/// Official `GamepadTabbedPage` 6-column collection grid column count (scales down
/// cleanly on narrow split/mobile viewports without breaking 1080p 6-column parity).
fn steam_collection_grid_cols(width: f32, s: f32) -> usize {
    if width >= 820.0 * s {
        6
    } else if width >= 660.0 * s {
        5
    } else if width >= 500.0 * s {
        4
    } else if width >= 340.0 * s {
        3
    } else {
        2
    }
}

// Share width and clip for both labels; if there is room for two lines but
// not the nominal gap, keep the full count rather than clipping its baseline.
struct SteamTileText {
    area: Rect,
    title: std::sync::Arc<egui::Galley>,
    count: std::sync::Arc<egui::Galley>,
    title_y: f32,
    count_y: Option<f32>,
}

fn steam_collection_tile_text(
    p: &egui::Painter,
    rect: Rect,
    title: &str,
    count: &str,
    count_ink: Color32,
    s: f32,
    member: bool,
    dynamic_badge: bool,
) -> Option<SteamTileText> {
    let mut text = rect.shrink2(vec2(10.0 * s, 8.0 * s));
    if member {
        text.min.y = rect.top() + 30.0 * s;
    }
    if dynamic_badge {
        text.max.y = rect.bottom() - 26.0 * s;
    }
    if !text.is_positive() {
        return None;
    }
    let layout = |label: &str, font, ink, rows| {
        let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, ink, text.width());
        job.wrap.max_rows = rows;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    };
    let count = layout(count, ui::widgets::font(13.5 * s), count_ink, 1);
    let title_font = ui::widgets::font_bold(15.5 * s);
    let mut title_galley = layout(title, title_font.clone(), SpPalette::HIGH_EMPHASIS, 2);
    let gap = 6.0 * s;
    if title_galley.size().y + gap + count.size().y > text.height() {
        title_galley = layout(title, title_font, SpPalette::HIGH_EMPHASIS, 1);
    }
    let title_h = title_galley.size().y;
    let count_h = count.size().y;
    let spare = text.height() - title_h - count_h;
    // At less than two line heights, showing the name matters more than
    // drawing a fragment of a count that cannot actually fit.
    let count_gap = (spare >= 0.0).then_some(spare.min(gap));
    let total = title_h + count_gap.map_or(0.0, |gap| gap + count_h);
    let title_y = (rect.center().y - total * 0.5)
        .clamp(text.top(), (text.bottom() - total).max(text.top()));
    Some(SteamTileText {
        area: text,
        title: title_galley,
        count,
        title_y,
        count_y: count_gap.map(|gap| title_y + title_h + gap),
    })
}

/// Square `185×185` (`r=0px`) SteamOS `GamepadTabbedPage` collection tile
/// (matching `tb1d1.library.tab.collections.png`) with optional 2×2 real cover collage.
#[allow(clippy::too_many_arguments)]
fn paint_steam_collection_tile(
    bp: &mut BigPicture,
    ui: &Ui,
    id: Id,
    rect: Rect,
    title: &str,
    count_label: &str,
    collage_apps: &[AppId],
    member: bool,
    dynamic_badge: bool,
    interactive: bool,
    s: f32,
) -> super::focus::Hit {
    let clip = ui.clip_rect();
    let hit = if interactive {
        bp.focus.item(ui, id, rect, clip, super::focus::Place::Page)
    } else {
        super::focus::Hit {
            focused: false,
            activated: false,
            glow: 0.0,
            response: None,
        }
    };
    if hit.focused {
        bp.focus.hide_ring();
    }
    if !clip.intersects(rect) {
        return hit;
    }
    let p = ui.painter().with_clip_rect(clip);
    let cr = egui::CornerRadius::ZERO;
    if hit.focused {
        zoo::paint_button_focus_shadow(&p, rect, s);
    }
    let top_col = if hit.focused {
        Color32::from_rgb(0x3a, 0x4b, 0x61)
    } else if member {
        Color32::from_rgb(0x21, 0x3b, 0x54)
    } else {
        Color32::from_rgb(0x2b, 0x35, 0x44)
    };
    let bot_col = if hit.focused {
        Color32::from_rgb(0x24, 0x30, 0x40)
    } else {
        SpPalette::GREYNEUTRAL_4
    };
    p.rect_filled(rect, cr, bot_col);
    ui::widgets::gradient(&p.with_clip_rect(rect.intersect(clip)), rect, top_col, bot_col, false);

    // Paint up to 4 real game capsules in a 2×2 collage beneath a legible scrim.
    if !collage_apps.is_empty() {
        let half_w = rect.width() * 0.5;
        let half_h = rect.height() * 0.5;
        for (slot, &aid) in collage_apps.iter().take(4).enumerate() {
            let cell = Rect::from_min_size(
                pos2(rect.left() + (slot % 2) as f32 * half_w, rect.top() + (slot / 2) as f32 * half_h),
                vec2(half_w, half_h),
            );
            let _ = ui::widgets::paint_cover(ui, cell, &model::art::capsule(aid), cr)
                || ui::widgets::paint_cover(ui, cell, &model::art::header(aid), cr);
        }
        p.rect_filled(
            rect,
            cr,
            Color32::from_black_alpha(if hit.focused { 115 } else { 150 }),
        );
    }

    if member {
        p.rect_filled(
            Rect::from_min_size(rect.min, vec2(rect.width(), (3.0 * s).max(2.0))),
            cr,
            SpPalette::BLUE_8,
        );
        let badge_r = Rect::from_min_size(
            pos2(rect.right() - 28.0 * s, rect.top() + 8.0 * s),
            vec2(20.0 * s, 20.0 * s),
        );
        p.rect_filled(badge_r, cr, SpPalette::BLUE_8);
        p.text(badge_r.center(), Align2::CENTER_CENTER, icons::CHECK, ui::widgets::font_bold(12.0 * s), SpPalette::HIGH_EMPHASIS);
    }
    let count_ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_11 };
    if let Some(text) =
        steam_collection_tile_text(&p, rect, title, count_label, count_ink, s, member, dynamic_badge)
    {
        let text_p = p.with_clip_rect(text.area.intersect(clip));
        let tx = rect.center().x - text.title.size().x * 0.5;
        text_p.galley(pos2(tx, text.title_y), text.title, SpPalette::HIGH_EMPHASIS);
        if let Some(cy) = text.count_y {
            let cx = rect.center().x - text.count.size().x * 0.5;
            text_p.galley(pos2(cx, cy), text.count, count_ink);
        }
    }
    if dynamic_badge {
        let icon_pos = pos2(rect.right() - 14.0 * s, rect.bottom() - 14.0 * s);
        p.text(icon_pos, Align2::RIGHT_BOTTOM, icons::FUNNEL, ui::widgets::font(15.0 * s), SpPalette::BLUE_8);
    }
    let border = if hit.focused {
        Stroke::new((2.5 * s).max(2.0), SpPalette::FOCUS_BG)
    } else if member {
        Stroke::new(1.0, SpPalette::BLUE_8)
    } else {
        Stroke::new(1.0, SpPalette::GREYNEUTRAL_8)
    };
    p.rect_stroke(rect, cr, border, StrokeKind::Inside);
    hit
}

/// 2:3 SteamOS Library game capsule tile used inside `DeviceCollections` detail grid.
fn paint_steam_game_capsule(
    bp: &mut BigPicture,
    ui: &Ui,
    id: Id,
    rect: Rect,
    app_id: AppId,
    title: &str,
    s: f32,
) -> super::focus::Hit {
    let clip = ui.clip_rect();
    let hit = bp.focus.item(ui, id, rect, clip, super::focus::Place::Page);
    if hit.focused {
        bp.focus.hide_ring();
    }
    if !clip.intersects(rect) {
        return hit;
    }
    let p = ui.painter().with_clip_rect(clip);
    let cr = super::paint::radius(zoo::CARD_RADIUS_CSS * s);
    if hit.focused {
        zoo::paint_button_focus_shadow(&p, rect, s);
    }
    let painted = ui::widgets::paint_cover(ui, rect, &model::art::capsule(app_id), cr);
    if !painted {
        p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6);
        let inner_w = (rect.width() - 16.0 * s).max(1.0);
        let galley = p.layout(title.to_owned(), ui::widgets::font_semibold(14.5 * s), SpPalette::HIGH_EMPHASIS, inner_w);
        let pos = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size()).min;
        p.galley(pos, galley, SpPalette::HIGH_EMPHASIS);
    } else if hit.focused {
        let footer = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 36.0 * s), rect.max);
        p.rect_filled(footer, egui::CornerRadius::ZERO, Color32::from_black_alpha(190));
        super::paint::line(
            &p,
            footer.center(),
            Align2::CENTER_CENTER,
            title,
            ui::widgets::font_semibold(13.5 * s),
            SpPalette::HIGH_EMPHASIS,
            (footer.width() - 12.0 * s).max(1.0),
        );
    }
    let border = if hit.focused {
        Stroke::new((2.5 * s).max(2.0), SpPalette::FOCUS_BG)
    } else {
        Stroke::new(1.0, SpPalette::GREYNEUTRAL_8)
    };
    p.rect_stroke(rect, cr, border, StrokeKind::Inside);
    hit
}

fn collection_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    label: &str,
    hint: &str,
) -> super::focus::Hit {
    if !f.is_steam_skin() {
        return compact_row(bp, ui, f, id, rect, icon, label, hint);
    }
    let s = f.s;
    let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::focus::Place::Page);
    suppress_outer_ring_if_steam(bp, f.is_steam_skin(), hit.focused);
    let p = ui.painter();
    let r = super::paint::radius(4.0 * s);
    let (fill, ink, sub_ink, border, icon_color) = steam_collection_row_colors(hit.focused);
    p.rect_filled(rect, r, fill);
    p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
    let cy = rect.center().y;
    let icon_x = rect.left() + 18.0 * s;
    p.text(
        pos2(icon_x, cy),
        Align2::LEFT_CENTER,
        icon,
        ui::widgets::font(19.0 * s),
        icon_color,
    );
    let hint_w = if hint.is_empty() {
        0.0
    } else {
        let hw = super::paint::text_width(p, hint, ui::widgets::font_semibold(15.0 * s));
        super::paint::line(
            p,
            pos2(rect.right() - 16.0 * s, cy),
            Align2::RIGHT_CENTER,
            hint,
            ui::widgets::font_semibold(15.0 * s),
            sub_ink,
            (rect.width() * 0.35).max(1.0),
        );
        hw + 24.0 * s
    };
    if !label.is_empty() {
        let text_x = icon_x + 30.0 * s;
        super::paint::line(
            p,
            pos2(text_x, cy),
            Align2::LEFT_CENTER,
            label,
            ui::widgets::font_semibold(18.0 * s),
            ink,
            (rect.right() - text_x - hint_w - 16.0 * s).max(1.0),
        );
    }
    hit
}

// Match the Steam and account-create surfaces: a draft containing only
// Unicode whitespace is still cancellable, but cannot offer Create.
fn compact_create_actions(draft: &str, mut row: impl FnMut(u8, &str, &str) -> bool) -> (bool, bool) {
    let create = !draft.trim().is_empty()
        && row(2, icons::CHECK, t!("Create and add this game"));
    let cancel = row(3, icons::X, t!("Cancel"));
    (create, cancel)
}

fn collection_label(name: &str, count: usize) -> String {
    format!("{name} ({count})")
}

fn message(error: Error) -> &'static str {
    match error {
        Error::Name => t!("Enter a collection name of 1 to 128 characters."),
        Error::Duplicate => t!("A local collection already has this name."),
        Error::Limit => t!("You can have up to 256 local collections."),
        Error::Busy => t!("Local collections are busy. Try again."),
        Error::Stale => t!("Local collections changed. Review them and try again."),
        Error::Account | Error::Storage => t!("Local collections unavailable. Reopen to retry."),
    }
}

// Prefer the successor at the deleted ordinal, then the preceding last group.
fn neighbor_after_delete(removed: usize, remaining: usize) -> Option<usize> {
    remaining.checked_sub(1).map(|last| removed.min(last))
}

// Only invalidate the filter that names the deleted Aurora-owned shelf.
// Raw Steam filters and other owners' shelves may have the same visible name.
fn clear_deleted_filter(filter: &mut Option<super::LibraryFilter>, key: &str) {
    if matches!(filter.as_ref(), Some(super::LibraryFilter::Collection(current)) if current == key) {
        *filter = None;
    }
}

const MAX_LOCAL_SYNC_NAME_CHARS: usize = 128;
const MAX_LOCAL_SYNC_APPIDS: usize = 4096;

/// Same identity for local imports, native review, and replay checks.
pub(super) fn normalized_shelf_name(name: &str) -> String {
    name.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>().join(" ")
}

fn matching_shelf(shelf: &Shelf, name: &str) -> Result<Option<usize>, Error> {
    let wanted = normalized_shelf_name(name);
    let mut hits = shelf.groups().iter().enumerate()
        .filter(|(_, group)| normalized_shelf_name(&group.name) == wanted);
    let first = hits.next().map(|(index, _)| index);
    if hits.next().is_some() { return Err(Error::Duplicate); }
    Ok(first)
}

fn validate_local_shelf_upsert<'a>(
    owner: SteamId,
    name: &'a str,
    appids: &[u32],
) -> Result<(&'a str, BTreeSet<AppId>), String> {
    if owner == 0 {
        return Err(message(Error::Account).to_owned());
    }
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_LOCAL_SYNC_NAME_CHARS
        || trimmed.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061c}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2060}'..='\u{206f}'
                        | '\u{feff}'
                )
        })
    {
        return Err(message(Error::Name).to_owned());
    }
    let clean_appids: BTreeSet<AppId> = appids.iter().copied().filter(|&id| id != 0).collect();
    if clean_appids.len() > MAX_LOCAL_SYNC_APPIDS {
        return Err("Too many games in collection.".to_owned());
    }
    Ok((trimmed, clean_appids))
}

/// Upserts a collection strictly inside Aurora's local Shelf (`collections.json`).
/// Uses a single batch `Edit::SetMany` / `Edit::CreateMany` atomic write + fsync.
/// Returns `(shelf_id, member_count)`. NEVER reads or mutates Steam VDFs.
pub(crate) fn upsert_local_shelf_collection(
    owner: model::SteamId,
    name: &str,
    appids: &[u32],
) -> Result<(String, usize), String> {
    let (trimmed, clean_appids) = validate_local_shelf_upsert(owner, name, appids)?;
    let mut shelf = Shelf::load(owner).map_err(|e| message(e).to_owned())?;
    if let Some(index) = matching_shelf(&shelf, trimmed).map_err(|e| message(e).to_owned())? {
        let key = shelf.id(index);
        let old = &shelf.groups()[index].games;
        let additions: Vec<_> = clean_appids.difference(old).copied().collect();
        // Even a no-op replay must check the selected shelf generation under
        // its existing lock. Empty SetMany validates without writing JSON.
        shelf.apply(owner, Edit::SetMany(key, additions)).map_err(|e| message(e).to_owned())?;
        return Ok((key.to_string(), shelf.groups()[index].games.len()));
    }
    let batch: Vec<_> = clean_appids.into_iter().collect();
    if batch.is_empty() {
        return Err("Collection must include at least one valid game.".to_owned());
    }
    let count = batch.len();
    let display_name = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    shelf
        .apply(owner, Edit::CreateMany(&display_name, batch))
        .map_err(|e| message(e).to_owned())?;
    let key = shelf
        .groups()
        .len()
        .checked_sub(1)
        .map(|i| shelf.id(i))
        .ok_or_else(|| message(Error::Storage).to_owned())?;
    Ok((key.to_string(), count))
}

/// Opaque full persistent snapshot captured for one native Tech review.
pub(super) struct TechShelfReview {
    owner: SteamId,
    shelf: Shelf,
    index: Option<usize>,
    name: String,
}

impl TechShelfReview {
    pub(super) fn capture(owner: SteamId, requested: &str) -> Result<Self, Error> {
        let (name, _) = validate_local_shelf_upsert(owner, requested, &[])
            .map_err(|_| Error::Name)?;
        let shelf = Shelf::load(owner)?;
        let index = matching_shelf(&shelf, name)?;
        Ok(Self { owner, shelf, index, name: name.to_owned() })
    }

    pub(super) fn before(&self) -> Option<(u64, &client::collections::Entry)> {
        self.index.map(|i| (self.shelf.id(i), &self.shelf.groups()[i]))
    }

    pub(super) fn commit(
        mut self, after: Option<BTreeSet<AppId>>,
    ) -> Result<(u64, Option<client::collections::Entry>), Error> {
        // apply compares the complete snapshot (including persistent generation)
        // under its stable lock and replaces the JSON once, or changes nothing.
        match (self.index, after) {
            (Some(i), Some(ids)) => {
                let id = self.shelf.id(i);
                self.shelf.apply(self.owner, Edit::ReplaceMembers(id, ids))?;
                Ok((id, Some(self.shelf.groups()[i].clone())))
            }
            (Some(i), None) => {
                let id = self.shelf.id(i);
                self.shelf.apply(self.owner, Edit::Delete(id))?;
                Ok((id, None))
            }
            (None, Some(ids)) => {
                let i = self.shelf.groups().len();
                self.shelf.apply(self.owner, Edit::CreateMany(&self.name, ids.into_iter().collect()))?;
                Ok((self.shelf.id(i), Some(self.shelf.groups()[i].clone())))
            }
            (None, None) => Err(Error::Stale),
        }
    }
}

// The presentation guard must describe the exact modal and its hit geometry.
// If the view is resized, re-clipped, or an editor moves around the OSK, a
// previous frame at another position must not authorize a same-point click.
fn collection_d01_identity(identity: Id, card: Rect, screen: Rect, clip: Rect, scale: f32) -> Id {
    let bits = |r: Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
    identity.with((bits(card), bits(screen), bits(clip.intersect(screen)), scale.to_bits()))
}

fn collection_editor_base_id(
    owner: SteamId,
    subject: EditSubject,
    page_focus_epoch: u64,
    edit_target: Option<u64>,
    valid_target: bool,
    shelf_generation: Option<u64>,
    draft_empty: bool,
    rule_mode: bool,
    rule_preview: Option<(usize, usize, usize)>,
    rename_read_only: bool,
    rename_pending: bool,
    text_pct: u8,
) -> Id {
    Id::new((
        ("collection-editor", owner, subject, page_focus_epoch),
        (edit_target, valid_target, shelf_generation),
        (draft_empty, rule_mode, rule_preview, rename_read_only, rename_pending),
        text_pct,
    ))
}

// Keep real hit processing separate from dispatch. Focus::item consumes a
// controller A even when a registered item is clipped; no blocked click or
// confirm may be queued/replayed once the 500ms card is visible.
fn collection_d01_positive(ui: &Ui, ready: bool, activated: bool, card: Rect, target: Rect, clip: Rect) -> bool {
    let visible = clip.intersect(ui.clip_rect());
    ready && activated && ui.is_enabled() && ui.is_visible()
        && card.is_positive() && card.is_finite() && visible.contains_rect(card)
        && target.is_positive() && target.is_finite() && visible.contains_rect(target)
        && ui.is_rect_visible(target) && super::handoff::focused(ui.ctx())
}

// Both skins reconcile the same receipt. A newer shelf can retire the
// editor without saying its original rename succeeded or was undone.
fn apply_rename(bp: &mut BigPicture, f: &mut Frame, owner: SteamId, key: u64, draft: &str,
    field: Id) {
    if super::identity::viewer(&f.app.state) != Some(owner) || f.app.demo {
        reset(bp);
        return;
    }
    match bp.local_groups.submit_rename(owner, bp.page_focus_epoch, key, draft) {
        RenameStep::Confirmed => {
            bp.local_groups.finish_confirmed_rename(key);
            finish_rename_ui(bp, field);
        }
        RenameStep::Superseded { return_to, removed } => {
            bp.local_groups.finish_rename_return(return_to);
            if removed {
                clear_deleted_filter(&mut bp.library_filter, &bp.local_groups.key(key));
            }
            // Return to the current list; opening Rename again starts a fresh
            // review of the surviving exact key with a separate Save gesture.
            finish_rename_ui(bp, field);
            let notice = if removed {
                t!("Rename not confirmed. The original collection was removed.")
            } else {
                t!("Rename not confirmed. Review the current collection to try again.")
            };
            f.actions.push(Action::Toast(notice.into()));
        }
        RenameStep::Review => {
            bp.focus.pause_frame();
            bp.library_cache = None;
            f.actions.push(Action::Toast(message(Error::Stale).into()));
        }
        RenameStep::Rejected(error) => {
            // Keep draft, mode and focused control on the same visit.
            f.actions.push(Action::Toast(message(error).into()));
        }
        RenameStep::Pending => {
            // There was an atomic write, not a verified rename. Preserve the
            // same editor and draft; the affirmative control now reads only.
            bp.library_cache = None;
            f.actions.push(Action::Toast(t!("Not confirmed").into()));
        }
    }
}

fn finish_rename_ui(bp: &mut BigPicture, field: Id) {
    bp.library_search_open = false;
    bp.focus.pause_frame();
    bp.focus.suppress_drawer_pointer();
    bp.focus.current = Some(field);
    bp.focus.by_pointer = false;
    bp.library_cache = None;
}

fn drain_blocked_d01(focus: &mut super::focus::Focus, ready: bool) {
    if !ready {
        focus.take_press();
    }
}

fn membership_visit(bp: &BigPicture, f: &Frame, owner: SteamId, subject: EditSubject) -> MembershipVisit {
    MembershipVisit { owner, login: f.app.state.launch_epoch, subject, visit: bp.page_focus_epoch }
}

fn membership_surface(bp: &BigPicture, ui: &Ui, f: &Frame, visit: MembershipVisit) -> bool {
    bp.active && !bp.in_game() && !f.app.demo && !f.app.exiting && visit.login != 0
        && super::identity::viewer(&f.app.state) == Some(visit.owner)
        && bp.local_groups.owner == visit.owner
        && {
            let page = bp.page();
            let subject_matches=match &page {
                Page::LocalCollections(owner,app)=>*owner==visit.owner && visit.subject==EditSubject::Steam(*app),
                Page::LocalCollectionEdit(owner,origin)=>*owner==visit.owner && visit.subject==origin.subject(),
                _=>false,
            };
            subject_matches && bp.page_focus_frame_current(&page,visit.visit)
        }
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.osk_open() && !bp.pin_modal_open()
        && !bp.launch_dialog && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.is_lock_screen_active() && preview_ui_active(ui) && ui.is_visible()
        && ui.opacity() >= 0.99 && !ui.ctx().will_discard()
}

fn reveal_returned_tile(scroll: &mut super::focus::Scroller, tile: Rect, clip: Rect) {
    if !tile.is_positive() || !clip.is_positive() {
        return;
    }
    // On a short view, reveal the leading edge instead of ignoring the
    // restored tile. Do not chase its impossible-to-fit trailing edge.
    let leading_end = tile.top() + tile.height().min(clip.height());
    if tile.top() < clip.top() || leading_end > clip.bottom() {
        let y = tile.top() - clip.top() + scroll.pos;
        scroll.reveal(y, y + tile.height(), clip.height(), 0.0);
    }
}

fn collection_options_entry(facet: bool, title_rule: bool) -> u8 {
    if facet { 5 } else if title_rule { 12 } else { 11 }
}

fn collection_modal_inner(card: Rect, scale: f32) -> (f32, f32) {
    let pad = (28.0 * scale).min(card.width() * 0.15);
    (card.left() + pad, (card.width() - 2.0 * pad).max(0.0))
}

// Use the animated card's actual extent for both paint and hit bounds. The
// minimum hit size selects a stacked layout, never a row wider than its card.
fn collection_modal_actions(card: Rect, scale: f32, bottom_pad: f32) -> [Rect; 2] {
    let (left, width) = collection_modal_inner(card, scale);
    let min_hit = super::paint::MIN_HIT_TARGET_PX;
    let gap = (zoo::MODAL_BUTTON_ROW_GAP_CSS * scale).min(width * 0.10);
    let bottom = card.bottom() - (bottom_pad * scale).min(card.height() * 0.12);
    let available = (bottom - card.top()).max(0.0);
    let nominal = (zoo::BUTTON_HEIGHT_CSS * scale).max(min_hit);
    if width < 2.0 * min_hit + gap && available >= 2.0 * min_hit + gap {
        let height = nominal.min((available - gap) * 0.5);
        let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, height));
        [row(bottom - 2.0 * height - gap), row(bottom - height)]
    } else {
        let height = nominal.min(available);
        let button_width = (width - gap).max(0.0) * 0.5;
        let row = |x| Rect::from_min_size(pos2(x, bottom - height), vec2(button_width, height));
        [row(left), row(left + button_width + gap)]
    }
}

fn collection_scroll(
    slot: &mut Option<(Id, super::focus::Scroller)>, id: Id,
) -> &mut super::focus::Scroller {
    if slot.as_ref().is_none_or(|(old, _)| *old != id) {
        *slot = Some((id, Default::default()));
    }
    &mut slot.as_mut().expect("scope established").1
}

fn collection_scroll_body(
    scroll: &mut super::focus::Scroller,
    ui: &Ui,
    focus: &mut super::focus::Focus,
    bounds: Rect,
    content_height: f32,
    stick: f32,
    active: bool,
    scale: f32,
    measured_rows: u64,
) -> (f32, bool) {
    scroll.clamp(content_height, bounds.height());
    if !bounds.is_positive() || content_height <= bounds.height() {
        let retired = scroll.cancel_drawer_gesture();
        if retired {
            focus.suppress_drawer_pointer();
            focus.take_press();
        }
        return (0.0, retired);
    }
    let drag = scroll.drawer_gesture(ui, focus, bounds, active);
    let stick = if active && stick.is_finite() { stick } else { 0.0 };
    let wheel = scroll.root_drawer_wheel_y(ui, focus, bounds, content_height, scale, measured_rows, active, stick != 0.0);
    let previous = scroll.pos;
    scroll.target += stick - wheel;
    scroll.clamp(content_height, bounds.height());
    scroll.pos = scroll.target;
    let reading = drag || stick != 0.0 || wheel != 0.0 || previous != scroll.pos;
    if reading {
        focus.take_press();
        ui.ctx().request_repaint();
    }
    (scroll.pos, reading)
}

fn collection_title_layout(p: &egui::Painter, text: &str, width: f32, scale: f32, rows: usize) -> std::sync::Arc<egui::Galley> {
    let mut job = zoo::ZooTypeStyle::HeadingEmphasis.layout_job(text, width.max(1.0), scale);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

fn collection_notice_body(
    card: Rect, actions: [Rect; 2], clip: Rect, s: f32, pad: f32,
) -> Rect {
    let (left, width) = collection_modal_inner(card, s);
    let bottom = actions[0].top().min(actions[1].top()) - 8.0 * s;
    Rect::from_min_max(pos2(left, card.top() + (pad * s).min(card.height() * 0.18)),
        pos2(left + width, bottom)).intersect(clip)
}

fn paint_collection_notice(
    ui: &Ui, focus: &mut super::focus::Focus,
    scroll: &mut super::focus::Scroller, bounds: Rect,
    title: &str, message: &str, scale: f32, text_s: f32,
    text_pct: u8, stick: f32, active: bool,
) -> bool {
    if !bounds.is_positive() { return false; }
    let p = ui.painter().with_clip_rect(bounds);
    let heading = collection_title_layout(&p, title, bounds.width(), text_s, if text_pct == 100 { 1 } else { 12 });
    let gap = 12.0 * scale;
    let body = super::paint::wrapped_galley(&p, message, ui::widgets::font(16.0 * text_s),
        SpPalette::FIELD_LABEL, bounds.width(), if text_pct == 100 { 3 } else { 24 });
    let height = heading.size().y + gap + body.size().y;
    let (offset, reading) = collection_scroll_body(scroll, ui, focus, bounds, height, stick, active,
        text_s, height.to_bits().into());
    let y = bounds.top() - offset;
    let next = y + heading.size().y + gap;
    p.galley(pos2(bounds.left(), y), heading, SpPalette::HIGH_EMPHASIS);
    p.galley(pos2(bounds.left(), next), body, SpPalette::FIELD_LABEL);
    reading
}

#[derive(Clone, Copy)]
struct CollectionOptionRows {
    rows: [Rect; 5],
    height: f32,
}

fn collection_menu_metrics(
    p: &egui::Painter, screen: Rect, title: &str, labels: [&str; 5], vs: f32, text_pct: u8,
) -> (f32, f32, [f32; 5], bool) {
    let text_s = vs * f32::from(text_pct) / 100.0;
    let pad = zoo::CONTEXT_MENU_PAD_CSS * vs;
    let measure = |label: &str, font| p.layout_no_wrap(label.to_owned(), font, Color32::WHITE).size().x;
    let preferred_width = labels.iter().map(|label| measure(label, ui::widgets::font(16.0 * text_s)))
        .fold(measure(title, ui::widgets::font_semibold(14.5 * text_s)), f32::max);
    let safe_width = (screen.width() - 32.0 * vs).max(screen.width() * 0.75).max(0.0);
    let normal_width = 300.0 * vs;
    let menu_w = if text_pct == 100 { normal_width } else { normal_width.max(preferred_width + 2.0 * pad) }
        .min(safe_width);
    let label_width = (menu_w - 2.0 * pad.min(menu_w * 0.15)).max(1.0);
    let wrap = preferred_width > label_width || text_pct != 100;
    let min_hit = super::paint::MIN_HIT_TARGET_PX;
    let natural = (super::steam_skin::SpMetrics::FIELD_ROW_HEIGHT * vs).max(min_hit);
    let max_row = (screen.height() - 2.0 * vs).max(min_hit);
    let row_heights = labels.map(|label| {
        let h = if wrap {
            super::paint::wrapped_galley(p, label, ui::widgets::font(16.0 * text_s),
                Color32::WHITE, label_width, 4).size().y + 12.0 * vs
        } else { 0.0 };
        natural.max(h).min(max_row)
    });
    (menu_w, label_width, row_heights, wrap)
}

fn collection_option_rows(card: Rect, div: f32, row_heights: [f32; 5]) -> CollectionOptionRows {
    let mut y = card.top();
    let rows = std::array::from_fn(|i| {
        let r = Rect::from_min_size(pos2(card.left(), y), vec2(card.width(), row_heights[i]));
        y = r.bottom() + if [0, 3].contains(&i) { div } else { 0.0 };
        r
    });
    CollectionOptionRows { rows, height: y - card.top() }
}

fn collection_menu_label(
    painter: &egui::Painter, r: Rect, label: &str, focused: bool, enabled: bool,
    high_contrast: bool, s: f32, text_s: f32, wrap: bool,
) {
    if !wrap {
        zoo::paint_context_menu_row(painter, r, label, focused, enabled, high_contrast, s);
        return;
    }
    let fill = if focused && enabled {
        if high_contrast { Color32::WHITE } else { zoo::CONTEXT_MENU_FOCUSED_BG }
    } else { zoo::CONTEXT_MENU_BG };
    let ink = if !enabled { SpPalette::GREYNEUTRAL_10 }
        else if focused && high_contrast { Color32::BLACK }
        else if focused { zoo::CONTEXT_MENU_FOCUSED_INK }
        else { zoo::CONTEXT_MENU_IDLE_INK };
    painter.rect_filled(r, egui::CornerRadius::ZERO, fill);
    let p = painter.with_clip_rect(r.intersect(painter.clip_rect()));
    let pad = (zoo::CONTEXT_MENU_PAD_CSS * s).min(r.width() * 0.15);
    let galley = super::paint::wrapped_galley(&p, label, ui::widgets::font(16.0 * text_s), ink,
        (r.width() - 2.0 * pad).max(1.0), 4);
    let y = r.center().y - galley.size().y * 0.5;
    p.galley(pos2(r.left() + pad, y), galley, ink);
}

/// LocalCollections receives the already keyboard-reserved root Frame.view.
/// Intersect it with the actual painter clip; do not measure a second OSK.
fn collection_editor_aperture(view: Rect, clip: Rect) -> Option<Rect> {
    let avail = view.intersect(clip);
    (avail.is_finite() && avail.is_positive()).then_some(avail)
}

#[derive(Clone, Copy)]
struct CollectionEditorBody {
    title_y: Option<f32>,
    field: Rect,
    actions: Option<[Rect; 2]>,
}

#[cfg(test)]
fn collection_editor_body(card: Rect, s: f32, keyboard: bool) -> CollectionEditorBody {
    collection_editor_measured_body(card, s, keyboard, 40.0 * s, 0.0)
}

fn collection_editor_measured_body(
    card: Rect, s: f32, keyboard: bool, title_height: f32, feedback_height: f32,
) -> CollectionEditorBody {
    let (left, width) = collection_modal_inner(card, s);
    let min_hit = super::paint::MIN_HIT_TARGET_PX;
    let field_h = (52.0 * s).max(min_hit);
    let actions = collection_modal_actions(card, s, 24.0);
    let action_top = actions[0].top().min(actions[1].top());
    let actions_visible = actions.iter().all(|r| r.is_positive() && card.contains_rect(*r)
        && r.width() >= min_hit && r.height() >= min_hit);
    let normal_title = card.top() + 24.0 * s;
    let normal_y = normal_title + title_height;
    let base_bottom = action_top - 8.0 * s;
    let normal_bottom = if base_bottom - card.top() - feedback_height >= field_h + 8.0 * s {
        base_bottom - feedback_height
    } else { base_bottom };
    // When the keyboard already owns input, a cramped card must prioritize
    // the actual draft. Inactive save/cancel rows return with the normal
    // editor on Done/Back; they never cover the field or consume a gesture.
    let compact_keyboard = keyboard && (!actions_visible || normal_y + field_h > normal_bottom);
    let keep_actions = !compact_keyboard && actions_visible && normal_bottom - card.top() >= min_hit;
    let pad = (8.0 * s).min(card.height() * 0.08).max(0.0);
    let limit = if keep_actions { normal_bottom } else { card.bottom() - pad };
    let has_title = normal_y + field_h <= limit;
    let title_y = has_title.then_some(normal_title);
    let field_y = if has_title { normal_y } else { (card.top() + pad).min(limit.max(card.top())) };
    let field_h = field_h.min((limit - field_y).max(0.0));
    let field = Rect::from_min_size(pos2(left, field_y), vec2(width, field_h));
    CollectionEditorBody { title_y, field, actions: keep_actions.then_some(actions) }
}

struct CollectionRulePreview {
    actions: [Rect; 2],
    compact: bool,
    origin: egui::Pos2,
    galley: std::sync::Arc<egui::Galley>,
}

fn collection_rule_preview(
    painter: &egui::Painter, card: Rect, body: CollectionEditorBody,
    status: &str, vs: f32, text_s: f32,
) -> Option<CollectionRulePreview> {
    let clip = painter.clip_rect();
    let (left, width) = collection_modal_inner(card, vs);
    let min_hit = super::paint::MIN_HIT_TARGET_PX;
    let actions = body.actions.unwrap_or_else(|| collection_modal_actions(card, vs, 24.0));
    if !actions.iter().all(|r| clip.contains_rect(*r) && r.width() >= min_hit && r.height() >= min_hit) {
        return None;
    }
    let ink = SpPalette::FIELD_LABEL;
    let galley = painter.layout(status.to_owned(), ui::widgets::font(14.0 * text_s), ink, width);
    let bottom = actions[0].top().min(actions[1].top()) - 4.0 * vs;
    let place = |top: f32, compact| {
        let origin = pos2(left, top + (bottom - top - galley.size().y) * 0.5);
        let bounds = Rect::from_min_size(origin, galley.size());
        (bounds.is_finite() && bounds.is_positive() && clip.contains_rect(bounds)
            && bounds.top() >= top && bounds.bottom() <= bottom && bounds.right() <= left + width)
            .then(|| CollectionRulePreview { actions, compact, origin, galley: galley.clone() })
    };
    // The compact review is its own step: prioritize the whole count and both
    // actions over the already-entered field/title, without shrinking text.
    body.actions.and_then(|_| place(body.field.bottom() + 4.0 * vs, false))
        .or_else(|| place(card.top() + 4.0 * vs, true))
}

fn collection_editor_field_hit(clip: Rect, field: Rect) -> bool {
    field.is_finite() && clip.contains_rect(field)
        && field.height() >= super::paint::MIN_HIT_TARGET_PX
        && field.width() >= super::paint::MIN_HIT_TARGET_PX
}

fn collection_editor_field_interactive(clip: Rect, field: Rect, keyboard: bool, rename_pending: bool) -> bool {
    // A written-but-unconfirmed receipt offers Refresh/Close only. Its
    // draft remains visible, but no focusable text field with a dead A.
    !keyboard && !rename_pending && collection_editor_field_hit(clip, field)
}

fn collection_editor_field_ink(field: Rect, s: f32) -> (Rect, f32) {
    // Keep the same horizontally scrolling single-line painter even in the
    // short keyboard-only presentation. Never invert its text/caret clip.
    let pad_x = (zoo::TEXT_INPUT_PAD_X_CSS * s).min(field.width() * 0.15).max(0.0);
    let pad_y = (6.0 * s).min(field.height() * 0.15).max(0.0);
    let inner = field.shrink2(vec2(pad_x, pad_y));
    (inner, (18.0 * s).min((inner.height() * 0.85).max(1.0)))
}

fn begin_local_collection_keyboard(bp: &mut BigPicture, caret: usize, ctx: &egui::Context) {
    if let Some(editor) = &mut bp.local_groups.rule_editor {
        editor.review = None;
        editor.review_visible_frame = None;
        editor.error = None;
    }
    bp.osk.caret = caret;
    bp.library_search_open = true;
    bp.osk.reset_focus();
    ctx.request_repaint();
}

pub(super) fn page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,top:f32,owner:SteamId,app:AppId)->f32 {
    edit_page(bp,ui,f,top,owner,EditSubject::Steam(app),None)
}
pub(super) fn local_edit_page(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,top:f32,owner:SteamId,origin:CollectionEditOrigin)->f32 {
    edit_page(bp,ui,f,top,owner,origin.subject(),Some(origin))
}
fn edit_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, owner: SteamId, subject:EditSubject, origin:Option<CollectionEditOrigin>) -> f32 {
    if f.app.demo || !subject.valid() || super::identity::viewer(&f.app.state) != Some(owner) || f.app.state.launch_epoch==0 {
        reset(bp);
        return 0.0;
    }
    // Root and shortcut subjects are never converted to Steam AppIDs.
    let root_key=match subject {EditSubject::Root(key)=>Some(key),_=>None};
    let steam_app=match subject {EditSubject::Steam(id)=>Some(id),_=>None};
    let shortcut=match &origin {
        Some(CollectionEditOrigin::Shortcut{key,member,..})=>{
            let Some(row)=current_typed_shortcut(f,owner,*key,member) else {
                if preview_ui_active(ui) {bp.back(f.now);}
                return 0.0;
            };
            Some(row)
        }
        _=>None,
    };
    let visit = membership_visit(bp, f, owner, subject);
    if origin.as_ref().is_some_and(|source|match source { CollectionEditOrigin::Root{login,..}|CollectionEditOrigin::Shortcut{login,..}=>*login!=visit.login }) {
        if preview_ui_active(ui){bp.back(f.now);}return 0.0;
    }
    let entering=bp.local_groups.edit_visit!=Some(visit);
    let scope_changed = bp.local_groups.bind_edit_visit(visit);
    bp.local_groups.refresh(owner);
    bp.local_groups.edit_visit = Some(visit);
    if entering {
        if let Some(source)=&origin {
            let (key,generation,manual)=match source {
                CollectionEditOrigin::Root{key,generation,login} if *login==visit.login=>(*key,*generation,false),
                CollectionEditOrigin::Shortcut{group,generation,login,..} if *login==visit.login=>(*group,*generation,true),
                _=>{if preview_ui_active(ui){bp.back(f.now);}return 0.0;}
            };
            let current=if manual {bp.local_groups.manual_group_generation(owner,key)}
                else {bp.local_groups.group_generation(owner,key)};
            if current!=Some(generation) {
                if preview_ui_active(ui) {bp.back(f.now);}
                return 0.0;
            }
            if root_key.is_some() {bp.local_groups.mode=Mode::Options(key);}
        }
    } else if root_key.is_some() && bp.local_groups.mode==Mode::Browse {
        if preview_ui_active(ui) {bp.back(f.now);}
        return 0.0;
    }
    if scope_changed || entering && origin.is_some() {
        bp.library_search_open = false;
        bp.osk.reset_focus();
        if preview_ui_active(ui) {
            bp.focus.pause_frame();
            bp.focus.suppress_drawer_pointer();
            bp.focus.current = None;
            bp.preferred = None;
        }
        ui.ctx().request_repaint();
    }

    if let Some(CollectionEditOrigin::Shortcut{group,..})=&origin
        && bp.local_groups.manual_group_generation(owner,*group).is_none(){
        if preview_ui_active(ui){bp.back(f.now);}return 0.0;
    }
    let mode = bp.local_groups.mode;
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    if !steam_skin && origin.is_some() { return 0.0; }
    if !steam_skin {
        bp.local_groups.membership_input.clear();
    }
    if !steam_skin && matches!(mode, Mode::Rules(_)) {
        // The fallback page uses this same text buffer for static creation.
        // Retire the scoped rule before that page can interpret its draft.
        bp.local_groups.cancel();
        bp.library_search_open = false;
        bp.osk.reset_focus();
        bp.focus.pause_frame();
        ui.ctx().request_repaint();
        return 0.0;
    }
    let item = |code: u8, key: u64| Id::unique(("local-membership", owner, subject, code, key));
    if !steam_skin && preview_ui_active(ui) {
        // Same durable-key fallback as the Steam grid, including the last
        // group deleted while the previous editor was open.
        if let Some(target) = bp.local_groups.take_compact_group_return(true) {
            bp.focus.pause_frame();
            bp.focus.current = None;
            bp.focus.by_pointer = false;
            bp.preferred = Some(target.map_or_else(|| item(1, 0), |key| item(4, key)));
        }
    }

    let game = steam_app.map(|id|collection_titles(f.app)(id).to_string())
        .or_else(||shortcut.as_ref().map(|(_,title)|title.clone())).unwrap_or_else(||t!("Local collections").into());
    let mut y = top + 20.0 * s;

    if steam_skin {
        let vs = super::screens::steam_views_scale(bp, ui, f);
        let vp_fill = Rect::from_min_size(
            pos2(f.view.left(), top),
            vec2(f.view.width(), f.view.height().max(720.0 * vs)),
        );
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);

        let error = bp.local_groups.shelf.is_none();
        let modal_open = error
            || mode != Mode::Browse
            || !bp.local_groups.draft.is_empty()
            || bp.library_search_open;
        let text_pct = super::steam_ui::settings_paint::native_text_scale_pct(ui.ctx());
        let text_s = vs * f32::from(text_pct) / 100.0;
        if !error && !matches!(mode, Mode::Options(_) | Mode::Delete(_)) {
            bp.local_groups.modal_scroll = None;
        }
        let frame = ui.ctx().cumulative_frame_nr();
        let (back_key, options_key, manual_scroll, pointer_busy, repeated_confirm) = ui.input(|input| {
            let raw = &input.raw.events;
            (
                raw.iter().any(|event| matches!(event, egui::Event::Key {
                    key: egui::Key::Escape, pressed: true, ..
                })),
                f.start || f.x || input.key_pressed(egui::Key::F9),
                f.stick_scroll != 0.0 || input.smooth_scroll_delta != egui::Vec2::ZERO
                    || input.is_scrolling() || raw.iter().any(|event| matches!(event,
                        egui::Event::MouseWheel { delta, phase: egui::TouchPhase::Move, .. }
                            if *delta != egui::Vec2::ZERO)),
                input.pointer.any_down() || input.pointer.any_pressed() || input.pointer.any_released()
                    || input.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })),
                raw.iter().any(|event| matches!(event, egui::Event::Key {
                    key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, ..
                })),
            )
        });
        let first_draw = bp.local_groups.membership_input.begin(frame);
        let browse = preview_ui_active(ui) && !modal_open && !back_key && !scope_changed;
        let restoring = bp.local_groups.reveal_group.is_some()
            || bp.local_groups.recovered_group_frame.as_ref().is_some_and(|(seen, _)| *seen == frame);
        // OSK, options and a pending return get first refusal before tabs/tiles can consume A.
        if browse && (f.y || options_key || restoring) {
            bp.focus.take_press();
        }
        if !browse {
            bp.local_groups.membership_input.clear();
        }
        let tab_bottom = super::screens::draw_steam_library_collections_tab_bar(
            bp, ui, f, top, browse && !restoring, vs,
        );
        let pad_x = (38.0 * vs).min(f.view.width() * 0.08);
        let left = f.view.left() + pad_x;
        let width = (f.view.width() - 2.0 * pad_x).max(1.0);
        y = tab_bottom + 28.0 * vs;

        if error {
            bp.local_groups.repark_group_frame(frame);
            let card_w = super::steam_ui::modals::confirm_card_width(f.view, vs);
            let card_h = (220.0 * vs + 80.0 * (text_s - vs)).min(f.view.height());
            let card = Rect::from_center_size(f.view.center(), vec2(card_w, card_h));
            let identity = collection_d01_identity(Id::new((owner,subject,bp.page_focus_epoch,text_pct,"collection-error")), card, f.view, ui.clip_rect(), vs);
            let active = ui.is_enabled() && !bp.library_search_open;
            let (card,_,entrance) = zoo::paint_d01_entrance_gated(ui,f.view,card,vs,active,identity,true,1.0);
            let ready = entrance.confirmation_allowed();
            let actions = collection_modal_actions(card, vs, 24.0);
            let [back_r, retry_r] = actions;
            let clip = card.intersect(ui.clip_rect());
            let reading = paint_collection_notice(ui, &mut bp.focus,
                collection_scroll(&mut bp.local_groups.modal_scroll, identity),
                collection_notice_body(card, actions, clip, vs, 24.0),
                t!("Local collections"), message(Error::Storage), vs, text_s, text_pct, if first_draw { f.stick_scroll } else { 0.0 }, active);
            if zoo::zoo_focus_button(ui, &mut bp.focus, item(0, 0), back_r, clip, Some(icons::CARET_LEFT), t!("Back"), zoo::ZooButtonState::Idle, false, true, vs).activated && !bp.library_search_open {
                bp.back(f.now);
                return 0.0;
            }
            let retry_hit = zoo::zoo_focus_button(ui, &mut bp.focus, item(10, 0), retry_r, clip, Some(icons::CHECK), t!("Try again"), zoo::ZooButtonState::PrimaryBlue, false, true, vs);
            drain_blocked_d01(&mut bp.focus, ready);
            if !reading && collection_d01_positive(ui, ready, retry_hit.activated, card, retry_r, clip.intersect(f.view)) && !bp.library_search_open {
                bp.local_groups.retry();
                ui.ctx().request_repaint();
                return 0.0;
            }
            return f.view.height();
        }

        let groups: Vec<_> = bp
            .local_groups
            .shelf
            .as_ref()
            .expect("checked")
            .groups()
            .iter()
            .enumerate()
            .filter(|(i,_)| {
                let shelf=bp.local_groups.shelf.as_ref().expect("checked");
                let key=shelf.id(*i);
                root_key.is_none_or(|root|key==root) && (shortcut.is_none() || (shelf.title_rule(key).is_none() && shelf.facet_rule(key).is_none()))
            })
            .map(|(i, g)| {
                let collage: Vec<AppId> = g.games.iter().copied().take(4).collect();
                (
                    bp.local_groups.shelf.as_ref().expect("checked").id(i),
                    g.name.clone(),
                    bp.local_groups.shelf.as_ref().expect("checked").member_count(bp.local_groups.shelf.as_ref().expect("checked").id(i)).unwrap_or(g.games.len()),
                    steam_app.is_some_and(|app|g.games.contains(&app)) || shortcut.as_ref().is_some_and(|(member,_)|bp.local_groups.shelf.as_ref().and_then(|s|s.members(s.id(i)).ok()).is_some_and(|members|members.contains(member))),
                    collage,
                )
            })
            .collect();
        let mut edit = None;
        let mut membership = None;
        let generation = bp.local_groups.shelf.as_ref().expect("checked").generation();
        let draft = bp.local_groups.draft.clone();

        // Always render the pure 6-column square `185×185` (`r=0px`) collection tile grid
        // beneath any active D01 modal (paint-only while a modal is open).
        // Zero inline Back row and zero inline Rename/Delete buttons under each tile!
        let cols = steam_collection_grid_cols(width, vs);
        let gap = (28.0 * vs).min(width * 0.03);
        let tile_side = ((width - gap * (cols.saturating_sub(1)) as f32) / cols as f32)
            .clamp(1.0, 185.0 * vs);
        let open_opts_key = browse && !restoring && options_key && !f.y
            && !bp.focus.moved && bp.focus.last_dir.is_none() && !f.lb && !f.rb;
        let mut grid_open = browse && !restoring;
        if steam_app.is_some() && grid_open && f.y && !bp.focus.moved {
            bp.osk.caret = draft.chars().count();
            bp.library_search_open = true;
            bp.osk.reset_focus();
            grid_open = false;
            ui.ctx().request_repaint();
        }
        let settled = {
            let sc = bp.scroller("page");
            !manual_scroll && sc.pos == sc.target
        };
        let sample_options = first_draw && settled && !restoring && !f.y && !f.lb && !f.rb
            && membership_surface(bp, ui, f, visit);
        let sample_grid = sample_options && !options_key;
        let card_clip = ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect());
        let return_surface = browse && card_clip.is_positive()
            && membership_surface(bp, ui, f, visit);
        let restore_ready = return_surface && settled && !pointer_busy && !bp.focus.moved
            && !options_key && !f.y && !f.lb && !f.rb;
        let recovered = bp.local_groups.recover_group_visible_frame(
            frame, return_surface, restore_ready, groups.iter().map(|g| g.0))
            .map(|key| key.map_or_else(|| item(1, 0), |key| item(4, key)));
        if let Some(id) = recovered {
            // No trailing A/Back click becomes a membership change. Keep the
            // selection through repeat layout passes in this same frame.
            bp.focus.pause_frame();
            bp.focus.suppress_drawer_pointer();
            bp.focus.current = Some(id);
            bp.focus.by_pointer = false;
            bp.preferred = Some(id);
            ui.ctx().request_repaint();
        }

        if steam_app.is_some() {
        // Slot 0: `+ New collection` square tile (`item(1, 0)`).
        let new_tile_r = Rect::from_min_size(pos2(left, y), vec2(tile_side, tile_side));
        if grid_open {
            bp.preferred = Some(item(1, 0));
        } else if recovered == Some(item(1, 0)) {
            reveal_returned_tile(bp.scroller("page"), new_tile_r, card_clip);
        }
        let new_hit = paint_steam_collection_tile(
            bp,
            ui,
            item(1, 0),
            new_tile_r,
            &format!("{}  {}", icons::PLUS, t!("New collection")),
            &game,
            &[],
            false,
            false,
            (grid_open && !options_key) || recovered.is_some(),
            vs,
        );
        if grid_open && !options_key && new_hit.activated {
            bp.osk.caret = draft.chars().count();
            bp.library_search_open = true;
            bp.osk.reset_focus();
            bp.focus.take_press();
            grid_open = false;
            ui.ctx().request_repaint();
        }

        }
        if steam_app.is_none() && grid_open {bp.preferred=groups.first().map(|g|item(4,g.0));}
        for (idx, (key, name, count, member, collage)) in groups.iter().enumerate() {
            let facet = bp.local_groups.shelf.as_ref().is_some_and(|s| s.facet_rule(*key).is_some());
            let dynamic = facet || bp.local_groups.shelf.as_ref().is_some_and(|s| s.title_rule(*key).is_some());
            let slot = idx + usize::from(steam_app.is_some());
            let col = slot % cols;
            let row_idx = slot / cols;
            let tx = left + col as f32 * (tile_side + gap);
            let ty = y + row_idx as f32 * (tile_side + gap);
            let tile_r = Rect::from_min_size(pos2(tx, ty), vec2(tile_side, tile_side));
            let count_text = if facet { t!("Dynamic collections").to_owned() } else if dynamic { format!("{} · {count}", t!("Dynamic collections")) } else { format!("({count})") };
            let id = item(4, *key);
            if recovered == Some(id) {
                reveal_returned_tile(bp.scroller("page"), tile_r, card_clip);
            }
            let controller = grid_open && bp.focus.controller_press_on(id);
            let tile_hit = paint_steam_collection_tile(
                bp,
                ui,
                id,
                tile_r,
                name,
                &count_text,
                collage,
                *member,
                false,
                grid_open || recovered.is_some(),
                vs,
            );
            // egui's secondary click also represents an actual touch hold.
            // Bind the opening edge to this fully visible, settled card.
            let secondary_or_hold = tile_hit.response.as_ref().is_some_and(|r| {
                r.enabled() && r.secondary_clicked()
            });
            let controller_options = tile_hit.focused && open_opts_key && !pointer_busy;
            let options_requested = secondary_or_hold || controller_options
                || ((dynamic || root_key.is_some()) && tile_hit.activated && !bp.focus.moved);
            let target = MembershipTarget { visit, key: *key, member: *member, generation };
            let card = MembershipCard { target, rect: tile_r, clip: card_clip };
            let response = tile_hit.response.as_ref();
            let complete = response.is_some_and(|r| {
                r.enabled() && r.rect == tile_r && r.interact_rect == tile_r
            });
            let directional = bp.focus.last_dir.is_some();
            let hit = MembershipHit {
                focused: tile_hit.focused,
                activated: tile_hit.activated,
                fresh_a: controller && bp.recording_fresh_a && !bp.focus.moved && !directional
                    && !pointer_busy && !repeated_confirm,
                allow_contact: !controller && !bp.recording_fresh_a && !directional && !secondary_or_hold,
                primary_click: response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary)),
            };
            let (menu_proof, primary_proof) = if grid_open && first_draw {
                ui.input(|input| {
                    let observer = &mut bp.local_groups.membership_input;
                    let menu = observer.options(frame, card, sample_options && complete,
                        tile_hit.focused, controller_options, secondary_or_hold, &input.events);
                    // Dynamic cards may open their options, never apply a
                    // membership toggle. They still need the original same
                    // painted card/physical A or touch release proof.
                    let primary = observer.card(frame, card, sample_grid && complete,
                        hit, &input.events);
                    (menu, primary)
                })
            } else { (false, false) };
            if grid_open && first_draw && settled && options_requested
                && (menu_proof || ((dynamic || root_key.is_some()) && primary_proof))
            {
                bp.local_groups.mode = Mode::Options(*key);
                bp.focus.current = Some(item(collection_options_entry(facet, dynamic), *key));
                bp.focus.by_pointer = false;
                bp.focus.pause_frame();
                bp.focus.suppress_drawer_pointer();
                grid_open = false;
                membership = None;
                ui.ctx().request_repaint();
            } else if grid_open && first_draw && options_requested
                && (controller_options || (dynamic && controller))
                && !super::recording_full_rect(tile_r, card_clip)
            {
                // Reveal but do not replay the edge after the scroll settles.
                bp.focus.redirect_direction(id);
                ui.ctx().request_repaint();
            } else if grid_open && !dynamic && root_key.is_none() && first_draw && !secondary_or_hold {
                if primary_proof && membership.is_none() {
                    membership = Some(target);
                } else if controller && tile_hit.activated && !pointer_busy && !directional
                    && !manual_scroll && !options_key && !f.y
                {
                    // Focus already consumed the edge. Follow the same card,
                    // including partial clipping, but never replay that edge.
                    if !super::recording_full_rect(tile_r, card_clip) {
                        bp.focus.redirect_direction(id);
                    }
                    ui.ctx().request_repaint();
                }
            }
        }
        if !grid_open {
            bp.local_groups.membership_input.clear();
        } else if first_draw {
            bp.local_groups.membership_input.retain_frame(frame);
        }
        let total_slots = groups.len() + usize::from(steam_app.is_some());
        let total_rows = total_slots.div_ceil(cols);
        y += total_rows as f32 * (tile_side + gap);

        if let Mode::Options(key) = mode {
            // Rule-backed groups are not directly mutable by Add/Remove.
            if let Some((_, name, count, member, _)) = groups.iter().find(|g| g.0 == key) {
                let screen = f.view.intersect(ui.max_rect()).intersect(ui.clip_rect());
                let high_contrast = bp.settings.ensure_accessibility_loaded().high_contrast;
                let toggle_lbl = if *member {
                    t!("Remove from collection")
                } else {
                    t!("Add to collection")
                };
                let facet = bp.local_groups.shelf.as_ref().is_some_and(|s| s.facet_rule(key).is_some());
                let dynamic = facet || bp.local_groups.shelf.as_ref().is_some_and(|s| s.title_rule(key).is_some());
                let rule_label = format!("{} · {}", t!("Local"), t!("Dynamic collections"));
                let rows_spec = [
                    (11u8, toggle_lbl, true, !dynamic && root_key.is_none()),
                    (12u8, rule_label.as_str(), false, shortcut.is_none() && !facet && (root_key.is_none() || dynamic)),
                    (5u8, t!("Rename local collection"), false, shortcut.is_none()),
                    (6u8, t!("Delete local collection"), true, shortcut.is_none()),
                    (0u8, t!("Cancel"), false, true),
                ];
                let title = collection_label(name, *count);
                let pad = zoo::CONTEXT_MENU_PAD_CSS * vs;
                let (menu_w, label_width, row_heights, wrap) = collection_menu_metrics(
                    ui.painter(), screen, &title, rows_spec.map(|(_, label, _, _)| label), vs, text_pct);

                let div_h = 2.0 * vs;
                // Keep room for a full row wherever the view can present one;
                // on short views the header yields before actionable geometry.
                let header_h = (40.0 * vs).max(23.0 * text_s + 12.0 * vs)
                    .min((screen.height() - div_h - row_heights.into_iter().fold(0.0_f32, f32::max)).max(0.0));
                let card_h = (header_h + div_h * 3.0 + row_heights.iter().sum::<f32>()).min(screen.height().max(0.0));
                let card = Rect::from_center_size(screen.center(), vec2(menu_w, card_h));
                let identity = collection_d01_identity(Id::new((owner,visit.login,subject,visit.visit,key,*member,generation,bp.local_groups.revision,text_pct,"collection-options")), card, screen, ui.clip_rect(), vs);
                let active = ui.is_enabled() && !bp.library_search_open && preview_ui_active(ui);
                let (card,chrome,entrance) = zoo::paint_d01_entrance_gated(ui,screen,card,vs,active,identity,true,1.0);
                let ready = entrance.confirmation_allowed();
                let clip = card.intersect(screen).intersect(ui.clip_rect());
                let mp = ui.painter().with_clip_rect(clip);
                let head_r = Rect::from_min_size(card.min, vec2(card.width(), header_h.min(card.height())));
                if head_r.is_positive() {
                    let p = mp.with_clip_rect(head_r.intersect(clip));
                    p.rect_filled(head_r, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_4);
                    super::paint::line(&p, pos2(head_r.left() + pad.min(head_r.width() * 0.15), head_r.center().y),
                        Align2::LEFT_CENTER, &title, ui::widgets::font_semibold(14.5 * text_s),
                        SpPalette::FIELD_LABEL, label_width);
                }
                let list_top = (head_r.bottom() + div_h).min(card.bottom());
                mp.rect_filled(Rect::from_min_max(pos2(card.left(), head_r.bottom()), pos2(card.right(), list_top)),
                    egui::CornerRadius::ZERO, Color32::BLACK);
                let list = Rect::from_min_max(pos2(card.left(), list_top), card.max).intersect(clip);
                let layout = collection_option_rows(list, div_h, row_heights);
                let scroll = collection_scroll(&mut bp.local_groups.modal_scroll, identity);
                let (offset, reading) = collection_scroll_body(scroll, ui, &mut bp.focus, list, layout.height,
                    if first_draw { f.stick_scroll } else { 0.0 }, active, text_s, layout.height.to_bits().into());
                let mp = mp.with_clip_rect(list);
                let mut close_opts = (!reading && chrome.dismissed_outside)
                    || ui.input(|i| i.key_pressed(egui::Key::Escape));
                let mut intent = None;
                for ((code, label, div_after, enabled), nominal) in rows_spec.into_iter().zip(layout.rows) {
                    let rid = item(code, key);
                    if code == if root_key.is_some() {5} else {collection_options_entry(facet, dynamic)} {
                        bp.preferred = Some(rid);
                    }
                    let r = nominal.translate(vec2(0.0, -offset));
                    if enabled {
                        let hit = bp.focus.item(ui, rid, r, list, super::focus::Place::Page);
                        if hit.focused { bp.focus.hide_ring(); }
                        collection_menu_label(&mp, r, label, hit.focused, true, high_contrast, vs, text_s, wrap);
                        if hit.activated && !bp.focus.moved && !reading && list.contains_rect(r) {
                            if code == 0 {
                                close_opts = true;
                            } else if !close_opts && intent.is_none()
                                && collection_d01_positive(ui, ready, hit.activated, card, r, clip)
                            {
                                intent = Some(code);
                            }
                        }
                    } else {
                        collection_menu_label(&mp, r, label, false, false, high_contrast, vs, text_s, wrap);
                    }
                    if div_after {
                        mp.rect_filled(Rect::from_min_size(pos2(card.left(), r.bottom()), vec2(card.width(), div_h)),
                            egui::CornerRadius::ZERO, Color32::BLACK);
                    }
                }
                if active && layout.height > list.height() {
                    let before = scroll.target;
                    scroll.follow_drawer(&bp.focus, list, reading);
                    scroll.clamp(layout.height, list.height());
                    if (scroll.target - before).abs() > 0.01 { ui.ctx().request_repaint(); }
                }
                drain_blocked_d01(&mut bp.focus, ready);
                // Cancel/outside/Escape wins even if A and a pointer click
                // arrive in the same frame, before any affirmative transition.
                if !close_opts {
                    match intent {
                        Some(11) if root_key.is_none() && !dynamic && first_draw && !back_key && !options_key && !f.y && !repeated_confirm => {
                            membership = Some(MembershipTarget { visit, key, member: *member, generation });
                            close_opts = true;
                        }
                        Some(12) if shortcut.is_none() && !facet && (root_key.is_none() || dynamic) && preview_ui_active(ui) => {
                            let draft = bp.local_groups.shelf.as_ref().and_then(|s| s.title_rule(key))
                                .map(|r| r.query().to_owned()).unwrap_or_default();
                            bp.local_groups.rule_editor = Some(RuleEditor::new(owner, bp.page_focus_epoch, key));
                            bp.local_groups.mode = Mode::Rules(key);
                            bp.local_groups.draft = draft;
                            bp.focus.pause_frame();
                            bp.focus.current = Some(item(1, 0));
                            bp.focus.by_pointer = false;
                            bp.osk.reset_focus();
                            ui.ctx().request_repaint();
                        }
                        Some(5) if shortcut.is_none() && bp.local_groups.begin_rename(owner, bp.page_focus_epoch, key, name) => {
                            bp.osk.caret = name.chars().count();
                            bp.focus.current = Some(item(1, 0));
                            bp.focus.by_pointer = false;
                            bp.library_search_open = true;
                            bp.osk.reset_focus();
                            ui.ctx().request_repaint();
                        }
                        Some(6) if shortcut.is_none() && first_draw && !back_key && !repeated_confirm
                            && membership_surface(bp, ui, f, visit)
                            && bp.local_groups.begin_delete(visit, key) => {
                            bp.focus.current = Some(item(0, 0));
                            bp.focus.by_pointer = false;
                            ui.ctx().request_repaint();
                        }
                        _ => {}
                    }
                }
                if close_opts && bp.local_groups.mode == Mode::Options(key) {
                    bp.local_groups.cancel();
                    bp.focus.take_press();
                    ui.ctx().request_repaint();
                }
            } else {
                bp.local_groups.cancel();
                bp.focus.pause_frame();
                bp.focus.suppress_drawer_pointer();
                ui.ctx().request_repaint();
            }
        } else if let Mode::Delete(key) = mode {
            // Centered D01 delete confirmation modal (Cancel strictly first & default-focused).
            let target_label = bp.local_groups.delete_target.as_ref().filter(|target| target.key == key && target.visit == visit)
                .map(|target| collection_label(&target.name, target.members.len()));
            let card_w = super::steam_ui::modals::confirm_card_width(f.view, vs);
            let card_h = (240.0 * vs + 80.0 * (text_s - vs)).min(f.view.height());
            let card = Rect::from_center_size(f.view.center(), vec2(card_w, card_h));
            let screen = ui.max_rect();
            let target_exists = bp.local_groups.deletion_edit(visit, key).is_some();
            let ticket_generation = bp.local_groups.delete_target.as_ref().map(|target| target.generation);
            let identity = collection_d01_identity(Id::new((owner,visit.login,subject,bp.page_focus_epoch,key,target_exists,ticket_generation,bp.local_groups.revision,text_pct,"collection-delete")), card, screen, ui.clip_rect(), vs);
            let active = ui.is_enabled() && !bp.library_search_open;
            let (card,chrome,entrance) = zoo::paint_d01_entrance_gated(ui,screen,card,vs,active,identity,true,1.0);
            let ready = entrance.confirmation_allowed();
            let actions = collection_modal_actions(card, vs, 26.0);
            let [cancel_r, confirm_r] = actions;
            let clip = card.intersect(ui.clip_rect());
            let reading = paint_collection_notice(ui, &mut bp.focus,
                collection_scroll(&mut bp.local_groups.modal_scroll, identity),
                collection_notice_body(card, actions, clip, vs, 26.0),
                target_label.as_deref().unwrap_or(t!("Delete local collection")),
                if target_exists { t!("Delete collection only? Games will be kept.") } else { message(Error::Stale) },
                vs, text_s, text_pct, if first_draw { f.stick_scroll } else { 0.0 }, active);
            bp.preferred = Some(item(0, 0));
            let cancel_hit = zoo::zoo_focus_button(ui, &mut bp.focus, item(0, 0), cancel_r, clip, Some(icons::CARET_LEFT), t!("Cancel"), zoo::ZooButtonState::Idle, false, true, vs);
            let canceled = (cancel_hit.activated || chrome.dismissed_outside || back_key) && !bp.library_search_open;
            // Run the real hit even when no affirmative action is available.
            let confirm_id = bp.local_groups.delete_target.as_ref().filter(|target| target.key == key)
                .map_or_else(|| item(9, key), |target| target.confirm_id(item(9, key)));
            let confirm_hit = zoo::zoo_focus_button(ui, &mut bp.focus, confirm_id, confirm_r, clip, Some(icons::X), t!("Confirm"), zoo::ZooButtonState::Idle, true, target_exists, vs);
            drain_blocked_d01(&mut bp.focus, ready);
            if canceled {
                bp.local_groups.cancel();
                ui.ctx().request_repaint();
            } else if target_exists && first_draw && !repeated_confirm && !bp.library_search_open && !reading
                && membership_surface(bp, ui, f, visit)
                && collection_d01_positive(ui, ready, confirm_hit.activated, card, confirm_r, clip.intersect(screen))
            {
                edit = bp.local_groups.deletion_edit(visit, key);
            }
        } else if matches!(mode, Mode::Rename(_) | Mode::Rules(_)) || !draft.is_empty() || bp.library_search_open {
            let rule_mode = matches!(mode, Mode::Rules(_));
            let title_text = match mode {
                Mode::Rules(key) => {
                    let name = groups.iter().find(|g| g.0 == key).map_or("", |g| g.1.as_str());
                    format!("{} · {} · {name}", t!("Local"), t!("Dynamic collections"))
                }
                Mode::Rename(key) => groups
                    .iter()
                    .find(|g| g.0 == key)
                    .map(|(_, n, c, _, _)| collection_label(n, *c))
                    .unwrap_or_else(|| t!("Rename local collection").to_owned()),
                _ => t!("New collection").to_owned(),
            };
            let Some(avail) = collection_editor_aperture(f.view, ui.clip_rect()) else {
                // No visible owner geometry: keep the draft; root still owns
                // the keyboard and Back. Never create an invisible click.
                bp.osk.field_rect = None;
                if let Some(editor) = &mut bp.local_groups.rule_editor {
                    editor.review_visible_frame = None;
                }
                drain_blocked_d01(&mut bp.focus, false);
                return (y - top + 32.0 * vs).max(f.view.height());
            };
            let card_w = super::steam_ui::modals::confirm_card_width(avail, vs).min(avail.width());
            let btn_h = (zoo::BUTTON_HEIGHT_CSS * vs).max(super::paint::MIN_HIT_TARGET_PX);
            let field_h = (52.0 * vs).max(super::paint::MIN_HIT_TARGET_PX);
            let rename_feedback = bp.local_groups.rename_editor.as_ref().and_then(|e| e.feedback);
            let rename_pending = bp.local_groups.rename_pending();
            let rename_read_only = bp.local_groups.rename_editor.as_ref().is_some_and(RenameEditor::read_only_step);
            let feedback_h = if (rule_mode || rename_feedback.is_some()) && !bp.library_search_open { (31.0 * vs).max(24.0 * text_s + 7.0 * vs) } else { 0.0 };
            let modal_width = collection_modal_inner(Rect::from_min_size(pos2(0.0, 0.0), vec2(card_w, 1.0)), vs).1;
            let gap = (zoo::MODAL_BUTTON_ROW_GAP_CSS * vs).min(modal_width * 0.10);
            let stacked = modal_width < 2.0 * super::paint::MIN_HIT_TARGET_PX + gap;
            let button_budget = if stacked { 2.0 * btn_h + gap } else { btn_h };
            let title_rows = if text_pct == 100 { 1 } else { 2 };
            let measured = collection_title_layout(ui.painter(), &title_text, modal_width, text_s, title_rows);
            let title_budget = (42.0 * vs).max(measured.size().y + 12.0 * vs);
            let card_h = (26.0 * vs * 2.0 + title_budget + field_h + 18.0 * vs + button_budget + feedback_h)
                .min((avail.height() - 16.0 * vs).max(190.0 * vs).min(avail.height()));
            let card = Rect::from_center_size(avail.center(), vec2(card_w, card_h));
            let screen = ui.max_rect();
            let edit_target = match mode { Mode::Rename(key) | Mode::Rules(key) => Some(key), _ => None };
            let valid_target = edit_target.is_none_or(|key| groups.iter().any(|g| g.0 == key));
            let ready_review = bp.local_groups.rule_editor.as_ref().and_then(|e| e.review_for(&draft));
            let rule_status = bp.local_groups.rule_editor.as_ref().and_then(|e| e.error)
                .or_else(|| (!valid_target).then(|| message(Error::Stale)));
            let rule_preview = ready_review.map(|r| (r.members.len(), r.added, r.removed));
            let shelf_generation = bp.local_groups.shelf.as_ref().map(Shelf::generation);
            let identity = collection_d01_identity(
                collection_editor_base_id(
                    owner,
                    subject,
                    bp.page_focus_epoch,
                    edit_target,
                    valid_target,
                    shelf_generation,
                    draft.trim().is_empty(),
                    rule_mode,
                    rule_preview,
                    rename_read_only,
                    rename_pending,
                    text_pct,
                ),
                card,
                screen,
                ui.clip_rect(),
                vs,
            );
            let active = ui.is_enabled() && !bp.library_search_open && (!rule_mode || preview_ui_active(ui));
            let (card,chrome,entrance) = zoo::paint_d01_entrance_gated(ui,screen,card,vs,active,identity,!bp.library_search_open,1.0);
            let ready = entrance.confirmation_allowed();
            let body_card = card.intersect(avail);
            let (left_in, inner_w) = collection_modal_inner(body_card, vs);
            let clip = body_card.intersect(ui.clip_rect());
            let p = ui.painter().with_clip_rect(clip);
            let title = collection_title_layout(&p, &title_text, inner_w, text_s, title_rows);
            let mut body = collection_editor_measured_body(body_card, vs, bp.library_search_open,
                (40.0 * vs).max(title.size().y + 12.0 * vs), feedback_h);
            let mut preview_painted = false;
            if let Some((count, added, removed)) = rule_preview.filter(|_| rule_mode && !bp.library_search_open) {
                let status = format!("{}: {count} (+{added} / −{removed})", t!("Games"));
                if let Some(review) = collection_rule_preview(&p, body_card, body, &status, vs, text_s) {
                    body.actions = Some(review.actions);
                    if review.compact {
                        body.title_y = None;
                        body.field = Rect::NOTHING;
                    }
                    p.galley(review.origin, review.galley, SpPalette::FIELD_LABEL);
                    preview_painted = true;
                }
            }
            let readable_review = preview_painted && active && ui.is_visible()
                && ui.opacity() >= 0.99 && !ui.ctx().will_discard();
            let rule_confirm = bp.local_groups.rule_editor.as_mut()
                .is_some_and(|editor| editor.observe_review(frame, readable_review));
            if readable_review && !rule_confirm {
                ui.ctx().request_repaint();
            }
            let field_rect = body.field;
            if let Some(cy) = body.title_y {
                p.galley(pos2(left_in, cy), title, SpPalette::HIGH_EMPHASIS);
            }
            let visible_field = field_rect.is_finite() && field_rect.is_positive() && clip.contains_rect(field_rect);
            if bp.library_search_open {
                bp.osk.field_rect = visible_field.then_some(field_rect);
            }
            let hit = collection_editor_field_interactive(clip, field_rect, bp.library_search_open, rename_pending)
                .then(|| bp.focus.item(ui, item(1, 0), field_rect, clip, super::focus::Place::Page));
            let field_focused = hit.as_ref().is_some_and(|h| h.focused);
            if field_focused { bp.focus.hide_ring(); }
            let white_field = bp.library_search_open || field_focused;
            if visible_field {
                let (inner_field, text_size) = collection_editor_field_ink(field_rect, text_s);
                let field_painter = ui.painter().with_clip_rect(clip.intersect(field_rect));
                zoo::paint_zoo_text_input(&field_painter, field_rect, "", "", white_field, vs);
                let mut ft = f.t.clone();
                ft.text = if white_field { zoo::TEXT_INPUT_FOCUSED_INK } else { SpPalette::FIELD_LABEL };
                ft.text_faint = if white_field { SpPalette::GREYNEUTRAL_10 } else { zoo::TEXT_INPUT_PLACEHOLDER_INK };
                ft.accent = SpPalette::BLUE_8;
                super::osk::paint_single_line_field(
                    &field_painter,
                    inner_field,
                    &bp.local_groups.draft,
                    if rule_mode { t!("Search") } else { t!("Collection name") },
                    ui::widgets::font_semibold(text_size),
                    &ft,
                    f.now,
                    bp.library_search_open,
                    bp.osk.caret,
                    bp.osk.selected_all,
                );
            }
            let field_requested = !rename_pending && !bp.library_search_open && (!rule_mode || active)
                && collection_d01_positive(ui, ready, hit.as_ref().is_some_and(|h| h.activated),
                    card, field_rect, clip.intersect(screen));

            // In genuinely short keyboard-owned space only the real field
            // is rendered. Its draft and the navigation opener are retained;
            // once the keyboard closes the normal D01 buttons return.
            if let Some([cancel_r, save_r]) = body.actions {
                let by = cancel_r.top();
                let canceled;
                let mut rule_action = None;
                if let Mode::Rules(key) = mode {
                    if rule_preview.is_none() && feedback_h > 0.0 && field_rect.bottom() + feedback_h <= by {
                        let status = if let Some(e) = rule_status { e.to_owned() }
                            else { t!("Filter rule: {rule}", rule = t!("Search")).to_owned() };
                        let p = ui.painter().with_clip_rect(clip);
                        super::paint::line(&p, pos2(field_rect.left(), field_rect.bottom() + 12.0 * vs),
                            Align2::LEFT_CENTER, &status, ui::widgets::font(14.0 * text_s), SpPalette::FIELD_LABEL, field_rect.width());
                    }
                    canceled = (zoo::zoo_focus_button(ui, &mut bp.focus, item(8, key), cancel_r, clip,
                        Some(icons::X), t!("Cancel"), zoo::ZooButtonState::Idle, false, active, vs).activated
                        || chrome.dismissed_outside || back_key) && active;
                    let available = valid_target && active && TitleRule::new(&draft).is_ok()
                        && (rule_preview.is_none() || rule_confirm);
                    let save_hit = zoo::zoo_focus_button(ui, &mut bp.focus, item(7, key), save_r, clip,
                        Some(icons::CHECK), if rule_preview.is_some() { t!("Confirm") } else { t!("Continue") },
                        zoo::ZooButtonState::PrimaryBlue, false, available, vs);
                    if canceled {
                        bp.local_groups.cancel();
                        bp.library_search_open = false;
                        ui.ctx().request_repaint();
                    } else if available && first_draw && !repeated_confirm && !field_requested
                        && collection_d01_positive(ui, ready, save_hit.activated, card, save_r, clip.intersect(screen))
                    {
                        rule_action = Some((key, rule_confirm));
                    }
                } else if let Mode::Rename(key) = mode {
                    if let Some(status) = rename_feedback.filter(|_| feedback_h > 0.0 && field_rect.bottom() + feedback_h <= by) {
                        let p = ui.painter().with_clip_rect(clip);
                        super::paint::line(&p, pos2(field_rect.left(), field_rect.bottom() + 12.0 * vs),
                            Align2::LEFT_CENTER, status, ui::widgets::font(14.0 * text_s), SpPalette::FIELD_LABEL, field_rect.width());
                    }
                    let exit_label = bp.local_groups.rename_exit_label();
                    canceled = (zoo::zoo_focus_button(ui, &mut bp.focus, item(8, key), cancel_r, clip, Some(icons::X), exit_label, zoo::ZooButtonState::Idle, false, active, vs).activated
                        || chrome.dismissed_outside || back_key) && !bp.library_search_open;
                    let available = active && valid_target && bp.local_groups.rename_editor.as_ref()
                        .is_some_and(|editor| editor.bound(owner, key, bp.page_focus_epoch));
                    let save_hit = zoo::zoo_focus_button(ui, &mut bp.focus, item(7, key), save_r, clip, Some(icons::CHECK), bp.local_groups.rename_label(), zoo::ZooButtonState::PrimaryBlue, false, available, vs);
                    if canceled {
                        bp.local_groups.cancel();
                        bp.library_search_open = false;
                        ui.ctx().request_repaint();
                    } else if available && first_draw && !repeated_confirm && !field_requested
                        && membership_surface(bp, ui, f, visit)
                        && collection_d01_positive(ui, ready, save_hit.activated, card, save_r, clip.intersect(screen))
                    {
                        edit = Some(Edit::Rename(key, &draft));
                    }
                } else {
                    canceled = (zoo::zoo_focus_button(ui, &mut bp.focus, item(3, 0), cancel_r, clip, Some(icons::X), t!("Cancel"), zoo::ZooButtonState::Idle, false, active, vs).activated
                        || chrome.dismissed_outside) && !bp.library_search_open;
                    let nonempty = active && !draft.trim().is_empty();
                    let save_hit = zoo::zoo_focus_button(ui, &mut bp.focus, item(2, 0), save_r, clip, Some(icons::CHECK), t!("Create and add this game"), zoo::ZooButtonState::PrimaryBlue, false, nonempty, vs);
                    if canceled {
                        bp.local_groups.draft.clear();
                        bp.library_search_open = false;
                        bp.focus.current = Some(item(1, 0));
                        bp.focus.by_pointer = false;
                        ui.ctx().request_repaint();
                    } else if nonempty && !bp.library_search_open && !field_requested
                        && collection_d01_positive(ui, ready, save_hit.activated, card, save_r, clip.intersect(screen))
                    {
                        if let Some(app)=steam_app { edit = Some(Edit::Create(&draft, app)); }
                    }
                }
                // An outside/Cancel gesture wins over a simultaneous field or Save
                // hit. The field handoff and Save cannot both run in one drain.
                if field_requested && !canceled && edit.is_none() && rule_action.is_none() {
                    begin_local_collection_keyboard(bp, draft.chars().count(), ui.ctx());
                }
                drain_blocked_d01(&mut bp.focus, ready);
                if let Some((key, confirm)) = rule_action {
                    step_title_rule(bp, f, owner, key, frame, confirm);
                    ui.ctx().request_repaint();
                }
            } else {
                // At very short sizes a complete field can still open its
                // keyboard even if the modal buttons have no usable geometry.
                if field_requested {
                    begin_local_collection_keyboard(bp, draft.chars().count(), ui.ctx());
                }
                drain_blocked_d01(&mut bp.focus, false);
            }
        }

        if let Some(target) = membership {
            // Decide once, after all input owners have rendered. The newer
            // OSK/options/back boundary wins over an earlier card activation.
            if !back_key && bp.local_groups.mode == Mode::Browse && bp.local_groups.draft.is_empty()
                && membership_surface(bp, ui, f, visit)
            {
                let fresh=match &origin {
                    Some(CollectionEditOrigin::Shortcut{key,member,..})=>current_typed_shortcut(f,owner,*key,member).map(|(m,_)|m),
                    _=>None,
                };
                if let Some(shelf)=bp.local_groups.shelf.as_ref() {
                    edit=target.confirmed_subject(membership_visit(bp,f,owner,subject),shelf,fresh.as_ref());
                }
            }
            bp.local_groups.membership_input.clear();
        }
        if let Some(Edit::Rename(key, draft)) = &edit {
            apply_rename(bp, f, owner, *key, draft, item(1, 0));
            ui.ctx().request_repaint();
            return (y - top + 32.0 * vs).max(f.view.height());
        }
        if let Some(edit) = edit {
            let toggle = matches!(edit, Edit::Set(..) | Edit::SetShortcut(..));
            let deleted_key = match &edit {
                Edit::Delete(id) => Some(bp.local_groups.key(*id)),
                _ => None,
            };
            if let Some(shelf) = &mut bp.local_groups.shelf {
                let removed = match mode {
                    Mode::Delete(id) => (0..shelf.groups().len()).find(|&i| shelf.id(i) == id),
                    _ => None,
                };
                match shelf.apply(f.app.state.steam_id, edit) {
                    Ok(()) => {
                        if toggle {
                            bp.local_groups.revision = local::revision();
                        } else {
                            let target = match mode {
                                Mode::Rename(id) | Mode::Options(id) | Mode::Rules(id) => Some(id),
                                Mode::Browse => shelf.groups().len().checked_sub(1).map(|i| shelf.id(i)),
                                Mode::Delete(_) => removed.and_then(|i| neighbor_after_delete(i, shelf.groups().len())).map(|i| shelf.id(i)),
                            };
                            bp.local_groups.discard_editor();
                            bp.library_search_open = false;
                            bp.local_groups.reveal_group = Some(target.map_or(GroupReturn::Create, GroupReturn::Group));
                            bp.focus.pause_frame();
                            bp.focus.suppress_drawer_pointer();
                            bp.focus.current = None;
                            bp.focus.by_pointer = false;
                            if root_key.is_some() && deleted_key.is_some() {
                                if let Some(neighbor)=target {
                                    let key=super::steam_ui::library::CollectionKey::LocalGroup{owner,id:neighbor};
                                    bp.memory.insert(Page::Tab(super::Tab::Library).key(),super::steam_ui::library::collection_card_id(&key));
                                }
                            }
                            if let Some(key) = &deleted_key {
                                clear_deleted_filter(&mut bp.library_filter, key);
                            }
                        }
                        bp.library_cache = None;
                    }
                    Err(e) => {
                        if matches!(e, Error::Stale | Error::Account | Error::Storage) || bp.local_groups.deleting() {
                            bp.local_groups.discard_editor();
                            bp.library_search_open = false;
                            bp.focus.current = Some(item(1, 0));
                            bp.focus.by_pointer = false;
                            bp.library_cache = None;
                        }
                        f.actions.push(Action::Toast(message(e).into()));
                    }
                }
            }
            ui.ctx().request_repaint();
        }
        return (y - top + 32.0 * vs).max(f.view.height());
    }

    let Some(app)=steam_app else{return 0.0;};
    let title = format!("{} · {} #{}", t!("Local collections"), game, app);
    heading(ui, f, &mut y, &title);
    if let Mode::Delete(key) | Mode::Rename(key) = mode {
        if let Some(shelf) = bp.local_groups.shelf.as_ref() {
            if let Some((_, group)) = shelf.groups().iter().enumerate().find(|(i, _)| shelf.id(*i) == key) {
                heading(ui, f, &mut y, &collection_label(&group.name, shelf.member_count(key).unwrap_or(0)));
            }
        }
    }
    let mut row = |bp: &mut BigPicture, code: u8, key: u64, icon: &str, label: &str, hint: &str| {
        let id = item(code, key);
        let id = if code == 9 {
            bp.local_groups.delete_target.as_ref().filter(|target| target.key == key)
                .map_or(id, |target| target.confirm_id(id))
        } else { id };
        let row_h = (72.0 * s).max(44.0);
        let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, y), vec2(f.view.width() - 2.0 * f.pad, row_h));
        y += row_h + (10.0 * s).max(6.0);
        if code == 1 && bp.local_groups.rename_pending() {
            // Preserve the compact row's existing geometry and copy, but
            // paint it as the receipt description only: no focus or click.
            let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
            let cy = rect.center().y;
            let text_x = rect.left() + 49.0 * s;
            let value_w = if hint.is_empty() { 0.0 } else { rect.width() * 0.30 };
            p.rect_filled(rect, super::paint::radius(10.0 * s), f.t.surface);
            p.text(pos2(rect.left() + 23.0 * s, cy), Align2::CENTER_CENTER, icon,
                ui::widgets::font(21.0 * s), f.t.accent);
            super::paint::line(&p, pos2(text_x, cy), Align2::LEFT_CENTER, label,
                ui::widgets::font_semibold(21.0 * s), f.t.text,
                (rect.right() - text_x - value_w - 16.0 * s).max(1.0));
            if !hint.is_empty() {
                super::paint::line(&p, pos2(rect.right() - 16.0 * s, cy), Align2::RIGHT_CENTER,
                    hint, ui::widgets::font_medium(18.0 * s), f.t.text_dim, value_w);
            }
            return false;
        }
        if code == 1 && bp.library_search_open { bp.osk.field_rect = Some(rect); }
        let typing = code == 1 && bp.library_search_open;
        let hit = collection_row(bp, ui, f, id, rect, icon, if typing { "" } else { label }, if typing { "" } else { hint });
        if typing {
            let inner = Rect::from_min_max(pos2(rect.left() + 52.0 * s, rect.top() + 8.0 * s),
                pos2(rect.right() - 18.0 * s, rect.bottom() - 8.0 * s));
            super::osk::paint_single_line_field(ui.painter(), inner, &bp.local_groups.draft,
                t!("Collection name"), ui::widgets::font_semibold(22.0 * s), &f.t, f.now, true,
                bp.osk.caret, bp.osk.selected_all);
        }
        hit.activated && !bp.library_search_open
    };
    let error = bp.local_groups.shelf.is_none();
    let back = if matches!(mode, Mode::Rename(_)) { bp.local_groups.rename_exit_label() }
        else if bp.local_groups.editing() { t!("Cancel") } else { t!("Back") };
    if row(bp, 0, 0, icons::CARET_LEFT, back, if error { message(Error::Storage) } else { "" }) {
        bp.back(f.now);
        return 0.0;
    }
    let Some(shelf) = bp.local_groups.shelf.as_ref() else {
        if row(bp, 10, 0, icons::CHECK, t!("Try again"), "") {
            bp.local_groups.retry();
            ui.ctx().request_repaint();
            return 0.0;
        }
        heading(ui, f, &mut y, message(Error::Storage));
        return y - top + 32.0 * s;
    };
    let groups: Vec<_> = shelf.groups().iter().enumerate()
        .map(|(i, g)| (shelf.id(i), g.name.clone(), shelf.member_count(shelf.id(i)).unwrap_or(0),
            shelf.native_member_ids(shelf.id(i)).is_ok_and(|ids| ids.contains(&app)))).collect();
    let draft = bp.local_groups.draft.clone();
    let mut edit = None;
    if let Mode::Delete(key) = mode {
        // The activating control has a different identity. Cancel is always first.
        if bp.local_groups.deletion_edit(visit, key).is_some()
            && row(bp, 9, key, icons::X, t!("Delete collection only? Games will be kept."), t!("Confirm"))
            && membership_surface(bp, ui, f, visit)
        {
            edit = bp.local_groups.deletion_edit(visit, key);
        }
    } else {
        let rename_pending = bp.local_groups.rename_pending();
        if row(bp, 1, 0, icons::TAG, if draft.is_empty() { t!("Collection name") } else { &draft },
            if rename_pending { t!("Not confirmed") } else { t!("Keyboard") }) && !rename_pending {
            bp.osk.caret = draft.chars().count();
            bp.library_search_open = true;
            bp.osk.reset_focus();
            ui.ctx().request_repaint();
        }
        if let Mode::Rename(key) = mode {
            if groups.iter().any(|g| g.0 == key)
                && bp.local_groups.rename_editor.as_ref().is_some_and(|e| e.bound(owner, key, bp.page_focus_epoch)) {
                let label = bp.local_groups.rename_label();
                let feedback = bp.local_groups.rename_editor.as_ref().and_then(|e| e.feedback).unwrap_or("");
                if row(bp, 7, key, icons::CHECK, label, feedback) {
                    edit = Some(Edit::Rename(key, &draft));
                }
            }
            let exit_label = bp.local_groups.rename_exit_label();
            if row(bp, 8, key, icons::X, exit_label, "") {
                edit = None; // Closing wins over Save/Refresh in this path too.
                bp.local_groups.cancel();
                bp.library_search_open = false;
                ui.ctx().request_repaint();
            }
        } else if !draft.is_empty() {
            let (create, cancel) = compact_create_actions(&draft, |code, icon, label| {
                row(bp, code, 0, icon, label, "")
            });
            if create {
                edit = Some(Edit::Create(&draft, app));
            }
            if cancel {
                bp.local_groups.draft.clear();
                bp.library_search_open = false;
                bp.focus.current = Some(item(1, 0));
                bp.focus.by_pointer = false;
                ui.ctx().request_repaint();
            }
        } else {
            for (key, name, count, member) in groups {
                let hint = if member { t!("Remove from collection") } else { t!("Add to collection") };
                let label = collection_label(&name, count);
                if row(bp, 4, key, if member { icons::CHECK } else { icons::TAG }, &label, hint) {
                    edit = Some(Edit::Set(key, app, !member));
                }
                if row(bp, 5, key, icons::TAG, t!("Rename local collection"), &name)
                    && bp.local_groups.begin_rename(owner, bp.page_focus_epoch, key, &name) {
                    bp.osk.caret = name.chars().count();
                    bp.focus.current = Some(item(1, 0));
                    bp.focus.by_pointer = false;
                    bp.library_search_open = true;
                    bp.osk.reset_focus();
                    ui.ctx().request_repaint();
                }
                if row(bp, 6, key, icons::X, t!("Delete local collection"), &name)
                    && membership_surface(bp, ui, f, visit)
                    && bp.local_groups.begin_delete(visit, key)
                {
                    bp.focus.current = Some(item(0, 0));
                    bp.focus.by_pointer = false;
                    ui.ctx().request_repaint();
                }
            }
        }
    }
    if let Some(Edit::Rename(key, draft)) = &edit {
        if membership_surface(bp, ui, f, visit) && !bp.library_search_open {
            apply_rename(bp, f, owner, *key, draft, item(1, 0));
        }
        ui.ctx().request_repaint();
        return y - top + 32.0 * s;
    }
    if let Some(edit) = edit {
        let toggle = matches!(edit, Edit::Set(..));
        let deleted_key = match &edit {
            Edit::Delete(id) => Some(bp.local_groups.key(*id)),
            _ => None,
        };
        if let Some(shelf) = &mut bp.local_groups.shelf {
            let removed = match mode {
                Mode::Delete(id) => (0..shelf.groups().len()).find(|&i| shelf.id(i) == id),
                _ => None,
            };
            match shelf.apply(f.app.state.steam_id, edit) {
                Ok(()) => {
                    if toggle {
                        bp.local_groups.revision = local::revision();
                    } else {
                        let target = match mode {
                            Mode::Rename(id) | Mode::Options(id) | Mode::Rules(id) => Some(id),
                            // Shelf::apply appends the new collection.
                            Mode::Browse => shelf.groups().len().checked_sub(1).map(|i| shelf.id(i)),
                            Mode::Delete(_) => removed.and_then(|i| neighbor_after_delete(i, shelf.groups().len())).map(|i| shelf.id(i)),
                        };
                        bp.local_groups.discard_editor();
                        bp.library_search_open = false;
                        bp.local_groups.reveal_group = Some(target.map_or(GroupReturn::Create, GroupReturn::Group));
                        bp.focus.current = Some(if deleted_key.is_some() { item(0, 0) } else { item(1, 0) });
                        bp.focus.by_pointer = false;
                        if let Some(key) = &deleted_key {
                            clear_deleted_filter(&mut bp.library_filter, key);
                        }
                    }
                    bp.library_cache = None;
                }
                Err(e) => {
                    if matches!(e, Error::Stale | Error::Account | Error::Storage) || bp.local_groups.deleting() {
                        bp.local_groups.discard_editor();
                        bp.library_search_open = false;
                        bp.focus.current = Some(item(0, 0));
                        bp.focus.by_pointer = false;
                        bp.library_cache = None;
                    }
                    f.actions.push(Action::Toast(message(e).into()));
                }
            }
        }
        ui.ctx().request_repaint();
    }
    y - top + 32.0 * s
}

// The route stores a position, but opening a detail also remembers the
// address of the exact row in its parent. Titles need not be unique.
fn device_position(expected: Option<Id>, rows: impl Iterator<Item = Id>) -> Option<usize> {
    let expected = expected?;
    let mut matches = rows.enumerate().filter(|(_, id)| *id == expected);
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

fn restore_device_manager_selection(
    bp: &mut BigPicture,
    owner: SteamId,
    foreground: bool,
    rows: impl IntoIterator<Item = Id>,
) -> bool {
    let parent = Page::DeviceCollections(owner, None);
    if !foreground || bp.page() != parent {
        return false;
    }
    let Some(remembered) = bp.memory.remove(&parent.key()) else {
        return false;
    };
    if device_position(Some(remembered), rows.into_iter()).is_some() {
        // Default manager rows must not replace the original card. Mark
        // focus moved so the host's page scroller reveals it after reflow.
        restore_preview_focus(bp, remembered);
    } else {
        // The old identity is gone or ambiguous. Let the live manager
        // choose its default on a fresh frame, never reuse the old index.
        bp.focus.pause_frame();
        bp.focus.current = None;
        bp.focus.by_pointer = false;
        bp.preferred = None;
    }
    true
}

fn open_device_group(bp: &mut BigPicture, owner: SteamId, index: usize, row: Id, now: f64, login: PreviewLogin) {
    if matches!(index, ACCOUNT_HIDDEN_DETAIL | ACCOUNT_CREATE_PREVIEW) {
        if let Some(visit) = PreviewVisit::new(owner, index, PreviewParent::Manager, login)
            && row == visit.opener()
        {
            open_bound_preview(bp, visit, now);
        }
        return;
    }
    bp.open(Page::DeviceCollections(owner, Some(index)), now);
    // Record the activated row even if the pointer and the focus ring disagree.
    bp.memory.insert(Page::DeviceCollections(owner, None).key(), row);
}

fn numbered_title(index: usize, title: &str) -> String {
    format!("{} · {title}", index + 1)
}

fn dynamic_collection_row_id(owner: SteamId, index: usize,
    dynamic: &[crate::builtin::library::archive::DynamicCollection]) -> Id {
    let col = &dynamic[index];
    if !col.id.is_empty() && dynamic.iter().filter(|entry| entry.id == col.id).count() == 1 {
        // The archive key survives a display-name change and a change in order.
        Id::unique(("device-dynamic-key", owner, col.id.as_str()))
    } else {
        // An ambiguous/missing key must not alias another read-only disclosure.
        Id::unique(("device-dynamic-unbound", owner, index, col.id.as_str(), col.name.as_str()))
    }
}

fn dynamic_collection_row_label(col: &crate::builtin::library::archive::DynamicCollection) -> String {
    collection_label(&col.title(), col.games.len())
}

fn dynamic_collection_row_hint(col: &crate::builtin::library::archive::DynamicCollection) -> String {
    col.rule_badge_text()
}

fn dynamic_collection_readonly_toast(col: &crate::builtin::library::archive::DynamicCollection) -> String {
    format!(
        "{} · {}",
        t!("Dynamic collection rules are read-only in Aurora"),
        col.rule_badge_text(),
    )
}

// A reserved navigation value in this existing stack-backed route; never a device
// archive position. Keep the account Hidden provider and the archive separate.
const ACCOUNT_HIDDEN_DETAIL: usize = usize::MAX;
const ACCOUNT_CREATE_PREVIEW: usize = usize::MAX - 1;

fn account_hidden_entry(owner: SteamId) -> Id {
    Id::unique(("bp-account-hidden-preview", owner))
}

fn account_create_entry(owner: SteamId) -> Id {
    Id::unique(("bp-account-collection-create-preview", owner))
}

fn collection_root(bp: &BigPicture) -> bool {
    bp.tab == super::Tab::Library
        && bp.steam_library_tab == super::steam_ui::library::LibraryTab::Collections
        && bp.steam_library_collection.is_none()
}

pub(super) fn library_hidden_root_id() -> Id {
    root_preview_entry(ACCOUNT_HIDDEN_DETAIL)
}

fn root_preview_entry(kind: usize) -> Id {
    if kind == ACCOUNT_HIDDEN_DETAIL {
        Id::unique("bp-steam-lib-account-hidden-preview")
    } else {
        Id::unique("bp-steam-lib-create-collection-preview")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewParent { Manager, LibraryRoot }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewLogin {
    launch: u64,
    ui: u64,
}

fn preview_login(f: &Frame) -> PreviewLogin {
    PreviewLogin { launch: f.app.state.launch_epoch, ui: f.app.qam_identity_epochs().0 }
}

#[derive(Clone, Copy)]
struct ManagerPreviewFrame {
    owner: SteamId,
    login: PreviewLogin,
    frame: u64,
    target: Id,
}

// A remembered focus coordinate by itself does not prove that this visit
// opened the corresponding preview. Bind the exact owner, route, and source
// after Stack::open's arrive/discard pass; Back and account reset retire it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewVisit {
    owner: SteamId,
    kind: usize,
    parent: PreviewParent,
    login: PreviewLogin,
    // Lossless, finite nonnegative offset for the scoped parent page.
    parent_scroll: Option<u32>,
}

impl PreviewVisit {
    fn new(owner: SteamId, kind: usize, parent: PreviewParent, login: PreviewLogin) -> Option<Self> {
        (owner != 0 && matches!(kind, ACCOUNT_HIDDEN_DETAIL | ACCOUNT_CREATE_PREVIEW))
            .then_some(Self { owner, kind, parent, login, parent_scroll: None })
    }

    fn parent_page(self) -> Page {
        match self.parent {
            PreviewParent::Manager => Page::DeviceCollections(self.owner, None),
            PreviewParent::LibraryRoot => Page::Tab(super::Tab::Library),
        }
    }

    fn child_page(self) -> Page {
        Page::DeviceCollections(self.owner, Some(self.kind))
    }

    fn opener(self) -> Id {
        match (self.parent, self.kind) {
            (PreviewParent::Manager, ACCOUNT_HIDDEN_DETAIL) => account_hidden_entry(self.owner),
            (PreviewParent::Manager, _) => account_create_entry(self.owner),
            (PreviewParent::LibraryRoot, kind) => root_preview_entry(kind),
        }
    }
}

// The host can finish the retired child paint after back()/arrive() and
// replace current focus with Cancel. Carry only the exact scoped return
// decision across that boundary, never collection members or draft data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviewReturn {
    owner: SteamId,
    parent: PreviewParent,
    opener_kind: Option<usize>,
    login: PreviewLogin,
    parent_scroll: Option<u32>,
}

impl PreviewReturn {
    fn from_visit(visit: PreviewVisit) -> Self {
        Self { owner: visit.owner, parent: visit.parent, opener_kind: Some(visit.kind), login: visit.login,
            parent_scroll: visit.parent_scroll }
    }

    fn safe(owner: SteamId, parent: PreviewParent, login: PreviewLogin) -> Self {
        Self { owner, parent, opener_kind: None, login, parent_scroll: None }
    }

    fn parent_page(self) -> Page {
        match self.parent {
            PreviewParent::Manager => Page::DeviceCollections(self.owner, None),
            PreviewParent::LibraryRoot => Page::Tab(super::Tab::Library),
        }
    }

    fn fallback(self) -> Id {
        match self.parent {
            PreviewParent::Manager => Id::unique(("device-back", self.owner, None::<usize>)),
            PreviewParent::LibraryRoot => super::steam_ui::library::LibraryTab::Collections.id(),
        }
    }

    fn target(self) -> Id {
        self.opener_kind.and_then(|kind| PreviewVisit::new(self.owner, kind, self.parent, self.login))
            .map(PreviewVisit::opener).unwrap_or_else(|| self.fallback())
    }
}

fn remove_preview_return_anchor(bp: &mut BigPicture, marker: PreviewReturn) {
    let key = marker.parent_page().key();
    if bp.memory.get(&key) == Some(&marker.target()) {
        bp.memory.remove(&key);
    }
}

fn retire_preview_return(bp: &mut BigPicture, marker: PreviewReturn) {
    remove_preview_return_anchor(bp, marker);
    if bp.page() == marker.parent_page() {
        let target = marker.target();
        // Back can already have seeded current from the parent memory.
        // Retire only that logical ID, never an unrelated overlay's focus.
        if bp.focus.current == Some(target) {
            bp.focus.pause_frame();
            bp.focus.current = None;
            bp.focus.by_pointer = false;
        }
        if bp.preferred == Some(target) { bp.preferred = None; }
    }
}

fn discard_preview_return(bp: &mut BigPicture) {
    if let Some(marker) = bp.local_groups.preview_return.take() {
        retire_preview_return(bp, marker);
    }
}

fn preview_return_scope(bp: &BigPicture, marker: PreviewReturn, owner: SteamId, parent: PreviewParent, login: PreviewLogin) -> bool {
    owner != 0 && marker.owner == owner && marker.parent == parent && marker.login == login
        && bp.page() == marker.parent_page()
        && (parent != PreviewParent::LibraryRoot || collection_root(bp))
}

fn take_preview_return(bp: &mut BigPicture, owner: SteamId, parent: PreviewParent, login: PreviewLogin) -> Option<Id> {
    let marker = bp.local_groups.preview_return.take()?;
    if !preview_return_scope(bp, marker, owner, parent, login) {
        retire_preview_return(bp, marker);
        return None;
    }
    let remembered = bp.memory.remove(&marker.parent_page().key());
    Some(if remembered == Some(marker.target()) { marker.target() } else { marker.fallback() })
}

fn restore_preview_focus(bp: &mut BigPicture, target: Id) {
    // Consume any edge left by the child. Set current as well as preferred;
    // the ordinary Library painter may prefer its first card later this frame.
    bp.focus.pause_frame();
    bp.focus.current = Some(target);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.preferred = Some(target);
}

fn open_bound_preview(bp: &mut BigPicture, mut visit: PreviewVisit, now: f64) -> bool {
    if bp.page() != visit.parent_page()
        || (visit.parent == PreviewParent::LibraryRoot && !collection_root(bp))
    {
        return false;
    }
    if visit.parent == PreviewParent::Manager && visit.kind == ACCOUNT_HIDDEN_DETAIL {
        let offset = bp.scroller("page").pos;
        visit.parent_scroll = (offset.is_finite() && offset >= 0.0).then_some(offset.to_bits());
    }
    // A lazy Shelf bind must not retire either genuine account preview.
    // Bind the owner before the visit; this does not load or write a Shelf.
    bp.local_groups.rebind_shelf_owner(visit.owner);
    bp.open(visit.child_page(), now);
    if bp.page() != visit.child_page() {
        return false;
    }
    // open() calls arrive()/discard_editor; install the visit only afterward.
    bp.local_groups.preview_visit = Some(visit);
    bp.memory.insert(visit.parent_page().key(), visit.opener());
    bp.focus.pause_frame();
    true
}

fn preview_has_parent(bp: &BigPicture, owner: SteamId, kind: usize) -> bool {
    let Some(visit) = bp.local_groups.preview_visit else { return false; };
    if visit.owner != owner || visit.kind != kind || bp.page() != visit.child_page()
        || bp.memory.get(&visit.parent_page().key()) != Some(&visit.opener())
    {
        return false;
    }
    match visit.parent {
        PreviewParent::Manager => bp.stack.iter().rev().nth(1) == Some(&visit.parent_page()),
        PreviewParent::LibraryRoot => bp.stack.as_slice() == [visit.child_page()] && collection_root(bp),
    }
}

fn preview_has_login_parent(bp: &BigPicture, owner: SteamId, kind: usize, login: PreviewLogin) -> bool {
    bp.local_groups.preview_visit.is_some_and(|visit| visit.login == login)
        && preview_has_parent(bp, owner, kind)
}

// A stale route should not reveal an unrelated remembered row. Use a real
// safe control in the actual parent, not whichever ID survived in memory.
fn invalid_preview_back(bp: &mut BigPicture, owner: SteamId, now: f64, login: PreviewLogin) {
    let parent = bp.stack.iter().rev().nth(1).cloned().unwrap_or(Page::Tab(bp.tab));
    let marker = if parent == Page::DeviceCollections(owner, None) {
        Some(PreviewReturn::safe(owner, PreviewParent::Manager, login))
    } else if parent == Page::Tab(super::Tab::Library) && collection_root(bp) {
        Some(PreviewReturn::safe(owner, PreviewParent::LibraryRoot, login))
    } else { None };
    if let Some(marker) = marker {
        bp.memory.insert(parent.key(), marker.target());
    }
    bp.local_groups.preview_visit = None;
    bp.focus.pause_frame();
    bp.back(now);
    if let Some(marker) = marker.filter(|marker| bp.page() == marker.parent_page()) {
        // arrive() reset any previous visit; retain only the safe parent return.
        bp.local_groups.preview_return = Some(marker);
    }
}

// Integration hook for #3: no shared Library painter/dispatcher changes in this lane.
fn open_library_preview(bp: &mut BigPicture, ui: &Ui, f: &Frame, kind: usize) -> bool {
    let Some(owner) = super::identity::viewer(&f.app.state) else { return false; };
    let Some(mut visit) = PreviewVisit::new(owner, kind, PreviewParent::LibraryRoot, preview_login(f)) else { return false; };
    if f.app.demo || !hidden_preview_allowed(bp, f) || !preview_ui_active(ui)
        || !ui.is_visible() || ui.ctx().will_discard() {
        return false;
    }
    let offset = bp.scroller("page").pos;
    visit.parent_scroll = (offset.is_finite() && offset >= 0.0).then_some(offset.to_bits());
    open_bound_preview(bp, visit, f.now)
}

pub(super) fn open_hidden_from_library(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> bool {
    open_library_preview(bp, ui, f, ACCOUNT_HIDDEN_DETAIL)
}

pub(super) fn open_create_preview_from_library(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> bool {
    open_library_preview(bp, ui, f, ACCOUNT_CREATE_PREVIEW)
}

// #3 calls before building/drawing the Library root, then validates the
// registered row after drawing. No new dependency on the shared painter here.
fn preview_return_active(ui: &Ui) -> bool {
    preview_ui_active(ui) && ui.is_visible() && !ui.ctx().will_discard()
}

fn take_visible_preview_return(bp: &mut BigPicture, ui: &Ui, owner: SteamId, parent: PreviewParent, login: PreviewLogin) -> Option<Id> {
    // Retire a wrong account, login or parent even while an overlay owns input.
    let marker = bp.local_groups.preview_return?;
    if !preview_return_scope(bp, marker, owner, parent, login) {
        discard_preview_return(bp);
        return None;
    }
    // Covered/discarded paint cannot spend a valid return or move focus.
    if !preview_return_active(ui) { return None; }
    take_preview_return(bp, owner, parent, login)
}

fn take_manager_preview_return(bp: &mut BigPicture, ui: &Ui, owner: SteamId, login: PreviewLogin) -> Option<Id> {
    let frame = ui.ctx().cumulative_frame_nr();
    if let Some(target) = take_visible_preview_return(bp, ui, owner, PreviewParent::Manager, login) {
        bp.local_groups.preview_recovery = Some(ManagerPreviewFrame { owner, login, frame, target });
    }
    // A second layout pass must not reopen recovery's input in the same frame.
    bp.local_groups.preview_recovery = bp.local_groups.preview_recovery.filter(|r|
        r.owner == owner && r.login == login && r.frame == frame);
    let recovery = bp.local_groups.preview_recovery?;
    (preview_return_active(ui) && bp.page() == Page::DeviceCollections(owner, None))
        .then_some(recovery.target)
}

fn manager_preview_target(owner: SteamId, target: Id, steam_skin: bool, hidden: bool, create: bool) -> Id {
    if (hidden && target == account_hidden_entry(owner)) || (create && target == account_create_entry(owner)) {
        target
    } else if steam_skin {
        // SteamGameMode has a real Collections rail control on the next live
        // paint, but no inline manager Back item.
        super::steam_ui::library::LibraryTab::Collections.id()
    } else {
        Id::unique(("device-back", owner, None::<usize>))
    }
}

fn restore_preview_scroll(bp: &mut BigPicture, marker: Option<PreviewReturn>, target: Id) {
    if let Some(offset) = marker.filter(|m| m.target() == target)
        .and_then(|m| m.parent_scroll).map(f32::from_bits)
        .filter(|offset| offset.is_finite() && *offset >= 0.0)
    {
        let scroll = bp.scroller("page");
        scroll.cancel_drawer_gesture();
        scroll.pos = offset;
        scroll.target = offset;
    }
}

pub(super) fn restore_library_preview_focus(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> Option<Id> {
    let Some(owner) = super::identity::viewer(&f.app.state) else {
        discard_preview_return(bp);
        bp.local_groups.library_preview_recovery = None;
        return None;
    };
    if f.app.demo || !hidden_preview_surface(bp, f) || !collection_root(bp)
        || bp.page() != Page::Tab(super::Tab::Library)
    {
        discard_preview_return(bp);
        bp.local_groups.library_preview_recovery = None;
        return None;
    }
    let login = preview_login(f);
    let frame = ui.ctx().cumulative_frame_nr();
    let marker = bp.local_groups.preview_return;
    if let Some(target) = take_visible_preview_return(bp, ui, owner, PreviewParent::LibraryRoot, login) {
        let target = if hidden_preview_allowed(bp, f) { target }
            else { super::steam_ui::library::LibraryTab::Collections.id() };
        restore_preview_scroll(bp,marker,target);
        bp.local_groups.library_preview_recovery = Some(ManagerPreviewFrame { owner, login, frame, target });
    }
    // A second layout pass sees the same return-only frame, not fresh input.
    bp.local_groups.library_preview_recovery = bp.local_groups.library_preview_recovery.filter(|r|
        r.owner == owner && r.login == login && r.frame == frame);
    let recovery = bp.local_groups.library_preview_recovery?;
    if !preview_return_active(ui) { return None; }
    let target = if hidden_preview_allowed(bp, f) { recovery.target }
        else { super::steam_ui::library::LibraryTab::Collections.id() };
    restore_preview_focus(bp, target);
    Some(target)
}

pub(super) fn finish_library_preview_focus(bp: &mut BigPicture, target: Id) {
    if !collection_root(bp) || bp.page() != Page::Tab(super::Tab::Library) {
        return;
    }
    // Draw may prefer the first collection or omit the preview control after
    // provider/context drift. Recover only to a control on the current rail.
    let tab = super::steam_ui::library::LibraryTab::Collections.id();
    let target = if bp.focus.exists(target) { Some(target) }
        else { bp.focus.exists(tab).then_some(tab) };
    bp.focus.current = target;
    bp.focus.by_pointer = false;
    bp.focus.moved = target.is_some();
    bp.preferred = target;
}

fn hidden_preview_surface(bp: &BigPicture, f: &Frame) -> bool {
    f.is_steam_skin() && bp.tab == super::Tab::Library && !bp.in_game()
}

fn hidden_preview_allowed(bp: &BigPicture, f: &Frame) -> bool {
    hidden_preview_surface(bp, f) && !bp.pin_modal_open()
        && !bp.is_surface_pin_restricted(super::system::family_pin::RestrictedSurface::Settings)
}

fn with_account_hidden<R>(
    f: &mut Frame,
    owner: SteamId,
    read: impl FnOnce(&client::State, &BTreeSet<AppId>) -> R,
) -> Option<R> {
    if f.app.demo || super::identity::viewer(&f.app.state) != Some(owner) {
        return None;
    }
    super::screens::with_library(f.app, f.actions, |lib, ctx| {
        let hidden = lib.managed_hidden_readonly(owner, ctx.state.steam_id)?;
        Some(read(ctx.state, hidden))
    }).flatten()
}

// Current same-account provider evidence for the collection root only. The
// renderer must prove a fresh visible input receipt before opening the existing
// read-only preview; neither this offer nor its count can restore a game.
#[derive(Clone, Copy)]
pub(super) struct LibraryHiddenRootOffer {
    pub(super) owner: SteamId,
    login: PreviewLogin,
    visit: u64,
    pub(super) count: Option<usize>,
}

impl LibraryHiddenRootOffer {
    #[cfg(test)]
    pub(super) fn fixture(owner: SteamId, launch: u64, ui: u64, visit: u64, count: Option<usize>) -> Self {
        Self { owner, login: PreviewLogin { launch,ui }, visit, count }
    }

    pub(super) fn paint_scope(self) -> (SteamId, u64, u64, u64, Option<usize>) {
        (self.owner, self.login.launch, self.login.ui, self.visit, self.count)
    }

    pub(super) fn current(self, bp: &BigPicture, f: &Frame) -> bool {
        self.count.is_some() && super::identity::viewer(&f.app.state) == Some(self.owner)
            && self.login == preview_login(f) && self.visit == bp.page_focus_epoch
            && !f.app.demo && hidden_preview_allowed(bp, f) && collection_root(bp)
            && bp.page() == Page::Tab(super::Tab::Library)
    }
}

pub(super) fn library_hidden_root_offer(bp: &BigPicture, f: &mut Frame) -> Option<LibraryHiddenRootOffer> {
    let owner = super::identity::viewer(&f.app.state)?;
    let login = preview_login(f);
    if f.app.demo || owner == 0 || login.launch == 0 || login.ui == 0
        || !hidden_preview_allowed(bp, f) || !collection_root(bp)
        || bp.page() != Page::Tab(super::Tab::Library)
    { return None; }
    let count = with_account_hidden(f, owner, |_, hidden| hidden.iter().filter(|&&id| id != 0).count());
    Some(LibraryHiddenRootOffer { owner, login, visit: bp.page_focus_epoch, count })
}

fn account_hidden_rows(state: &client::State, hidden: &BTreeSet<AppId>) -> Vec<(AppId, String)> {
    let mut rows = hidden.iter().copied().filter(|id| *id != 0).map(|id| {
        // Membership comes only from the same-owner provider. Never use a
        // device archive, local install/spoofed title, or a different account.
        let name = state.apps.as_ref().and_then(|apps| apps.get(&id))
            .filter(|app| app.app_id == id)
            .map(|app| app.name.trim())
            .filter(|name| usable_title(name) && !name.chars().any(|c| c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')))
            .map(str::to_owned)
            .unwrap_or_else(|| t!("App {id}", id = id));
        (id, name)
    }).collect::<Vec<_>>();
    rows.sort_unstable_by(|(a, an), (b, bn)| an.cmp(bn).then_with(|| a.cmp(b)));
    rows
}

struct AccountHiddenRow {
    id: AppId,
    name: String,
    history: hidden_preview::History,
}

fn account_hidden_readonly_rows(
    state: &client::State, owner: SteamId, hidden: &BTreeSet<AppId>,
) -> Vec<AccountHiddenRow> {
    use hidden_preview::History;
    let mut evidence = BTreeMap::new();
    if owner != 0 && state.steam_id == owner
        && let Some(Ok(games)) = state.player_games.get(&owner)
    {
        for game in games.iter().filter(|game| hidden.contains(&game.app_id)) {
            evidence.entry(game.app_id)
                .and_modify(|seen| *seen = History::Unknown)
                .or_insert_with(|| History::from_record(game.last_played, game.playtime_minutes));
        }
    }
    account_hidden_rows(state, hidden).into_iter()
        .map(|(id, name)| AccountHiddenRow { id, name, history: evidence.remove(&id).unwrap_or_default() })
        .collect()
}

// Native Back already fences the whole collection input batch. This only
// closes the inner read-only disclosure; the next B uses the unchanged
// stack/memory return to the correct manager or Library-root opener.
pub(super) fn close_hidden_readonly_detail(bp: &mut BigPicture) -> bool {
    let Some(visit) = bp.local_groups.preview_visit else { return false; };
    if visit.kind != ACCOUNT_HIDDEN_DETAIL || bp.page() != visit.child_page()
        || !bp.is_steam_skin() || bp.in_game() || !preview_has_parent(bp, visit.owner, visit.kind)
    { return false; }
    let scope = hidden_preview::Scope::new(visit, bp.page_focus_epoch);
    if !bp.local_groups.hidden_preview.close_detail(scope) { return false; }
    bp.focus.pause_frame();
    true
}

fn account_hidden_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, owner: SteamId) -> f32 {
    let login = preview_login(f);
    let Some(visit) = bp.local_groups.preview_visit.filter(|visit| {
        !f.app.demo && !f.app.exiting && super::identity::viewer(&f.app.state) == Some(owner)
            && login.launch != 0 && login.ui != 0 && hidden_preview_surface(bp, f)
            && visit.owner == owner && visit.kind == ACCOUNT_HIDDEN_DETAIL
            && preview_has_login_parent(bp, owner, ACCOUNT_HIDDEN_DETAIL, login)
    }) else {
        // Retiring an invalid owner must not let its inner Back hook swallow
        // the safe parent transition or keep an old title visible.
        bp.local_groups.hidden_preview = Default::default();
        if preview_return_active(ui) { invalid_preview_back(bp, owner, f.now, login); }
        return 0.0;
    };
    let epoch = bp.page_focus_epoch;
    let scope = hidden_preview::Scope::new(visit, epoch);
    bp.local_groups.hidden_preview.bind(scope);
    let allowed = hidden_preview_allowed(bp, f);
    let view = f.view;
    let vs = super::screens::steam_views_scale(bp, ui, f);
    let content = Rect::from_min_size(pos2(view.left(), top),
        vec2(view.width(), view.height().max(720.0 * vs)));
    ui.painter().rect_filled(content, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    let tab_input = allowed && !bp.local_groups.hidden_preview.detail_open()
        && preview_return_active(ui)
        && preview_input_ready(&mut bp.local_groups.preview_input, &mut bp.focus,
            ui, hidden_preview::browse_id(scope));
    let tab_bottom = super::screens::draw_steam_library_collections_tab_bar(bp, ui, f, top,
        tab_input && !f.x && !f.y, vs);
    if !bp.page_focus_frame_current(&visit.child_page(), epoch) {
        // switch_tab also calls arrive(), which normally arms a Back receipt.
        // A committed tab choice must not restore this visit on a later Collections frame.
        if visit.parent == PreviewParent::LibraryRoot && bp.page() == visit.parent_page()
            && bp.steam_library_tab != super::steam_ui::library::LibraryTab::Collections
            && bp.local_groups.preview_return == Some(PreviewReturn::from_visit(visit))
        {
            discard_preview_return(bp);
        }
        return 0.0; // The tab edge owns this frame; no stale controls/reads.
    }

    let rows = if allowed {
        with_account_hidden(f, owner, |state, hidden| account_hidden_readonly_rows(state, owner, hidden))
    } else { None };
    let mut y = tab_bottom + 22.0 * vs;
    let left = view.left() + f.pad;
    zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, (view.width() - 2.0 * f.pad).max(1.0),
        t!("Hidden Games"), true, vs);
    let (bottom, outcome) = hidden_preview::draw(ui, &mut bp.focus, &mut bp.preferred,
        &mut bp.local_groups.hidden_preview, scope, rows.as_deref(), view, y, vs,
        f.x, f.y, allowed && !f.lb && !f.rb);
    if outcome == hidden_preview::Outcome::Back {
        bp.focus.pause_frame();
        bp.back(f.now);
        ui.ctx().request_repaint();
    }
    bottom - top + 24.0 * vs
}

// Fit the preview without shrinking the only real control below the usual
// 44-point target. Small/invalid viewports fail safely instead of clipping
// a required Cancel button. No reference capture of this modal exists.
fn create_preview_layout(view: Rect, scale: f32) -> Option<[Rect; 5]> {
    if !view.is_positive() || !scale.is_finite() || scale <= 0.0
        || ![view.left(), view.right(), view.top(), view.bottom()].iter().all(|v| v.is_finite())
        || view.width() < 220.0 || view.height() < 160.0
    {
        return None;
    }
    let u = scale.min(view.width() / 420.0).min(view.height() / 280.0).max(0.5);
    let pad = 16.0 * u;
    let gap = 10.0 * u;
    let title_h = 36.0 * u;
    let row_h = 42.0 * u;
    let cancel_h = (54.0 * u).max(44.0);
    let width = (500.0 * u).min(view.width() - 16.0);
    let height = 2.0 * pad + 3.0 * gap + title_h + 2.0 * row_h + cancel_h;
    if height > view.height() - 16.0 || width - 2.0 * pad < 44.0 {
        return None;
    }
    let card = Rect::from_center_size(view.center(), vec2(width, height));
    let row = |y, h| Rect::from_min_size(pos2(card.left() + pad, y), vec2(width - 2.0 * pad, h));
    let title = row(card.top() + pad, title_h);
    let name = row(title.bottom() + gap, row_h);
    let disabled = row(name.bottom() + gap, row_h);
    let cancel = row(disabled.bottom() + gap, cancel_h);
    Some([card, title, name, disabled, cancel])
}

// This renderer owns only the cancel intent. It has no BigPicture app,
// provider, Shelf, extension-action list, draft field or save operation.
fn draw_create_preview(ui: &mut Ui, focus: &mut super::focus::Focus, input: &mut PreviewInput,
    screen: Rect, scale: f32, cancel_id: Id) -> Option<bool> {
    use super::steam_ui::primitives::{sp_row_info, sp_button, SpButtonKind};

    let active = preview_ui_active(ui);
    let Some([card, title, name, disabled, cancel]) = create_preview_layout(screen, scale) else {
        input.suspend(ui.ctx().cumulative_frame_nr());
        // An inactive paint can have an empty or transiently clipped view.
        // It may suspend input, but cannot dismiss the live visit.
        return (!active).then_some(false);
    };
    let ready = preview_input_ready(input, focus, ui, cancel_id);
    let mut inactive_ui;
    let paint_ui = if active {
        &*ui
    } else {
        // Render the same shell/Cancel without registering an enabled scrim
        // or emitting pointer activations in an unfocused window.
        inactive_ui = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
        inactive_ui.set_clip_rect(ui.clip_rect());
        inactive_ui.disable();
        &inactive_ui
    };
    let identity = collection_d01_identity(cancel_id, card, screen, paint_ui.clip_rect(), scale);
    // Read-only preview has no affirmative action; retain its independent
    // opening/held-pointer Cancel guard, including B/outside dismissal.
    let (shown,chrome,_entrance)=zoo::paint_d01_entrance_gated(paint_ui,screen,card,scale,active,identity,active,1.0);
    let delta=shown.min-card.min;
    let (card,title,name,disabled,cancel)=(shown,title.translate(delta),name.translate(delta),disabled.translate(delta),cancel.translate(delta));
    let p = paint_ui.painter().with_clip_rect(card);
    let title_scale = (title.height() / 36.0).min(scale);
    super::paint::line(&p, title.left_center(), Align2::LEFT_CENTER, t!("New collection"),
        ui::widgets::font_semibold(24.0 * title_scale), SpPalette::HIGH_EMPHASIS, title.width());
    sp_row_info(&p, name, t!("Collection name"), t!("Read only"), title_scale);
    // A disabled informational row, not a Create/Save button or editor input.
    sp_row_info(&p, disabled, t!("Create"), t!("Unavailable"), title_scale);
    let mut passive_focus = super::focus::Focus::default();
    let button_focus = if active { focus } else { &mut passive_focus };
    let canceled = sp_button(paint_ui, button_focus, cancel_id, cancel, card.intersect(paint_ui.clip_rect()),
        Some(icons::X), t!("Cancel"), SpButtonKind::Neutral, None, title_scale).activated;
    Some(ready && (canceled || chrome.dismissed_outside))
}


/// Only these typed routes may be used by the Collection consumer. The
/// shortcut key is an ephemeral current catalog route, not its storage ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CollectionMemberRoute { Steam(AppId), Shortcut(Id) }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CollectionCatalogRow {
    pub(crate) owner: SteamId,
    pub(crate) member: Member,
    pub(crate) title: String,
    pub(crate) route: CollectionMemberRoute,
    login: u64,
    facts: local::FacetFacts,
}

impl CollectionCatalogRow {
    fn valid(&self, owner: SteamId) -> bool {
        self.owner == owner && self.member.valid(owner) && match (&self.member, self.route) {
            (Member::Steam(id), CollectionMemberRoute::Steam(route)) => *id == route,
            (Member::Shortcut { .. }, CollectionMemberRoute::Shortcut(_)) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectionResolution {
    pub(crate) rows: Vec<CollectionCatalogRow>,
    pub(crate) missing: usize,
}

/// Use a fresh catalog for both counting and final activation. Never use the
/// numeric ID, title or an old shortcut key as fallback when identity changes.
pub(crate) fn resolve_collection_member(owner: SteamId, member: &Member, catalog: &[CollectionCatalogRow])
    -> Option<CollectionCatalogRow> {
    if !member.valid(owner) { return None; }
    let wanted = member.resolved_identity()?;
    let mut found = catalog.iter().filter(|row| row.valid(owner) && row.member == wanted);
    let row = found.next()?;
    if found.next().is_some() || catalog.iter().any(|other| other.valid(owner)
        && other.member != row.member && other.route == row.route) { return None; }
    Some(row.clone())
}

// Keep the complete native/shortcut route namespaces separate. This is the
// exact route key, not a secondary hash, title, or persisted shortcut identity.
fn collection_route_index_key(route: CollectionMemberRoute) -> (u8, u64) {
    match route {
        CollectionMemberRoute::Steam(id) => (0, u64::from(id)),
        CollectionMemberRoute::Shortcut(id) => (1, id.value()),
    }
}

pub(crate) fn resolve_collection_set(owner: SteamId, members: &BTreeSet<Member>, catalog: &[CollectionCatalogRow])
    -> CollectionResolution {
    if owner == 0 || members.is_empty() {
        return CollectionResolution { rows: Vec::new(), missing: members.len() };
    }
    // One pass over this owner's current catalog. Index every valid row,
    // including non-members: outside rows can still make a route ambiguous.
    // Neither index is retained between calls or used for click-time proof.
    let mut by_member = BTreeMap::new();
    let mut unique_route = BTreeMap::new();
    for row in catalog.iter().filter(|row| row.valid(owner)) {
        by_member.entry(&row.member).and_modify(|slot| *slot = None).or_insert(Some(row));
        unique_route.entry(collection_route_index_key(row.route)).and_modify(|unique| *unique = false).or_insert(true);
    }

    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut missing = 0;
    for member in members {
        let resolved = (|| {
            if !member.valid(owner) { return None; }
            let wanted = member.resolved_identity()?;
            let row = (*by_member.get::<Member>(&wanted)?)?;
            // With a unique identity, any second valid row on this route
            // necessarily belongs to a different member. Never pick a winner.
            (unique_route.get(&collection_route_index_key(row.route)) == Some(&true)).then_some(row)
        })();
        let Some(row) = resolved else {
            missing += 1;
            continue;
        };
        if seen.insert(&row.member) { rows.push(row.clone()); }
    }
    rows.sort_by(|a,b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then(a.member.cmp(&b.member)));
    CollectionResolution { rows, missing }
}

/// Convert real library predicates, rejecting rather than dropping filters we
/// cannot re-evaluate. Sort controls the presentation, never membership.
pub(crate) fn dynamic_rule(filter: &LibraryFilterState) -> Result<local::FacetRule,Error> {
    if filter.ready_only
        || !filter.genre_tags.is_empty()
        || filter.extra.played.is_some() { return Err(Error::Stale); }
    let install = match filter.install_scope {
        LibraryInstallScope::All => BTreeSet::new(),
        LibraryInstallScope::InstalledLocal => BTreeSet::from([local::FacetInstall::Local]),
        LibraryInstallScope::NotInstalled => BTreeSet::from([local::FacetInstall::NotInstalled]),
        LibraryInstallScope::InstalledRemote => return Err(Error::Stale),
    };
    // Persist the actual Library AND predicate. Compatibility is V3 only
    // when active; existing V1/V2 and empty-placeholder semantics remain.
    local::FacetRule::new_library_compat(filter.extra.categories.iter().copied().collect(),install,
        filter.extra.language.iter().filter(|s| !s.trim().is_empty()).cloned().collect(),filter.compatibility())
}

/// Supply the current owner's same-login folder result (None until ready).
/// Remote state is optional evidence, never a request to run Remote Play.
/// Never attach Steam evidence to a shortcut with the same numeric AppID.
pub(crate) fn bind_dynamic_install(rows: &mut [CollectionCatalogRow], owner: SteamId,
    mut read: impl FnMut(AppId) -> (Option<bool>,Option<bool>)) {
    for row in rows {
        let (local, remote) = if row.valid(owner) && row.login != 0 {
            match row.member { Member::Steam(id) => read(id), _ => (None,None) }
        } else { (None,None) };
        row.facts.installed_local = local;
        row.facts.installed_remote = remote;
    }
}

fn project_catalog(owner: SteamId, rule: &local::FacetRule, rows: &[CollectionCatalogRow])
    -> Result<BTreeSet<Member>,Error> {
    if owner == 0 { return Err(Error::Account); }
    let login = rows.first().map(|r| r.login);
    let mut routes = std::collections::HashSet::new();
    for row in rows {
        if row.owner != owner { return Err(Error::Account); }
        if row.login == 0 || Some(row.login) != login || !row.valid(owner) || !routes.insert(row.route)
            || (matches!(row.member, Member::Steam(_)) && rule.install_unconfirmed(&row.facts)) {
            return Err(Error::Stale);
        }
    }
    rule.project(owner, rows.iter().map(|r| (&r.member, &r.facts)))
}

#[derive(Clone, Debug)]
pub(crate) struct DynamicReview {
    owner: SteamId,
    login: u64,
    generation: u64,
    name: String,
    rule: local::FacetRule,
    members: BTreeSet<Member>,
}
impl DynamicReview {
    pub(crate) fn count(&self) -> usize { self.members.len() }
}

/// Installation observations are transient, not part of the persisted rule.
/// Verify the caller's catalog still matches the actual account catalog (typed
/// identity, route, title and metadata) at each positive boundary.
fn validate_dynamic_rows(f: &mut Frame, owner: SteamId, supplied: &[CollectionCatalogRow]) -> Result<u64,Error> {
    if owner == 0 || f.app.demo || super::identity::viewer(&f.app.state) != Some(owner) { return Err(Error::Account); }
    let login = f.app.state.launch_epoch;
    if login == 0 { return Err(Error::Account); }
    let current = collection_catalog(f, owner).ok_or(Error::Stale)?;
    if current.len() != supplied.len() || !current.iter().zip(supplied).all(|(a,b)|
        a.owner == owner && b.owner == owner && a.login == login && b.login == login
        && a.member == b.member && a.route == b.route && a.title == b.title
        && a.facts.categories == b.facts.categories && a.facts.languages == b.facts.languages
        && a.facts.deck_compat == b.facts.deck_compat && a.facts.steamos_compat == b.facts.steamos_compat) {
        return Err(Error::Stale);
    }
    Ok(login)
}

pub(crate) fn prepare_dynamic(f: &mut Frame, owner: SteamId, name: &str,
    filter: &LibraryFilterState, rows: &[CollectionCatalogRow]) -> Result<DynamicReview,Error> {
    let login = validate_dynamic_rows(f,owner,rows)?;
    let rule = dynamic_rule(filter)?;
    let members = project_catalog(owner,&rule,rows)?;
    let shelf = Shelf::load(owner)?;
    let generation = shelf.generation();
    shelf.validate_facet_create(owner,generation,name,&rule)?;
    Ok(DynamicReview { owner,login,generation,name:name.to_owned(),rule,members })
}

/// Confirm the prior review with a fresh catalog, fresh install observations,
/// current login, same members, and the Shelf's existing locked generation CAS.
pub(crate) fn commit_dynamic(f: &mut Frame, review: &DynamicReview, fresh_rows: &[CollectionCatalogRow])
    -> Result<local::CreatedCollection,Error> {
    let owner = review.owner;
    if validate_dynamic_rows(f,owner,fresh_rows)? != review.login { return Err(Error::Account); }
    if project_catalog(owner,&review.rule,fresh_rows)? != review.members { return Err(Error::Stale); }
    let mut shelf = Shelf::load(owner)?;
    shelf.create_facet(owner,review.generation,&review.name,&review.rule,
        fresh_rows.iter().map(|r| (&r.member,&r.facts)),&review.members)
}

fn verified_collection_visibility(
    scope: (SteamId, u64), viewer: Option<SteamId>, login: u64, hidden: Option<&BTreeSet<AppId>>,
) -> Option<&BTreeSet<AppId>> {
    let (owner, opened_login) = scope;
    if owner == 0 || viewer != Some(owner) || opened_login == 0 || login != opened_login {
        return None;
    }
    // Awaiting the same-owner hidden snapshot is not an empty hidden set.
    // Do not reveal or activate a hidden member while a library is rebinding.
    hidden
}

/// Exact PICS metadata shared by current catalog projection and its source
/// comparison; no inferred ratings or shortcut metadata.
pub(super) fn catalog_facet_facts(app:&model::OwnedApp)->local::FacetFacts {
    client::collections::facets::catalog_facts(app)
}
pub(crate) fn collection_catalog(f: &mut Frame, owner: SteamId) -> Option<Vec<CollectionCatalogRow>> {
    let login = f.app.state.launch_epoch;
    if f.app.demo || login == 0 || super::identity::viewer(&f.app.state) != Some(owner) { return None; }
    super::screens::with_library(f.app, f.actions, |lib, ctx| {
        let hidden = verified_collection_visibility((owner, login), super::identity::viewer(ctx.state),
            ctx.state.launch_epoch, lib.managed_hidden(owner, ctx.state.steam_id))?;
        if lib.bp_shortcut_count_for(owner).is_none() { return None; }
        let apps = ctx.state.apps.as_ref()?;
        let mut by_id = std::collections::BTreeMap::new();
        // Current, actual account catalog. Never infer an AppID from a title,
        // installed path, historical archive row or another account's list.
        for (&id, app) in apps {
            if id == 0 || app.app_id != id || !matches!(app.kind.as_str(), "game" | "demo" | "")
                || !usable_title(&app.name) || hidden.contains(&id)
                || !lib.visible_to_plugins(id) { continue; }
            insert_create_candidate(&mut by_id, CollectionCatalogRow {
                owner, member: Member::Steam(id), title: app.name.clone(), route: CollectionMemberRoute::Steam(id),
                login: ctx.state.launch_epoch, facts: catalog_facet_facts(app),
            });
        }
        for row in lib.collection_shortcut_members(owner) {
            let id = row.member.app_id();
            if id != 0 && usable_title(&row.title) && !hidden.contains(&id) {
                // Preserve current collision safety, even for an excluded Steam ID.
                if apps.contains_key(&id) { by_id.insert(id, None); }
                else { insert_create_candidate(&mut by_id, CollectionCatalogRow {
                    owner, member: row.member, title: row.title, route: CollectionMemberRoute::Shortcut(row.key),
                    login: ctx.state.launch_epoch, facts: Default::default(),
                }); }
            }
        }
        let mut rows: Vec<_> = by_id.into_values().flatten().collect();
        rows.sort_by(|a,b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then(a.member.cmp(&b.member)));
        Some(rows)
    }).flatten()
}

pub(crate) fn manual_collection_catalog(f:&mut Frame,owner:SteamId)->Option<Vec<CollectionCatalogRow>> {
    let login=f.app.state.launch_epoch;
    if f.app.demo || login==0 || super::identity::viewer(&f.app.state)!=Some(owner){return None;}
    super::screens::with_library(f.app,f.actions,|lib,ctx|{
        let hidden=verified_collection_visibility((owner,login),super::identity::viewer(ctx.state),
            ctx.state.launch_epoch,lib.managed_hidden(owner,ctx.state.steam_id))?;
        lib.bp_shortcut_count_for(owner)?;
        let apps=ctx.state.apps.as_ref()?;
        let mut rows=Vec::new();
        for (&id,app) in apps {
            if id==0 || app.app_id!=id || !matches!(app.kind.as_str(),"game"|"demo"|"")
                || !usable_title(&app.name) || hidden.contains(&id) || !lib.visible_to_plugins(id){continue;}
            rows.push(CollectionCatalogRow{owner,login,member:Member::Steam(id),title:app.name.clone(),
                route:CollectionMemberRoute::Steam(id),facts:catalog_facet_facts(app)});
        }
        for row in lib.collection_shortcut_members(owner) {
            if row.member.valid(owner) && usable_title(&row.title) && !hidden.contains(&row.member.app_id()){
                rows.push(CollectionCatalogRow{owner,login,member:row.member,title:row.title,
                    route:CollectionMemberRoute::Shortcut(row.key),facts:Default::default()});
            }
        }
        // The exact member and the real route must both be unique; never
        // collapse different sources just because they share an AppId.
        let mut members=BTreeMap::new();
        let mut routes=BTreeMap::new();
        for row in &rows {
            *members.entry(row.member.clone()).or_insert(0usize)+=1;
            *routes.entry(collection_route_index_key(row.route)).or_insert(0usize)+=1;
        }
        rows.retain(|row|members.get(&row.member)==Some(&1)
            && routes.get(&collection_route_index_key(row.route))==Some(&1));
        rows.sort_by(|a,b|a.title.to_lowercase().cmp(&b.title.to_lowercase()).then(a.member.cmp(&b.member)));
        Some(rows)
    }).flatten()
}

fn current_typed_shortcut(f:&mut Frame, owner:SteamId,key:Id,expected:&Member)->Option<(Member,String)> {
    if !matches!(expected,Member::Shortcut{..}) || !expected.valid(owner) {return None;}
    let row=super::shortcuts::scoped_shortcut_row(f,owner,key)?;
    let _=row; // Existing secure shortcut detail gate must still resolve one route.
    let catalog=manual_collection_catalog(f,owner)?;
    let resolved=resolve_collection_member(owner,expected,&catalog)?;
    (resolved.route==CollectionMemberRoute::Shortcut(key)).then_some((resolved.member,resolved.title))
}

fn insert_create_candidate(rows: &mut std::collections::BTreeMap<AppId, Option<CollectionCatalogRow>>, row: CollectionCatalogRow) {
    // Ambiguous same-number rows cannot be committed as one inferred member.
    rows.entry(row.member.app_id()).and_modify(|old| *old = None).or_insert(Some(row));
}

#[derive(Debug)]
struct RuleReview {
    generation: u64,
    rule: TitleRule,
    members: BTreeSet<Member>,
    matched_rows: Vec<CollectionCatalogRow>,
    added: usize,
    removed: usize,
}

impl RuleReview {
    fn matches_snapshot(&self, generation: u64, members: &BTreeSet<Member>, rows: &[CollectionCatalogRow]) -> bool {
        self.generation == generation && &self.members == members
            && self.matched_rows.iter().map(|row| (&row.member, &row.title))
                .eq(rows.iter().map(|row| (&row.member, &row.title)))
    }
}

struct RuleEditor {
    owner: SteamId,
    page_epoch: u64,
    key: u64,
    review: Option<RuleReview>,
    attempted_frame: Option<u64>,
    review_visible_frame: Option<(u64, bool)>,
    error: Option<&'static str>,
}

impl RuleEditor {
    fn new(owner: SteamId, page_epoch: u64, key: u64) -> Self {
        Self { owner, page_epoch, key, review: None, attempted_frame: None, review_visible_frame: None, error: None }
    }

    fn bound(&self, owner: SteamId, page_epoch: u64, key: u64) -> bool {
        owner != 0 && self.owner == owner && self.page_epoch == page_epoch && self.key == key
    }

    fn review_for(&self, draft: &str) -> Option<&RuleReview> {
        self.review.as_ref().filter(|review| TitleRule::new(draft).as_ref() == Ok(&review.rule))
    }

    fn observe_review(&mut self, frame: u64, visible: bool) -> bool {
        if !visible {
            self.review_visible_frame = None;
            return false;
        }
        if let Some((current, armed)) = self.review_visible_frame
            && current == frame
        {
            return armed;
        }
        let armed = self.review_visible_frame.and_then(|(old, _)| old.checked_add(1)) == Some(frame);
        self.review_visible_frame = Some((frame, armed));
        armed
    }

    fn accepts_frame(&mut self, frame: u64) -> bool {
        if self.attempted_frame == Some(frame) { return false; }
        self.attempted_frame = Some(frame);
        true
    }
}

fn step_title_rule(bp: &mut BigPicture, f: &mut Frame, owner: SteamId, key: u64, frame: u64, confirm: bool) {
    let Some(mut editor) = bp.local_groups.rule_editor.take() else { return; };
    if !editor.bound(owner, bp.page_focus_epoch, key) || f.app.demo
        || super::identity::viewer(&f.app.state) != Some(owner) {
        bp.local_groups.cancel();
        return;
    }
    // Never turn Continue or a clipped review into a write. A write must
    // refer to the same draft whose full review was shown in a prior frame.
    if confirm != editor.review_for(&bp.local_groups.draft).is_some() || !editor.accepts_frame(frame) {
        bp.local_groups.rule_editor = Some(editor);
        return;
    }
    editor.review_visible_frame = None;
    let outcome = (|| {
        let rule = TitleRule::new(&bp.local_groups.draft)?;
        let mut fresh = Shelf::load(owner)?;
        if bp.local_groups.shelf.as_ref() != Some(&fresh) {
            bp.local_groups.shelf = Some(fresh);
            bp.local_groups.revision = local::revision();
            bp.library_cache = None;
            return Err(Error::Stale);
        }
        let current = fresh.members(key)?;
        let catalog = collection_catalog(f, owner).ok_or(Error::Stale)?;
        let members = rule.project_members(owner, catalog.iter().map(|row| (row.member.clone(), row.title.as_str())))?;
        let matched_rows: Vec<_> = catalog.iter().filter(|row| members.contains(&row.member)).cloned().collect();
        let generation = fresh.generation();
        if let Some(review) = editor.review.take().filter(|r| r.rule == rule) {
            if !review.matches_snapshot(generation, &members, &matched_rows) {
                return Err(Error::Stale);
            }
            if super::identity::viewer(&f.app.state) != Some(owner) { return Err(Error::Account); }
            let receipt = fresh.recompute_title_members(owner, generation, key, rule, members)?;
            bp.local_groups.shelf = Some(fresh);
            bp.local_groups.revision = local::revision();
            bp.library_cache = None;
            Ok(Some(receipt))
        } else {
            let current: BTreeSet<_> = current.into_iter().map(|m|
                resolve_collection_member(owner, &m, &catalog).map_or(m, |row| row.member)).collect();
            let added = members.difference(&current).count();
            let removed = current.difference(&members).count();
            editor.review = Some(RuleReview { generation, rule, members, matched_rows, added, removed });
            Ok(None)
        }
    })();
    match outcome {
        Ok(Some(receipt)) => {
            bp.local_groups.cancel();
            bp.library_search_open = false;
            bp.osk.reset_focus();
            f.actions.push(Action::Toast(format!("{} · {}: {}", t!("Local"), t!("Games"), receipt.members)));
        }
        Ok(None) => {
            editor.error = None;
            // The preview and write require two different input frames.
            bp.local_groups.rule_editor = Some(editor);
            bp.focus.pause_frame();
        }
        Err(error) => {
            editor.review = None;
            editor.error = Some(if error == Error::Limit { t!("Unavailable") } else { message(error) });
            bp.local_groups.rule_editor = Some(editor);
            bp.focus.pause_frame();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreateField { Name, Filter }

struct AccountCreateEditor {
    owner: SteamId,
    page_epoch: u64,
    shelf: Option<Shelf>,
    candidates: Option<Vec<CollectionCatalogRow>>,
    selected: BTreeSet<Member>,
    name: String,
    filter: String,
    page: usize,
    keyboard: Option<CreateField>,
    keyboard_return: Option<CreateField>,
    keyboard_back_frame: Option<u64>,
    error: Option<&'static str>,
    attempted_frame: Option<u64>,
    presented_controls: Vec<Id>,
    focus_recovery_frame: Option<u64>,
}
impl AccountCreateEditor {
    fn new(owner: SteamId, page_epoch: u64) -> Self {
        Self { owner, page_epoch, shelf: None, candidates: None, selected: Default::default(),
            name: String::new(), filter: String::new(), page: 0, keyboard: None, keyboard_return: None, keyboard_back_frame: None, error: None, attempted_frame: None,
            presented_controls: Vec::new(), focus_recovery_frame: None }
    }
    fn bound(&self, owner: SteamId, page_epoch: u64) -> bool {
        owner != 0 && self.owner == owner && self.page_epoch == page_epoch
    }
    fn reload(&mut self, f: &mut Frame) {
        if super::identity::viewer(&f.app.state) != Some(self.owner) { return; }
        self.error = None;
        // Explicit reload after Stale/Busy/Storage, never automatic submission.
        // Keep draft and selection; if an item disappeared, require Clear/review.
        match Shelf::load(self.owner) {
            Ok(shelf) => self.shelf = Some(shelf),
            Err(e) => { self.shelf = None; self.error = Some(message(e)); }
        }
        self.candidates = collection_catalog(f, self.owner);
        if self.candidates.is_none() { self.error = Some(t!("Unavailable")); }
        self.page = 0;
    }
    fn filtered_candidates(&self) -> Vec<&CollectionCatalogRow> {
        // This is contextual library search, not the saved literal title rule.
        // Keep members typed and retain the current catalog order.
        let query = Query::new(&self.filter);
        self.candidates.as_deref().unwrap_or_default().iter()
            .filter(|row| query.matches(&row.title))
            .collect()
    }
    fn select(&mut self, row: &CollectionCatalogRow) {
        if !row.valid(self.owner) { return; }
        if self.selected.remove(&row.member) { return; }
        if self.selected.len() < local::MAX_CREATE_MEMBERS { self.selected.insert(row.member.clone()); }
        else { self.error = Some(t!("Unavailable")); }
    }
    fn selection_in(&self, rows: &[CollectionCatalogRow]) -> bool {
        !self.selected.is_empty() && self.selected.len() <= local::MAX_CREATE_MEMBERS
            && self.selected.iter().all(|member| !matches!(member, Member::Legacy(_))
                && resolve_collection_member(self.owner, member, rows).is_some())
    }
    fn member_id(&self, member: &Member) -> Id {
        Id::unique(("bp-account-collection-member", self.owner, self.page_epoch, member))
    }
    // Only a control observed in this editor visit may be retired by a
    // smaller projection. A same-title row at the old index is not its
    // successor. Fence the entire recovery frame, including repaint/touch.
    fn reconcile_controls(&mut self, focus: &mut super::focus::Focus, frame: u64,
        controls: Vec<Id>, fallback: Id) -> bool {
        if focus.current.is_some_and(|id| self.presented_controls.contains(&id) && !controls.contains(&id)) {
            let _ = focus.take_press();
            focus.retire_drawer_pointer_for_repaint();
            if controls.contains(&fallback) { focus.redirect_direction(fallback); }
            else { focus.current = None; focus.by_pointer = false; }
            self.focus_recovery_frame = Some(frame);
        }
        self.presented_controls = controls;
        self.focus_recovery_frame == Some(frame)
    }
    fn field_id(&self, field: CreateField) -> Id {
        let tag: u8 = if field == CreateField::Name { 1 } else { 2 };
        Id::unique(("w09-local-collection", self.owner, self.page_epoch, tag, 0u64))
    }
    fn rearm_target(&self, cancel: Id) -> Id {
        self.keyboard_return.map_or(cancel, |field| self.field_id(field))
    }
    fn finish_keyboard(&mut self, field: CreateField, query_changed: bool) -> Id {
        self.keyboard = None;
        self.keyboard_back_frame = None;
        self.keyboard_return = Some(field);
        if query_changed { self.page = 0; }
        self.field_id(field)
    }
    fn name_or_filter(&mut self, field: CreateField) -> &mut String {
        match field { CreateField::Name => &mut self.name, CreateField::Filter => &mut self.filter }
    }
    fn submit(&mut self, f: &mut Frame, owner: SteamId, epoch: u64) -> Result<local::CreatedCollection, Error> {
        if !self.bound(owner, epoch) || f.app.demo || super::identity::viewer(&f.app.state) != Some(owner) {
            return Err(Error::Account);
        }
        let fresh = collection_catalog(f, owner).ok_or(Error::Stale)?;
        if !self.selection_in(&fresh) { return Err(Error::Stale); }
        // Recheck the same owner after deriving members, before the only write.
        if super::identity::viewer(&f.app.state) != Some(owner) { return Err(Error::Account); }
        let shelf = self.shelf.as_mut().ok_or(Error::Storage)?;
        shelf.create_members(owner, shelf.generation(), &self.name, &self.selected)
    }
}


// This route binds the page, visit and original preview opener. The shared
// root OSK renderer must not paint over this independently drawn editor.
pub(super) fn account_create_keyboard_open(bp: &BigPicture) -> bool {
    if bp.in_game() { return false; }
    let Page::DeviceCollections(owner, Some(ACCOUNT_CREATE_PREVIEW)) = bp.page() else {
        return false;
    };
    preview_has_parent(bp, owner, ACCOUNT_CREATE_PREVIEW)
        && bp.local_groups.create_editor.as_ref().is_some_and(|editor|
            editor.bound(owner, bp.page_focus_epoch) && editor.keyboard.is_some())
}

pub(super) fn queue_account_create_keyboard_back(bp: &mut BigPicture, ctx: &egui::Context) -> bool {
    if !account_create_keyboard_open(bp) || !super::handoff::focused(ctx) {
        return false;
    }
    let editor = bp.local_groups.create_editor.as_mut().expect("bound account create keyboard");
    editor.keyboard_back_frame = Some(ctx.cumulative_frame_nr());
    true
}

fn finish_account_create_keyboard(bp: &mut BigPicture, editor: &mut AccountCreateEditor,
    field: CreateField, query_changed: bool) {
    let returned = editor.finish_keyboard(field, query_changed);
    bp.osk.reset_focus();
    bp.focus.pause_frame();
    bp.focus.current = Some(returned);
    bp.focus.by_pointer = false;
    bp.local_groups.preview_input = PreviewInput::default();
}

/// Context-free Back/Toggle can hide the exact local keyboard without
/// discarding its editor. The rendered B path first gives the native OSK
/// its own popup, preedit and extra-page cancellation semantics.
pub(super) fn close_account_create_keyboard(bp: &mut BigPicture) -> bool {
    if !account_create_keyboard_open(bp) { return false; }
    let mut editor = bp.local_groups.create_editor.take().expect("bound account create editor");
    let field = editor.keyboard.expect("bound account create field");
    finish_account_create_keyboard(bp, &mut editor, field, false);
    bp.local_groups.create_editor = Some(editor);
    true
}

fn edit_collection_physical(state: &mut super::osk::OskState, text: &mut String, ctx: &egui::Context) {
    // The existing bounded edit contract is parameterized; the controller
    // alias keeps its independent 80-scalar limit.
    super::osk::edit_alias_physical(state, text, ctx, MAX_LOCAL_SYNC_NAME_CHARS);
}

#[allow(clippy::too_many_arguments)]
fn edit_collection_overlay(state: &mut super::osk::OskState, text: &mut String,
    ui: &Ui, theme: &ui::Theme, s: f32, screen: Rect, now: f64, input: super::osk::OskInput) -> bool {
    super::osk::edit_alias_overlay(state, text, MAX_LOCAL_SYNC_NAME_CHARS,
        ui, theme, s, screen, now, t!("Done"), input)
}

fn draw_account_create_editor(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, editor: &mut AccountCreateEditor, screen: Rect) -> bool {
    use super::steam_ui::primitives::sp_row_info;
    let s = f.s.min(screen.width() / 650.0).min(screen.height() / 460.0).max(0.5);
    let cancel_id = Id::unique(("bp-account-collection-create-cancel", editor.owner));
    let active = preview_ui_active(ui);
    let keyboard_back = active && editor.keyboard_back_frame.take() == Some(ui.ctx().cumulative_frame_nr());
    if !active { editor.keyboard_back_frame = None; }
    let h = (46.0 * s).max(44.0);
    let gap = (6.0 * s).max(4.0);
    let pad = (16.0 * s).max(8.0);
    if !screen.is_positive() || !screen.is_finite() || screen.width() < 400.0 || screen.height() < 6.0 * h + 7.0 * gap + 2.0 * pad {
        if keyboard_back {
            if let Some(field) = editor.keyboard {
                // This geometry has no keyboard to consume the edge. It can
                // still retire that one unavailable layer, never the draft.
                finish_account_create_keyboard(bp, editor, field, false);
                return false;
            }
        }
        if active && editor.keyboard.is_none() {
            let controls = create_preview_layout(screen, f.s).map(|_| vec![cancel_id]).unwrap_or_default();
            if editor.reconcile_controls(&mut bp.focus, ui.ctx().cumulative_frame_nr(), controls, cancel_id) {
                // The old geometry may have owned a held pointer. Rearm the
                // existing neutral-frame gate before drawing compact Cancel.
                bp.local_groups.preview_input = PreviewInput::default();
            }
        }
        if draw_create_preview(ui, &mut bp.focus, &mut bp.local_groups.preview_input, screen, f.s, cancel_id) == Some(true) {
            if let Some(field) = editor.keyboard {
                finish_account_create_keyboard(bp, editor, field, false);
                return false;
            }
            bp.back(f.now); return true;
        }
        return false;
    }
    let card = Rect::from_center_size(screen.center(), vec2((1000.0 * s).min(screen.width() - 16.0),
        (760.0 * s).min(screen.height() - 16.0)));
    let left = card.left() + pad;
    let width = card.width() - 2.0 * pad;
    let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, h));
    let split = |y, n: usize, index: usize| {
        let w = (width - gap * (n - 1) as f32) / n as f32;
        Rect::from_min_size(pos2(left + index as f32 * (w + gap), y), vec2(w, h))
    };
    let clip = card.intersect(ui.clip_rect()).intersect(screen);
    let ready = preview_input_ready(&mut bp.local_groups.preview_input, &mut bp.focus, ui,
        editor.rearm_target(cancel_id));
    if ready && editor.keyboard.is_none() { editor.keyboard_return = None; }
    let keyboard = editor.keyboard;
    let top = card.top() + pad;
    let owner = editor.owner;
    let epoch = editor.page_epoch;
    let id = |tag: u8, key: u64| Id::unique(("w09-local-collection", owner, epoch, tag, key));
    let name_id = editor.field_id(CreateField::Name);
    let filter_id = editor.field_id(CreateField::Filter);
    let fy = top + h + gap;
    let status_y = fy + h + gap;
    let list_top = status_y + h + gap;
    let actions_y = card.bottom() - pad - h;
    let nav_y = actions_y - h - gap;
    let per_page = (((nav_y - gap - list_top) / (h + gap)).floor() as usize).clamp(1, 16);
    let filtered = editor.filtered_candidates();
    let pages = filtered.len().div_ceil(per_page).max(1);
    let page = editor.page.min(pages - 1);
    let rows: Vec<_> = filtered.into_iter().skip(page * per_page).take(per_page).cloned().collect();
    editor.page = page;
    let can_submit = editor.shelf.is_some() && editor.candidates.is_some() && !editor.name.trim().is_empty() && !editor.selected.is_empty();
    let can_retry = editor.error.is_some() || editor.shelf.is_none() || editor.candidates.is_none();
    let mut controls = Vec::new();
    let mut record = |key, rect: Rect, enabled| {
        if enabled && rect.is_finite() && rect.is_positive() && clip.contains_rect(rect) {
            controls.push(key);
        }
    };
    record(name_id, split(fy, 2, 0), true);
    record(filter_id, split(fy, 2, 1), true);
    for (i, candidate) in rows.iter().enumerate() {
        let r = row(list_top + i as f32 * (h + gap));
        if r.bottom() > nav_y - gap { break; }
        record(editor.member_id(&candidate.member), r, true);
    }
    record(id(4, 0), split(nav_y, 3, 0), page > 0);
    record(id(5, 0), split(nav_y, 3, 1), page + 1 < pages);
    record(id(6, 0), split(nav_y, 3, 2), !editor.selected.is_empty());
    record(id(7, 0), split(actions_y, 3, 0), can_retry);
    record(cancel_id, split(actions_y, 3, 1), true);
    record(id(8, 0), split(actions_y, 3, 2), can_submit);
    let fallback = if controls.contains(&filter_id) { filter_id } else { cancel_id };
    let recovered = active && keyboard.is_none() && editor.reconcile_controls(
        &mut bp.focus, ui.ctx().cumulative_frame_nr(), controls, fallback);
    let allowed = active && ready && keyboard.is_none() && !recovered;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(card));
    child.set_clip_rect(clip);
    if !allowed { child.disable(); }
    let mut passive_focus = super::focus::Focus::default();
    let focus = if active && keyboard.is_none() { &mut bp.focus } else { &mut passive_focus };
    let p = child.painter().with_clip_rect(clip);
    p.rect_filled(card, 8.0, SpPalette::GREYNEUTRAL_3);
    super::paint::line(&p, row(top).left_center(), Align2::LEFT_CENTER,
        &format!("{} · {}", t!("New collection"), t!("Local")), ui::widgets::font_semibold(24.0 * s),
        SpPalette::HIGH_EMPHASIS, width);
    let name_label = if editor.name.is_empty() { t!("Collection name").to_owned() }
        else { format!("{}: {}", t!("Collection name"), editor.name) };
    let filter_label = if editor.filter.is_empty() { t!("Search").to_owned() }
        else { format!("{}: {}", t!("Search"), editor.filter) };
    let mut requested = None;
    // All positive actions require the neutral opening frame and visible card.
    let button = |focus: &mut super::focus::Focus, key: Id, r: Rect, label: &str, on: bool, primary: bool| {
        if !on {
            // Same shape, but no focus target or pointer interaction for an
            // unavailable action (including empty selection and paging edge).
            zoo::paint_zoo_button(&p, r, label, zoo::ZooButtonState::Disabled, s);
            return false;
        }
        let hit = zoo::zoo_focus_button(&child, focus, key, r, clip, None, label,
            if primary { zoo::ZooButtonState::PrimaryBlue } else { zoo::ZooButtonState::Idle }, false, on, s);
        on && collection_d01_positive(&child, allowed, hit.activated && !focus.moved, card, r, clip)
    };
    if button(focus, name_id, split(fy, 2, 0), &name_label, true, false) { requested = Some(CreateField::Name); }
    if button(focus, filter_id, split(fy, 2, 1), &filter_label, true, false) { requested = Some(CreateField::Filter); }
    let status = editor.error.unwrap_or_else(|| if editor.candidates.is_none() { t!("Unavailable") } else { t!("Local") });
    sp_row_info(&p, row(status_y), &format!("{}: {}", t!("Selected"), editor.selected.len()), status, s);
    let mut changed_row = None;
    for (i, candidate) in rows.iter().enumerate() {
        let r = row(list_top + i as f32 * (h + gap));
        if r.bottom() > nav_y - gap { break; }
        let selected = editor.selected.contains(&candidate.member);
        let row_id = editor.member_id(&candidate.member);
        let hit = zoo::zoo_action_row(&child, focus, row_id, r, clip,
            Some(if selected { icons::CHECK } else { icons::BOOKS }), &candidate.title,
            if selected { t!("Selected") } else if matches!(&candidate.member, Member::Shortcut { .. }) { t!("Local") } else { "" },
            selected, false, s);
        if collection_d01_positive(&child, allowed, hit.activated && !focus.moved, card, r, clip) {
            changed_row = Some((*candidate).clone()); break;
        }
    }
    if rows.is_empty() {
        sp_row_info(&p, row(list_top), t!("Games"), if editor.candidates.is_some() { t!("No games in this collection.") } else { t!("Unavailable") }, s);
    }
    let prev = button(focus, id(4, 0), split(nav_y, 3, 0), t!("Previous"), editor.page > 0, false);
    let next = button(focus, id(5, 0), split(nav_y, 3, 1), &format!("{} ({}/{})", t!("Next"),editor.page+1,pages), editor.page+1 < pages, false);
    let clear = button(focus, id(6, 0), split(nav_y, 3, 2), t!("Clear"), !editor.selected.is_empty(), false);
    let retry = button(focus, id(7, 0), split(actions_y, 3, 0), t!("Retry"), can_retry, false);
    let cancel = button(focus, cancel_id, split(actions_y, 3, 1), t!("Cancel"), true, false);
    let create = button(focus, id(8, 0), split(actions_y, 3, 2), t!("Create"), can_submit, true);
    if cancel {
        bp.focus.pause_frame(); bp.osk.reset_focus(); bp.back(f.now); return true;
    }
    if let Some(field) = keyboard {
        if active {
            // DeviceCollections is not routed through the shared OSK dispatcher:
            // reuse the real keyboard widget and text editing methods here.
            let field_id = if field == CreateField::Name { name_id } else { filter_id };
            let nav = if keyboard_back {
                super::osk::OskInput { back: true, ..Default::default() }
            } else {
                super::osk::OskInput { dir: bp.focus.last_dir, confirm: ready && bp.focus.take_press(),
                    x: f.x, y: f.y, lt: f.lt, rt: f.rt, lb: f.lb, rb: f.rb, ..Default::default() }
            };
            bp.focus.pause_frame();
            let previous_query = (field == CreateField::Filter).then(|| editor.filter.clone());
            let text = editor.name_or_filter(field);
            bp.osk.sync_target(field_id, text);
            if ready || keyboard_back {
                if !keyboard_back {
                    // The shared bounded edit contract takes the owner's
                    // actual limit. Unlike the old tail truncation, it checks
                    // the selection, suffix and whole candidate before editing.
                    edit_collection_physical(&mut bp.osk, text, ui.ctx());
                }
                let keyboard_top_before = screen.bottom() - super::osk::overlay_height_for_ctx(ui.ctx(), screen, f.s, &bp.osk);
                let close = edit_collection_overlay(&mut bp.osk, text, ui, &f.t, f.s, screen, f.now, nav);
                let query_changed = previous_query.as_ref().is_some_and(|old| old.as_str() != text.as_str());
                if !close {
                    // The underlying field is disabled while typing. Keep the
                    // actual text and caret visible in the space above the OSK.
                    // Candidate generation/commit can change the measured
                    // rail during this paint. Reserve the painted bottom
                    // panel as well as the resting pre/post bounds.
                    let keyboard_top = screen.bottom() - super::osk::overlay_height_for_ctx(ui.ctx(), screen, f.s, &bp.osk);
                    let painted_top = super::osk::painted_keyboard_rect(ui.ctx())
                        .filter(|r| r.is_positive() && r.is_finite() && r.bottom() >= screen.bottom() - 1.0)
                        .map_or(keyboard_top, |r| r.top());
                    let bottom = keyboard_top.min(keyboard_top_before).min(painted_top) - gap;
                    let field = Rect::from_min_max(
                        pos2(card.left() + pad, (bottom - h).max(screen.top() + gap)),
                        pos2(card.right() - pad, bottom));
                    if field.is_positive() && field.height() >= 20.0 * s {
                        let p = ui.painter().with_clip_rect(field.intersect(screen).intersect(ui.clip_rect()));
                        p.rect_filled(field, 4.0, SpPalette::GREYNEUTRAL_3);
                        let inner = field.shrink2(vec2(12.0 * s, 3.0 * s));
                        let placeholder = if previous_query.is_some() { t!("Search") } else { t!("Collection name") };
                        super::osk::paint_single_line_field(&p, inner, text, placeholder,
                            ui::widgets::font_semibold(18.0 * s), &f.t, f.now, true, bp.osk.caret, bp.osk.selected_all);
                    }
                }
                if close {
                    finish_account_create_keyboard(bp, editor, field, query_changed);
                } else if query_changed {
                    editor.page = 0;
                }
            }
            ui.ctx().request_repaint();
        }
        return false;
    }
    if let Some(field) = requested {
        editor.keyboard = Some(field);
        editor.keyboard_return = None;
        editor.keyboard_back_frame = None;
        bp.osk.reset_focus();
        bp.local_groups.preview_input = PreviewInput::default();
        bp.focus.pause_frame();
        ui.ctx().request_repaint();
    } else if let Some(row) = changed_row { editor.select(&row); }
    else if prev { editor.page -= 1; }
    else if next { editor.page += 1; }
    else if clear { editor.selected.clear(); }
    else if retry { editor.reload(f); }
    else if create {
        let frame = ui.ctx().cumulative_frame_nr();
        if editor.attempted_frame != Some(frame) {
            editor.attempted_frame = Some(frame);
            // Only this explicit positive edge can write. Re-check current
            // route, owner and generation, and retain all inputs on failure.
            if preview_has_login_parent(bp, editor.owner, ACCOUNT_CREATE_PREVIEW, preview_login(f)) && hidden_preview_allowed(bp, f) {
                let owner = editor.owner;
                match editor.submit(f, owner, bp.page_focus_epoch) {
                    Ok(receipt) => {
                        bp.local_groups.shelf = editor.shelf.clone();
                        bp.local_groups.revision = local::revision();
                        bp.library_cache = None;
                        f.actions.push(Action::Toast(format!("{} · {} ({})", t!("Local"), editor.name.trim(), receipt.members)));
                        bp.focus.pause_frame(); bp.osk.reset_focus(); bp.back(f.now); return true;
                    }
                    Err(e) => { editor.error = Some(message(e)); }
                }
            } else { editor.error = Some(message(Error::Stale)); }
        }
    }
    drain_blocked_d01(&mut bp.focus, ready);
    false
}



fn account_create_preview(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, owner: SteamId) -> f32 {
    let login = preview_login(f);
    if !hidden_preview_surface(bp, f) || !preview_has_login_parent(bp, owner, ACCOUNT_CREATE_PREVIEW, login) {
        invalid_preview_back(bp, owner, f.now, login);
        return 0.0;
    }
    if !hidden_preview_allowed(bp, f) {
        // Security/route revocation retires the editor, not just its keyboard.
        bp.local_groups.create_editor = None;
        bp.osk.reset_focus();
        bp.focus.pause_frame();
        bp.back(f.now);
        return 0.0;
    }
    let screen = f.view.intersect(ui.clip_rect());
    let cancel_id = Id::unique(("bp-account-collection-create-cancel", owner));
    let epoch = bp.page_focus_epoch;
    let active = preview_ui_active(ui);
    // Never load private data from a disabled/background frame.
    if bp.local_groups.create_editor.is_none() && active {
        let mut editor = AccountCreateEditor::new(owner, epoch);
        editor.reload(f);
        bp.local_groups.create_editor = Some(editor);
    }
    let Some(mut editor) = bp.local_groups.create_editor.take() else {
        let _ = draw_create_preview(ui, &mut bp.focus, &mut bp.local_groups.preview_input, screen, f.s, cancel_id);
        return f.view.height();
    };
    if !editor.bound(owner, epoch) || super::identity::viewer(&f.app.state) != Some(owner) {
        invalid_preview_back(bp, owner, f.now, login);
        return 0.0;
    }
    // The editor is put back only on the current bound visit. Cancel/back
    // discards it; a positive receipt refreshes local projections before Back.
    let finished = draw_account_create_editor(bp, ui, f, &mut editor, screen);
    if !finished && preview_has_login_parent(bp, owner, ACCOUNT_CREATE_PREVIEW, login)
        && bp.page_focus_epoch == epoch && super::identity::viewer(&f.app.state) == Some(owner)
    {
        bp.local_groups.create_editor = Some(editor);
    }
    f.view.height()
}

// A recovery paint disables all input, but the exact available opener must
// still exist in Focus::end's item buffer. Ordinary overlay-disabled rows
// stay paint-only; unavailable rows never acquire a focus target.
fn paint_passive_manager_preview_row(ui: &Ui, focus: &mut super::focus::Focus, id: Id, rect: Rect,
    label: &str, available: bool, recovering: bool, s: f32) {
    if recovering && available {
        // No pointer response and no action consumer in this registration.
        let _ = focus.item(ui, id, rect, Rect::NOTHING, super::focus::Place::Page);
    }
    super::steam_ui::primitives::sp_row_info(ui.painter(), rect, label,
        if available { t!("Read only") } else { t!("Unavailable") }, s);
}

/// Historical device collections have no edit, upload or game launch actions.
pub(super) fn device_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, owner: SteamId, group: Option<usize>) -> f32 {
    if f.app.demo || super::identity::viewer(&f.app.state) != Some(owner) {
        reset(bp);
        return 0.0;
    }
    if group == Some(ACCOUNT_HIDDEN_DETAIL) {
        return account_hidden_page(bp, ui, f, top, owner);
    }
    if group == Some(ACCOUNT_CREATE_PREVIEW) {
        return account_create_preview(bp, ui, f, owner);
    }
    let login = preview_login(f);
    let show_hidden = group.is_none() && hidden_preview_surface(bp, f);
    let create_available = show_hidden && hidden_preview_allowed(bp, f);
    let hidden_available = create_available && with_account_hidden(f, owner, |_, _| ()).is_some();
    let archive = super::screens::with_library(f.app, f.actions, |lib, ctx| {
        let overview = lib.device_overview(ctx.state, group)?;
        let dynamic = lib.visible_dynamic_collections_for(ctx.state);
        Some((overview, dynamic))
    }).flatten();
    if archive.is_none() && !show_hidden {
        bp.back(f.now);
        return 0.0;
    }
    let parent = Page::DeviceCollections(owner, None).key();
    let back = Id::unique(("device-back", owner, group));
    let hidden_entry = account_hidden_entry(owner);
    let create_entry = account_create_entry(owner);
    let steam_skin = f.is_steam_skin();
    let mut recovering = false;
    let mut restoring_manager = false;
    let return_marker = bp.local_groups.preview_return;
    if let Some(index) = group {
        let Some(((groups, _), _)) = archive.as_ref() else { return 0.0 };
        let expected = bp.memory.get(&parent).copied();
        let rows = groups.iter().map(|row| Id::unique(("device-row", owner, row.ui_scope_id())));
        let Some(current) = device_position(expected, rows) else {
            bp.back(f.now);
            return 0.0;
        };
        if current != index {
            // Recompute the account-name warning for the correct group too.
            bp.replace_top(Page::DeviceCollections(owner, Some(current)), f.now);
            ui.ctx().request_repaint();
            return 0.0;
        }
    } else if bp.local_groups.preview_return.is_some_and(|marker| preview_return_scope(bp, marker, owner, PreviewParent::Manager, login))
        && !preview_return_active(ui) {
        // Defer both marker consumption and generic memory restoration until
        // the parent actually owns input again.
    } else if let Some(id) = take_manager_preview_return(bp, ui, owner, login) {
        let target = manager_preview_target(owner, id, steam_skin, hidden_available, create_available);
        restore_preview_scroll(bp, return_marker, target);
        restore_preview_focus(bp, target);
        recovering = true;
        // The retiring child's pointer release/A must not activate a parent
        // row (including reopening this preview) during the recovery paint.
        ui.disable();
        ui.ctx().request_repaint();
    } else {
        // Only real archive detail openers and current manager controls can
        // be restored. Dynamic read-only chips never open a detail; their
        // ambiguous index-based display IDs aren't return witnesses.
        let live_rows = archive.iter().flat_map(|((groups, _), _)| {
            groups.iter().map(move |row| Id::unique(("device-row", owner, row.ui_scope_id())))
        }).chain([
            hidden_available.then_some(hidden_entry),
            create_available.then_some(create_entry),
            (!steam_skin).then_some(back),
        ].into_iter().flatten());
        restoring_manager = restore_device_manager_selection(
            bp,
            owner,
            preview_ui_active(ui) && ui.is_visible() && !ui.ctx().will_discard(),
            live_rows,
        );
        if restoring_manager {
            ui.ctx().request_repaint();
        }
    }
    let s = f.s;
    let vs = if steam_skin {
        super::screens::steam_views_scale(bp, ui, f)
    } else {
        s
    };
    let (c_text, c_dim) = if steam_skin {
        (
            SpPalette::HIGH_EMPHASIS,
            SpPalette::GREYNEUTRAL_12,
        )
    } else {
        (f.t.text, f.t.text_dim)
    };
    let left = if steam_skin {
        f.view.left() + (38.0 * vs).min(f.view.width() * 0.08)
    } else {
        f.view.left() + f.pad
    };
    let width = if steam_skin {
        (f.view.width() - 2.0 * (38.0 * vs).min(f.view.width() * 0.08)).max(1.0)
    } else {
        f.view.width() - 2.0 * f.pad
    };
    let row_h = if steam_skin { (60.0 * vs).max(44.0) } else { 70.0 * s };
    let row_step = if steam_skin { row_h + (8.0 * vs).max(6.0) } else { 80.0 * s };
    let rect = |y| Rect::from_min_size(pos2(left, y), vec2(width, row_h));
    let mut y = top + 20.0 * s;
    let who = super::identity::current(&f.app.state);
    if steam_skin {
        let vp_fill = Rect::from_min_size(
            pos2(f.view.left(), top),
            vec2(f.view.width(), f.view.height().max(720.0 * vs)),
        );
        ui.painter().rect_filled(vp_fill, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
        let tab_bottom = super::screens::draw_steam_library_collections_tab_bar(
            bp,
            ui,
            f,
            top,
            preview_ui_active(ui) && !restoring_manager,
            vs,
        );
        y = tab_bottom + 24.0 * vs;
    } else {
        heading(ui, f, &mut y, if show_hidden { t!("Collections") } else { t!("Collections on this device") });
        if let Some(who) = &who {
            y = super::paint::wrapped(ui.painter(), pos2(left, y), who, ui::widgets::font(20.0 * s),
                c_dim, width, usize::MAX).bottom() + 8.0 * s;
        }
    }
    if show_hidden {
        // Official SteamOS forbids inline `"Back"` list rows (Back belongs strictly to Footer `B`).
        if !steam_skin {
            if collection_row(bp, ui, f, back, rect(y), icons::CARET_LEFT, t!("Back"), "").activated {
                bp.back(f.now);
                return y - top + row_step;
            }
            y += row_step;
        } else if preview_ui_active(ui) && hidden_available && !restoring_manager {
            bp.preferred = Some(hidden_entry);
        }
        if hidden_available && preview_ui_active(ui) {
            let hit = if steam_skin {
                zoo::zoo_action_row(ui, &mut bp.focus, hidden_entry, rect(y), ui.clip_rect(), Some(icons::EYE), t!("Hidden Games"), t!("Read only"), false, false, vs).activated
            } else {
                collection_row(bp, ui, f, hidden_entry, rect(y), icons::EYE, t!("Hidden Games"), t!("Read only")).activated
            };
            if hit {
                open_device_group(bp, owner, ACCOUNT_HIDDEN_DETAIL, hidden_entry, f.now, login);
                return y - top + row_step;
            }
        } else {
            paint_passive_manager_preview_row(ui, &mut bp.focus, hidden_entry, rect(y),
                t!("Hidden Games"), hidden_available, recovering, vs);
        }
        y += row_step;
        if create_available && preview_ui_active(ui) {
            let hit = if steam_skin {
                zoo::zoo_action_row(ui, &mut bp.focus, create_entry, rect(y), ui.clip_rect(), Some(icons::TAG), t!("New collection"), t!("Local"), false, false, vs).activated
            } else {
                collection_row(bp, ui, f, create_entry, rect(y), icons::TAG, t!("New collection"), t!("Local")).activated
            };
            if hit {
                open_device_group(bp, owner, ACCOUNT_CREATE_PREVIEW, create_entry, f.now, login);
                bp.focus.pause_frame();
                return y - top + row_step;
            }
        } else {
            if recovering && create_available {
                let _ = bp.focus.item(ui, create_entry, rect(y), Rect::NOTHING, super::focus::Place::Page);
            }
            super::steam_ui::primitives::sp_row_info(ui.painter(), rect(y), t!("New collection"),
                if create_available { t!("Local") } else { t!("Unavailable") }, vs);
        }
        y += row_step;
        if steam_skin {
            zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, width, t!("Collections on this device"), false, vs);
        } else {
            heading(ui, f, &mut y, t!("Collections on this device"));
        }
    }
    let Some(((groups, summary), dynamic)) = archive else {
        super::steam_ui::primitives::sp_row_info(ui.painter(), rect(y), t!("Collections on this device"), t!("Unavailable"), vs);
        return y - top + row_step + 24.0 * vs;
    };
    let note = t!("Recovered from this device. Read only, visible across accounts and never synced to Steam.");
    y = super::paint::wrapped(ui.painter(), pos2(left, y), note, ui::widgets::font(if steam_skin { 14.5 * vs } else { 20.0 * s }), c_dim, width, usize::MAX).bottom() + if steam_skin { 8.0 * vs } else { 20.0 * s };
    y = super::paint::wrapped(ui.painter(), pos2(left, y), &summary, ui::widgets::font(if steam_skin { 13.5 * vs } else { 19.0 * s }),
        c_dim, width, usize::MAX).bottom() + 12.0 * vs;
    if !show_hidden && !steam_skin {
        if collection_row(bp, ui, f, back, rect(y), icons::CARET_LEFT, t!("Back"), "").activated {
            bp.back(f.now);
            return y - top + row_step;
        }
        y += 88.0 * s;
    }
    if let Some(index) = group {
        let row = &groups[index];
        let title = numbered_title(index, &row.title());
        if steam_skin {
            let heading_text = format!("{title} ({})", row.games.len());
            zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, width, &heading_text, true, s);
            if row.games.is_empty() {
                zoo::paint_zoo_line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, t!("No games in this collection."), zoo::ZooTypeStyle::Body, width, s);
                y += 32.0 * s;
            } else {
                let title_for = collection_titles(f.app);
                let cols = steam_collection_grid_cols(width, s);
                let gap = 14.0 * s;
                let cap_w = ((width - gap * (cols.saturating_sub(1)) as f32) / cols as f32).max(100.0 * s);
                let cap_h = cap_w * 1.5;
                let mut clicked_readonly = false;
                for (gi, &id) in row.games.iter().enumerate() {
                    let col = gi % cols;
                    let r_idx = gi / cols;
                    let cr = Rect::from_min_size(pos2(left + col as f32 * (cap_w + gap), y + r_idx as f32 * (cap_h + gap)), vec2(cap_w, cap_h));
                    if paint_steam_game_capsule(bp, ui, Id::unique(("device-title", owner, row.ui_scope_id(), id)), cr, id, title_for(id), s).activated {
                        clicked_readonly = true;
                    }
                }
                y += row.games.len().div_ceil(cols) as f32 * (cap_h + gap);
                if clicked_readonly {
                    super::nav_sound::play_with_policy(super::nav_sound::Cue::Back, bp.nav_sound_policy(f.app));
                    f.actions.push(Action::Toast(note.into()));
                }
            }
        } else {
            y = super::paint::wrapped(ui.painter(), pos2(left, y), &format!("{title} ({})", row.games.len()), ui::widgets::font_semibold(24.0 * s), c_text, width, 3).bottom() + 16.0 * s;
            if row.games.is_empty() { heading(ui, f, &mut y, t!("No games in this collection.")); }
            let title_for = collection_titles(f.app);
            let mut clicked_readonly = false;
            for &id in &row.games {
                let label = title_for(id);
                if collection_row(
                    bp,
                    ui,
                    f,
                    Id::unique(("device-title", owner, row.ui_scope_id(), id)),
                    rect(y),
                    icons::BOOKS,
                    label,
                    &format!("#{id}"),
                )
                .activated
                {
                    clicked_readonly = true;
                }
                y += row_step;
            }
            if clicked_readonly {
                super::nav_sound::play_with_policy(
                    super::nav_sound::Cue::Back,
                    bp.nav_sound_policy(f.app),
                );
                f.actions.push(Action::Toast(note.into()));
            }
        }
    } else if steam_skin {
        let cols = steam_collection_grid_cols(width, vs);
        let gap = (28.0 * vs).min(width * 0.03);
        let tile_side = ((width - gap * (cols.saturating_sub(1)) as f32) / cols as f32)
            .clamp(1.0, 185.0 * vs);
        for (i, row) in groups.iter().enumerate() {
            let col = i % cols;
            let r_idx = i / cols;
            let tr = Rect::from_min_size(pos2(left + col as f32 * (tile_side + gap), y + r_idx as f32 * (tile_side + gap)), vec2(tile_side, tile_side));
            let id = Id::unique(("device-row", owner, row.ui_scope_id()));
            if i == 0 && !show_hidden && preview_ui_active(ui) && !restoring_manager {
                bp.preferred = Some(id);
            }
            let collage: Vec<AppId> = row.games.iter().copied().take(4).collect();
            if paint_steam_collection_tile(bp, ui, id, tr, &numbered_title(i, &row.title()), &format!("({})", row.games.len()), &collage, false, false, true, vs).activated {
                open_device_group(bp, owner, i, id, f.now, login);
                return y - top + tile_side + gap;
            }
        }
        if !groups.is_empty() {
            y += groups.len().div_ceil(cols) as f32 * (tile_side + gap) + 12.0 * vs;
        }
        if !dynamic.is_empty() {
            zoo::paint_zoo_section_heading(ui.painter(), left, &mut y, width, t!("Dynamic collections"), false, vs);
            let pad_x = zoo::CARD_PAD_CSS * vs;
            let pad_y = 12.0 * vs;
            let inner_w = (width - 2.0 * pad_x).max(1.0);
            let title_galley = ui.painter().layout_job(egui::text::LayoutJob::simple(
                format!("{}  {}", icons::LOCK, t!("Dynamic collection rules are read-only in Aurora")),
                ui::widgets::font_semibold(16.0 * vs),
                SpPalette::BLUE_8,
                inner_w,
            ));
            let body_galley = ui.painter().layout_job(egui::text::LayoutJob::simple(
                t!("Steam dynamic collection filter rules cannot be edited or synced back to Steam from Aurora.").to_owned(),
                ui::widgets::font(14.5 * vs),
                SpPalette::GREYNEUTRAL_12,
                inner_w,
            ));
            let title_h = title_galley.size().y;
            let card_h = pad_y * 2.0 + title_h + 6.0 * vs + body_galley.size().y;
            let card = Rect::from_min_size(pos2(left, y), vec2(width, card_h));
            zoo::paint_field_card(ui.painter(), card, false, vs);
            ui.painter().galley(pos2(card.left() + pad_x, card.top() + pad_y), title_galley, SpPalette::BLUE_8);
            ui.painter().galley(pos2(card.left() + pad_x, card.top() + pad_y + title_h + 6.0 * vs), body_galley, SpPalette::GREYNEUTRAL_12);
            y = card.bottom() + 14.0 * vs;

            let mut clicked_dynamic: Option<String> = None;
            for (i, col_entry) in dynamic.iter().enumerate() {
                let col = i % cols;
                let r_idx = i / cols;
                let tr = Rect::from_min_size(pos2(left + col as f32 * (tile_side + gap), y + r_idx as f32 * (tile_side + gap)), vec2(tile_side, tile_side));
                let id = dynamic_collection_row_id(owner, i, &dynamic);
                let collage: Vec<AppId> = col_entry.games.iter().copied().take(4).collect();
                if paint_steam_collection_tile(bp, ui, id, tr, &col_entry.title(), &format!("({})", col_entry.games.len()), &collage, false, true, true, vs).activated {
                    clicked_dynamic = Some(dynamic_collection_readonly_toast(col_entry));
                }
            }
            y += dynamic.len().div_ceil(cols) as f32 * (tile_side + gap);
            if let Some(toast) = clicked_dynamic {
                super::nav_sound::play_with_policy(super::nav_sound::Cue::Back, bp.nav_sound_policy(f.app));
                f.actions.push(Action::Toast(toast));
            }
        }
    } else {
        for (i, row) in groups.iter().enumerate() {
            let id = Id::unique(("device-row", owner, row.ui_scope_id()));
            if collection_row(bp, ui, f, id, rect(y), icons::TAG, &numbered_title(i, &row.title()), &row.games.len().to_string()).activated {
                open_device_group(bp, owner, i, id, f.now, login);
                return y - top + row_step;
            }
            y += row_step;
        }
        if !dynamic.is_empty() {
            if !groups.is_empty() {
                y += 16.0 * s;
            }
            heading(ui, f, &mut y, t!("Dynamic collections"));
            let pad_x = 18.0 * s;
            let pad_y = 14.0 * s;
            let inner_w = (width - 2.0 * pad_x).max(1.0);
            let (title_color, body_color, banner_fill, banner_stroke, banner_r) = if steam_skin {
                (
                    SpPalette::BLUE_8,
                    SpPalette::GREYNEUTRAL_12,
                    SpPalette::GREYNEUTRAL_6,
                    SpPalette::GREYNEUTRAL_8,
                    super::paint::radius(4.0 * s),
                )
            } else {
                (
                    f.t.away,
                    f.t.text_dim,
                    f.t.surface,
                    f.t.border,
                    super::paint::radius(10.0 * s),
                )
            };
            let title_galley = ui.painter().layout_job(egui::text::LayoutJob::simple(
                format!("{}  {}", icons::LOCK, t!("Dynamic collection rules are read-only in Aurora")),
                ui::widgets::font_semibold(18.0 * s),
                title_color,
                inner_w,
            ));
            let body_galley = ui.painter().layout_job(egui::text::LayoutJob::simple(
                t!("Steam dynamic collection filter rules cannot be edited or synced back to Steam from Aurora.").to_owned(),
                ui::widgets::font(16.0 * s),
                body_color,
                inner_w,
            ));
            let title_h = title_galley.size().y;
            let card_h = pad_y * 2.0 + title_h + 6.0 * s + body_galley.size().y;
            let card = Rect::from_min_size(pos2(left, y), vec2(width, card_h));
            ui.painter().rect_filled(card, banner_r, banner_fill);
            ui.painter().rect_stroke(card, banner_r, Stroke::new(1.0, banner_stroke), StrokeKind::Inside);
            ui.painter().galley(pos2(card.left() + pad_x, card.top() + pad_y), title_galley, title_color);
            ui.painter().galley(
                pos2(card.left() + pad_x, card.top() + pad_y + title_h + 6.0 * s),
                body_galley,
                body_color,
            );
            y = card.bottom() + 14.0 * s;

            let mut clicked_dynamic: Option<String> = None;
            for (i, col) in dynamic.iter().enumerate() {
                let id = dynamic_collection_row_id(owner, i, &dynamic);
                let label = dynamic_collection_row_label(col);
                let hint = dynamic_collection_row_hint(col);
                if collection_row(bp, ui, f, id, rect(y), icons::FUNNEL, &label, &hint).activated {
                    clicked_dynamic = Some(dynamic_collection_readonly_toast(col));
                }
                y += row_step;
            }
            if let Some(toast) = clicked_dynamic {
                super::nav_sound::play_with_policy(
                    super::nav_sound::Cue::Back,
                    bp.nav_sound_policy(f.app),
                );
                f.actions.push(Action::Toast(toast));
            }
        }
    }
    y - top + 24.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREVIEW_LOGIN: PreviewLogin = PreviewLogin { launch: 4, ui: 12 };

    fn member_card(key: u64) -> MembershipCard {
        MembershipCard {
            target: MembershipTarget {
                visit: MembershipVisit { owner: 41, login: 5, subject: EditSubject::Steam(7), visit: 8 },
                key,
                member: false,
                generation: 4,
            },
            rect: Rect::from_min_max(pos2(8.0, 12.0), pos2(48.0, 52.0)),
            clip: Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0)),
        }
    }

    fn pad_card(fresh: bool, activated: bool) -> MembershipHit {
        MembershipHit { focused: true, fresh_a: fresh, activated, ..Default::default() }
    }

    #[test]
    fn w34_collection_reveal_requires_a_new_edge_and_writes_fixture_once() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("membership.json");
        let original = br#"{"owner":41,"generation":4,"ids":[1,2],"groups":[{"name":"One","games":[]},{"name":"Two","games":[]}]}"#;
        std::fs::write(&path, original).unwrap();
        // No product path, account, or live Shelf::apply in this fixture.
        let shelf: Shelf = serde_json::from_slice(original).unwrap();
        let mut input = MembershipInput::default();
        let card = member_card(1);
        let mut writes = 0;
        let mut paint = |frame, card: MembershipCard, foreground: bool, hit| {
            if input.begin(frame) && input.card(frame, card, foreground, hit, &[])
                && let Some(Edit::Set(key, app, member)) = card.target.confirmed_edit(card.target.visit, &shelf)
            {
                let snapshot = serde_json::json!({ "key": key, "app": app, "member": member });
                std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
                writes += 1;
            }
        };
        paint(1, card, true, pad_card(false, false));
        let behind_header = MembershipCard {
            rect: card.rect.translate(vec2(0.0, -34.0)), ..card
        };
        paint(2, behind_header, true, pad_card(true, true)); // partly clipped
        paint(3, MembershipCard { rect: card.rect.translate(vec2(0.0, -80.0)), ..card },
            true, pad_card(true, true)); // fully offscreen
        paint(4, card, true, pad_card(false, true)); // revealed, inherited held confirm
        paint(5, member_card(2), true, pad_card(false, true)); // hold through group change
        paint(6, member_card(2), false, pad_card(true, true)); // OSK wins Y+A
        paint(7, member_card(2), true, pad_card(false, true)); // no replay on close
        assert_eq!(std::fs::read(&path).unwrap().as_slice(), original.as_slice());
        paint(8, member_card(2), true, pad_card(true, true)); // stable, new physical edge
        paint(8, member_card(2), true, pad_card(true, true)); // discarded/repainted pass
        assert_eq!(writes, 1);
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"key":2,"app":7,"member":true}));
    }

    #[test]
    fn w34_collection_card_binds_pointer_and_every_target_dimension() {
        use egui::{Event, Modifiers, PointerButton};
        let mut input = MembershipInput::default();
        let card = member_card(1);
        let pointer = |pressed| Event::PointerButton {
            pos: card.rect.center(), button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE,
        };
        let click = |clicked| MembershipHit {
            focused: true, activated: clicked, primary_click: clicked, allow_contact: true,
            ..Default::default()
        };
        for moved in [
            MembershipCard { target: MembershipTarget { key: 2, ..card.target }, ..card },
            MembershipCard { target: MembershipTarget { member: true, ..card.target }, ..card },
            MembershipCard { target: MembershipTarget { generation: 5, ..card.target }, ..card },
            MembershipCard { rect: card.rect.translate(vec2(1.0, 0.0)), ..card },
            MembershipCard { clip: card.clip.translate(vec2(1.0, 0.0)), ..card },
            MembershipCard { target: MembershipTarget { visit: MembershipVisit {
                owner: 42, ..card.target.visit }, ..card.target }, ..card },
            MembershipCard { target: MembershipTarget { visit: MembershipVisit {
                login: 6, ..card.target.visit }, ..card.target }, ..card },
            MembershipCard { target: MembershipTarget { visit: MembershipVisit {
                subject: EditSubject::Steam(9), ..card.target.visit }, ..card.target }, ..card },
            MembershipCard { target: MembershipTarget { visit: MembershipVisit {
                visit: 9, ..card.target.visit }, ..card.target }, ..card },
        ] {
            input.painted.clear();
            assert!(!input.card(1, card, true, click(false), &[]));
            assert!(!input.card(2, card, true, click(false), &[pointer(true)]));
            assert!(!input.card(3, moved, true, click(true), &[pointer(false)]));
        }
        input.painted.clear();
        assert!(!input.card(1, card, true, click(false), &[]));
        assert!(!input.card(2, card, true, click(false), &[pointer(true)]));
        assert!(input.card(3, card, true, click(true), &[pointer(false)]));
        assert!(!input.card(4, card, true, click(true), &[pointer(false)]));
    }

    #[test]
    fn m24s_collection_options_requires_exact_stable_contact_and_fresh_controller() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let card = member_card(1);
        let mut input = MembershipInput::default();
        let right = |pressed| Event::PointerButton { pos: card.rect.center(),
            button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
        let touch = |phase, pos| Event::Touch { device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(1), phase, pos, force: None };
        let start = touch(TouchPhase::Start, card.rect.center());
        let end = touch(TouchPhase::End, card.rect.center());
        for moved in [
            MembershipCard { target: MembershipTarget { key: 2, ..card.target }, ..card },
            MembershipCard { target: MembershipTarget { generation: 5, ..card.target }, ..card },
            MembershipCard { target: MembershipTarget { visit: MembershipVisit {
                login: 6, ..card.target.visit }, ..card.target }, ..card },
            MembershipCard { rect: card.rect.translate(vec2(1.0, 0.0)), ..card },
            MembershipCard { clip: card.clip.translate(vec2(1.0, 0.0)), ..card },
        ] {
            input.clear();
            assert!(!input.options(1, card, true, true, false, false, &[]));
            assert!(!input.options(2, card, true, true, false, false, &[start.clone()]));
            assert!(!input.options(3, moved, true, true, false, true, &[end.clone()]));
        }
        input.clear();
        assert!(!input.options(1, card, true, true, true, false, &[]), "unpainted controller");
        assert!(input.options(2, card, true, true, true, false, &[]));
        assert!(!input.options(2, card, true, true, true, false, &[]), "repeat pass");
        input.clear();
        assert!(!input.options(1, card, true, true, false, false, &[]));
        assert!(!input.options(2, card, true, true, false, false, &[right(true)]));
        assert!(input.options(3, card, true, true, false, true, &[right(false)]));
        assert!(!input.options(4, card, true, true, false, true, &[right(false)]), "no replay");
        input.clear();
        assert!(!input.options(1, card, true, true, false, false, &[]));
        assert!(!input.options(2, card, true, true, false, false, &[start.clone()]));
        assert!(!input.options(3, card, true, true, false, false, &[]));
        assert!(input.options(4, card, true, true, false, true, &[end.clone()]));
        input.clear();
        assert!(!input.options(1, card, true, true, false, false, &[]));
        assert!(!input.options(2, card, true, true, false, false, &[start.clone()]));
        assert!(input.options(3, card, true, true, false, true, &[]), "egui held long-touch pulse");
        input.clear();
        assert!(!input.options(1, card, true, true, false, false, &[]));
        assert!(!input.options(2, card, true, true, false, false, &[start.clone()]));
        assert!(!input.options(3, card, false, true, false, false, &[]), "manual scroll/filter");
        assert!(!input.options(4, card, true, true, false, true, &[end.clone()]));
        input.clear();
        assert!(!input.options(1, card, true, true, false, false, &[]));
        assert!(!input.options(2, card, true, true, false, false, &[start]));
        let drag = touch(TouchPhase::Move, card.rect.center() + vec2(0.0, 14.0));
        assert!(!input.options(3, card, true, true, false, false, &[drag]));
        assert!(!input.options(4, card, true, true, false, true, &[end]));
    }

    #[test]
    fn m29p_empty_local_group_edit_from_root_without_game_authority() {
        let shelf:Shelf=serde_json::from_str(r#"{"owner":41,"generation":4,"ids":[1,2],"groups":[{"name":"Empty","games":[]},{"name":"Dynamic","games":[]}],"title_rules":{"2":"game"}}"#).unwrap();
        let visit=MembershipVisit{owner:41,login:5,subject:EditSubject::Root(1),visit:8};
        let mut local=Local{owner:41,edit_visit:Some(visit),shelf:Some(shelf),..Default::default()};
        assert_eq!(local.group_generation(41,1),Some(4));
        assert!(local.begin_rename(41,8,1,"Empty"));
        assert!(local.cancel());
        assert!(local.begin_delete(visit,1));
        assert!(matches!(local.deletion_edit(visit,1),Some(Edit::Delete(1))));
        assert!(local.deletion_edit(MembershipVisit{login:6,..visit},1).is_none());
        assert!(local.deletion_edit(visit,2).is_none());
        assert!(local.cancel());
        let target=MembershipTarget{visit,key:1,member:false,generation:4};
        assert!(target.confirmed_subject(visit,local.shelf.as_ref().unwrap(),None).is_none());
        assert!(DeletionTarget::capture(visit,2,local.shelf.as_ref().unwrap()).is_none());
    }

    #[test]
    fn m29p_shortcut_membership_checks_exact_typed_subject_and_generation() {
        let shelf:Shelf=serde_json::from_str(r#"{"owner":41,"generation":4,"ids":[1,2],"groups":[{"name":"Manual","games":[7]},{"name":"Dynamic","games":[]}],"title_rules":{"2":"game"}}"#).unwrap();
        let visit=MembershipVisit{owner:41,login:5,subject:EditSubject::Shortcut(Id::new("typed-shortcut")),visit:8};
        let member=Member::Shortcut{owner:41,app_id:7,source:local::ShortcutSource::UserImport,entity:"a".repeat(64)};
        let target=MembershipTarget{visit,key:1,member:false,generation:4};
        assert!(matches!(target.confirmed_subject(visit,&shelf,Some(&member)),Some(Edit::SetShortcut(1,m,true)) if m==member));
        assert!(target.confirmed_subject(visit,&shelf,Some(&Member::Steam(7))).is_none());
        assert!(target.confirmed_subject(MembershipVisit{login:6,..visit},&shelf,Some(&member)).is_none());
        assert!(MembershipTarget{generation:3,..target}.confirmed_subject(visit,&shelf,Some(&member)).is_none());
        assert!(MembershipTarget{key:2,..target}.confirmed_subject(visit,&shelf,Some(&member)).is_none());
        assert!(DeletionTarget::capture(visit,1,&shelf).is_none());
    }

    #[test]
    fn w34_collection_confirmed_edit_rejects_stale_value_generation_and_dynamic_group() {
        let shelf: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":4,"ids":[1,2],"groups":[{"name":"One","games":[7]},{"name":"Two","games":[]}],"title_rules":{"2":"game"}}"#,
        ).unwrap();
        let one = member_card(1).target;
        assert!(one.confirmed_edit(one.visit, &shelf).is_none());
        let live = MembershipTarget { member: true, ..one };
        assert!(matches!(live.confirmed_edit(one.visit, &shelf), Some(Edit::Set(1, 7, false))));
        assert!(live.confirmed_edit(MembershipVisit { login: 6, ..one.visit }, &shelf).is_none());
        assert!(MembershipTarget { generation: 3, ..live }.confirmed_edit(one.visit, &shelf).is_none());
        assert!(member_card(2).target.confirmed_edit(one.visit, &shelf).is_none());
    }


    #[test]
    fn w47_delete_confirmation_keeps_the_exact_seen_collection_and_visit() {
        let shelf: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":4,"ids":[1,2],"groups":[{"name":"Same name","games":[7]},{"name":"Same name","games":[9]}]}"#,
        ).unwrap();
        let visit = member_card(1).target.visit;
        let mut local = Local { owner: visit.owner, edit_visit: Some(visit), shelf: Some(shelf.clone()), ..Default::default() };
        assert!(local.begin_delete(visit, 1));
        assert!(matches!(local.deletion_edit(visit, 1), Some(Edit::Delete(1))));
        let id = Id::new("same confirmation rectangle");
        let original_contact = local.delete_target.as_ref().unwrap().confirm_id(id);
        assert!(local.deletion_edit(visit, 2).is_none());
        for changed in [
            MembershipVisit { login: visit.login + 1, ..visit },
            MembershipVisit { owner: visit.owner + 1, ..visit },
            MembershipVisit { subject: EditSubject::Steam(8), ..visit },
            MembershipVisit { visit: visit.visit + 1, ..visit },
        ] {
            assert!(local.deletion_edit(changed, 1).is_none());
        }
        // Another projection can carry the same durable ID and generation,
        // but different content must never inherit an earlier modal.
        let changed: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":4,"ids":[1,2],"groups":[{"name":"Same name","games":[8]},{"name":"Same name","games":[9]}]}"#,
        ).unwrap();
        assert_ne!(original_contact, DeletionTarget::capture(visit, 1, &changed).unwrap().confirm_id(id));
        local.shelf = Some(changed);
        assert!(local.deletion_edit(visit, 1).is_none());
        let renamed: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":4,"ids":[1,2],"groups":[{"name":"Renamed","games":[7]},{"name":"Same name","games":[9]}]}"#,
        ).unwrap();
        local.shelf = Some(renamed);
        assert!(local.deletion_edit(visit, 1).is_none());
        let newer: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":5,"ids":[1,2],"groups":[{"name":"Same name","games":[7]},{"name":"Same name","games":[9]}]}"#,
        ).unwrap();
        assert_ne!(original_contact, DeletionTarget::capture(visit, 1, &newer).unwrap().confirm_id(id));
        local.shelf = Some(newer);
        assert!(local.deletion_edit(visit, 1).is_none());
        assert!(local.cancel());
        local.shelf = Some(shelf);
        assert!(local.deletion_edit(visit, 1).is_none());
        assert!(local.begin_delete(visit, 2));
        assert!(matches!(local.deletion_edit(visit, 2), Some(Edit::Delete(2))));
        assert_ne!(original_contact, local.delete_target.as_ref().unwrap().confirm_id(id));
        assert!(local.deletion_edit(visit, 1).is_none());
    }

    #[test]
    fn wave32_logout_clears_private_rows_and_retains_public_groups() {
        let mut local = Local { owner: 41, draft: "private".into(), ..Default::default() };
        let mut groups = vec![("\0aurora/41/0".to_owned(), BTreeSet::new()),
                              ("Public".to_owned(), BTreeSet::new())];
        local.append(0, &mut groups);
        local.append(0, &mut groups);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "Public");
        assert!(local.draft.is_empty() && local.shelf.is_none());
        assert!(local.toggle_local_membership(0, 0, 1, true).is_err());
    }

    #[test]
    fn normalized_replay_requires_an_unambiguous_private_shelf() {
        let shelf: Shelf = serde_json::from_str(r#"{"owner":41,"ids":[1,2],"groups":[{"name":"Tech  Test","games":[7]},{"name":"TECH TEST","games":[8]}]}"#).unwrap();
        assert!(matches!(matching_shelf(&shelf, "tech test"), Err(Error::Duplicate)));
        assert_eq!(matching_shelf(&shelf, "new").unwrap(), None);
        assert_eq!(normalized_shelf_name("  TECH   Test "), "tech test");
    }

    #[test]
    fn wave21_local_deletion_keeps_a_real_neighbor_or_back_if_empty() {
        assert_eq!(neighbor_after_delete(1, 2), Some(1));
        assert_eq!(neighbor_after_delete(2, 2), Some(1));
        assert_eq!(neighbor_after_delete(0, 0), None);
    }

    #[test]
    fn wave3_deleting_a_local_shelf_preserves_other_filters_and_owners() {
        use super::super::LibraryFilter;
        let key = "\0aurora/41/64";
        for keep in [LibraryFilter::Favorites, LibraryFilter::Installed,
            LibraryFilter::Collection("64".into()), LibraryFilter::Collection("\0aurora/42/64".into()),
            LibraryFilter::Collection("\0aurora/41/65".into())] {
            let mut filter = Some(keep.clone());
            clear_deleted_filter(&mut filter, key);
            assert!(filter == Some(keep));
        }
        let mut filter = Some(LibraryFilter::Collection(key.into()));
        clear_deleted_filter(&mut filter, key);
        assert!(filter.is_none());
    }

    #[test]
    fn device_collection_follows_the_original_row_not_the_display_name_or_index() {
        let key = |owner: SteamId, raw: &str| Id::unique(("device-row", owner, ("device-archive", 2u8, raw)));
        let a = key(41, "周末");
        let b = key(41, "周\u{200f}末");
        assert_ne!(numbered_title(0, "周末"), numbered_title(1, "周末"));
        assert_eq!(device_position(Some(a), [b, a].into_iter()), Some(1));
        assert_eq!(device_position(Some(a), [b].into_iter()), None);
        assert_eq!(device_position(Some(a), [a, b, a].into_iter()), None);
        assert_eq!(device_position(Some(a), [key(42, "周末")].into_iter()), None);
        assert_eq!(device_position(None, [a].into_iter()), None);
    }

    #[test]
    fn device_group_anchors_the_activated_row_even_if_focus_lags() {
        let mut bp = BigPicture::default();
        let list = Page::DeviceCollections(41, None);
        let a = Id::unique("first");
        let b = Id::unique("second");
        bp.open(list.clone(), 1.0);
        bp.focus.current = Some(a);
        open_device_group(&mut bp, 41, 1, b, 2.0, PREVIEW_LOGIN);
        let saved = bp.memory.get(&list.key()).copied();
        assert_eq!(device_position(saved, [b].into_iter()), Some(0));
        assert_eq!(device_position(saved, [a].into_iter()), None);
        bp.back(3.0);
        assert_eq!(bp.page(), list);
        assert_eq!(bp.focus.current, Some(b));
    }

    #[test]
    fn w52_manager_back_reveals_the_exact_reordered_card_on_its_active_frame() {
        let mut bp = BigPicture::default();
        let owner = 41;
        let list = Page::DeviceCollections(owner, None);
        let fallback = Id::unique("first");
        let opener = Id::unique("last");
        bp.open(list.clone(), 1.0);
        bp.focus.current = Some(fallback);
        open_device_group(&mut bp, owner, 8, opener, 2.0, PREVIEW_LOGIN);
        bp.back(3.0);
        assert!(!restore_device_manager_selection(&mut bp, owner, false, [opener, fallback]));
        assert_eq!(bp.memory.get(&list.key()), Some(&opener));
        assert!(!restore_device_manager_selection(&mut bp, owner + 1, true, [opener, fallback]));

        bp.preferred = Some(fallback);
        assert!(restore_device_manager_selection(&mut bp, owner, true, [opener, fallback]));
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.preferred, Some(opener));
        assert!(bp.focus.moved && !bp.focus.by_pointer);
        assert!(!bp.memory.contains_key(&list.key()));
        assert!(!restore_device_manager_selection(&mut bp, owner, true, [fallback, opener]));
    }

    #[test]
    fn w52_manager_back_drops_missing_or_ambiguous_cards_without_an_index_fallback() {
        let owner = 41;
        let opener = Id::unique("removed");
        let first = Id::unique("first");
        for rows in [vec![], vec![first], vec![opener, first, opener]] {
            let mut bp = BigPicture::default();
            let list = Page::DeviceCollections(owner, None);
            bp.open(list.clone(), 1.0);
            open_device_group(&mut bp, owner, 0, opener, 2.0, PREVIEW_LOGIN);
            bp.back(3.0);
            bp.preferred = Some(opener);
            assert!(restore_device_manager_selection(&mut bp, owner, true, rows));
            assert_eq!(bp.focus.current, None);
            assert_eq!(bp.preferred, None);
            assert!(!bp.memory.contains_key(&list.key()));
        }
    }

    #[test]
    fn cancel_edit_restores_the_group_only_until_the_page_changes() {
        for mode in [Mode::Rename(73), Mode::Delete(73)] {
            let mut local = Local { owner: 41, mode, ..Default::default() };
            assert!(local.cancel());
            assert_eq!(local.reveal_group, Some(GroupReturn::Group(73)));
            local.discard_editor();
            assert!(local.reveal_group.is_none());
            local.mode = mode;
            assert!(local.cancel());
            local.refresh(0);
            assert!(local.reveal_group.is_none());
        }
    }

    #[test]
    fn w38_edit_return_waits_and_never_falls_back_to_a_reused_position() {
        let mut local = Local { owner: 41, mode: Mode::Delete(73), ..Default::default() };
        let visit = MembershipVisit { owner: 41, login: 2, subject: EditSubject::Steam(7), visit: 3 };
        assert!(!local.bind_edit_visit(visit));
        assert!(local.cancel());
        assert_eq!(local.take_group_return(false, [73, 14]), None);
        assert_eq!(local.reveal_group, Some(GroupReturn::Group(73)));
        // The exact group survives even if its member count reached zero
        // or its ordered slot moved while the editor was open.
        assert_eq!(local.take_group_return(true, [14, 73]), Some(Some(73)));
        assert_eq!(local.take_group_return(true, [14, 73]), None);
        local.reveal_group = Some(GroupReturn::Group(73));
        assert_eq!(local.take_group_return(true, [14]), Some(None));

        local.mode = Mode::Delete(73);
        local.reveal_group = Some(GroupReturn::Group(73));
        local.draft = "old".to_owned();
        assert!(local.bind_edit_visit(MembershipVisit { login: 4, ..visit }));
        assert_eq!(local.mode, Mode::Browse);
        assert!(local.draft.is_empty() && local.reveal_group.is_none());
    }

    #[test]
    fn w52_collection_cancel_restores_only_observed_neighbor_after_removed_group() {
        let shelf: Shelf = serde_json::from_str(
            r#"{"owner":41,"ids":[11,73,14,82],"groups":[{"name":"Ａ冒険","games":[]},{"name":"消失组","games":[]},{"name":"周末收藏","games":[]},{"name":"Long title","games":[]}]}"#,
        ).unwrap();
        let visit = MembershipVisit { owner: 41, login: 2, subject: EditSubject::Steam(7), visit: 3 };
        for mode in [Mode::Rules(73), Mode::Options(73), Mode::Rename(73), Mode::Delete(73)] {
            let mut local = Local { owner: 41, mode, shelf: Some(shelf.clone()), ..Default::default() };
            assert!(!local.bind_edit_visit(visit));
            assert!(local.cancel());
            assert_eq!(local.take_group_return(false, [82, 14, 91, 11]), None);
            assert_eq!(local.take_group_return(true, [82, 14, 91, 11]), Some(Some(14)));
            assert_eq!(local.take_group_return(true, [14, 11]), None);
        }
        let mut local = Local { owner: 41, mode: Mode::Rules(73), shelf: Some(shelf), ..Default::default() };
        assert!(local.cancel());
        assert_eq!(local.take_group_return(true, [92, 93]), Some(None)); // all new keys
        let old: Vec<_> = (1..=1000).collect();
        assert_eq!(crate::bigpicture::screens::library_search::Gap16Facets::retained_neighbor(&old, 500, [1001, 503, 499]), Some(499));
        assert_eq!(crate::bigpicture::screens::library_search::Gap16Facets::retained_neighbor(&old, 500, [499, 501, 1001]), Some(501));
        assert_eq!(crate::bigpicture::screens::library_search::Gap16Facets::retained_neighbor(&old, 500, [501, 500]), Some(500));
        assert_eq!(crate::bigpicture::screens::library_search::Gap16Facets::retained_neighbor(&old, 500, []), None);
    }

    #[test]
    fn w42_collection_options_uses_an_enabled_row_and_geometry_fits() {
        assert_eq!(collection_options_entry(false, false), 11);
        assert_eq!(collection_options_entry(false, true), 12);
        assert_eq!(collection_options_entry(true, true), 5);
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for width in [104.0, 265.0, 500.0 * scale] {
                let card = Rect::from_min_size(pos2(37.0, 16.0), vec2(width, 240.0 * scale));
                for bottom_pad in [24.0, 26.0] {
                    let [cancel, action] = collection_modal_actions(card, scale, bottom_pad);
                    assert!(card.contains_rect(cancel) && card.contains_rect(action));
                    assert!(!cancel.intersect(action).is_positive());
                    assert!(cancel.width() >= super::super::paint::MIN_HIT_TARGET_PX);
                    assert!(action.width() >= super::super::paint::MIN_HIT_TARGET_PX);
                }
            }
        }
    }

    #[test]
    fn w42_collection_empty_delete_and_partially_clipped_successor_restore_once() {
        assert_eq!(neighbor_after_delete(0, 0), None);
        let mut local = Local { reveal_group: Some(GroupReturn::Create), ..Default::default() };
        assert_eq!(local.take_group_return(false, []), None);
        assert_eq!(local.take_group_return(true, []), Some(None));
        assert_eq!(local.take_group_return(true, []), None);

        let clip = Rect::from_min_max(pos2(0.0, 100.0), pos2(700.0, 500.0));
        let mut scroll = super::super::focus::Scroller::default();
        scroll.pos = 412.0;
        scroll.target = 412.0;
        let within = Rect::from_min_size(pos2(20.0, 250.0), vec2(180.0, 200.0));
        reveal_returned_tile(&mut scroll, within, clip);
        assert_eq!(scroll.target, 412.0);
        let partial = within.translate(vec2(0.0, 80.0));
        reveal_returned_tile(&mut scroll, partial, clip);
        assert_eq!((scroll.pos, scroll.target), (412.0, 442.0));
    }

    #[test]
    fn w52_returned_card_reveals_its_leading_edge_in_a_short_scaled_view() {
        let clip = Rect::from_min_max(pos2(0.0, 80.0), pos2(500.0, 200.0));
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let tile = Rect::from_min_size(pos2(20.0, 200.0), vec2(185.0 * scale, 185.0 * scale));
            let mut scroll = super::super::focus::Scroller::default();
            scroll.pos = 300.0;
            scroll.target = 300.0;
            reveal_returned_tile(&mut scroll, tile, clip);
            assert_eq!((scroll.pos, scroll.target), (300.0, 420.0));
            scroll.pos = scroll.target;
            reveal_returned_tile(&mut scroll, tile.translate(vec2(0.0, -120.0)), clip);
            assert_eq!(scroll.target, 420.0);
        }
    }

    #[test]
    fn w38_collection_title_and_count_stay_inside_real_high_scale_tile() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.ctx().layer_painter(egui::LayerId::background());
            let long = "收藏超长名字 FavoriteMIXED".repeat(16);
            for s in [1.0, 1.25, 1.42, 1.5] {
                let tile = Rect::from_min_size(pos2(50.0, 40.0), vec2(110.0 * s, 110.0 * s));
                let SteamTileText { area, title, count, title_y: y, count_y } = steam_collection_tile_text(
                    &p, tile, &long, "(0)", Color32::WHITE, s, true, false,
                ).expect("wall-bounded text");
                assert_eq!(count_y, Some(y + title.size().y + 6.0 * s));
                assert!(tile.contains_rect(area));
                assert!(title.rows.len() <= 2 && count.rows.len() == 1);
                assert!(y >= area.top());
                assert!(y + title.size().y + 6.0 * s + count.size().y <= area.bottom() + 0.01);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_compact_collection_keeps_zero_count_and_long_title_on_separate_rows() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.ctx().layer_painter(egui::LayerId::background());
            let long = "周末收藏 FavoriteMIXED".repeat(16);
            for s in [1.0, 1.25, 1.42, 1.5] {
                let origin = pos2(50.0, 40.0);
                let wide = Rect::from_min_size(origin, vec2(100.0 * s, 110.0 * s));
                let one = steam_collection_tile_text(
                    &p, wide, "周末 A", "(0)", Color32::WHITE, s, true, false,
                ).expect("measured single lines");
                let height = 41.0 * s + one.title.size().y + one.count.size().y;
                let compact = Rect::from_min_size(origin, vec2(100.0 * s, height));
                let text = steam_collection_tile_text(
                    &p, compact, &long, "(0)", Color32::WHITE, s, true, false,
                ).expect("compact text area");
                let cy = text.count_y.expect("complete zero-count row");
                assert!(compact.contains_rect(text.area));
                assert_eq!((text.title.rows.len(), text.count.rows.len()), (1, 1));
                assert!(text.title_y + text.title.size().y <= cy);
                assert!(cy - (text.title_y + text.title.size().y) < 6.0 * s);
                assert!(cy + text.count.size().y <= text.area.bottom() + 0.01);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn preview_input_ignores_opening_frame_and_inherited_pointer_release() {
        let mut local = Local::default();
        let guard = &mut local.preview_input;
        assert!(!guard.begin(10, true));
        assert!(!guard.begin(10, false), "same-frame repaint must not arm");
        assert!(!guard.begin(11, true));
        assert!(!guard.begin(12, false), "old pointer release must be swallowed");
        assert!(!guard.begin(12, false));
        assert!(guard.begin(13, true), "a fresh gesture may begin");
        assert!(guard.begin(14, false));
        local.discard_editor();
        assert!(!local.preview_input.begin(14, false), "reopen resets even within a frame");
        assert!(local.preview_input.begin(15, false));
    }

    fn preview_frame(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, focus: &mut super::super::focus::Focus,
        input: &mut PreviewInput, screen: Rect, time: f64, press: bool,
        events: Vec<egui::Event>, cancel_id: Id) -> (bool, Vec<String>) {
        preview_frame_scope(ctx, textures, focus, input, screen, time, press, events, cancel_id, true, true)
    }

    fn preview_frame_scope(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, focus: &mut super::super::focus::Focus,
        input: &mut PreviewInput, screen: Rect, time: f64, press: bool,
        events: Vec<egui::Event>, cancel_id: Id, enabled: bool, focused: bool) -> (bool, Vec<String>) {
        let mut outcome = None;
        super::super::paint::set_reduced_motion_ctx(ctx,true);
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(time), events, focused, ..Default::default()
        }, |ui| {
            focus.begin(ui, None, press);
            if !enabled { ui.disable(); }
            outcome = draw_create_preview(ui, focus, input, screen, 1.0, cancel_id);
        });
        textures.finish(&mut out);
        (outcome.expect("valid preview layout"), preview_labels(&out))
    }

    fn preview_labels(out: &egui::FullOutput) -> Vec<String> {
        fn text(shape: &egui::Shape, labels: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => labels.push(t.galley.job.text.clone()),
                egui::Shape::Vec(shapes) => for s in shapes { text(s, labels); },
                _ => {},
            }
        }
        let mut labels = Vec::new();
        for clipped in &out.shapes { text(&clipped.shape, &mut labels); }
        labels
    }

    fn pointer_at(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }]
    }

    #[test]
    fn w11_local_rule_preview_is_bound_and_confirm_needs_a_new_frame() {
        let mut editor = RuleEditor::new(41, 3, 70);
        assert!(editor.bound(41, 3, 70));
        assert!(!editor.bound(42, 3, 70));
        assert!(!editor.bound(41, 4, 70));
        assert!(!editor.bound(41, 3, 71));
        assert!(editor.accepts_frame(8));
        editor.review = Some(RuleReview { generation: 4, rule: TitleRule::new("Cat").unwrap(),
            members: BTreeSet::new(), matched_rows: Vec::new(), added: 0, removed: 0 });
        assert!(editor.review_for(" Cat ").is_some());
        assert!(editor.review_for("Dog").is_none());
        assert!(!editor.accepts_frame(8));
        assert!(editor.accepts_frame(9));
        let mut local = Local { mode: Mode::Rules(70), rule_editor: Some(editor), ..Local::default() };
        assert!(local.cancel());
        assert!(local.rule_editor.is_none());
        assert_eq!(local.reveal_group, Some(GroupReturn::Group(70)));
    }

    #[test]
    fn w53_title_rule_preview_is_complete_at_short_and_scaled_sizes() {
        let ctx = egui::Context::default();
        let status = "Games: 1234 (+56 / −789)";
        for (width, height, text_s, expected, compact) in [
            (380.0, 120.0, 1.0, true, true),
            (380.0, 120.0, 1.5, true, true),
            (380.0, 280.0, 1.5, true, false),
            (380.0, 280.0, 1.0, true, false),
            (380.0, 58.0, 1.5, false, false),
        ] {
            let card = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(card), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(card);
                let body = collection_editor_measured_body(card, 1.0, false, 42.0, 24.0 * text_s + 7.0);
                if let Some(review) = collection_rule_preview(&p, card, body, status, 1.0, text_s) {
                    let bounds = Rect::from_min_size(review.origin, review.galley.size());
                    assert!(card.contains_rect(bounds));
                    assert!(review.actions.iter().all(|r| r.top() > bounds.bottom()));
                    let is_compact = review.compact;
                    p.galley(review.origin, review.galley, SpPalette::FIELD_LABEL);
                    result = Some(is_compact);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(result, expected.then_some(compact), "{width}x{height}, scale {text_s}");
            assert_eq!(preview_labels(&out).iter().any(|label| label == status), expected,
                "the real painter must emit the complete numeric review");
        }
    }

    #[test]
    fn w53_title_rule_requires_a_readable_prior_frame_and_same_snapshot() {
        let mut editor = RuleEditor::new(41, 3, 70);
        // First independent input computes, but cannot confirm.
        assert!(editor.accepts_frame(10));
        assert!(!editor.observe_review(10, false));
        let row = CollectionCatalogRow { owner: 41, login: 5, member: Member::Steam(7),
            title: "Cat Adventure".into(), route: CollectionMemberRoute::Steam(7), facts: Default::default() };
        editor.review = Some(RuleReview { generation: 4, rule: TitleRule::new("Cat").unwrap(),
            members: [Member::Steam(7)].into(), matched_rows: vec![row.clone()], added: 1, removed: 0 });
        assert!(!editor.accepts_frame(10));
        assert!(!editor.observe_review(11, false));
        assert!(!editor.observe_review(12, true));
        assert!(!editor.observe_review(12, true), "a second pass is not a second frame");
        assert!(editor.observe_review(13, true));
        assert!(!editor.observe_review(13, false), "clipping wins over an earlier pass");
        assert!(!editor.observe_review(13, true));
        assert!(editor.observe_review(14, true));
        assert!(!editor.bound(42, 3, 70));
        assert!(editor.review_for("Dog").is_none());
        let review = editor.review_for("Cat").unwrap();
        let members = [Member::Steam(7)].into();
        assert!(review.matches_snapshot(4, &members, std::slice::from_ref(&row)));
        assert!(!review.matches_snapshot(5, &members, std::slice::from_ref(&row)));
        let mut changed = row;
        changed.title.push('!');
        assert!(!review.matches_snapshot(4, &members, &[changed]));
        // Only one second input can be accepted; Cancel retires the draft
        // and recovers the same card without touching the Shelf.
        assert!(editor.accepts_frame(14));
        assert!(!editor.accepts_frame(14));
        let mut local = Local { mode: Mode::Rules(70), rule_editor: Some(editor), ..Local::default() };
        assert!(local.cancel());
        assert!(local.rule_editor.is_none());
        assert_eq!(local.reveal_group, Some(GroupReturn::Group(70)));
        assert!(local.shelf.is_none());
    }

    #[test]
    fn w52_dynamic_collection_projection_stamp_tracks_same_identity_new_facts() {
        use std::hash::{Hash, Hasher};
        let row=|id| CollectionCatalogRow {owner:41,login:4,member:Member::Steam(id),
            title:"same title".into(),route:CollectionMemberRoute::Steam(id),
            facts:local::FacetFacts {deck_compat:Some(3),steamos_compat:Some(2),..Default::default()}};
        let stamp=|rows:&[CollectionCatalogRow]| {
            let mut h=std::collections::hash_map::DefaultHasher::new();
            rows.hash(&mut h); h.finish()
        };
        let rule=local::FacetRule::new_library_compat(Default::default(),Default::default(),Default::default(),
            local::FacetCompatibility {deck:local::FacetDeck::Verified,
                steamos:local::FacetSteamOs::Compatible,..Default::default()}).unwrap();
        let mut rows=vec![row(7),row(9)];
        let before=stamp(&rows);
        assert_eq!(project_catalog(41,&rule,&rows).unwrap(),[Member::Steam(7),Member::Steam(9)].into());
        rows[0].facts.deck_compat=Some(2);
        assert_ne!(stamp(&rows),before);
        assert_eq!(project_catalog(41,&rule,&rows).unwrap(),[Member::Steam(9)].into());
        let next=stamp(&rows);
        rows[1].facts.steamos_compat=None;
        assert_ne!(stamp(&rows),next);
        assert!(project_catalog(41,&rule,&rows).unwrap().is_empty());
        let hidden=stamp(&rows);
        rows.remove(0); assert_ne!(stamp(&rows),hidden);
        let login=stamp(&rows); rows[0].login=5; assert_ne!(stamp(&rows),login);
        let owner=stamp(&rows); rows[0].owner=42; assert_ne!(stamp(&rows),owner);
        assert_eq!(project_catalog(41,&rule,&rows),Err(Error::Account));
    }

    #[test]
    fn w35_saved_filter_uses_live_typed_rows_and_rejects_partial_filters() {
        let mut filter=LibraryFilterState::default();
        assert!(dynamic_rule(&filter).is_err());
        filter.extra.categories=vec![2,3];
        filter.extra.language=Some("schinese".into());
        filter.install_scope=LibraryInstallScope::InstalledLocal;
        let rule=dynamic_rule(&filter).unwrap();
        let mk=|id,categories:Vec<u32>,lang:&str| CollectionCatalogRow { owner:41,login:4,
            member:Member::Steam(id),title:format!("Game {id}"), route:CollectionMemberRoute::Steam(id),
            facts:local::FacetFacts {categories,languages:vec![lang.into()],..Default::default()} };
        let mut rows=vec![mk(7,vec![2,3]," SCHINESE "),mk(8,vec![3],"english"),
            mk(9,vec![2,3],"japanese"),mk(10,vec![2],"schinese")];
        assert!(filter.extra.catalog_matches(&rows[0].facts.categories,&rows[0].facts.languages));
        assert!(!filter.extra.catalog_matches(&rows[3].facts.categories,&rows[3].facts.languages));
        assert!(project_catalog(41,&rule,&rows).is_err()); // no FolderCheck receipt
        bind_dynamic_install(&mut rows,41,|_|(Some(true),None));
        assert_eq!(project_catalog(41,&rule,&rows).unwrap(),[Member::Steam(7)].into());
        rows[2].facts.languages=vec!["schinese".into()];
        bind_dynamic_install(&mut rows,41,|id|(Some(id!=7),None));
        assert_eq!(project_catalog(41,&rule,&rows).unwrap(),[Member::Steam(9)].into());
        // The same actual Native filter and saved dynamic preview use AND;
        // a partial match with no install receipt cannot block the result.
        rows[3].facts.installed_local=None;
        assert_eq!(project_catalog(41,&rule,&rows).unwrap(),[Member::Steam(9)].into());
        let present=rows.iter().filter(|r| filter.extra.catalog_matches(&r.facts.categories,&r.facts.languages)
            && r.facts.installed_local==Some(true)).map(|r|r.member.clone()).collect::<BTreeSet<_>>();
        assert_eq!(project_catalog(41,&rule,&rows).unwrap(),present);
        assert_eq!(project_catalog(42,&rule,&rows),Err(Error::Account));
        rows[2].login=5;
        assert_eq!(project_catalog(41,&rule,&rows),Err(Error::Stale));
        filter.ready_only=true;
        assert!(dynamic_rule(&filter).is_err());
        filter.ready_only=false;filter.install_scope=LibraryInstallScope::InstalledRemote;
        assert!(dynamic_rule(&filter).is_err());
        // Empty placeholder fields differ from an explicit all-categories
        // selection. Neither silently becomes a match-everything rule.
        let mut empty=LibraryFilterState::default();
        empty.extra.language=Some("   ".into());
        empty.genre_tags=" ".into();
        assert!(dynamic_rule(&empty).is_err());
        empty.extra.categories=vec![2,3];
        let all=dynamic_rule(&empty).unwrap();
        rows[2].login=4;
        assert_eq!(project_catalog(41,&all,&rows).unwrap(),[Member::Steam(7),Member::Steam(9)].into());
        assert!(project_catalog(41,&all,&[]).unwrap().is_empty());
    }
    #[test]
    fn w52_dynamic_compat_reprojects_current_rows_and_keeps_hidden_collision_scope() {
        use crate::bigpicture::screens::library_search::SteamOsFilter;
        let mut filter=LibraryFilterState{controller_full:true,deck_playable_or_verified:true,
            steamos:SteamOsFilter::Compatible,install_scope:LibraryInstallScope::InstalledLocal,..Default::default()};
        filter.extra.categories=vec![2,29];
        let rule=dynamic_rule(&filter).unwrap();
        let owner=41;let login=9;
        let app=model::OwnedApp{app_id:7,name:"Fixture".into(),categories:vec![2,29,28],
            deck:2,steamos_compat:2,..Default::default()};
        let steam=CollectionCatalogRow{owner,login,member:Member::Steam(7),title:app.name.clone(),
            route:CollectionMemberRoute::Steam(7),facts:catalog_facet_facts(&app)};
        let mut rows=vec![steam.clone()];
        assert_eq!(project_catalog(owner,&rule,&rows),Err(Error::Stale));
        bind_dynamic_install(&mut rows,owner,|_|(Some(true),None));
        assert_eq!(project_catalog(owner,&rule,&rows).unwrap(),[Member::Steam(7)].into());
        rows[0].facts.steamos_compat=Some(1);
        assert!(project_catalog(owner,&rule,&rows).unwrap().is_empty());
        rows[0].facts.steamos_compat=Some(2);rows[0].facts.deck_compat=None;
        assert!(project_catalog(owner,&rule,&rows).unwrap().is_empty());
        rows[0].facts.deck_compat=Some(3);
        bind_dynamic_install(&mut rows,owner,|_|(Some(false),None));
        assert!(project_catalog(owner,&rule,&rows).unwrap().is_empty());
        bind_dynamic_install(&mut rows,owner,|_|(Some(true),None));
        rows[0].login=0;
        assert_eq!(project_catalog(owner,&rule,&rows),Err(Error::Stale));
        rows[0].login=login;
        assert_eq!(project_catalog(42,&rule,&rows),Err(Error::Account));
        // Existing verified hidden source and typed collision map are still
        // the input boundary. No compatibility mode changes it.
        let hidden=BTreeSet::from([7]);
        let visible=verified_collection_visibility((owner,login),Some(owner),login,Some(&hidden)).unwrap();
        assert!(rows.iter().filter(|r|!visible.contains(&r.member.app_id())).count()==0);
        let shortcut=CollectionCatalogRow{owner,login,member:Member::Shortcut{owner,app_id:7,
            source:local::ShortcutSource::UserImport,entity:"e".repeat(64)},title:"same number".into(),
            route:CollectionMemberRoute::Shortcut(Id::new("fixture")),facts:Default::default()};
        let mut by_id=BTreeMap::new();
        insert_create_candidate(&mut by_id,steam);insert_create_candidate(&mut by_id,shortcut);
        assert!(by_id.into_values().flatten().next().is_none());
    }
    #[test]
    fn w29_collection_resolver_never_falls_back_to_reused_number_or_title() {
        use client::collections::local::ShortcutSource;
        let old = Member::Shortcut { owner: 41, app_id: 77, source: ShortcutSource::Plugin, entity: "a".repeat(64) };
        let replacement = Member::Shortcut { owner: 41, app_id: 77, source: ShortcutSource::Plugin, entity: "b".repeat(64) };
        let make = |member, owner, key| CollectionCatalogRow { owner, member, login: 1, facts: Default::default(),
            title: "Same title".into(), route: CollectionMemberRoute::Shortcut(Id::new(key)) };
        let original = make(old.clone(), 41, "old");
        let reused = make(replacement, 41, "new");
        let changed_key = make(old.clone(), 41, "same-entity-new-target");
        let steam = CollectionCatalogRow { owner: 41, login: 1, facts: Default::default(), member: Member::Steam(77),
            title: "Same title".into(), route: CollectionMemberRoute::Steam(77) };
        assert_eq!(resolve_collection_member(41, &old, &[original.clone()]), Some(original.clone()));
        assert_eq!(resolve_collection_member(41, &old, &[changed_key.clone()]), Some(changed_key.clone()));
        assert_eq!(resolve_collection_member(41, &old, &[reused.clone()]), None);
        assert_eq!(resolve_collection_member(41, &old, &[steam.clone()]), None);
        assert_eq!(resolve_collection_member(42, &old, &[original.clone()]), None);
        assert_eq!(resolve_collection_member(41, &Member::Legacy(77), &[original.clone()]), None);
        assert_eq!(resolve_collection_member(41, &Member::Legacy(77), &[steam.clone()]), Some(steam.clone()));
        let mixed = resolve_collection_set(41, &BTreeSet::from([old.clone(), Member::Steam(77)]),
            &[steam.clone(), original.clone()]);
        assert_eq!((mixed.rows.len(), mixed.missing), (2, 0));
        let retired = resolve_collection_set(41, &BTreeSet::from([old.clone()]), &[reused.clone()]);
        assert_eq!((retired.rows.len(), retired.missing), (0, 1));
        let mut editor = AccountCreateEditor::new(41, 9);
        editor.select(&original);
        assert!(editor.selection_in(&[changed_key]));
        assert!(!editor.selection_in(&[reused]));
        assert!(!editor.selection_in(&[steam]));
    }

    #[test]
    fn w09_create_selection_rejects_wrong_visit_reused_id_and_empty() {
        let owned = CollectionCatalogRow { owner: 41, login: 1, facts: Default::default(), member: Member::Steam(7), title: "Example title".into(), route: CollectionMemberRoute::Steam(7) };
        let shortcut = CollectionCatalogRow { owner: 41, login: 1, facts: Default::default(), member: Member::Shortcut { owner: 41, app_id: 7,
            source: local::ShortcutSource::UserImport, entity: "a".repeat(64) }, title: "Other source".into(), route: CollectionMemberRoute::Shortcut(Id::new("other")) };
        let mut editor = AccountCreateEditor::new(41, 99);
        assert!(editor.bound(41, 99));
        assert!(!editor.bound(42, 99));
        assert!(!editor.bound(41, 100));
        assert!(!editor.selection_in(&[owned.clone()]));
        editor.select(&owned);
        assert!(editor.selection_in(&[owned.clone()]));
        assert!(!editor.selection_in(&[shortcut.clone()]));
        assert!(!editor.selection_in(&[]));
        editor.name = "Keep draft".into();
        editor.error = Some(message(Error::Stale));
        assert_eq!(editor.name, "Keep draft");
        assert!(editor.selected.contains(&Member::Steam(7)));
        let mut map = std::collections::BTreeMap::new();
        insert_create_candidate(&mut map, owned);
        insert_create_candidate(&mut map, shortcut);
        assert!(map[&7].is_none());
    }

    #[test]
    fn w52_contextual_collection_search_keeps_typed_selection_across_queries() {
        let row = |id, title: &str| CollectionCatalogRow {
            owner: 41, login: 1, facts: Default::default(), member: Member::Steam(id),
            title: title.into(), route: CollectionMemberRoute::Steam(id),
        };
        let wanted = row(77, "周末独立 RPG 冒险");
        let mut editor = AccountCreateEditor::new(41, 9);
        editor.select(&wanted);
        editor.candidates = Some(vec![
            row(7, "周末策略"), row(9, "独立 RPG"), wanted.clone(),
        ]);
        editor.filter = "  周末　rpg  ".into();
        assert_eq!(editor.filtered_candidates(), vec![&wanted]);
        editor.filter = "策略".into();
        assert_eq!(editor.filtered_candidates()[0].member, Member::Steam(7));
        assert_eq!(editor.selected, BTreeSet::from([Member::Steam(77)]));
        editor.filter = "不存在".into();
        assert!(editor.filtered_candidates().is_empty());
        editor.filter.clear();
        assert_eq!(editor.filtered_candidates().len(), 3);
    }

    #[test]
    fn w52_collection_editor_consumes_root_ime_aperture_once_and_keeps_the_real_field_clear() {
        let root = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 696.62));
        assert_eq!(collection_editor_aperture(root, root), Some(root));
        let short = Rect::from_min_max(pos2(0.0, 60.0), pos2(1280.0, 219.375));
        assert_eq!(collection_editor_aperture(short, short), Some(short));
        assert!(collection_editor_aperture(short, Rect::NOTHING).is_none());
        for s in [1.0, 1.15, 1.42, 1.5] {
            let normal = Rect::from_center_size(root.center(), vec2(660.0 * s, 230.0 * s));
            let open = collection_editor_body(normal, s, false);
            assert!(open.title_y.is_some());
            assert!(normal.contains_rect(open.field) && open.field.height() >= 44.0);
            let buttons = open.actions.expect("full editor retains both action rows");
            assert!(buttons.iter().all(|r| normal.contains_rect(*r) && !r.intersect(open.field).is_positive()));
            for height in [159.375_f32, 100.0, 56.0, 32.0] {
                let card = Rect::from_min_size(pos2(150.0, 60.0), vec2(500.0, height));
                let body = collection_editor_body(card, s, true);
                assert!(card.contains_rect(body.field) && body.field.is_positive());
                if let Some(actions) = body.actions {
                    assert!(actions.iter().all(|r| !r.intersect(body.field).is_positive()));
                }
                if height == 159.375 && s == 1.5 {
                    assert!(body.actions.is_none(), "typed field is not covered by inactive buttons");
                    assert!(body.field.height() >= 44.0);
                }
                let (ink, size) = collection_editor_field_ink(body.field, s);
                assert!(ink.is_positive() && body.field.contains_rect(ink) && size <= 18.0 * s);
            }
        }
    }

    #[test]
    fn w52_collection_short_ime_field_paints_a_clipped_scrolling_fullwidth_caret() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let card = Rect::from_min_size(pos2(200.0, 60.0), vec2(400.0, 159.375));
        let body = collection_editor_body(card, 1.5, true);
        let (ink, size) = collection_editor_field_ink(body.field, 1.5);
        assert!(body.actions.is_none() && ink.is_positive());
        let text = format!("{}末e\u{0301}", "全角中".repeat(35));
        let theme = ui::Theme::default();
        for caret in [0, 40, text.chars().count()] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                super::super::osk::paint_single_line_field(&ui.painter().with_clip_rect(card), ink,
                    &text, "", ui::widgets::font_semibold(size), &theme, 0.0, true, caret, false);
            });
            textures.finish(&mut out);
            assert!(out.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::LineSegment { .. })
                    && shape.clip_rect.is_positive() && body.field.contains_rect(shape.clip_rect)
            }), "real caret is painted inside the actual field at caret {caret}");
        }
    }

    fn collection_physical_frame(state: &mut super::super::osk::OskState, text: &mut String, events: Vec<egui::Event>) {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut edited = false;
        let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            if !edited {
                edit_collection_physical(state, text, ui.ctx());
                assert!(state.physical_draft_frame(ui.ctx()));
                edited = true;
            }
        });
        textures.finish(&mut out);
        assert!(edited);
    }

    #[test]
    fn w52_collection_physical_limit_preserves_suffix_clusters_and_replacement() {
        use egui::{Event, Key, Modifiers};
        let mut state = super::super::osk::OskState::local_draft();
        let before = format!("{}e\u{0301}", "甲".repeat(126));
        let mut text = before.clone();
        state.sync_target(Id::unique("collection-test-field"), &text);
        state.caret = 4;
        collection_physical_frame(&mut state, &mut text, vec![Event::Paste("中".into())]);
        assert_eq!(text, before);
        assert_eq!(state.caret, 4);
        let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        collection_physical_frame(&mut state, &mut text,
            vec![key(Key::Backspace), Event::Paste("全多".into())]);
        assert_eq!(text, format!("甲甲甲全{}e\u{0301}", "甲".repeat(122)));
        assert_eq!(text.chars().count(), 128);
        let mut text = format!("{}尾", "甲".repeat(126));
        state.sync_target(Id::unique("collection-second-field"), &text);
        state.caret = 3;
        let before = text.clone();
        collection_physical_frame(&mut state, &mut text, vec![Event::Paste("e\u{0301}".into())]);
        assert_eq!(text, before);
        assert_eq!(state.caret, 3);
        state.selected_all = true;
        let replacement = "新".repeat(128);
        collection_physical_frame(&mut state, &mut text, vec![Event::Paste(replacement.clone())]);
        assert_eq!(text, replacement);
        assert_eq!((state.caret, state.selected_all), (128, false));
    }

    #[test]
    fn w52_collection_bounded_real_pinyin_overlay_and_candidate_pick_respect_128() {
        use super::super::{osk::{OskState, OskInput}, osk_prefs::OskPreferences,
            steam_skin_switch::{publish_active_skin, ActiveSkin}};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        publish_active_skin(&ctx, ActiveSkin::SteamGameMode);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let mut state = OskState::local_draft();
        let mut text = format!("前{}末", "甲".repeat(125));
        let original = text.clone(); // 127 scalar old text, room for one only.
        state.sync_target(Id::unique("collection-pinyin-field"), &text);
        state.apply_preferences(OskPreferences::default());
        state.configure_private_field_pinyin(true, true);
        state.instant_menus = true;
        state.nav_sounds = false;
        state.caret = 1;
        let mut now = 1.0;
        let mut frame = |state: &mut OskState, text: &mut String, input: OskInput| {
            now += 0.125;
            let mut input = Some(input);
            let mut closed = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                time: Some(now), focused: true, ..Default::default() }, |ui| {
                if let Some(input) = input.take() {
                    closed = Some(edit_collection_overlay(state, text, ui, &ui::Theme::default(),
                        1.42, screen, now, input));
                }
            });
            textures.finish(&mut out);
            assert_eq!(closed, Some(false), "candidate or literal is not modal confirmation");
        };
        // Real keyboard rows: n, i, h, a, o. Set focus only to an existing
        // key, present it once, then use a fresh explicit confirm edge.
        for (row, col) in [(3usize, 6usize), (1, 8), (2, 6), (2, 1), (1, 9)] {
            state.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
            frame(&mut state, &mut text, OskInput::default());
            frame(&mut state, &mut text, OskInput { confirm: true, ..Default::default() });
            frame(&mut state, &mut text, OskInput::default());
        }
        assert_eq!(state.demo_composition().map(|(raw, _)| raw), Some("nihao"));
        assert_eq!(text, original);
        frame(&mut state, &mut text, OskInput { rt: true, ..Default::default() });
        assert_eq!(text, original, "two-scalar candidate must not be split to fit");
        assert_eq!(state.demo_composition().map(|(raw, _)| raw), Some("nihao"));
        frame(&mut state, &mut text, OskInput::default());
        state.selected_all = true;
        frame(&mut state, &mut text, OskInput { rt: true, ..Default::default() });
        assert_eq!(text, "你好");
        assert_eq!((state.caret, state.selected_all), (2, false));
    }

    #[test]
    fn m27y_account_create_retires_shrunk_projection_before_new_focus_can_act() {
        let mut editor = AccountCreateEditor::new(41, 99);
        let mut focus = super::super::focus::Focus::default();
        let filter = editor.field_id(CreateField::Filter);
        let old = editor.member_id(&Member::Steam(7));
        let remaining = editor.member_id(&Member::Steam(8));
        let next = Id::unique(("w09-local-collection", 41u64, 99u64, 5u8, 0u64));
        editor.selected.insert(Member::Steam(7));
        editor.name = "Keep draft".into();
        focus.current = Some(old);
        assert!(!editor.reconcile_controls(&mut focus, 1, vec![filter, old, remaining, next], filter));
        assert!(editor.reconcile_controls(&mut focus, 2, vec![filter, remaining], filter));
        assert_eq!(focus.current, Some(filter));
        assert!(focus.moved);
        assert!(editor.reconcile_controls(&mut focus, 2, vec![filter, remaining], filter),
            "the same-frame repaint cannot rearm a previous contact");
        assert!(!editor.reconcile_controls(&mut focus, 3, vec![filter], filter));
        assert_eq!(focus.current, Some(filter));
        assert!(!editor.reconcile_controls(&mut focus, 4, vec![filter, old, next], filter));
        focus.current = Some(next);
        assert!(editor.reconcile_controls(&mut focus, 5, vec![filter, old], filter));
        assert_eq!(focus.current, Some(filter));
        assert_eq!(editor.selected, BTreeSet::from([Member::Steam(7)]));
        assert_eq!(editor.name, "Keep draft");
        let foreign = Id::new("outside-this-editor");
        focus.current = Some(foreign);
        assert!(!editor.reconcile_controls(&mut focus, 6, vec![filter], filter));
        assert_eq!(focus.current, Some(foreign));

        // Exercise the actual one-shot controller latch as in the rendered
        // editor. Recovery retires the coalesced press, not the next edge.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            focus.current = Some(old);
            assert!(!editor.reconcile_controls(&mut focus, 7, vec![filter, old], filter));
        });
        textures.finish(&mut output);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            assert!(editor.reconcile_controls(&mut focus, 8, vec![filter, remaining], filter));
            assert!(!focus.take_press());
        });
        textures.finish(&mut output);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert!(!editor.reconcile_controls(&mut focus, 9, vec![filter, remaining], filter));
        });
        textures.finish(&mut output);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            focus.begin(ui, None, true);
            assert!(!editor.reconcile_controls(&mut focus, 10, vec![filter, remaining], filter));
            assert!(focus.take_press());
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w50_create_keyboard_rearms_origin_and_only_resets_page_for_changed_query() {
        let mut editor = AccountCreateEditor::new(41, 99);
        let cancel = Id::new("cancel");
        editor.page = 3;
        editor.name = "Long collection name".into();
        editor.filter = "party".into();
        editor.selected.insert(Member::Steam(7));
        assert_eq!(editor.rearm_target(cancel), cancel);
        editor.keyboard = Some(CreateField::Filter);
        let prior = editor.field_id(CreateField::Filter);
        assert_eq!(editor.finish_keyboard(CreateField::Filter, false), prior);
        assert_eq!(editor.rearm_target(cancel), prior);
        assert_eq!(editor.page, 3);
        assert_eq!(editor.keyboard, None);
        assert!(editor.selected.contains(&Member::Steam(7)));
        assert_eq!(editor.name, "Long collection name");
        editor.keyboard = Some(CreateField::Filter);
        editor.filter = "other".into();
        editor.finish_keyboard(CreateField::Filter, true);
        assert_eq!(editor.page, 0);
        assert_ne!(editor.rearm_target(cancel), AccountCreateEditor::new(41, 100).field_id(CreateField::Filter));
    }

    #[test]
    fn m46u_compact_create_only_offers_cancel_for_full_width_blank_draft() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 320.0));
        let id = |code| egui::Id::unique(("m46u-compact-create", code));
        let rect = |code| egui::Rect::from_min_size(
            egui::pos2(16.0, f32::from(code) * 60.0), egui::vec2(210.0, 48.0));
        let frame = |draft: &str, event| {
            let mut actions = (false, false);
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, events: event, ..Default::default()
            }, |ui| {
                actions = compact_create_actions(draft, |code, _, _| {
                    ui.interact(rect(code), id(code), egui::Sense::click()).clicked()
                });
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            actions
        };
        let pointer = |code, pressed| vec![
            egui::Event::PointerMoved(rect(code).center()),
            egui::Event::PointerButton { pos: rect(code).center(), button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE },
        ];

        let blank = "\u{3000}\t\u{3000}";
        assert_eq!(frame(blank, vec![]), (false, false));
        assert!(crate::test_textures::last_pass_widget(&ctx, id(2u8)).is_none(),
            "whitespace-only draft must not register Create as a focus/click target");
        assert!(crate::test_textures::last_pass_widget(&ctx, id(3u8)).is_some());
        assert_eq!(frame(blank, pointer(3, true)), (false, false));
        assert_eq!(frame(blank, pointer(3, false)), (false, true));

        // A fresh multilingual draft with full-width padding can still submit.
        let name = "\u{3000}\u{6536}\u{85cf} Deck\u{3000}";
        assert_eq!(frame(name, vec![]), (false, false));
        assert!(crate::test_textures::last_pass_widget(&ctx, id(2u8)).is_some());
        assert_eq!(frame(name, pointer(2, true)), (false, false));
        assert_eq!(frame(name, pointer(2, false)), (true, false));
    }

    #[test]
    fn w09_cancel_discards_local_create_draft_and_preserves_return_anchor() {
        let visit = PreviewVisit::new(41, ACCOUNT_CREATE_PREVIEW, PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap();
        let mut editor = AccountCreateEditor::new(41, 99);
        editor.name = "Do not write".into();
        editor.selected.insert(Member::Steam(7));
        let mut local = Local { owner: 41, preview_visit: Some(visit), create_editor: Some(editor), ..Default::default() };
        local.discard_editor();
        assert!(local.create_editor.is_none());
        assert_eq!(local.preview_return, Some(PreviewReturn::from_visit(visit)));
        assert!(local.shelf.is_none());
    }

    #[test]
    fn lazy_shelf_owner_bind_keeps_only_matching_retired_preview_marker() {
        let visit = PreviewVisit::new(41, ACCOUNT_CREATE_PREVIEW, PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap();
        let marker = PreviewReturn::from_visit(visit);
        let shelf: Shelf = serde_json::from_str(r#"{"owner":7,"ids":[1],"groups":[{"name":"Old","games":[8]}]}"#).unwrap();
        let mut local = Local { shelf: Some(shelf), draft: "old draft".into(),
            mode: Mode::Rename(1), revision: 99, preview_return: Some(marker), preview_visit: Some(visit),
            ..Default::default() };
        assert!(!local.preview_input.begin(1, false));
        assert!(local.preview_input.begin(2, false));
        local.rebind_shelf_owner(41); // lazy read cache binding is not a new login
        assert_eq!(local.owner, 41);
        assert_eq!(local.preview_return, Some(marker));
        assert!(local.shelf.is_none() && local.draft.is_empty() && local.preview_visit.is_none());
        assert!(local.mode == Mode::Browse && local.revision == 0);
        assert!(!local.preview_input.begin(2, false), "only return marker survives, never input");
        local.rebind_shelf_owner(41);
        assert_eq!(local.preview_return, Some(marker));
        local.rebind_shelf_owner(42);
        assert!(local.preview_return.is_none() && local.shelf.is_none());

        let next = PreviewReturn::from_visit(PreviewVisit::new(42, ACCOUNT_HIDDEN_DETAIL,
            PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap());
        let mut wrong = Local { owner: 41, preview_return: Some(next), ..Default::default() };
        wrong.rebind_shelf_owner(42);
        assert!(wrong.preview_return.is_none(), "a nonzero cache-owner change cannot carry a return");
        let mut lazy_wrong = Local { preview_return: Some(marker), ..Default::default() };
        lazy_wrong.rebind_shelf_owner(42);
        assert!(lazy_wrong.preview_return.is_none());
        let mut logged_out = Local { preview_return: Some(marker), ..Default::default() };
        logged_out.rebind_shelf_owner(0);
        assert!(logged_out.preview_return.is_none());
    }

    #[test]
    fn disabled_background_still_retires_wrong_owner_or_parent_return() {
        let mut bp = BigPicture::default();
        bp.tab = super::super::Tab::Library;
        bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
        let visit = PreviewVisit::new(41, ACCOUNT_HIDDEN_DETAIL, PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap();
        let parent = visit.parent_page();
        let overlay = Id::unique("owner-of-disabled-background");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        for (n, (owner, source)) in [(42, PreviewParent::LibraryRoot), (41, PreviewParent::Manager)]
            .into_iter().enumerate()
        {
            assert!(open_bound_preview(&mut bp, visit, n as f64 * 3.0 + 1.0));
            bp.back(n as f64 * 3.0 + 2.0);
            bp.focus.current = Some(overlay);
            assert!(bp.local_groups.preview_return.is_some());
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(n as f64 + 1.0), focused: true, ..Default::default()
            }, |ui| {
                ui.disable();
                assert_eq!(take_visible_preview_return(&mut bp, ui, owner, source, PREVIEW_LOGIN), None);
            });
            textures.finish(&mut out);
            assert!(bp.local_groups.preview_return.is_none());
            assert!(!bp.memory.contains_key(&parent.key()));
            assert_eq!(bp.focus.current, Some(overlay), "invalid retirement cannot steal overlay focus");
        }
    }

    #[test]
    fn lazy_cache_binding_keeps_real_return_waiting_until_visible() {
        let mut bp = BigPicture::default();
        bp.tab = super::super::Tab::Library;
        bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
        let visit = PreviewVisit::new(41, ACCOUNT_CREATE_PREVIEW, PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap();
        assert!(open_bound_preview(&mut bp, visit, 1.0));
        bp.back(2.0);
        assert_eq!(bp.local_groups.owner, 41, "creation binds the genuine opener owner without storage I/O");
        assert!(bp.local_groups.shelf.is_none(), "open/cancel never loads or writes a shelf");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(3.0), focused: true, ..Default::default()
        }, |ui| {
            ui.disable();
            assert_eq!(take_visible_preview_return(&mut bp, ui, 41, PreviewParent::LibraryRoot, PREVIEW_LOGIN), None);
            // The root subsequently binds its read cache in a background frame.
            // Exercise only the pure owner-binding operation, never Shelf::load.
            bp.local_groups.rebind_shelf_owner(41);
        });
        textures.finish(&mut out);
        assert_eq!(bp.local_groups.preview_return, Some(PreviewReturn::from_visit(visit)));
        let mut target = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(4.0), focused: true, ..Default::default()
        }, |ui| {
            if target.is_none() {
                target = take_visible_preview_return(&mut bp, ui, 41, PreviewParent::LibraryRoot, PREVIEW_LOGIN);
            }
        });
        textures.finish(&mut out);
        assert_eq!(target, Some(visit.opener()));
        assert!(bp.local_groups.preview_return.is_none());
        assert!(bp.local_groups.shelf.is_none() && bp.local_groups.draft.is_empty());
    }

    #[test]
    fn collection_preview_suspend_rearms_only_after_fresh_foreground_neutral_frame() {
        let mut guard = PreviewInput::default();
        assert!(!guard.begin(1, false));
        assert!(guard.begin(2, false));
        guard.suspend(2);
        assert!(!guard.begin(2, false), "focus loss in same multi-pass frame wins");
        assert!(!guard.begin(3, true));
        assert!(!guard.begin(4, false), "inherited release cannot close preview");
        assert!(guard.begin(5, false));
        guard.suspend(6);
        assert!(!guard.begin(6, false));
        assert!(!guard.begin(7, false));
        assert!(guard.begin(8, false));
    }

    #[test]
    fn cancel_preview_disabled_and_lost_window_never_steals_focus_or_replays_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let id = Id::unique("preview-cancel-owner");
        let overlay = Id::unique("other-modal-focus");
        let mut focus = super::super::focus::Focus::default();
        let mut guard = PreviewInput::default();
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.0, false, vec![], id).0);
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.1, false, vec![], id).0);
        focus.current = Some(overlay);
        assert!(!preview_frame_scope(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.2, true, vec![], id, false, true).0);
        assert_eq!(focus.current, Some(overlay), "disabled paint must leave overlay focus alone");
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.3, true, vec![], id).0);
        assert_eq!(focus.current, Some(id));
        focus.current = Some(overlay);
        let edges = vec![egui::Event::WindowFocused(false), egui::Event::WindowFocused(true)];
        assert!(!preview_frame_scope(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.4, true, edges, id, true, true).0);
        assert_eq!(focus.current, Some(overlay), "same-frame window loss must beat regained focus");
        assert!(!preview_frame_scope(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.5, true, vec![], id, true, false).0);
        assert_eq!(focus.current, Some(overlay));
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.6, true, vec![], id).0);
        assert!(preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.7, true, vec![], id).0);
    }

    #[test]
    fn collection_return_waits_for_real_foreground_without_spending_opener() {
        let mut bp = BigPicture::default();
        let visit = PreviewVisit::new(41, ACCOUNT_CREATE_PREVIEW, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
        bp.open(visit.parent_page(), 1.0);
        assert!(open_bound_preview(&mut bp, visit, 2.0));
        bp.back(3.0);
        let marker = bp.local_groups.preview_return;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let overlay = Id::unique("other-modal-focus");
        bp.focus.current = Some(overlay);
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, ..Default::default()
        }, |ui| {
            ui.disable();
            assert_eq!(take_visible_preview_return(&mut bp, ui, 41, PreviewParent::Manager, PREVIEW_LOGIN), None);
        });
        textures.finish(&mut out);
        assert_eq!(bp.local_groups.preview_return, marker);
        assert_eq!(bp.focus.current, Some(overlay));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: false, ..Default::default()
        }, |ui| {
            assert_eq!(take_visible_preview_return(&mut bp, ui, 41, PreviewParent::Manager, PREVIEW_LOGIN), None);
        });
        textures.finish(&mut out);
        assert_eq!(bp.local_groups.preview_return, marker);
        let mut target = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, ..Default::default()
        }, |ui| {
            if target.is_none() {
                target = take_visible_preview_return(&mut bp, ui, 41, PreviewParent::Manager, PREVIEW_LOGIN);
            }
        });
        textures.finish(&mut out);
        assert_eq!(target, Some(visit.opener()));
        assert!(bp.local_groups.preview_return.is_none());
    }

    #[test]
    fn cancel_preview_real_painter_suppresses_opening_a_and_has_no_create_action() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let id = Id::unique("cancel-preview-regression");
        let mut focus = super::super::focus::Focus::default();
        let mut guard = PreviewInput::default();
        focus.current = Some(id);
        let (closed, labels) = preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.0, true, vec![], id);
        assert!(!closed, "inherited A cannot dismiss even if Cancel is already focused");
        assert_eq!(focus.current, Some(id));
        assert!(labels.iter().any(|label| label.contains(t!("Collection name"))));
        assert!(labels.iter().any(|label| label.contains(t!("Unavailable"))));
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.1, false, vec![], id).0);
        assert!(preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.2, true, vec![], id).0);
    }

    #[test]
    fn cancel_preview_real_painter_ignores_disabled_row_and_accepts_outside_after_focus_drift() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let [_, _, _, blocked, cancel] = create_preview_layout(screen, 1.0).unwrap();
        let id = Id::unique("cancel-preview-pointer-regression");
        let mut focus = super::super::focus::Focus::default();
        let mut guard = PreviewInput::default();
        let outside = pos2(8.0, 8.0);
        // Enter with the pointer already down on the parent's opening region.
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.0, false, pointer_at(outside, true), id).0);
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.05, false, pointer_at(outside, false), id).0);
        // "Create" is a passive row, so a real click cannot dismiss or write.
        let inside = blocked.center();
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.1, false, pointer_at(inside, true), id).0);
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.15, false, pointer_at(inside, false), id).0);
        // Losing Cancel focus must not re-arm the opening gate and swallow Back.
        focus.current = Some(Id::unique("other-chrome"));
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.2, false, pointer_at(outside, true), id).0);
        assert!(preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.25, false, pointer_at(outside, false), id).0);
        // Reopen in the SAME egui context and with the SAME owner/control
        // ID. A fresh visit first registers logical focus, but the opening
        // frame deliberately suppresses pointer interaction. egui hit-tests
        // the previous pass's registered widgets, not just its painted rect.
        guard = PreviewInput::default();
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.3, false, vec![], id).0);
        assert_eq!(focus.current, Some(id));
        assert!(focus.exists(id), "opening Cancel is logically registered");
        assert!(!ctx.interactive_rects_last_pass().contains(&cancel),
            "opening frame must not register an actionable Cancel widget");

        // Even a press at the right coordinate cannot retroactively acquire
        // the widget that was absent during hit testing. Preserve this whole
        // independent gesture as a negative case, including its late release.
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.35, false, pointer_at(cancel.center(), true), id).0);
        assert!(!ctx.read_response(id).is_some_and(|response| response.is_pointer_button_down_on()));
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.4, false, pointer_at(cancel.center(), false), id).0);
        assert!(!ctx.read_response(id).is_some_and(|response| response.clicked()));

        // A separate ready paint must actually register the visible button
        // before the next fresh press. Use its real egui hit rectangle, not
        // a manufactured controller confirmation or a guessed paint location.
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.45, false, vec![], id).0);
        assert!(ctx.interactive_rects_last_pass().contains(&cancel),
            "ready preview registered the actual Cancel hit rectangle");
        let hit = ctx.read_response(id).expect("registered Cancel response");
        assert!(hit.enabled());
        assert_eq!(hit.interact_rect, cancel);
        let point = hit.interact_rect.center();
        assert!(!preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.5, false, pointer_at(point, true), id).0);
        assert!(ctx.read_response(id).expect("fresh Cancel press").is_pointer_button_down_on());
        assert!(preview_frame(&ctx, &mut textures, &mut focus, &mut guard, screen, 1.55, false, pointer_at(point, false), id).0);
        assert!(ctx.read_response(id).expect("fresh Cancel release").clicked());
    }

    #[test]
    fn create_preview_invalid_background_layout_does_not_dismiss_or_replay_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 480.0));
        let cancel = Id::unique("collection-preview-clipped-background");
        let small = Rect::from_min_size(screen.min, vec2(219.0, 159.0));
        for (case, (enabled, focused, clipped)) in [(false, true, Rect::ZERO), (true, false, small)].into_iter().enumerate() {
            let mut focus = super::super::focus::Focus::default();
            let mut guard = PreviewInput::default();
            let mut frame = |tick: u32, view: Rect, enabled: bool, focused: bool, press: bool| {
                let mut result = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some((case as u32 * 8 + tick) as f64),
                    focused, ..Default::default()
                }, |ui| {
                    focus.current = Some(cancel);
                    focus.begin(ui, None, press);
                    if !enabled { ui.disable(); }
                    result = draw_create_preview(ui, &mut focus, &mut guard, view, 1.0, cancel);
                });
                textures.finish(&mut out);
                result
            };
            assert_eq!(frame(1, screen, true, true, false), Some(false));
            assert_eq!(frame(2, screen, true, true, false), Some(false));
            // The parent backs only on None (no safe actual Cancel layout)
            // or on Some(true). An inactive clipped paint is neither.
            assert_eq!(frame(3, clipped, enabled, focused, true), Some(false));
            assert_eq!(frame(4, screen, true, true, true), Some(false));
            assert_eq!(frame(5, screen, true, true, true), Some(true));
            assert_eq!(frame(6, Rect::ZERO, true, true, false), None);
        }
    }

    #[test]
    fn collection_create_preview_cancel_reveals_exact_opener_and_preserves_shelf() {
        let mut bp = BigPicture::default();
        let parent = Page::DeviceCollections(41, None);
        let opener = account_create_entry(41);
        let shelf: Shelf = serde_json::from_str(r#"{"owner":41,"ids":[1],"groups":[{"name":"Keep","games":[7]}]}"#).unwrap();
        let before = serde_json::to_string(&shelf).unwrap();
        bp.local_groups = Local { owner: 41, shelf: Some(shelf), ..Default::default() };
        bp.open(parent.clone(), 1.0);
        bp.focus.current = Some(account_hidden_entry(41));
        open_device_group(&mut bp, 41, ACCOUNT_CREATE_PREVIEW, opener, 2.0, PREVIEW_LOGIN);
        assert_eq!(bp.page(), Page::DeviceCollections(41, Some(ACCOUNT_CREATE_PREVIEW)));
        assert!(preview_has_parent(&bp, 41, ACCOUNT_CREATE_PREVIEW));
        assert!(!preview_has_parent(&bp, 42, ACCOUNT_CREATE_PREVIEW));
        bp.back(3.0);
        assert_eq!(bp.page(), parent);
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(serde_json::to_string(bp.local_groups.shelf.as_ref().unwrap()).unwrap(), before);
        assert!(bp.local_groups.draft.is_empty());
        assert_ne!(ACCOUNT_HIDDEN_DETAIL, ACCOUNT_CREATE_PREVIEW);
        assert_ne!(opener, account_create_entry(42));
    }

    #[test]
    fn collection_return_survives_retired_child_focus_and_consumes_once() {
        let mut bp = BigPicture::default();
        let visit = PreviewVisit::new(41, ACCOUNT_CREATE_PREVIEW, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
        bp.open(visit.parent_page(), 1.0);
        assert!(open_bound_preview(&mut bp, visit, 2.0));
        let snapshot = serde_json::to_string(&bp.local_groups.shelf).unwrap();
        bp.back(3.0);
        assert_eq!(bp.local_groups.preview_return, Some(PreviewReturn::from_visit(visit)));
        assert!(bp.local_groups.preview_visit.is_none());
        // Reproduce the host's actual late Focus::end on the retired paint.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 480.0));
        let retired = Id::unique("retired-cancel");
        let rect = Rect::from_min_size(pos2(30.0, 30.0), vec2(250.0, 58.0));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(3.0), ..Default::default()
        }, |ui| {
            bp.focus.begin(ui, None, false);
            bp.focus.item(ui, retired, rect, screen, super::super::focus::Place::Page);
            bp.focus.end(&[retired], retired);
        });
        textures.finish(&mut out);
        assert_eq!(bp.focus.current, Some(retired));
        // Parent recovery consumes an inherited A and wins even if the
        // ordinary painter prefers the first unrelated card.
        let unrelated = Id::unique("other-parent-row");
        let mut restored = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(4.0), ..Default::default()
        }, |ui| {
            bp.focus.begin(ui, None, true);
            // A repeated headless paint of this frame reuses the observed
            // result; the first pass must actually consume the marker.
            let target = *restored.get_or_insert_with(|| take_preview_return(&mut bp, 41, PreviewParent::Manager, PREVIEW_LOGIN)
                .expect("one-shot marker survives retired paint"));
            assert_eq!(target, visit.opener());
            restore_preview_focus(&mut bp, target);
            // Use the same disabled recovery row painter as device_page;
            // manually registering the opener would hide a missing item.
            ui.disable();
            paint_passive_manager_preview_row(ui, &mut bp.focus, target, rect, "New collection", true, true, 1.0);
            assert!(bp.focus.exists(target), "the available opener must survive the disabled recovery paint");
            assert!(!bp.focus.take_press(), "stale A must not reopen preview");
            assert_eq!(bp.page(), visit.parent_page());
            bp.focus.item(ui, unrelated, rect.translate(vec2(0.0, 68.0)), screen,
                super::super::focus::Place::Page);
            bp.focus.end(&[unrelated], unrelated);
        });
        textures.finish(&mut out);
        assert_eq!(bp.focus.current, Some(visit.opener()));
        assert!(bp.focus.moved);
        assert_eq!(restored, Some(visit.opener()));
        assert_eq!(take_preview_return(&mut bp, 41, PreviewParent::Manager, PREVIEW_LOGIN), None);
        assert_eq!(serde_json::to_string(&bp.local_groups.shelf).unwrap(), snapshot);
    }

    #[test]
    fn manager_passive_preview_rows_register_only_available_recovery_controls() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 480.0));
        let rect = Rect::from_min_size(pos2(30.0, 30.0), vec2(250.0, 58.0));
        let mut focus = super::super::focus::Focus::default();
        for (n, (available, recovering)) in [(false, false), (true, false), (false, true), (true, true)]
            .into_iter().enumerate()
        {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(n as f64 + 1.0), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, true);
                if recovering { focus.pause_frame(); }
                ui.disable();
                for (i, (id, label)) in [(account_hidden_entry(41), "Hidden Games"),
                    (account_create_entry(41), "New collection")].into_iter().enumerate()
                {
                    paint_passive_manager_preview_row(ui, &mut focus, id, rect.translate(vec2(0.0, i as f32 * 68.0)),
                        label, available, recovering, 1.0);
                    assert_eq!(focus.exists(id), available && recovering);
                }
            });
            textures.finish(&mut out);
        }
    }


    #[test]
    fn w52_hidden_manager_return_restores_scroll_only_to_an_available_opener() {
        let mut bp = BigPicture::default();
        let visit = PreviewVisit::new(41, ACCOUNT_HIDDEN_DETAIL, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
        bp.open(visit.parent_page(), 1.0);
        for available in [true, false] {
            bp.scroller("page").pos = 437.5;
            assert!(open_bound_preview(&mut bp, visit, 2.0));
            bp.back(3.0);
            let marker = bp.local_groups.preview_return;
            assert_eq!(marker.and_then(|m| m.parent_scroll), Some(437.5f32.to_bits()));
            let returned = take_preview_return(&mut bp, 41, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
            assert_eq!(returned, visit.opener());
            let target = manager_preview_target(41, returned, true, available, false);
            bp.scroller("page").pos = 9.0;
            bp.scroller("page").target = 9.0;
            restore_preview_scroll(&mut bp, marker, target);
            let expected = if available { 437.5 } else { 9.0 };
            assert_eq!(bp.scroller("page").pos, expected);
            assert_eq!(bp.scroller("page").target, expected);
            assert!(take_preview_return(&mut bp, 41, PreviewParent::Manager, PREVIEW_LOGIN).is_none());
        }
    }

    // Native UI regression: run in a disposable demo profile, then feed a synthetic
    // logged-in library through the same root painter, buttons and child page as the shell.
    #[test]
    fn m36p_hidden_library_tab_exit_is_not_back() {
        const CHILD: &str = "AURORA_M36P_HIDDEN_TAB_FIXTURE";
        const DONE: &str = "M36P_HIDDEN_TAB_FIXTURE_OK";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let home = tempfile::tempdir().unwrap();
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", thread.name().unwrap(), "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("AURORA_ISOLATED_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] { cmd.env(key, home.path()); }
            let output = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains(DONE),
                "Hidden fixture {}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
            return;
        }
        m36p_hidden_tab_fixture();
        println!("{DONE}");
    }

    const M38C_HIDDEN_OWNER: u64 = 76561197960349943;

    // Stage the unpolled frame separately, as in the idle-picker regression.
    // SteamApp contains a BigPicture; neither it nor the second page for the
    // case should occupy an outer debug-stack return slot during real paint.
    #[inline(never)]
    fn m38c_hidden_frame<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    #[inline(never)]
    fn m38c_hidden_with<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Waker};
        let mut frame = m38c_hidden_frame(make, visit);
        assert!(frame.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }

    #[inline(never)]
    fn m36p_hidden_tab_fixture() {
        let profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        m38c_hidden_with(|| {
            eprintln!("M38C Hidden: entering SteamApp::new");
            crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(egui::Context::default()), None)
        }, |app| {
            eprintln!("M38C Hidden: SteamApp constructed");
            let mut commands = m38c_hidden_prepare_host(app, profile.path());
            m38c_hidden_cases(app);
            assert!(commands.try_recv().is_err());
        });
    }

    #[inline(never)]
    fn m38c_hidden_apply_epoch(state: &mut client::State, owner: u64, epoch: u64) {
        state.apply(&client::Event::LaunchEpoch { owner, epoch });
    }

    // Keep the State reset and synthetic provider events out of frame drawing.
    #[inline(never)]
    fn m38c_hidden_prepare_host(
        app: &mut crate::app::SteamApp,
        profile: &std::path::Path,
    ) -> tokio::sync::mpsc::UnboundedReceiver<client::Command> {
        use extensions::Extension;
        assert!(app.demo);
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx);
        app.state = client::State::default();
        app.local.steam_root = profile.to_path_buf();
        app.registry = extensions::Registry::default();
        app.demo = false;
        let login = client::Event::LoggedIn { steam_id: M38C_HIDDEN_OWNER, account: "synthetic".into() };
        app.state.apply(&login);
        m38c_hidden_apply_epoch(&mut app.state, M38C_HIDDEN_OWNER, 9);
        app.state.apply(&client::Event::Link(client::Link::Online));
        let mut provider = crate::builtin::library::Library::default();
        provider.load(&serde_json::json!({"hidden":[10],"collections_base":[M38C_HIDDEN_OWNER,{}],"collection_owner":M38C_HIDDEN_OWNER}).to_string());
        provider.on_event(&login, &mut extensions::Ctx::new(&app.state, &app.local, &ui::Theme::default(),
            1.0, &app.client, &mut app.registry, &mut Vec::new()));
        assert!(provider.managed_hidden(M38C_HIDDEN_OWNER, M38C_HIDDEN_OWNER).unwrap().contains(&10));
        // A parked list survives login, but is not evidence for this visit's read-only root.
        assert!(provider.managed_hidden_readonly(M38C_HIDDEN_OWNER, M38C_HIDDEN_OWNER).is_none());
        let loaded = client::Event::SteamCollections(Ok(vec![model::SteamCollection {
            id: "hidden".into(), name: String::new(), games: vec![10], dynamic: false,
        }]));
        provider.on_event(&loaded, &mut extensions::Ctx::new(&app.state, &app.local, &ui::Theme::default(),
            1.0, &app.client, &mut app.registry, &mut Vec::new()));
        assert_eq!(provider.managed_hidden_readonly(M38C_HIDDEN_OWNER, M38C_HIDDEN_OWNER), Some(&BTreeSet::from([10])));
        assert!(provider.managed_hidden_readonly(M38C_HIDDEN_OWNER, M38C_HIDDEN_OWNER + 1).is_none());
        app.registry.register(provider);
        while commands.try_recv().is_ok() {}
        commands
    }

    #[inline(never)]
    fn m38c_hidden_cases(app: &mut crate::app::SteamApp) {
        use crate::bigpicture::{SteamSkinFrameGuard, steam_skin_switch::ActiveSkin};
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;

        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts_with(&ctx, false);
        let mut textures = crate::test_textures::FrameTextures::default();
        let _skin = SteamSkinFrameGuard::enter(true);
        crate::bigpicture::steam_skin_switch::publish_active_skin(&ctx, ActiveSkin::SteamGameMode);

        let mut finished = 0;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || for (mode, scale) in [
                (ViewScalePreference::Auto { restore: 1.0 }, 1.42), (ViewScalePreference::Manual(1.5), 1.5),
            ] {
                for edge in 0..5 { // LB, RB, pointer, real B, stale login
                    m38c_hidden_with(|| {
                        eprintln!("M38C Hidden {lang:?} {scale} edge {edge}: entering BigPicture::default");
                        BigPicture::default()
                    }, |bp| {
                        eprintln!("M38C Hidden {lang:?} {scale} edge {edge}: page constructed");
                        m38c_hidden_case(&ctx, &mut textures, app, bp, lang, mode, scale, edge);
                    });
                    finished += 1;
                }
            });
        }
        assert_eq!(finished, 20, "every language, scale, and exit must finish a real page visit");
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn m38c_hidden_case(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        app: &mut crate::app::SteamApp, bp: &mut BigPicture, lang: i18n::Lang,
        mode: crate::bigpicture::system::display_ergonomics::ViewScalePreference, scale: f32, edge: usize,
    ) {
        use crate::bigpicture::{Tab, screens, steam_skin_switch::ActiveSkin};
        use crate::bigpicture::steam_ui::library::{self, CollectionKey, FilterScope, LibraryAction,
            LibraryCollectionCard, LibraryModel, LibraryTab};
        use crate::bigpicture::screens::library_search::{LibrarySortMode, SteamOsFilter};

        const OFFSET: f32 = 437.5;
        let root = Page::Tab(Tab::Library);
        let child = Page::DeviceCollections(M38C_HIDDEN_OWNER, Some(ACCOUNT_HIDDEN_DETAIL));
        let opener = library_hidden_root_id();
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.tab = Tab::Library;
        bp.steam_library_tab = LibraryTab::Collections;
        bp.page_focus_epoch = ctx.cumulative_frame_nr() + 1;
        bp.settings.set_accessibility_for_test(crate::bigpicture::system::accessibility::AccessibilityConfig {
            ui_view_scale: Some(mode), ui_text_scale_pct: if edge % 2 == 0 { 100 } else { 150 },
            ..Default::default()
        });
        // Supply only synthetic presentation records; no installed software,
        // thumbnails, account projection or network discovery is needed.
        let cards: Vec<_> = (0..8).map(|i| LibraryCollectionCard {
            key: CollectionKey::AccountStatic { owner: M38C_HIDDEN_OWNER, id: format!("fixture-{i}") },
            name: format!("Collection {i}"), count: 0, eligible_total: None, read_only_steam: true,
            collage_apps: vec![], typed_collage: vec![], typed_missing: 0,
        }).collect();
        let model = |bp: &BigPicture| std::sync::Arc::new(LibraryModel {
            filter_scope: Some(FilterScope { owner: M38C_HIDDEN_OWNER, visit: bp.page_since.to_bits(), epoch: bp.page_focus_epoch }),
            ready_only: false, shortcut_view: Default::default(), shortcut_revision: 1, import_scope: None,
            active_tab: bp.steam_library_tab, counts: Default::default(), sort_mode: LibrarySortMode::Title,
            explicit_search_sort: None, active_filter_count: 0, search_open: false, search_query: String::new(),
            deck_filter: Default::default(), steamos_filter: SteamOsFilter::All, controller_full_only: false,
            install_scope: LibraryInstallScope::All, selected_tags: Default::default(), gap16_facets: Default::default(),
            gap16_languages: vec![], available_tags: vec![], drilled_collection: None, typed_members: Default::default(),
            games: vec![], collections: cards.clone(), shortcuts: vec![], can_manage_local_collections: true,
            remote_play_notice: None, loading_library: false, offline_library_empty: false,
        });
        let view = Rect::from_min_max(pos2(0.0, 64.0), pos2(1920.0, 1028.0));
        let unrelated = Id::unique("m36p-unrelated-memory");
        bp.memory.insert(Page::Notifications.key(), unrelated);
        let mut paint = |bp: &mut BigPicture, events, lb, rb, covered, select_root| {
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 20.0;
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_max(
                egui::Pos2::ZERO, view.max)), time: Some(now), events, focused: true, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                if covered { ui.disable(); }
                bp.preferred = None;
                bp.focus.begin(ui, None, false);
                let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                    s: scale, view, pad: 24.0, now, x: false, y: false, lt: false, rt: false,
                    lb, rb, start: false, stick_scroll: 0.0 };
                if edge == 4 && rb && !covered {
                    let next = f.app.state.launch_epoch + 1;
                    m38c_hidden_apply_epoch(&mut f.app.state, M38C_HIDDEN_OWNER, next);
                }
                if select_root { screens::apply_library_action(bp, ui, &mut f, LibraryAction::SelectTab(LibraryTab::Collections)); }
                let top = view.top() - bp.scroller("page").pos;
                if bp.page() == child {
                    device_page(bp, ui, &mut f, top, M38C_HIDDEN_OWNER, Some(ACCOUNT_HIDDEN_DETAIL));
                } else {
                    let m = model(bp);
                    let (_, action) = library::draw(bp, ui, &mut f, top, &m);
                    if let Some(action) = action { screens::apply_library_action(bp, ui, &mut f, action); }
                }
            });
            textures.finish(&mut out);
            assert!(actions.is_empty());
        };
        let button = |pos, pressed| egui::Event::PointerButton { pos, pressed,
            button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
        bp.scroller("page").pos = OFFSET;
        bp.scroller("page").target = OFFSET;
        bp.focus.current = Some(opener);
        paint(bp, vec![], false, false, false, false);
        eprintln!("M38C Hidden {lang:?} {scale} edge {edge}: first root paint consumed");
        assert_eq!(bp.page(), root);
        assert!(bp.focus.exists(opener), "the real root must register Hidden(1)");
        let point = bp.focus.focused().expect("actual root opener geometry").0.center();
        assert!(view.contains(point));
        paint(bp, vec![egui::Event::PointerMoved(point), button(point,true)], false, false, false, false);
        paint(bp, vec![button(point,false)], false, false, false, false);
        assert_eq!(bp.page(), child, "the real root button must open the bound preview");
        let visit = bp.local_groups.preview_visit.unwrap();
        assert_eq!((visit.parent, visit.opener(), visit.parent_scroll),
            (PreviewParent::LibraryRoot, opener, Some(OFFSET.to_bits())));
        // Covered shoulder and unarmed release cannot switch the child.
        paint(bp, vec![], true, false, true, false);
        paint(bp, vec![button(point,false)], false, false, false, false);
        assert_eq!(bp.local_groups.preview_visit, Some(visit));
        assert_eq!(bp.page(), child);
        paint(bp, vec![], false, false, false, false);
        if edge == 4 {
            paint(bp, vec![], false, true, false, false);
            assert_eq!((bp.page(), bp.steam_library_tab), (root.clone(), LibraryTab::Collections));
            let safe = bp.local_groups.preview_return.expect("stale login returns to the safe rail");
            assert_eq!((safe.opener_kind, safe.parent_scroll), (None, None));
            assert_ne!(safe.login, visit.login);
            assert_ne!(bp.memory.get(&root.key()), Some(&opener));
            assert_eq!(bp.memory.get(&Page::Notifications.key()), Some(&unrelated));
            return;
        }
        if edge == 3 {
            bp.back(1.0 + ctx.cumulative_frame_nr() as f64 / 20.0);
            assert_eq!(bp.page(), root);
            assert_eq!(bp.local_groups.preview_return, Some(PreviewReturn::from_visit(visit)));
            bp.scroller("page").pos = 0.0;
            bp.scroller("page").target = 0.0;
            paint(bp, vec![], false, false, false, false);
            assert_eq!(bp.focus.current, Some(opener));
            assert_eq!(bp.scroller("page").pos, OFFSET);
            assert_eq!(bp.scroller("page").target, OFFSET);
            assert!(bp.local_groups.preview_return.is_none());
            assert!(!bp.memory.contains_key(&root.key()));
            return;
        }
        let target = if edge == 1 { LibraryTab::NonSteam } else { LibraryTab::Favorites };
        if edge == 2 {
            bp.focus.current = Some(target.id());
            paint(bp, vec![], false, false, false, false);
            let pill = bp.focus.focused().expect("real neighbor tab rectangle").0.center();
            paint(bp, vec![egui::Event::PointerMoved(pill), button(pill,true)], false, false, false, false);
            assert_eq!(bp.page(), child, "down does not commit a tab change");
            paint(bp, vec![button(pill,false)], false, false, false, false);
        } else {
            paint(bp, vec![], edge == 0, edge == 1, false, false);
        }
        assert_eq!((bp.page(), bp.steam_library_tab), (root.clone(), target));
        assert!(bp.local_groups.preview_visit.is_none() && bp.local_groups.preview_return.is_none());
        assert_ne!(bp.memory.get(&root.key()), Some(&opener));
        assert_ne!(bp.focus.current, Some(opener));
        assert_ne!(bp.preferred, Some(opener));
        assert_eq!(bp.memory.get(&Page::Notifications.key()), Some(&unrelated));
        paint(bp, vec![], false, false, false, false);
        assert!(!bp.focus.exists(opener), "the neighbor must not register the old opener");
        paint(bp, vec![], false, false, false, true);
        assert_eq!(bp.steam_library_tab, LibraryTab::Collections);
        assert_eq!(bp.focus.current, Some(LibraryTab::Collections.id()));
        assert_eq!(bp.scroller("page").pos, 0.);
        assert_eq!(bp.scroller("page").target, 0.);
        assert!(bp.local_groups.library_preview_recovery.is_none(), "a fresh root frame is not a return frame");
    }

    #[test]
    fn w52_hidden_root_return_preserves_only_the_exact_scoped_scroll() {
        let mut bp = BigPicture::default();
        bp.tab = super::super::Tab::Library;
        bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
        let mut visit = PreviewVisit::new(41,ACCOUNT_HIDDEN_DETAIL,PreviewParent::LibraryRoot,PREVIEW_LOGIN).unwrap();
        visit.parent_scroll=Some(437.5f32.to_bits());
        let opener = visit.opener();
        let tab = super::super::steam_ui::library::LibraryTab::Collections.id();
        assert!(open_bound_preview(&mut bp,visit,1.0));
        bp.back(2.0);
        let marker = bp.local_groups.preview_return;
        assert_eq!(marker,Some(PreviewReturn::from_visit(visit)));
        bp.scroller("page").pos=9.0;
        let target=take_preview_return(&mut bp,41,PreviewParent::LibraryRoot,PREVIEW_LOGIN).unwrap();
        assert_eq!(target,opener);
        restore_preview_scroll(&mut bp,marker,target);
        assert_eq!(bp.scroller("page").pos,437.5);
        assert_eq!(bp.scroller("page").target,437.5);
        assert!(take_preview_return(&mut bp,41,PreviewParent::LibraryRoot,PREVIEW_LOGIN).is_none());

        assert!(open_bound_preview(&mut bp,visit,3.0));
        bp.back(4.0);
        let marker=bp.local_groups.preview_return;
        bp.memory.insert(visit.parent_page().key(),Id::unique("unrelated"));
        let target=take_preview_return(&mut bp,41,PreviewParent::LibraryRoot,PREVIEW_LOGIN).unwrap();
        assert_eq!(target,tab);
        bp.scroller("page").pos=0.0;
        restore_preview_scroll(&mut bp,marker,target);
        assert_eq!(bp.scroller("page").pos,0.0);

        assert!(open_bound_preview(&mut bp,visit,5.0));
        bp.back(6.0);
        assert!(take_preview_return(&mut bp,42,PreviewParent::LibraryRoot,PREVIEW_LOGIN).is_none());
        assert!(take_preview_return(&mut bp,41,PreviewParent::LibraryRoot,PREVIEW_LOGIN).is_none());
        assert!(bp.local_groups.preview_return.is_none());
    }

    #[test]
    fn collection_root_return_falls_back_only_when_exact_anchor_is_lost() {
        let mut bp = BigPicture::default();
        bp.tab = super::super::Tab::Library;
        bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
        let visit = PreviewVisit::new(41, ACCOUNT_HIDDEN_DETAIL, PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap();
        let tab = super::super::steam_ui::library::LibraryTab::Collections.id();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 480.0));
        // A painted/registered fallback remains real, not merely an ID.
        for (n, registered) in [tab, visit.opener()].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(n as f64 + 0.1), ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                bp.focus.item(ui, registered, Rect::from_min_size(pos2(30.0, 30.0), vec2(250.0, 58.0)),
                    screen, super::super::focus::Place::Page);
                finish_library_preview_focus(&mut bp, visit.opener());
                assert_eq!(bp.focus.current, Some(registered));
            });
            textures.finish(&mut out);
        }
        assert!(open_bound_preview(&mut bp, visit, 1.0));
        bp.back(2.0);
        bp.memory.insert(visit.parent_page().key(), Id::unique("unrelated-card"));
        assert_eq!(take_preview_return(&mut bp, 41, PreviewParent::LibraryRoot, PREVIEW_LOGIN), Some(tab));
        assert_eq!(take_preview_return(&mut bp, 41, PreviewParent::LibraryRoot, PREVIEW_LOGIN), None);
        assert!(open_bound_preview(&mut bp, visit, 3.0));
        bp.back(4.0);
        assert_eq!(take_preview_return(&mut bp, 42, PreviewParent::LibraryRoot, PREVIEW_LOGIN), None);
        assert!(!bp.memory.contains_key(&visit.parent_page().key()));
        assert_eq!(take_preview_return(&mut bp, 41, PreviewParent::LibraryRoot, PREVIEW_LOGIN), None,
            "another account must not retain the old return");
    }

    #[test]
    fn collection_return_is_retired_by_later_navigation_and_reset() {
        let mut bp = BigPicture::default();
        let visit = PreviewVisit::new(41, ACCOUNT_HIDDEN_DETAIL, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
        bp.open(visit.parent_page(), 1.0);
        assert!(open_bound_preview(&mut bp, visit, 2.0));
        bp.back(3.0);
        assert!(bp.local_groups.preview_return.is_some());
        bp.open(Page::Notifications, 4.0);
        assert!(bp.local_groups.preview_return.is_none());
        bp.back(5.0);
        assert_eq!(take_preview_return(&mut bp, 41, PreviewParent::Manager, PREVIEW_LOGIN), None);
        assert!(open_bound_preview(&mut bp, visit, 6.0));
        bp.back(7.0);
        assert!(bp.local_groups.preview_return.is_some());
        reset(&mut bp);
        assert!(bp.local_groups.preview_return.is_none());
        assert!(!bp.memory.contains_key(&visit.parent_page().key()));
        assert!(bp.focus.current.is_none());
    }

    #[test]
    fn nested_preview_requires_bound_source_and_exact_opener() {
        let mut bp = BigPicture::default();
        let parent = Page::DeviceCollections(41, None);
        let fallback = Id::unique(("device-back", 41u64, None::<usize>));
        bp.open(parent.clone(), 1.0);
        for kind in [ACCOUNT_HIDDEN_DETAIL, ACCOUNT_CREATE_PREVIEW] {
            let visit = PreviewVisit::new(41, kind, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
            let wrong = PreviewVisit::new(42, kind, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
            assert!(!open_bound_preview(&mut bp, wrong, 2.0));
            open_device_group(&mut bp, 41, kind, wrong.opener(), 2.0, PREVIEW_LOGIN);
            assert_eq!(bp.page(), parent, "another account's opener cannot navigate");
            open_device_group(&mut bp, 41, kind, visit.opener(), 3.0, PREVIEW_LOGIN);
            assert!(preview_has_parent(&bp, 41, kind));
            bp.memory.insert(parent.key(), wrong.opener());
            assert!(!preview_has_parent(&bp, 41, kind));
            invalid_preview_back(&mut bp, 41, 4.0, PREVIEW_LOGIN);
            assert_eq!(bp.page(), parent);
            assert_eq!(bp.focus.current, Some(fallback));
            assert!(bp.local_groups.preview_visit.is_none());
            bp.open(visit.child_page(), 5.0);
            bp.memory.insert(parent.key(), visit.opener());
            assert!(!preview_has_parent(&bp, 41, kind), "no bound visit after return");
            invalid_preview_back(&mut bp, 41, 6.0, PREVIEW_LOGIN);
            assert_eq!(bp.focus.current, Some(fallback));
        }
        assert!(PreviewVisit::new(0, ACCOUNT_HIDDEN_DETAIL, PreviewParent::Manager, PREVIEW_LOGIN).is_none());
        open_device_group(&mut bp, 0, ACCOUNT_CREATE_PREVIEW, account_create_entry(0), 7.0, PREVIEW_LOGIN);
        assert_eq!(bp.page(), parent, "reserved invalid owner must not fall through to archive");
        assert!(PreviewVisit::new(41, 0, PreviewParent::Manager, PREVIEW_LOGIN).is_none());
    }

    #[test]
    fn collection_preview_reset_removes_only_the_active_visit_openers() {
        let mut bp = BigPicture::default();
        let visit = PreviewVisit::new(41, ACCOUNT_CREATE_PREVIEW, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
        let parent = visit.parent_page();
        let child = visit.child_page();
        let other = Page::Tab(super::super::Tab::Home).key();
        let other_id = Id::unique("ordinary-home-focus");
        bp.open(parent.clone(), 1.0);
        bp.memory.insert(other.clone(), other_id);
        assert!(open_bound_preview(&mut bp, visit, 2.0));
        bp.memory.insert(child.key(), Id::unique("old-cancel"));
        assert!(!bp.local_groups.preview_input.begin(1, false));
        bp.focus.current = Some(visit.opener());
        bp.preferred = Some(visit.opener());
        reset(&mut bp);
        assert!(bp.local_groups.preview_visit.is_none());
        assert!(!bp.local_groups.preview_input.begin(1, false));
        assert!(!bp.memory.contains_key(&parent.key()));
        assert!(!bp.memory.contains_key(&child.key()));
        assert_eq!(bp.memory.get(&other), Some(&other_id));
        assert!(bp.focus.current.is_none() && bp.preferred.is_none());
        assert!(bp.stack.is_empty());
    }

    #[test]
    fn direct_collection_preview_requires_root_and_its_exact_opening_anchor() {
        let mut bp = BigPicture::default();
        bp.tab = super::super::Tab::Library;
        bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
        let root = Page::Tab(super::super::Tab::Library);
        for kind in [ACCOUNT_HIDDEN_DETAIL, ACCOUNT_CREATE_PREVIEW] {
            let visit = PreviewVisit::new(41, kind, PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap();
            let opener = visit.opener();
            bp.open(visit.child_page(), 1.0);
            bp.memory.insert(root.key(), opener);
            assert!(!preview_has_parent(&bp, 41, kind), "memory alone cannot start a visit");
            invalid_preview_back(&mut bp, 41, 2.0, PREVIEW_LOGIN);
            assert_eq!(bp.page(), root);
            assert_eq!(bp.focus.current, Some(super::super::steam_ui::library::LibraryTab::Collections.id()));
            assert!(open_bound_preview(&mut bp, visit, 3.0));
            assert!(preview_has_parent(&bp, 41, kind));
            assert!(!preview_has_parent(&bp, 42, kind));
            bp.back(4.0);
            assert_eq!(bp.page(), root);
            assert_eq!(bp.focus.current, Some(opener));
            assert!(bp.local_groups.preview_visit.is_none(), "Back retires visit");
            bp.open(visit.child_page(), 5.0);
            assert!(!preview_has_parent(&bp, 41, kind), "replay cannot borrow the earlier opener");
            invalid_preview_back(&mut bp, 41, 6.0, PREVIEW_LOGIN);
            bp.memory.remove(&root.key());
            bp.focus.current = None;
        }
    }

    #[test]
    fn w51_collection_keyboard_back_preserves_source_draft_and_parent() {
        let mut bp = BigPicture::default();
        bp.tab = super::super::Tab::Library;
        bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
        let visit = PreviewVisit::new(41, ACCOUNT_CREATE_PREVIEW, PreviewParent::LibraryRoot, PREVIEW_LOGIN).unwrap();
        assert!(open_bound_preview(&mut bp, visit, 1.0));
        let mut editor = AccountCreateEditor::new(41, bp.page_focus_epoch);
        editor.keyboard = Some(CreateField::Filter);
        editor.name = "draft".into();
        editor.filter = "search".into();
        editor.page = 3;
        editor.selected.insert(Member::Steam(77));
        let field = editor.field_id(CreateField::Filter);
        bp.local_groups.create_editor = Some(editor);
        assert!(account_create_keyboard_open(&bp));
        bp.back(2.0);
        assert_eq!(bp.page(), visit.child_page());
        assert!(!account_create_keyboard_open(&bp));
        let editor = bp.local_groups.create_editor.as_ref().unwrap();
        assert_eq!(editor.rearm_target(Id::new("cancel")), field);
        assert_eq!(bp.focus.current, Some(field));
        assert_eq!(editor.page, 3);
        assert_eq!(editor.name, "draft");
        assert_eq!(editor.filter, "search");
        assert!(editor.selected.contains(&Member::Steam(77)));
        bp.back(3.0);
        assert_eq!(bp.page(), visit.parent_page());
        assert_eq!(bp.focus.current, Some(visit.opener()));
        assert!(bp.local_groups.create_editor.is_none());
        assert!(!close_account_create_keyboard(&mut bp));
    }

    #[test]
    fn collection_create_preview_layout_respects_cancel_target_and_bounds() {
        for (width, height) in [(220.0, 160.0), (640.0, 360.0), (1280.0, 720.0)] {
            let view = Rect::from_min_size(pos2(17.0, 31.0), vec2(width, height));
            for scale in [0.5, 1.0, 1.42, 2.0] {
                let [card, title, name, disabled, cancel] = create_preview_layout(view, scale).unwrap();
                assert!(view.contains_rect(card));
                for rect in [title, name, disabled, cancel] { assert!(card.contains_rect(rect)); }
                assert!(cancel.width() >= 44.0 && cancel.height() >= 44.0);
                assert!(title.bottom() < name.top() && name.bottom() < disabled.top() && disabled.bottom() < cancel.top());
            }
        }
        assert!(create_preview_layout(Rect::ZERO, 1.0).is_none());
        assert!(create_preview_layout(Rect::EVERYTHING, 1.0).is_none());
    }

    #[test]
    fn hidden_preview_uses_only_explicit_members_and_matching_app_metadata() {
        let mut state = client::State::default();
        state.apps = Some([
            (7, model::OwnedApp { app_id: 7, name: "Visible title".into(), ..Default::default() }),
            (8, model::OwnedApp { app_id: 8, name: "Not hidden".into(), ..Default::default() }),
            (9, model::OwnedApp { app_id: 98, name: "Wrong app metadata".into(), ..Default::default() }),
            (11, model::OwnedApp { app_id: 11, name: "Spoof\u{202e}7".into(), ..Default::default() }),
        ].into_iter().collect());
        let hidden = BTreeSet::from([0, 7, 9, 11]);
        let rows = account_hidden_rows(&state, &hidden);
        assert_eq!(rows.len(), 3);
        assert!(rows.contains(&(7, "Visible title".into())));
        assert!(rows.contains(&(9, t!("App {id}", id = 9))));
        assert!(rows.contains(&(11, t!("App {id}", id = 11))));
        assert_eq!(hidden, BTreeSet::from([0, 7, 9, 11]));
        let projected = account_hidden_readonly_rows(&state, 41, &hidden);
        assert_eq!(projected.len(), rows.len());
        assert!(projected.iter().all(|row| row.history == hidden_preview::History::Unknown));
    }

    #[test]
    fn w52_hidden_cold_bind_and_same_account_relogin_cannot_reuse_the_opener() {
        let mut bp = BigPicture::default();
        let owner = 41;
        let visit = PreviewVisit::new(owner, ACCOUNT_HIDDEN_DETAIL, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
        let new_login = PreviewLogin { launch: PREVIEW_LOGIN.launch + 1, ..PREVIEW_LOGIN };
        let new_ui_login = PreviewLogin { ui: PREVIEW_LOGIN.ui + 1, ..PREVIEW_LOGIN };
        let parent = visit.parent_page();
        bp.open(parent.clone(), 1.0);
        assert_eq!(bp.local_groups.owner, 0);
        assert!(open_bound_preview(&mut bp, visit, 2.0));
        assert_eq!(bp.local_groups.owner, owner);
        bp.local_groups.rebind_shelf_owner(owner); // lazy cache bind, not a shelf read
        assert!(bp.local_groups.shelf.is_none());
        assert!(preview_has_login_parent(&bp, owner, ACCOUNT_HIDDEN_DETAIL, PREVIEW_LOGIN));
        assert!(!preview_has_login_parent(&bp, owner, ACCOUNT_HIDDEN_DETAIL, new_login));
        assert!(!preview_has_login_parent(&bp, owner, ACCOUNT_HIDDEN_DETAIL, new_ui_login));
        bp.back(3.0);
        assert_eq!(bp.page(), parent);
        assert_eq!(bp.focus.current, Some(visit.opener()));
        bp.preferred = Some(visit.opener());
        assert_eq!(take_preview_return(&mut bp, owner, PreviewParent::Manager, new_login), None);
        assert!(bp.focus.current.is_none() && bp.preferred.is_none());
        assert!(!bp.memory.contains_key(&parent.key()));
        assert_eq!(take_preview_return(&mut bp, owner, PreviewParent::Manager, PREVIEW_LOGIN), None);
    }

    #[test]
    fn w52_manager_hidden_unavailable_returns_to_live_rail_without_replaying_input() {
        let mut bp = BigPicture::default();
        let owner = 41;
        let visit = PreviewVisit::new(owner, ACCOUNT_HIDDEN_DETAIL, PreviewParent::Manager, PREVIEW_LOGIN).unwrap();
        bp.open(visit.parent_page(), 1.0);
        assert!(open_bound_preview(&mut bp, visit, 2.0));
        bp.back(3.0);
        let tab = super::super::steam_ui::library::LibraryTab::Collections.id();
        let old_inline = Id::unique(("device-back", owner, None::<usize>));
        assert_eq!(manager_preview_target(owner, visit.opener(), true, true, true), visit.opener());
        assert_eq!(manager_preview_target(owner, visit.opener(), false, false, true), old_inline);
        assert_eq!(manager_preview_target(owner, old_inline, true, true, true), tab);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0));
        let rail = Rect::from_min_size(pos2(400.0, 50.0), vec2(100.0, 44.0));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(4.0), focused: true, ..Default::default()
        }, |ui| {
            let target = take_manager_preview_return(&mut bp, ui, owner, PREVIEW_LOGIN).unwrap();
            assert_eq!(target, visit.opener());
            // A second layout pass must take the same recovery path, not
            // make the archive/tabs interactive again on the child's edge.
            assert_eq!(take_manager_preview_return(&mut bp, ui, owner, PREVIEW_LOGIN), Some(target));
            let safe = manager_preview_target(owner, target, true, false, true);
            assert_eq!(safe, tab);
            restore_preview_focus(&mut bp, safe);
            assert!(!bp.focus.end(&[account_create_entry(owner)], tab));
        });
        textures.finish(&mut out);
        assert!(bp.local_groups.preview_return.is_none());
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(5.0), focused: true, ..Default::default()
        }, |ui| {
            assert_eq!(take_manager_preview_return(&mut bp, ui, owner, PREVIEW_LOGIN), None);
            bp.focus.begin(ui, None, true);
            let hit = bp.focus.item(ui, tab, rail, screen, super::super::focus::Place::Page);
            assert!(hit.focused && !hit.activated);
            assert!(bp.focus.exists(tab));
            assert!(!bp.focus.exists(old_inline));
        });
        textures.finish(&mut out);
    }


    #[test]
    fn m49c_rename_cancel_refresh_does_not_lose_the_observed_return() {
        let before: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":4,"ids":[11,73,14],"groups":[{"name":"Left","games":[]},{"name":"Original","games":[]},{"name":"Right","games":[]}]}"#
        ).unwrap();
        let mut local = Local { owner: 41, shelf: Some(before.clone()), ..Default::default() };
        let visit = MembershipVisit { owner: 41, login: 5, subject: EditSubject::Steam(7), visit: 8 };
        assert!(!local.bind_edit_visit(visit));
        assert!(local.begin_rename(41, visit.visit, 73, "Original"));
        local.draft = "Duplicate".into();
        // Simulate actual Back: no live Shelf mutation or original edit ticket.
        assert!(local.cancel());
        assert_eq!(local.shelf.as_ref(), Some(&before));
        assert!(local.draft.is_empty() && local.rename_editor.is_none());
        assert!(matches!(local.submit_rename(41, visit.visit, 73, "Duplicate"), RenameStep::Rejected(Error::Stale)));
        let return_to = GroupReturn::Around(73, vec![11, 73, 14]);
        assert_eq!(local.reveal_group, Some(return_to.clone()));
        local.shelf = None; // failed async read, not an empty result
        assert_eq!(local.take_compact_group_return(true), None);
        assert_eq!(local.reveal_group, Some(return_to.clone()));
        assert_eq!(local.recover_group_frame(10, false, []), None);

        let after: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":5,"ids":[91,14,73,11],"groups":[{"name":"Duplicate","games":[]},{"name":"Right","games":[]},{"name":"Ｄｕｐｌｉｃａｔｅ","games":[]},{"name":"Left","games":[]}]}"#
        ).unwrap();
        local.shelf = Some(after.clone());
        assert_eq!(local.take_compact_group_return(false), None);
        assert_eq!(local.recover_group_frame(11, true, [91,14,73,11]), Some(Some(73)));
        // Same cumulative frame re-layout after an asynchronous replacement:
        // follow the observed neighbor, not the new occupant or name.
        assert_eq!(local.recover_group_frame(11, false, [91,14,11]), Some(Some(14)));
        assert_eq!(local.recover_group_frame(11, false, [91,11]), Some(Some(11)));
        assert_eq!(local.recover_group_frame(11, false, [91]), Some(None));
        local.repark_group_frame(11);
        assert_eq!(local.reveal_group, Some(return_to));
        local.shelf = None;
        assert_eq!(local.take_compact_group_return(true), None);
        local.shelf = Some(after.clone());
        assert_eq!(local.take_compact_group_return(true), Some(Some(73)));
        assert_eq!(local.take_compact_group_return(true), None);
        assert_eq!(local.recover_group_frame(12, true, [91,14,73,11]), None);
        assert_eq!(local.shelf.as_ref(), Some(&after));

        // A genuine empty Shelf differs from a failed read, so fallback is
        // consumed exactly once when a verified empty projection arrives.
        local.reveal_group = Some(GroupReturn::Group(73));
        local.shelf = Some(serde_json::from_str(r#"{"owner":41,"generation":6,"ids":[],"groups":[]}"#).unwrap());
        assert_eq!(local.take_compact_group_return(true), Some(None));
        assert_eq!(local.take_compact_group_return(true), None);

        // Duplicate display names are not a stable identity. This checks the
        // actual read-only local normalizer and refuses ambiguous name lookup.
        let same: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":7,"ids":[73,91],"groups":[{"name":"Duplicate Name","games":[]},{"name":"duplicate  name","games":[]}]}"#
        ).unwrap();
        assert_eq!(matching_shelf(&same,"　DUPLICATE name　"), Err(Error::Duplicate));
        assert_eq!(GroupReturn::Group(73).resolve([91,73]), Some(73));

        for scale in [1.0, 1.42, 1.5] {
            let clip=Rect::from_min_max(pos2(0.0, 100.0),pos2(800.0, 500.0));
            let mut scroll=super::super::focus::Scroller::default();
            scroll.pos=730.0; scroll.target=730.0;
            let tile=Rect::from_min_size(pos2(20.0,100.0),vec2(185.0*scale,185.0*scale));
            reveal_returned_tile(&mut scroll,tile,clip);
            assert_eq!(scroll.target,730.0); // unchanged visible return
            let clipped=tile.translate(vec2(0.0, clip.bottom()-tile.bottom()+35.0));
            reveal_returned_tile(&mut scroll,clipped,clip);
            assert_eq!(scroll.target,765.0); // follow only the currently resolved tile
        }
    }


    #[test]
    fn m52d_cancel_return_reparks_if_the_same_frame_loses_its_presentation() {
        let shelf: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":8,"ids":[11,73,14],"groups":[{"name":"Left","games":[]},{"name":"Original","games":[]},{"name":"Same Name","games":[]}]}"#
        ).unwrap();
        let visit = MembershipVisit { owner: 41, login: 5, subject: EditSubject::Steam(7), visit: 8 };
        for mode in [Mode::Options(73), Mode::Rules(73), Mode::Rename(73), Mode::Delete(73)] {
            let mut local = Local { owner: 41, mode, shelf: Some(shelf.clone()), ..Default::default() };
            assert!(!local.bind_edit_visit(visit));
            local.draft = "Same Name".into();
            assert!(local.cancel());
            assert_eq!(local.shelf.as_ref(), Some(&shelf));
            assert!(local.draft.is_empty());
            assert_eq!(local.recover_group_visible_frame(10, true, true, [91,14,73,11]), Some(Some(73)));

            // Repeated discarded/covered pass may see a different projection.
            // Neither its empty list nor its stale same-name card can seize
            // focus; preserve the original observed order for a fresh paint.
            assert_eq!(local.recover_group_visible_frame(10, false, false, [91,14]), None);
            assert_eq!(local.reveal_group, Some(GroupReturn::Around(73, vec![11,73,14])));
            assert_eq!(local.recover_group_visible_frame(11, false, false, []), None);
            assert_eq!(local.recover_group_visible_frame(12, true, false, [91,73,14,11]), None);
            assert_eq!(local.recover_group_visible_frame(13, true, true, [91,73,14,11]), Some(Some(73)));

            // Same-frame currently valid reflow keeps the existing positive
            // behavior even while scroll is settling. A lost target chooses
            // the prior neighbor, not the new same-name/ordinal card.
            assert_eq!(local.recover_group_visible_frame(13, true, false, [91,14,11]), Some(Some(14)));
            assert_eq!(local.recover_group_visible_frame(13, false, false, []), None);
            assert_eq!(local.recover_group_visible_frame(14, true, true, [91,99]), Some(None));
            assert_eq!(local.recover_group_visible_frame(15, true, true, [73,91]), None);

            // A new login/visit cannot inherit even an unspent return.
            local.mode = mode;
            assert!(local.cancel());
            assert_eq!(local.recover_group_visible_frame(20, false, false, []), None);
            assert!(local.bind_edit_visit(MembershipVisit { login: 6, ..visit }));
            assert_eq!(local.recover_group_visible_frame(21, true, true, [73,14]), None);
            assert_eq!(local.shelf.as_ref(), Some(&shelf));
        }
    }

    #[test]
    fn m49c_uncertain_rename_receipt_name_field_is_not_an_empty_action() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(600.0,350.0));
        let field=Rect::from_min_size(pos2(20.0,30.0),vec2(500.0,60.0));
        let id=Id::new("receipt-field");
        for (pending, keyboard, expected) in [(false,false,true),(true,false,false),
            (false,true,false),(true,true,false)] {
            let mut focus=super::super::focus::Focus::default();
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                focus.begin(ui,None,false);
                let hit=collection_editor_field_interactive(screen,field,keyboard,pending)
                    .then(||focus.item(ui,id,field,screen,super::super::focus::Place::Page));
                assert_eq!(hit.is_some(),expected);
                assert_eq!(focus.exists(id),expected);
            });
            textures.finish(&mut out);
        }
        assert!(!collection_editor_field_interactive(screen,field.translate(vec2(0.0,400.0)),false,false));
    }

    #[test]
    fn w52_confirmed_rename_removal_returns_only_to_the_observed_neighbor() {
        let after_rename: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":5,"ids":[11,73,14],"groups":[{"name":"Left","games":[]},{"name":"Renamed","games":[]},{"name":"Weekend set","games":[]}]}"#,
        ).unwrap();
        let mut local = Local {
            owner: 41, mode: Mode::Rename(73), shelf: Some(after_rename), ..Default::default()
        };
        local.finish_confirmed_rename(73);
        assert_eq!(local.mode, Mode::Browse);
        assert_eq!(local.take_group_return(false, [11, 93, 14]), None);
        // The concurrent update replaced the position by a new group. The
        // following observed key wins even though it moved to another slot.
        assert_eq!(local.take_group_return(true, [14, 93, 11]), Some(Some(14)));
        assert_eq!(local.take_group_return(true, [93]), None);
        local.finish_confirmed_rename(73);
        assert_eq!(local.take_group_return(true, [93]), Some(None));
        let shelf = local.shelf.as_ref().unwrap();
        assert_eq!(matching_shelf(shelf, "  wEeKeNd   set  "), Ok(Some(2)));
    }

    #[test]
    fn m29p_rename_successor_return_and_back_require_a_new_review() {
        let before: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":4,"ids":[11,12,14],"groups":[{"name":"Left","games":[]},{"name":"Original","games":[]},{"name":"Right","games":[]}]}"#,
        ).unwrap();
        let later: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":6,"ids":[14,12,11],"groups":[{"name":"Right","games":[]},{"name":"Later","games":[]},{"name":"Left","games":[]}]}"#,
        ).unwrap();
        let mut bp = BigPicture::default();
        let parent = Page::LocalCollections(41, 7);
        bp.open(parent.clone(), 1.0);
        bp.local_groups = Local { owner: 41, shelf: Some(before), ..Default::default() };
        let visit = bp.page_focus_epoch;
        assert!(bp.local_groups.begin_rename(41, visit, 12, "Original"));
        bp.local_groups.draft = "Old request".into();
        let previous = bp.local_groups.rename_editor.as_ref().unwrap().target;

        // Exercise the editor return after the client observed a strict
        // successor. Browse can re-open only the observed surviving key.
        let return_to = GroupReturn::from_observed_shelf(12, Some(&later));
        bp.local_groups.shelf = Some(later.clone());
        bp.local_groups.finish_rename_return(return_to);
        assert_eq!(bp.local_groups.mode, Mode::Browse);
        assert!(bp.local_groups.draft.is_empty());
        assert_eq!(bp.local_groups.take_group_return(true, [14, 12, 11]), Some(Some(12)));
        assert!(matches!(bp.local_groups.submit_rename(41, visit, 12, "Old request"),
            RenameStep::Rejected(Error::Stale)));
        assert!(bp.local_groups.begin_rename(41, visit, 12, &later.groups()[1].name));
        assert_eq!(bp.local_groups.draft, "Later");
        assert_ne!(bp.local_groups.rename_editor.as_ref().unwrap().target, previous);

        // The actual native B/Back consumes the editor without writing or
        // leaving the route. Delayed callbacks cannot submit the old draft.
        bp.back(2.0);
        assert_eq!(bp.page(), parent);
        assert_eq!(bp.local_groups.shelf.as_ref(), Some(&later));
        assert!(bp.local_groups.rename_editor.is_none());
        assert!(matches!(bp.local_groups.submit_rename(41, visit, 12, "Old request"),
            RenameStep::Rejected(Error::Stale)));
    }

    #[test]
    fn w52_hidden_readonly_details_back_then_exact_manager_or_library_root() {
        for parent in [PreviewParent::Manager, PreviewParent::LibraryRoot] {
            let mut bp = BigPicture::default();
            bp.skin.set_skin(super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.tab = super::super::Tab::Library;
            bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
            let mut requested = PreviewVisit::new(41, ACCOUNT_HIDDEN_DETAIL, parent, PREVIEW_LOGIN).unwrap();
            if parent == PreviewParent::Manager { bp.open(requested.parent_page(), 1.0); }
            bp.scroller("page").pos = 437.5;
            if parent == PreviewParent::LibraryRoot {
                // Match open_library_preview, which captures the Library scroll before opening.
                requested.parent_scroll = Some(437.5f32.to_bits());
            }
            assert!(open_bound_preview(&mut bp, requested, 2.0));
            // open_bound_preview captures Manager scroll and installs the visit
            // after arrive(). The real painter binds that installed scope, not
            // the pre-open request (which has no Manager scroll witness).
            let visit = bp.local_groups.preview_visit.expect("bound hidden visit");
            assert_eq!(visit.owner, requested.owner);
            assert_eq!(visit.kind, requested.kind);
            assert_eq!(visit.parent, requested.parent);
            assert_eq!(visit.login, requested.login);
            assert_eq!(visit.parent_scroll, Some(437.5f32.to_bits()));
            assert!(preview_has_login_parent(&bp, visit.owner, visit.kind, visit.login));
            let scope = hidden_preview::Scope::new(visit, bp.page_focus_epoch);
            bp.local_groups.hidden_preview.open_fixture(scope, 7);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            bp.back(2.5); // through the true native page stack input owner
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            assert!(close_hidden_readonly_detail(&mut bp));
            assert_eq!(bp.page(), visit.child_page());
            assert!(!bp.local_groups.hidden_preview.detail_open());
            assert_eq!(bp.local_groups.preview_visit, Some(visit));
            assert_eq!(scope, hidden_preview::Scope::new(visit, bp.page_focus_epoch));
            bp.back(3.0);
            assert_eq!(bp.page(), visit.parent_page());
            assert_eq!(bp.focus.current, Some(visit.opener()));
            assert_eq!(bp.local_groups.preview_return, Some(PreviewReturn::from_visit(visit)));
            assert_eq!(take_preview_return(&mut bp, visit.owner, parent, visit.login), Some(visit.opener()));
            assert_eq!(take_preview_return(&mut bp, visit.owner, parent, visit.login), None);
        }
    }

    #[test]
    fn w52_hidden_readonly_detail_rejects_stale_scope_and_returns_safely() {
        for parent in [PreviewParent::Manager, PreviewParent::LibraryRoot] {
            let mut bp = BigPicture::default();
            bp.skin.set_skin(super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.tab = super::super::Tab::Library;
            bp.steam_library_tab = super::super::steam_ui::library::LibraryTab::Collections;
            let requested = PreviewVisit::new(41, ACCOUNT_HIDDEN_DETAIL, parent, PREVIEW_LOGIN).unwrap();
            if parent == PreviewParent::Manager { bp.open(requested.parent_page(), 1.0); }
            assert!(open_bound_preview(&mut bp, requested, 2.0));
            let visit = bp.local_groups.preview_visit.unwrap();
            let stale_login = PreviewLogin { ui: visit.login.ui + 1, ..visit.login };
            let stale = PreviewVisit { login: stale_login, ..visit };
            bp.local_groups.hidden_preview.open_fixture(hidden_preview::Scope::new(stale, bp.page_focus_epoch), 7);
            assert!(!close_hidden_readonly_detail(&mut bp), "old login cannot swallow current Back");

            // Lose the exact opener as well. The stale detail should not
            // consume Back, and the returned parent must resolve to its safe
            // root control rather than borrowing an unrelated card.
            bp.memory.insert(visit.parent_page().key(), Id::unique("unrelated-hidden-return"));
            bp.back(3.0);
            assert_eq!(bp.page(), visit.parent_page());
            let marker = PreviewReturn::from_visit(visit);
            assert_eq!(take_preview_return(&mut bp, visit.owner, parent, visit.login), Some(marker.fallback()));
            assert_eq!(take_preview_return(&mut bp, visit.owner, parent, visit.login), None);
        }
    }

    #[test]
    fn hidden_preview_back_restores_the_clicked_owner_scoped_entry() {
        let mut bp = BigPicture::default();
        let parent = Page::DeviceCollections(41, None);
        let opener = account_hidden_entry(41);
        bp.open(parent.clone(), 1.0);
        bp.focus.current = Some(Id::unique("another row"));
        open_device_group(&mut bp, 41, ACCOUNT_HIDDEN_DETAIL, opener, 2.0, PREVIEW_LOGIN);
        assert_eq!(bp.page(), Page::DeviceCollections(41, Some(ACCOUNT_HIDDEN_DETAIL)));
        assert_ne!(bp.page(), Page::DeviceCollections(41, Some(0)));
        assert_ne!(opener, account_hidden_entry(42));
        bp.back(3.0);
        assert_eq!(bp.page(), parent);
        assert_eq!(bp.focus.current, Some(opener));
    }

    #[test]
    fn back_cancels_new_collection_before_leaving_page() {
        let mut local = Local { owner: 41, draft: "周末".into(), ..Default::default() };
        assert!(local.cancel());
        assert!(local.draft.is_empty());
        assert_eq!(local.owner, 41);
        assert!(!local.cancel());
    }

    #[test]
    fn cache_projection_never_writes_missing_or_hidden_members_back() {
        let shelf: Shelf = serde_json::from_str(r#"{"owner":41,"ids":[0],"groups":[{"name":"周末","games":[7,8,9,99]}]}"#).unwrap();
        let mut local = Local { mode: Mode::Browse, owner: 41, revision: local::revision(), shelf: Some(shelf), draft: "取消".into(), ..Default::default() };
        let mut groups = vec![("周末".to_owned(), [8].into_iter().collect())];
        local.append(41, &mut groups);
        assert_ne!(groups[0].0, groups[1].0);
        let key = groups[1].0.clone();
        assert!(local.label(&key).unwrap().contains("周末"));
        let visible = |hidden: bool| [8,7,9].into_iter().filter(|id| (*id == 9) == hidden && groups[1].1.contains(id)).collect::<Vec<_>>();
        assert_eq!(visible(false), [8,7]);
        assert_eq!(visible(true), [9]);
        groups[1].1.retain(|id| *id != 99);
        assert!(local.shelf.as_ref().unwrap().groups()[0].games.contains(&99));
        local.refresh(0);
        assert!(local.draft.is_empty() && local.label(&key).is_none() && local.shelf.is_none());
    }

    #[test]
    fn w16_rename_editor_keeps_draft_and_exact_scope_on_rejected_or_cancelled_gesture() {
        let shelf: Shelf = serde_json::from_str(r#"{"owner":41,"ids":[0],"groups":[{"name":"A","games":[7]}]}"#).unwrap();
        let mut local = Local { owner: 41, shelf: Some(shelf), ..Default::default() };
        assert!(local.begin_rename(41, 9, 0, "A"));
        local.draft = "New draft".into();
        let original = local.rename_editor.as_ref().unwrap().target;
        assert!(matches!(local.submit_rename(42, 9, 0, "New draft"), RenameStep::Rejected(Error::Account)));
        assert!(matches!(local.submit_rename(41, 8, 0, "New draft"), RenameStep::Rejected(Error::Stale)));
        assert!(matches!(local.submit_rename(41, 9, 1, "New draft"), RenameStep::Rejected(Error::Stale)));
        assert!(matches!(local.submit_rename(41, 9, 0, "prior draft"), RenameStep::Rejected(Error::Stale)));
        assert_eq!(local.draft, "New draft");
        assert_eq!(local.mode, Mode::Rename(0));
        assert_eq!(local.rename_editor.as_ref().unwrap().target, original);
        assert!(local.cancel());
        assert!(local.rename_editor.is_none());
        assert!(matches!(local.submit_rename(41, 9, 0, "New draft"), RenameStep::Rejected(Error::Stale)));
        assert!(local.begin_rename(41, 10, 0, "A"));
        local.rebind_shelf_owner(42);
        assert!(local.rename_editor.is_none() && local.draft.is_empty() && local.shelf.is_none());
    }

    #[test]
    fn w52_dynamic_rename_restores_empty_collection_by_key_after_reorder() {
        // Simulate the two authoritative snapshots; never touch a shelf file.
        let before: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":4,"ids":[73,14],"groups":[{"name":"A 收藏","games":[]},{"name":"Weekend 收藏","games":[7]}],"title_rules":{"73":"冒险"}}"#,
        ).unwrap();
        let after: Shelf = serde_json::from_str(
            r#"{"owner":41,"generation":5,"ids":[14,73],"groups":[{"name":"Weekend 收藏","games":[7]},{"name":"周末收藏","games":[]}],"title_rules":{"73":"冒险"}}"#,
        ).unwrap();
        let visit = member_card(73).target.visit;
        let mut local = Local { owner: 41, edit_visit: Some(visit), shelf: Some(before.clone()), ..Default::default() };
        assert!(local.begin_rename(41, visit.visit, 73, "A 收藏"));
        assert_eq!(matching_shelf(&before, "　wEeKeNd  收藏 ").unwrap(), Some(1));
        assert_ne!(before.id(0), after.id(0));
        assert_eq!(before.title_rule(73), after.title_rule(73));
        assert_eq!(after.title_rule(73).unwrap().query(), "冒险");
        assert_eq!(after.member_count(73).unwrap(), 0);

        let ordered = (0..after.groups().len()).map(|i| after.id(i)).collect::<Vec<_>>();
        local.shelf = Some(after);
        local.finish_confirmed_rename(73);
        assert_eq!(local.take_group_return(false, ordered.iter().copied()), None);
        assert_eq!(local.take_group_return(true, ordered.iter().copied()), Some(Some(73)));
        assert_eq!(local.label(&local.key(73)).unwrap().split(" · ").last(), Some("周末收藏"));

        assert!(local.deletion_edit(visit, 73).is_none());
        assert!(local.begin_delete(visit, 73));
        assert!(local.deletion_edit(visit, 14).is_none());
        assert!(local.cancel(), "Back only retires the confirmation");
        assert!(local.deletion_edit(visit, 73).is_none());
        assert_eq!(local.take_group_return(true, ordered), Some(Some(73)));
    }

    #[test]
    fn collection_label_retry_and_rename_cancel_preserve_scope() {
        assert_eq!(collection_label("周末", 3), "周末 (3)");
        assert_eq!(collection_label("Backlog", 0), "Backlog (0)");

        let mut local = Local {
            owner: 41,
            revision: 9,
            mode: Mode::Browse,
            ..Default::default()
        };
        local.retry();
        assert_eq!(local.owner, 41);
        assert_eq!(local.revision, 0);
        assert!(local.shelf.is_none());

        local.mode = Mode::Rename(12);
        local.draft = "New Name".into();
        local.revision = 9;
        assert!(local.cancel());
        assert_eq!(local.owner, 41);
        assert!(local.draft.is_empty());
        assert_eq!(local.revision, 0);
        assert_eq!(local.reveal_group, Some(GroupReturn::Group(12)));
    }

    #[test]
    fn w50_dynamic_collection_focus_follows_unique_archive_key() {
        use crate::builtin::library::archive::DynamicCollection;
        let entry = |key: &str, name: &str| DynamicCollection {
            id: key.into(), name: name.into(), games: vec![], rule_spec: None,
        };
        let before = vec![entry("a", "first"), entry("b", "second")];
        let after = vec![entry("b", "second"), entry("a", "renamed")];
        let key = dynamic_collection_row_id(41, 0, &before);
        assert_eq!(key, dynamic_collection_row_id(41, 1, &after));
        assert_ne!(key, dynamic_collection_row_id(42, 1, &after));
        let duplicate = vec![entry("a", "same"), entry("a", "same")];
        assert_ne!(dynamic_collection_row_id(41, 0, &duplicate), dynamic_collection_row_id(41, 1, &duplicate));
        assert_ne!(key, dynamic_collection_row_id(41, 0, &duplicate));
    }

    #[test]
    fn dynamic_collection_readonly_row_formatting_and_zero_mutation_guarantee() {
        use crate::builtin::library::archive::DynamicCollection;

        let with_rule = DynamicCollection {
            id: "uc-dyn-1".into(),
            name: "Action\u{202e} Picks".into(),
            games: vec![10, 20, 30],
            rule_spec: Some("tag:Action\n&& installed:true".into()),
        };
        let label = dynamic_collection_row_label(&with_rule);
        let hint = dynamic_collection_row_hint(&with_rule);
        let toast = dynamic_collection_readonly_toast(&with_rule);
        assert_eq!(label, format!("{} (3)", with_rule.title()));
        assert_eq!(hint, t!("Filter rule: {rule}", rule = "tag:Action && installed:true"));
        assert!(toast.contains(t!("Dynamic collection rules are read-only in Aurora")));
        assert!(toast.contains(&hint));

        let without_rule = DynamicCollection {
            id: "uc-dyn-2".into(),
            name: "   ".into(),
            games: vec![],
            rule_spec: None,
        };
        assert_eq!(
            dynamic_collection_row_label(&without_rule),
            format!("{} (0)", t!("Unnamed collection")),
        );
        assert_eq!(
            dynamic_collection_row_hint(&without_rule),
            t!("Read-only dynamic rule (not synced to Steam)"),
        );
        assert!(
            dynamic_collection_readonly_toast(&without_rule)
                .contains(t!("Dynamic collection rules are read-only in Aurora"))
        );

        // Reading dynamic collection disclosures through BigPicture/Library never mutates local collections.
        let lib = crate::builtin::library::Library::default();
        let before = serde_json::to_string(&with_rule).unwrap();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 41;
        assert!(lib.visible_dynamic_collections_for(&state).is_empty());
        assert_eq!(serde_json::to_string(&with_rule).unwrap(), before);
    }

    #[test]
    fn upsert_local_shelf_collection_validates_owner_name_and_appids_without_touching_vdf() {
        let (clean_name, clean_ids) =
            validate_local_shelf_upsert(41, "  Deck Favorites  ", &[400, 0, 10, 400, 20]).unwrap();
        assert_eq!(clean_name, "Deck Favorites");
        assert_eq!(clean_ids, BTreeSet::from([10, 20, 400]));

        // Reject invalid owner, empty/control/oversized names, and oversized appid lists.
        assert!(upsert_local_shelf_collection(0, "Favorites", &[10]).is_err());
        assert!(upsert_local_shelf_collection(41, "   ", &[10]).is_err());
        assert!(upsert_local_shelf_collection(41, "Bad\nName", &[10]).is_err());
        assert!(upsert_local_shelf_collection(41, &"A".repeat(129), &[10]).is_err());
        let too_many: Vec<u32> = (1..=4097).collect();
        assert!(upsert_local_shelf_collection(41, "Huge", &too_many).is_err());
    }

    #[test]
    fn w52_static_collection_index_matches_old_scan_for_4096_saved_members() {
        use client::collections::local::ShortcutSource;

        let owner = 41;
        let steam = |row_owner, id, route| CollectionCatalogRow {
            owner: row_owner, member: Member::Steam(id),
            title: if id % 2 == 0 { "Same title".into() } else { "same title".into() },
            route: CollectionMemberRoute::Steam(route), login: 4,
            facts: local::FacetFacts { categories: vec![id % 3], ..Default::default() },
        };
        let shortcut = |actor, app_id, entity: &str| Member::Shortcut {
            owner: actor, app_id, source: ShortcutSource::Plugin, entity: entity.repeat(64),
        };
        let shortcut_row = |row_owner, member, key| CollectionCatalogRow {
            owner: row_owner, member, title: "Same title".into(), route: CollectionMemberRoute::Shortcut(key),
            login: 4, facts: Default::default(),
        };
        let old = shortcut(owner, 9001, "a");
        let moved = shortcut(owner, 9002, "b");
        let duplicate = shortcut(owner, 9003, "c");
        let duplicate_exact = shortcut(owner, 9004, "d");
        let collision = shortcut(owner, 9005, "e");
        let isolated = shortcut(owner, 9006, "f");
        let foreign = shortcut(owner + 1, 9007, "1");
        let low_alias = Member::Legacy(17);
        let high_id = 0x8000_004d;
        let current_moved = shortcut_row(owner, moved.clone(), Id::new("current-route"));
        let current_isolated = shortcut_row(owner, isolated.clone(), Id::new("isolated-route"));
        let duplicated_row = shortcut_row(owner, duplicate_exact.clone(), Id::new("duplicate-exact"));
        let contested_route = Id::new("contested-route");
        let isolated_route = Id::new("isolated-route");

        let mut catalog: Vec<_> = (1..=8192).rev().map(|id| steam(owner, id, id)).collect();
        catalog.extend([
            steam(owner + 1, 10_000, 10_000),
            steam(owner, 10_001, 1), // Wrong typed route cannot poison the real Steam(1).
            steam(owner, 9001, 9001),
            steam(owner, high_id, high_id),
            shortcut_row(owner, shortcut(owner, high_id, "2"), Id::new("old-untyped")),
            shortcut_row(owner, shortcut(owner, 9001, "3"), Id::new("old-reused-route")),
            current_moved.clone(),
            shortcut_row(owner, duplicate.clone(), Id::new("duplicate-one")),
            shortcut_row(owner, duplicate.clone(), Id::new("duplicate-two")),
            duplicated_row.clone(),
            duplicated_row,
            shortcut_row(owner, collision.clone(), contested_route),
            shortcut_row(owner, shortcut(owner, 9008, "4"), contested_route), // Not a saved member.
            current_isolated.clone(),
            shortcut_row(owner + 1, foreign.clone(), isolated_route),
            shortcut_row(owner, foreign.clone(), isolated_route), // Wrong inner owner.
            shortcut_row(owner, shortcut(owner, 9009, "z"), isolated_route), // Invalid identity.
        ]);
        let mut members: BTreeSet<_> = (1..=4084).map(Member::Steam).collect();
        members.extend([
            low_alias, Member::Legacy(high_id), Member::Steam(0), Member::Steam(10_000),
            Member::Steam(10_001), old, moved, duplicate, duplicate_exact, collision, isolated, foreign,
        ]);
        assert_eq!(members.len(), 4096);

        // The retained single-target click guard is the exact old resolver.
        let mut reference = CollectionResolution { rows: Vec::new(), missing: 0 };
        let mut seen = BTreeSet::new();
        for member in &members {
            match resolve_collection_member(owner, member, &catalog) {
                Some(row) => {
                    if seen.insert(row.member.clone()) { reference.rows.push(row); }
                }
                None => reference.missing += 1,
            }
        }
        reference.rows.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then(a.member.cmp(&b.member)));
        assert_eq!((reference.rows.len(), reference.missing), (4086, 9));
        assert!(reference.rows.contains(&current_moved));
        assert!(reference.rows.contains(&current_isolated));
        assert_eq!(resolve_collection_set(owner, &members, &catalog), reference);
        catalog.reverse();
        assert_eq!(resolve_collection_set(owner, &members, &catalog), reference);

        assert_eq!(resolve_collection_set(owner, &BTreeSet::new(), &catalog),
            CollectionResolution { rows: Vec::new(), missing: 0 });
        assert_eq!(resolve_collection_set(0, &members, &catalog),
            CollectionResolution { rows: Vec::new(), missing: members.len() });
    }

    #[test]
    fn w40_collection_favorites_scope_intersects_500_rows_without_title_fallback() {
        let owner = 41;
        let login = 19;
        let hidden: BTreeSet<AppId> = (1..=500).filter(|id| id % 11 == 0 || *id == 210).collect();
        assert!(verified_collection_visibility((owner, login), Some(owner), login, None).is_none());
        assert!(verified_collection_visibility((owner, login), None, login, Some(&hidden)).is_none());
        assert!(verified_collection_visibility((owner, login), Some(42), login, Some(&hidden)).is_none());
        assert!(verified_collection_visibility((owner, login), Some(owner), 20, Some(&hidden)).is_none());
        assert!(verified_collection_visibility((owner, login), Some(owner), login, Some(&BTreeSet::new())).is_some());
        let visible = verified_collection_visibility((owner, login), Some(owner), login, Some(&hidden)).unwrap();

        let mut rows: Vec<_> = (1..=500).filter(|id| !visible.contains(id)).map(|id| CollectionCatalogRow {
            owner, login, member: Member::Steam(id), route: CollectionMemberRoute::Steam(id),
            title: "Simulated duplicate title • ".repeat(24),
            facts: local::FacetFacts {
                categories: if id % 5 == 0 { vec![2] } else { vec![1] },
                languages: vec!["English".into()], installed_local: Some(id % 7 == 0),
                ..Default::default()
            },
        }).collect();
        let favorites: BTreeSet<_> = (1..=500).filter(|id| id % 2 == 0).map(Member::Steam).collect();
        let collection: BTreeSet<_> = (1..=500).filter(|id| id % 3 == 0).map(Member::Steam).collect();
        let mut filter = LibraryFilterState { install_scope: LibraryInstallScope::InstalledLocal,
            ..Default::default() };
        filter.extra.categories = vec![2];
        let project = |rows: &[CollectionCatalogRow], filter: &LibraryFilterState| {
            let rule = dynamic_rule(filter).unwrap();
            let eligible = project_catalog(owner, &rule, rows).unwrap();
            let keys = collection.intersection(&favorites)
                .filter(|key| eligible.contains(*key)).cloned().collect();
            resolve_collection_set(owner, &keys, rows).rows.into_iter().map(|row| row.route).collect::<Vec<_>>()
        };
        assert_eq!(project(&rows, &filter), [CollectionMemberRoute::Steam(420)]);
        rows.reverse();
        assert_eq!(project(&rows, &filter), [CollectionMemberRoute::Steam(420)]);
        assert!(resolve_collection_member(owner, &Member::Steam(210), &rows).is_none());
        filter.extra.language = Some("French".into());
        assert!(project(&rows, &filter).is_empty());
        assert!(resolve_collection_member(42, &Member::Steam(420), &rows).is_none());
    }

    #[test]
    fn steam_skin_collection_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        assert_eq!(
            steam_collection_row_colors(true),
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
                SpPalette::GREYNEUTRAL_6,
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            steam_collection_row_colors(false),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::GREYNEUTRAL_11,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::BLUE_8,
            )
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = Id::unique("collection-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(280.0, 56.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, crate::bigpicture::focus::Place::Page);
                suppress_outer_ring_if_steam(&mut bp, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 8.0, screen);
            });
            textures.finish(&mut output);
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }

    #[derive(Debug)]
    struct CollectionD01Frame {
        ready: bool,
        affirmative: bool,
        cancel: bool,
        shown: Rect,
    }

    fn collection_d01_frame(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        focus: &mut super::super::focus::Focus,
        base: Id,
        screen: Rect,
        card: Rect,
        clip: Rect,
        time: f64,
        press: bool,
        events: Vec<egui::Event>,
        active: bool,
    ) -> CollectionD01Frame {
        let confirm_id = base.with("confirm");
        let cancel_id = base.with("cancel");
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(time), events, focused: true, ..Default::default()
        }, |ui| {
            ui.set_clip_rect(clip);
            focus.begin(ui, None, press);
            let identity = collection_d01_identity(base, card, screen, ui.clip_rect(), 1.0);
            let (shown, chrome, entrance) =
                zoo::paint_d01_entrance_gated(ui, screen, card, 1.0, active, identity, true, 1.0);
            let confirm = Rect::from_min_size(shown.left_bottom() + vec2(260.0, -68.0), vec2(200.0, 44.0));
            let cancel = Rect::from_min_size(shown.left_bottom() + vec2(20.0, -68.0), vec2(200.0, 44.0));
            let target_clip = shown.intersect(clip);
            let cancel_hit = zoo::zoo_focus_button(ui, focus, cancel_id, cancel, target_clip, None,
                "Cancel", zoo::ZooButtonState::Idle, false, true, 1.0);
            let confirm_hit = zoo::zoo_focus_button(ui, focus, confirm_id, confirm, target_clip, None,
                "Synthetic intent", zoo::ZooButtonState::Idle, false, true, 1.0);
            let ready = entrance.confirmation_allowed();
            let canceled = cancel_hit.activated || chrome.dismissed_outside;
            let affirmative = !canceled && collection_d01_positive(ui, ready, confirm_hit.activated, shown, confirm, target_clip);
            drain_blocked_d01(focus, ready);
            result = Some(CollectionD01Frame { ready, affirmative, cancel: canceled, shown });
        });
        textures.finish(&mut out);
        assert!(!focus.take_press(), "a blocked edge may not survive the draw");
        result.expect("synthetic modal frame")
    }

    #[test]
    fn w53_collections_d01_modals_text_scale_scroll_and_editor_hit() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::super::paint::set_reduced_motion_ctx(&ctx, true);
        let mut t = 1.0;
        for name in ["很长的本地动态合集名称".repeat(5), "Lokale dynamische Sammlungen ".repeat(5)] {
            for pct in [100_u8, 125, 150] {
                let text_s = f32::from(pct) / 100.0;
                let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(304.0, 164.0));
                let card = view.shrink(4.0);
                let mut focus = super::super::focus::Focus::default();
                let mut scroll = super::super::focus::Scroller::default();
                let id = Id::new(("measured-collection-field", pct, &name));
                let mut painted = None;
                for (press, stick) in [(false, 0.0), (false, 0.0), (true, 0.0), (false, 160.0)] {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), time: Some(t),
                        focused: true, ..Default::default() }, |ui| {
                        ui.set_clip_rect(view);
                        focus.current = Some(id);
                        focus.begin(ui, None, press);
                        let (shown, _, entrance) = zoo::paint_d01_entrance_gated(
                            ui, view, card, 1.0, true, id, true, 1.0);
                        let (left, width) = collection_modal_inner(shown, 1.0);
                        let glyphs = collection_title_layout(ui.painter(), &name, width, text_s, if pct == 100 { 1 } else { 2 });
                        let edit = collection_editor_measured_body(shown, 1.0, false,
                            40.0_f32.max(glyphs.size().y + 12.0), 31.0);
                        let clip = shown.intersect(view);
                        let field_visible = collection_editor_field_hit(clip, edit.field);
                        let tap = if field_visible {
                            focus.item(ui, id, edit.field, clip, super::super::focus::Place::Page).activated
                        } else { false };
                        if let Some(y) = edit.title_y {
                            ui.painter().with_clip_rect(clip).galley(pos2(left, y), glyphs, SpPalette::HIGH_EMPHASIS);
                        }
                        zoo::paint_zoo_text_input(&ui.painter().with_clip_rect(clip), edit.field, "", "", true, 1.0);
                        let labels = ["Aus Sammlung entfernen", "Lokal · Dynamische Sammlungen",
                            "Lokale Sammlung umbenennen", "Lokale Sammlung löschen", "取消"];
                        let (w, _, heights, wrap) = collection_menu_metrics(ui.painter(), view, &name, labels, 1.0, pct);
                        let list = Rect::from_min_size(pos2(shown.left(), shown.top()), vec2(w, shown.height() - 42.0));
                        let rows = collection_option_rows(list, 2.0, heights);
                        let (offset, reading) = collection_scroll_body(&mut scroll, ui, &mut focus, list,
                            rows.height, stick, true, text_s, rows.height.to_bits().into());
                        let p = ui.painter().with_clip_rect(list);
                        for (r, label) in rows.rows.into_iter().zip(labels) {
                            collection_menu_label(&p, r.translate(vec2(0.0, -offset)), label, false, true, false, 1.0, text_s, wrap);
                        }
                        let actions = collection_modal_actions(shown, 1.0, 24.0);
                        let notice = collection_notice_body(shown, actions, clip, 1.0, 24.0);
                        let mut notice_scroll = super::super::focus::Scroller::default();
                        paint_collection_notice(ui, &mut focus, &mut notice_scroll, notice,
                            &name, "Nur die Sammlung löschen? Die Spiele bleiben erhalten.", 1.0, text_s, pct, 0.0, false);
                        painted = Some((field_visible, tap && entrance.confirmation_allowed(), edit, rows,
                            list, offset, reading, notice, actions));
                    });
                    textures.finish(&mut out);
                    let (visible, activated, edit, rows, list, offset, reading, notice, actions) =
                        painted.take().expect("the real card recorded its geometry");
                    assert!(visible && edit.field.height() >= super::super::paint::MIN_HIT_TARGET_PX);
                    assert!(edit.actions.expect("buttons fit beside the pinned field").iter()
                        .all(|r| !r.intersect(edit.field).is_positive()));
                    assert!(rows.rows.iter().all(|r| r.height() >= super::super::paint::MIN_HIT_TARGET_PX));
                    assert!(notice.is_positive() && actions.iter().all(|r| !r.intersect(notice).is_positive()));
                    assert!(rows.height > list.height());
                    if press { assert!(activated, "fresh focused activation must reach the field at {pct}%"); }
                    if stick > 0.0 { assert!(reading && offset > 0.0, "short menu must scroll without shrinking rows"); }
                    t += 0.6;
                }
            }
        }
    }

    #[test]
    fn w112_collection_d01_positive_requires_presented_500ms_or_reduced_frame() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let card = Rect::from_center_size(screen.center(), vec2(500.0, 220.0));
        // Identical official guard and exact hit processing for each producer.
        for (reduced, entry) in [false,true].into_iter().flat_map(|r| [ "retry", "options", "delete", "rename", "create", "field" ].map(move |e| (r,e))) {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            super::super::paint::set_reduced_motion_ctx(&ctx, reduced);
            let base = Id::new(("synthetic-collection-d01", entry));
            let mut focus = super::super::focus::Focus::default();
            focus.current = Some(base.with("confirm"));
            let mut frame = |t, press| collection_d01_frame(&ctx, &mut textures, &mut focus, base, screen, card, screen, t, press, vec![], true);
            let first = frame(1.0, true);
            assert!(!first.ready && !first.affirmative);
            if !reduced && !zoo::motion_low_power() {
                assert!(first.shown.top() > card.top());
                let middle = frame(1.25, true);
                assert!(!middle.ready && !middle.affirmative);
                let settled = frame(1.5, true);
                assert_eq!(settled.shown, card);
                assert!(!settled.ready && !settled.affirmative);
            } else {
                assert_eq!(first.shown, card);
                assert!(!frame(1.25, false).affirmative);
                assert!(!frame(1.5, false).affirmative);
            }
            assert!(!frame(1.516, false).affirmative, "old input must not replay");
            let fresh = frame(1.532, true);
            assert!(fresh.ready && fresh.affirmative);
        }
    }

    #[test]
    fn w112_collection_d01_held_and_shifted_same_point_pointer_requires_new_click() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::super::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let card = Rect::from_center_size(screen.center(), vec2(500.0, 220.0));
        let shifted = card.translate(vec2(12.0, 0.0));
        let base = Id::new("synthetic-collection-same-point");
        let pos = card.left_bottom() + vec2(340.0, -46.0);
        let mut focus = super::super::focus::Focus::default();
        focus.current = Some(base.with("confirm"));
        let mut frame = |now, geometry, events| collection_d01_frame(&ctx, &mut textures, &mut focus, base, screen, geometry, screen, now, false, events, true);
        assert!(!frame(1.0, card, vec![]).affirmative);
        assert!(frame(1.1, card, vec![]).ready);
        assert!(!frame(1.2, card, pointer_at(pos, true)).affirmative);
        // Same ID and same physical pointer position, but the card moved.
        assert!(!frame(1.3, shifted, vec![]).ready);
        let release = frame(1.4, shifted, pointer_at(pos, false));
        assert!(!release.ready && !release.affirmative);
        let neutral = frame(1.5, shifted, vec![]);
        assert!(!neutral.affirmative);
        // No stored click becomes an action as the new geometry is presented.
        assert!(!frame(1.6, shifted, pointer_at(pos, true)).affirmative);
        let fresh = frame(1.7, shifted, pointer_at(pos, false));
        assert!(fresh.ready && fresh.affirmative);
    }

    #[test]
    fn w112_collection_d01_partial_clip_and_cancel_do_not_dispatch_affirmative() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        super::super::paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let card = Rect::from_center_size(screen.center(), vec2(500.0, 220.0));
        let clip = Rect::from_min_max(screen.min, pos2(screen.center().x + 80.0, screen.bottom()));
        let base = Id::new("synthetic-collection-clipped");
        let mut focus = super::super::focus::Focus::default();
        focus.current = Some(base.with("confirm"));
        assert!(!collection_d01_frame(&ctx, &mut textures, &mut focus,base,screen,card,clip,1.0,true,vec![],true).affirmative);
        assert!(!collection_d01_frame(&ctx, &mut textures, &mut focus,base,screen,card,clip,1.1,true,vec![],true).affirmative);
        let returned = collection_d01_frame(&ctx, &mut textures, &mut focus,base,screen,card,screen,1.2,true,vec![],true);
        assert!(!returned.ready && !returned.affirmative);
        // B/cancel remains a nonaffirmative escape even on the first frame.
        let cancel_visit = base.with("fresh-cancel");
        focus.current = Some(cancel_visit.with("cancel"));
        let canceled = collection_d01_frame(&ctx, &mut textures, &mut focus,cancel_visit,screen,card,screen,1.3,true,vec![],true);
        assert!(!canceled.ready && canceled.cancel && !canceled.affirmative);
        let mut local = Local { mode: Mode::Delete(7), ..Default::default() };
        assert!(local.cancel()); // only transient local mode; never Shelf.apply
        assert_eq!(local.mode, Mode::Browse);
    }

    #[test]
    fn re3_collections_options_d01_mode_cancels_cleanly_and_restores_tile_focus() {
        let mut local = Local {
            mode: Mode::Options(77),
            owner: 41,
            revision: 5,
            ..Default::default()
        };
        assert!(local.editing());
        assert!(!local.deleting());
        assert!(local.cancel());
        assert_eq!(local.mode, Mode::Browse);
        assert_eq!(local.reveal_group, Some(GroupReturn::Group(77)));
        assert!(!local.editing());
    }

    #[test]
    fn w53_collection_editor_base_id_preserves_all_discriminators() {
        let base = collection_editor_base_id(
            41,
            EditSubject::Steam(570),
            3,
            Some(9),
            true,
            Some(12),
            false,
            false,
            Some((4, 1, 0)),
            false,
            false,
            100,
        );
        let variants = [
            ("owner", collection_editor_base_id(42, EditSubject::Steam(570), 3, Some(9), true, Some(12), false, false, Some((4, 1, 0)), false, false, 100)),
            ("subject", collection_editor_base_id(41, EditSubject::Root(9), 3, Some(9), true, Some(12), false, false, Some((4, 1, 0)), false, false, 100)),
            ("epoch", collection_editor_base_id(41, EditSubject::Steam(570), 4, Some(9), true, Some(12), false, false, Some((4, 1, 0)), false, false, 100)),
            ("edit_target", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(10), true, Some(12), false, false, Some((4, 1, 0)), false, false, 100)),
            ("valid_target", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), false, Some(12), false, false, Some((4, 1, 0)), false, false, 100)),
            ("shelf_generation", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(13), false, false, Some((4, 1, 0)), false, false, 100)),
            ("draft_empty", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(12), true, false, Some((4, 1, 0)), false, false, 100)),
            ("rule_mode", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(12), false, true, Some((4, 1, 0)), false, false, 100)),
            ("rule_preview", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(12), false, false, Some((5, 2, 0)), false, false, 100)),
            ("rename_read_only", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(12), false, false, Some((4, 1, 0)), true, false, 100)),
            ("rename_pending", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(12), false, false, Some((4, 1, 0)), false, true, 100)),
            ("text_pct", collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(12), false, false, Some((4, 1, 0)), false, false, 150)),
        ];
        for (name, other) in variants {
            assert_ne!(base, other, "collection_editor_base_id must distinguish {name}");
        }
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let card = Rect::from_center_size(screen.center(), vec2(500.0, 220.0));
        assert_ne!(
            collection_d01_identity(base, card, screen, screen, 1.0),
            collection_d01_identity(
                collection_editor_base_id(41, EditSubject::Steam(570), 3, Some(9), true, Some(13), false, false, Some((4, 1, 0)), false, false, 100),
                card,
                screen,
                screen,
                1.0,
            ),
        );
    }
}
