//! Native results rail for the existing Page::Search. The parent owns the
//! input/OSK, while the native page stack owns Back and scroll/focus restoration.

#[path = "library_search_projection.rs"]
mod projection;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[path = "library_search_qa_tools.rs"]
mod qa_tools;
pub(super) use projection::{LibraryRankAliases, LibraryVisibility};
use projection::{
    AdmittedRankCache, AdmittedRankId, AppId, EditorResult, FocusAnchor, Owner, PartialStatus,
    Projection, Scope, Source, Visit,
    library_projection, store_projection, store_source,
};

use super::{
    BigPicture, ChatTarget, Frame, Page, global_library_hits_verified, library_search, shelf_hit,
    store_tile_discount, store_tile_price, with_library, with_store,
};
use crate::bigpicture::focus::Place;
use crate::bigpicture::paint;
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_skin_store_extra;
use crate::bigpicture::steam_skin_views as ssv;
use crate::bigpicture::steam_ui::chrome::top_search_id;
use crate::bigpicture::steam_ui::content_transition::{self, BodyPaint};
use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button_with_text_scale};
use crate::bigpicture::steam_ui::settings_paint::{native_text_scale_pct, text_scale_factor};
use crate::bigpicture::system::family_pin::RestrictedSurface;
use crate::builtin::{library::ShortcutRow, store::{Store, NativeSearchNext, NativeSearchNextKind}};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::SteamId;
use std::{collections::{BTreeMap, HashSet}, sync::Arc};
use ui::{icons, widgets as w};

type LibraryHits = Arc<Vec<(AppId, String, bool)>>;

/// Official SteamOS Search: 5 tabs plus Hidden only for current nonblank matches.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
enum SearchTab {
    #[default]
    All,
    Library,
    Friends,
    Store,
    Tools,
    Hidden,
}

impl SearchTab {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Library,
        Self::Friends,
        Self::Store,
        Self::Tools,
    ];

    const WITH_HIDDEN: [Self; 6] = [
        Self::All, Self::Library, Self::Friends, Self::Store, Self::Tools, Self::Hidden,
    ];

    fn visible(query: &str, hidden_hits: usize) -> &'static [Self] {
        if !query.trim().is_empty() && hidden_hits > 0 {
            &Self::WITH_HIDDEN
        } else {
            &Self::ALL
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::All => "#SearchTab_All",
            Self::Library => "#SearchTab_Library",
            Self::Friends => "#SearchTab_Friends",
            Self::Store => "#SearchTab_Store",
            Self::Tools => "#SearchTab_Tools",
            Self::Hidden => "#SearchTab_Hidden",
        }
    }

    // The shared offline catalog predates these seven official keys.
    // Use the observed Valve locale value only if the native resolver has no
    // installed-bundle entry; never fall back to a different domain's label.
    fn official_fallback(self, lang: i18n::Lang) -> &'static str {
        let labels = match self {
            Self::All => ["All", "\u{5168}\u{90e8}", "\u{412}\u{441}\u{451}", "Tout", "Todos"],
            Self::Library => ["Library", "\u{5e93}", "\u{411}\u{438}\u{431}\u{43b}\u{438}\u{43e}\u{442}\u{435}\u{43a}\u{430}", "Biblioth\u{e8}que", "Biblioteca"],
            Self::Friends => ["Friends", "\u{597d}\u{53cb}", "\u{414}\u{440}\u{443}\u{437}\u{44c}\u{44f}", "Contacts", "Amigos"],
            Self::Store => ["Store", "\u{5546}\u{5e97}", "\u{41c}\u{430}\u{433}\u{430}\u{437}\u{438}\u{43d}", "Magasin", "Tienda"],
            Self::Tools => ["Tools", "\u{5de5}\u{5177}", "\u{418}\u{43d}\u{441}\u{442}\u{440}\u{443}\u{43c}\u{435}\u{43d}\u{442}\u{44b}", "Outils", "Herramientas"],
            Self::Hidden => ["Hidden", "\u{5df2}\u{9690}\u{85cf}", "\u{421}\u{43a}\u{440}\u{44b}\u{442}\u{43e}\u{435}", "Masqu\u{e9}s", "Ocultos"],
        };
        labels[search_locale_index(lang)]
    }

    fn label(self) -> String {
        self.label_for_lang(i18n::language())
    }

    fn label_for_lang(self, lang: i18n::Lang) -> String {
        let fallback = self.official_fallback(lang);
        nonblank_search_label(i18n::steam_loc_for_lang(lang, self.token(), fallback), fallback)
    }

    fn projection_scope(self) -> Scope {
        match self {
            Self::All => Scope::All,
            Self::Library | Self::Tools => Scope::Library,
            Self::Friends => Scope::Friends,
            Self::Store => Scope::Store,
            Self::Hidden => Scope::Hidden,
        }
    }

    fn shoulder(self, lb: bool, rb: bool, tabs: &[Self]) -> Option<Self> {
        let delta = match (lb, rb) {
            (true, false) => tabs.len().checked_sub(1)?,
            (false, true) => 1,
            _ => return None,
        };
        let at = tabs.iter().position(|t| *t == self)?;
        Some(tabs[(at + delta) % tabs.len()])
    }
}

// An installed locale bundle may contain a present but blank value. Do not
// allocate an untitled tab or unlabelled notice: use its same-locale fallback.
fn nonblank_search_label(value: String, fallback: &str) -> String {
    if value.trim().is_empty() { fallback.to_owned() } else { value }
}

fn search_locale_index(lang: i18n::Lang) -> usize {
    match lang {
        i18n::Lang::English => 0,
        i18n::Lang::SimplifiedChinese => 1,
        i18n::Lang::Russian => 2,
        i18n::Lang::French => 3,
        i18n::Lang::Spanish => 4,
    }
}

const IN_LIBRARY_TOKEN: &str = "#GameCapsule_InLibrary";

fn in_library_fallback(lang: i18n::Lang) -> &'static str {
    ["In library", "\u{5728}\u{5e93}\u{4e2d}",
        "\u{412} \u{431}\u{438}\u{431}\u{43b}\u{438}\u{43e}\u{442}\u{435}\u{43a}\u{435}",
        "Dans votre biblioth\u{e8}que", "En la biblioteca"][search_locale_index(lang)]
}

fn in_library_badge(lang: i18n::Lang) -> String {
    let fallback = in_library_fallback(lang);
    nonblank_search_label(i18n::steam_loc_for_lang(lang, IN_LIBRARY_TOKEN, fallback), fallback)
}

/// The verified result owns titles/order. The separate stamp also fences
/// classification under the current account/login, edit/visit and app kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LibraryPartitionKey {
    account: SteamId,
    login_epoch: u64,
    generation: u64,
    apps_revision: u64,
    catalog_complete: bool,
}

impl LibraryPartitionKey {
    fn new(visit: &Visit, account: SteamId, login_epoch: u64, apps_revision: u64, catalog_complete: bool) -> Self {
        Self { account, login_epoch, generation: visit.key(Source::Library, 0).generation, apps_revision, catalog_complete }
    }
}

struct LibraryPartition {
    key: LibraryPartitionKey,
    hits: LibraryHits,
    games: Vec<usize>,
    tools: Vec<usize>,
    tool_ids: HashSet<AppId>,
}

impl LibraryPartition {
    fn current(
        slot: &mut Option<Arc<Self>>,
        key: LibraryPartitionKey,
        rows: &Projection<LibraryHits>,
        mut is_tool: impl FnMut(AppId, &str) -> bool,
    ) -> Option<Arc<Self>> {
        // Authorization/readiness is always resolved by the producer first.
        let hits = match rows {
            Projection::Ready(hits) | Projection::Partial(hits, _) => hits,
            _ => {
                *slot = None;
                return None;
            }
        };
        if let Some(old) = slot.as_ref()
            && old.key == key
            && Arc::ptr_eq(&old.hits, hits)
        {
            return Some(Arc::clone(old));
        }

        // Keep strong ownership of the exact upstream result; pointers cannot
        // be reused for a new result while this partition is alive. No title
        // copies: both index groups preserve the source's original order.
        let mut games = Vec::new();
        let mut tools = Vec::new();
        let mut tool_ids = HashSet::new();
        for (index, (id, title, _)) in hits.iter().enumerate() {
            if is_tool(*id, title) {
                tools.push(index);
                tool_ids.insert(*id);
            } else {
                games.push(index);
            }
        }
        let current = Arc::new(Self { key, hits: Arc::clone(hits), games, tools, tool_ids });
        *slot = Some(Arc::clone(&current));
        Some(current)
    }

    fn group<'a>(&'a self, indices: &'a [usize]) -> impl Iterator<Item = (AppId, &'a str)> + 'a {
        indices.iter().map(move |&i| {
            let (id, title, _) = &self.hits[i];
            (*id, title.as_str())
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SearchImeScope {
    visit: u64,
    account: SteamId,
    session: (u64, u64),
    language: &'static str,
    edit_epoch: u64,
}

impl SearchImeScope {
    fn same_field(self, next: Self) -> bool {
        Self { edit_epoch: next.edit_epoch, ..self } == next
    }
}

fn search_field_owns_ime(osk_open: bool, keyboard_return: bool, focus: Option<Id>) -> bool {
    // Root may still report the header as focused on the OSK close frame.
    // It is a result return, not a grant to the previous platform candidate.
    osk_open || (!keyboard_return && focus == Some(top_search_id()))
}

/// Keep no preedit text. An IME event belongs to the Search editor, not to
/// the pill/card/shortcut the launcher happened to focus before this frame.
#[derive(Clone, Default)]
struct SearchIme {
    scope: Option<SearchImeScope>,
    frame: Option<u64>,
    owned: bool,
    preediting: bool,
    back_frame: Option<u64>,
    needs_new_preedit: bool,
    retired: bool,
    retired_boundary: bool,
    fenced: bool,
    draining: bool,
}

impl SearchIme {
    /// The host processes a gamepad B before this page consumes platform IME events.
    /// Claim only this exact editor; an ordinary second B must still run normal Back.
    fn cancel_candidate_on_back(&mut self, scope: SearchImeScope, frame: u64, new_preedit: bool) -> bool {
        if self.scope != Some(scope) || !self.owned {
            return false;
        }
        if self.back_frame == Some(frame) {
            return true;
        }
        if !self.preediting && !new_preedit {
            return false;
        }
        self.retire_candidate();
        self.frame = Some(frame);
        self.back_frame = Some(frame);
        // take() discards this physical frame, including a simultaneous terminal/A.
        self.fenced = true;
        true
    }

    fn retire_candidate(&mut self) {
        self.needs_new_preedit = true;
        self.preediting = false;
        self.retired = true;
        self.retired_boundary = false;
    }

    fn retire_explicit_replacement(&mut self, frame: u64) {
        if self.preediting {
            // Known candidate retirement must not rearm on a second terminal.
            self.retire_candidate();
        } else if self.retired || self.needs_new_preedit {
            // A previously drained terminal remains a valid boundary across
            // an explicit clear; still require positive fresh preedit.
            self.retired = true;
            self.needs_new_preedit = true;
        } else {
            // No active candidate was interrupted: fence only this replacement
            // frame (and its one-frame drain) without leaving `retired` armed
            // to drop the next fresh composition or direct commit after Clear.
            self.frame = Some(frame);
            self.fenced = true;
        }
    }

    fn leave_tab(&mut self) {
        // A forced Hidden fallback may interrupt live preedit. A direct late
        // commit on the first paint of a different tab is not a new editor edge.
        if self.preediting {
            self.retire_candidate();
            self.fenced = true;
        }
        self.owned = false;
    }

    fn take(
        &mut self,
        scope: SearchImeScope,
        frame: u64,
        owns_editor: bool,
        events: &mut Vec<egui::Event>,
    ) -> (String, bool) {
        use egui::{Event, ImeEvent};
        if self.frame == Some(frame) {
            // A commit itself changes edit_epoch before egui's next pass.
            // The physical frame still belongs to the same edit, not to a new
            // result/card/submit edge. Retire a preedit on a real scope change.
            if self.scope != Some(scope) {
                if self.scope.is_some_and(|old| !old.same_field(scope)) {
                    // A second layout pass may see a different editor visit,
                    // account, login or language. It cannot grant native
                    // ownership to that field from the earlier physical pass.
                    // The next real editor paint may acquire its own witness.
                    self.owned = false;
                    self.fenced = true;
                }
                if self.preediting {
                    self.retired = true;
                    self.retired_boundary = false;
                }
                self.fenced |= self.preediting;
                self.preediting = false;
                self.scope = Some(scope);
            }
            // Layout passes can revisit the same raw events. Never commit twice.
            events.retain(|event| {
                if let Event::Ime(ime) = event {
                    if self.needs_new_preedit {
                        // The cancelled physical batch can itself contain the final
                        // commit. Remember the boundary, never the text. More terminal
                        // echoes are not positive evidence of a new candidate.
                        self.retired_boundary |= matches!(ime, ImeEvent::Commit(_) | ImeEvent::Disabled)
                            || matches!(ime, ImeEvent::Preedit { text, .. } if text.is_empty());
                    }
                    self.fenced = true;
                    false
                } else {
                    true
                }
            });
            return (String::new(), self.fenced || self.draining);
        }

        // The common footer can enqueue touch shortcuts after Search has
        // painted. Inhibit just the next frame's delayed edge, not the next
        // distinct gesture. This survives an edit epoch change on commit.
        self.draining = self.fenced && self.scope.is_some_and(|old| old.same_field(scope))
            && self.frame.and_then(|old| old.checked_add(1)) == Some(frame);
        let focused = owns_editor
            && !events.iter().any(|event| matches!(event, Event::WindowFocused(false)));
        let same_scope = self.scope == Some(scope);
        let current = focused && self.owned && same_scope;
        // Search has no verified surrounding-text replacement context. Like
        // the activity editor, consume the entire replacement batch rather
        // than inserting its Commit while silently dropping its deletion.
        // Keep a later split terminal retired until a fresh candidate arrives.
        if events.iter().any(|event| matches!(event, Event::Ime(ImeEvent::DeleteSurrounding { .. }))) {
            self.retire_candidate();
            self.retired_boundary = focused;
            self.scope = Some(scope);
            self.frame = Some(frame);
            self.owned = focused;
            self.fenced = true;
            events.retain(|event| !matches!(event, Event::Ime(_)));
            return (String::new(), true);
        }
        let mut fenced = self.preediting;
        if !current && self.preediting {
            if same_scope && !focused {
                // The literal and edit epoch can be unchanged when focus
                // leaves the field. A delayed terminal is still the old edit.
                self.retire_candidate();
            } else {
                self.retired = true;
                self.retired_boundary = false;
                self.preediting = false;
            }
        }

        let mut committed = String::new();
        let mut retire_boundary = false;
        let mut rearm_after_frame = false;
        events.retain(|event| {
            let Event::Ime(event) = event else { return true };
            fenced = true;
            // Wayland zwp_text_input_v3 can coalesce the retired candidate's
            // terminal event and the next fresh Preedit into one frame batch.
            // On refocus a real boundary and fresh preedit may arrive before
            // a neutral editor frame. A terminal alone never grants ownership.
            let can_start_fresh = (self.retired_boundary || retire_boundary) && focused && same_scope;
            match event {
                ImeEvent::Preedit { text, .. } => {
                    if !text.is_empty() && !focused {
                        if same_scope {
                            self.retire_candidate();
                        } else {
                            self.retired = true;
                            self.retired_boundary = false;
                        }
                        retire_boundary = false;
                    }
                    self.preediting = focused && !text.is_empty() && (!self.retired || can_start_fresh);
                    rearm_after_frame |= self.preediting && can_start_fresh;
                    retire_boundary |= (focused || same_scope) && text.is_empty();
                }
                ImeEvent::Commit(text) => {
                    let renewed = can_start_fresh && self.preediting;
                    if (current && !self.retired) || renewed {
                        committed.extend(text.chars().filter(|ch| {
                            !ch.is_control() && !matches!(*ch, '\u{2028}' | '\u{2029}')
                        }));
                    }
                    self.preediting = false;
                    if self.needs_new_preedit {
                        retire_boundary |= focused || same_scope;
                    } else {
                        rearm_after_frame |= focused;
                    }
                }
                ImeEvent::DeleteSurrounding { .. } => {}
                _ => {
                    self.preediting = false;
                    retire_boundary |= focused || (same_scope && matches!(event, ImeEvent::Disabled));
                }
            }
            false
        });
        // A disable followed by a stale commit is not new composition,
        // even when the platform splits them across frames. After retirement
        // drain the old terminal batch, or see fresh preedit after a marker.
        if rearm_after_frame {
            self.needs_new_preedit = false;
            self.retired = false;
            self.retired_boundary = false;
        } else if self.retired {
            self.retired_boundary |= retire_boundary;
        }
        self.scope = Some(scope);
        self.frame = Some(frame);
        self.owned = focused;
        self.fenced = fenced;
        (committed, fenced || self.draining)
    }
}

/// The host submits before Search can fence the IME-owned Enter edge.
/// Keep a prior vetted submission for this exact field and edit, but do
/// not let preedit, terminal or drain frames promote a short query.
fn fence_search_submission(
    last: &mut Option<SearchImeScope>, current: SearchImeScope, fenced: bool,
    query: &str, submitted: &mut String,
) {
    if fenced {
        if *last != Some(current) && query == submitted.as_str() {
            submitted.clear();
        }
    } else {
        *last = (!query.is_empty() && query == submitted.as_str()).then_some(current);
    }
}

#[derive(Clone, Default)]
struct SearchTabExt {
    library_partition: Option<Arc<LibraryPartition>>,
    all_rank: AdmittedRankCache,
    library_paint_generation: u64,
    submitted_scope: Option<SearchImeScope>,
    tab: SearchTab,
    grid_focus: Option<GridFocusStamp>,
    all_store_focus: Option<(u64, u64, GridFocusStamp)>,
    grid_back: Option<GridFocusStamp>,
    local_detail: Option<LocalDetailExit>,
    ime: SearchIme,
    transition_frame: Option<u64>,
    keyboard_return_pending: bool,
    keyboard_result: Option<(SearchTab, EditorResult)>,
    keyboard_origin_edit: Option<u64>,
    keyboard_crossed_link: bool,
    scroll_repaint: Option<(u32, u32)>,
    continuation_focus: Option<StoreContinuationFocus>,
    library_games_count: Option<usize>,
    friends_count: Option<usize>,
    tools_count: Option<usize>,
}

impl SearchTabExt {
    /// Keep the edit/Back/category fence for every pass of the physical frame.
    /// Re-syncing an already saved Visit must not re-admit its old input.
    fn transition_in_frame(&mut self, frame: u64, changed: bool) -> bool {
        if changed { self.transition_frame = Some(frame); }
        self.transition_frame == Some(frame)
    }

    // The shared root closes Search's OSK after body paint. Preserve its
    // pending return through a disabled/covered frame; release it only when
    // this visit owns the actual foreground again.
    fn observe_keyboard(&mut self, open: bool, foreground: bool, reset: bool) -> bool {
        if reset { self.keyboard_return_pending = false; }
        if open {
            self.keyboard_return_pending = true;
            false
        } else if foreground {
            std::mem::take(&mut self.keyboard_return_pending)
        } else {
            false
        }
    }

    fn observe_keyboard_result(
        &mut self, open: bool, foreground: bool, same_view: bool, selected: Option<EditorResult>,
    ) -> Option<Option<EditorResult>> {
        if !same_view {
            self.keyboard_result = None;
        } else if open && !self.keyboard_return_pending {
            self.keyboard_result = selected.map(|anchor| (self.tab, anchor));
        }
        if !self.observe_keyboard(open, foreground, !same_view) {
            return None;
        }
        Some(self.keyboard_result.take().filter(|(tab, _)| *tab == self.tab).map(|(_, anchor)| anchor))
    }

    fn observe_keyboard_for_visit(
        &mut self, open: bool, foreground: bool, same_view: bool, visit: &Visit, query: &str,
    ) -> Option<Option<EditorResult>> {
        let cleared = visit.clears_typed_query(query);
        if cleared {
            // Clear via physical Backspace, Delete, or the OSK is just as
            // final as explicit X Clear. Keep a pending return to the current
            // category, but never resolve the old typed identity in idle rows.
            self.keyboard_result = None;
        }
        let selected = if cleared { None } else { visit.editor_result() };
        self.observe_keyboard_result(open, foreground, same_view, selected)
    }

    // A keyboard hint is paint-only, never permission for an old row key.
    // Preserve the existing same-view edit behavior. Once the link changes,
    // only an unchanged edit and an exact Library/shortcut identity may cross.
    fn observe_keyboard_owner(
        &mut self, open: bool, foreground: bool, same_view: bool, visit: &Visit,
        owner: &Owner, query: &str, epoch: u64, arrival: u64,
    ) -> Option<Option<EditorResult>> {
        if open && !self.keyboard_return_pending {
            self.keyboard_origin_edit = Some(epoch);
            self.keyboard_crossed_link = false;
        }
        let link = !same_view && visit.editor_link_changed(owner, arrival);
        self.keyboard_crossed_link |= link;
        if (!same_view && !link) || !visit.editor_edit_is(query, epoch) {
            self.keyboard_origin_edit = None;
        }
        let answer = self.observe_keyboard_for_visit(open, foreground, same_view || link, visit, query);
        if self.keyboard_crossed_link {
            let original = self.keyboard_origin_edit == Some(epoch);
            let local = |hint: &EditorResult| original
                && matches!(hint, EditorResult::App(Source::Library, _) | EditorResult::Shortcut(_));
            self.keyboard_result = self.keyboard_result.filter(|(_, hint)| local(hint));
            answer.map(|hint| hint.filter(local))
        } else {
            answer
        }
    }

    /// The root captures the page's top before preparing this visit, and
    /// clamps scroll after painting. A snap can leave a settled scroller but
    /// stale painted geometry when no input or animation requests another
    /// frame. Request the actual next pose once, never a busy wake loop
    /// while a cover prevents the root from consuming the clamp.
    fn scroll_pose_changed(&mut self, painted_top: f32, view: Rect, height: f32,
                           pos: f32, target: f32) -> bool {
        let painted = view.top() - painted_top;
        let max = if height.is_finite() && view.height().is_finite() {
            (height - view.height().max(0.0)).max(0.0)
        } else {
            0.0
        };
        let target = if target.is_finite() { target.clamp(0.0, max) } else { 0.0 };
        let next = if pos.is_finite() { pos.clamp(0.0, max) } else { target };
        let mismatch = (painted.is_finite() && (painted - next).abs() > 0.01)
            .then_some((painted.to_bits(), next.to_bits()));
        let wake = mismatch.is_some() && self.scroll_repaint != mismatch;
        self.scroll_repaint = mismatch;
        wake
    }

    fn clear_counts(&mut self) {
        self.library_partition = None;
        self.all_rank.clear();
        self.grid_focus = None;
        self.all_store_focus = None;
        self.continuation_focus = None;
        self.library_games_count = None;
        self.friends_count = None;
        self.tools_count = None;
    }

    fn current_library_partition(
        &mut self, key: LibraryPartitionKey, rows: &Projection<LibraryHits>,
        is_tool: impl FnMut(AppId, &str) -> bool,
    ) -> Option<Arc<LibraryPartition>> {
        let previous = self.library_partition.clone();
        let current = LibraryPartition::current(&mut self.library_partition, key, rows, is_tool);
        let same = match (&previous, &current) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.library_paint_generation = self.library_paint_generation.wrapping_add(1);
        }
        current
    }

    fn filtered_counts(&self, visit: &Visit, store_poll_current: bool) -> SearchCounts {
        SearchCounts {
            library: self.library_games_count,
            friends: self.friends_count,
            // A blocked old submission/IME edge has no current Store answer.
            store: store_poll_current.then(|| visit.pill_count(Scope::Store)).flatten(),
            tools: self.tools_count,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SearchCounts {
    library: Option<usize>,
    friends: Option<usize>,
    store: Option<usize>,
    tools: Option<usize>,
}

impl SearchCounts {
    /// No remote Store search exists for a blank query: the count is known zero,
    /// even when no account/library/friends snapshot is currently available.
    fn idle(library: Option<usize>, friends: Option<usize>, tools: Option<usize>) -> Self {
        Self { library, friends, store: Some(0), tools }
    }

    fn pill_count(self, tab: SearchTab) -> Option<usize> {
        match tab {
            SearchTab::Library => self.library,
            SearchTab::Friends => self.friends,
            SearchTab::Store => self.store,
            SearchTab::Tools => self.tools,
            // Hidden belongs to the independent current-query projection.
            SearchTab::Hidden => None,
            // Partial positive counts can be shown, but partial zero must
            // not present a completed, empty global search.
            SearchTab::All => {
                let sources = [self.library, self.friends, self.store, self.tools];
                let total = sources.iter().copied().flatten().fold(0usize, usize::saturating_add);
                (total != 0 || sources.iter().all(Option::is_some)).then_some(total)
            },
        }
    }
}

fn search_pill_counts(
    query_empty: bool,
    idle: impl FnOnce() -> SearchCounts,
    filtered: impl FnOnce() -> SearchCounts,
) -> [Option<usize>; 5] {
    let counts = if query_empty { idle() } else { filtered() };
    SearchTab::ALL.map(|tab| counts.pill_count(tab))
}

#[derive(Clone, Debug)]
struct FriendSearchHit {
    steam_id: SteamId,
    name: String,
    status: String,
    avatar_url: String,
    accent: Color32,
    // Typed matching already uses these same current persona fields. Keep
    // them only in the ephemeral admitted hit for relevance, not in Visit.
    rank_aliases: Vec<String>,
}

enum UnifiedCard<'a> {
    Library {
        id: AppId,
        title: &'a str,
        source: Source,
    },
    Shortcut(&'a ShortcutRow),
    Friend(&'a FriendSearchHit),
    Store(&'a store::Item),
    GoToStore(projection::StoreRetryKey),
    ContinueStore(projection::StoreRetryKey, NativeSearchNext),
}

impl UnifiedCard<'_> {
    fn retained_grid_anchor(&self, visit: &Visit, slot: usize) -> Option<FocusAnchor> {
        match *self {
            Self::Library { id, source, .. } => Some(FocusAnchor::Row(visit.key(source, id))),
            Self::Shortcut(row) => visit.shortcut_key(row.key).map(FocusAnchor::Shortcut),
            Self::Store(item) => Some(FocusAnchor::Row(visit.key(Source::Store, item.app_id))),
            Self::GoToStore(key) => Some(FocusAnchor::StoreMore(key)),
            Self::ContinueStore(key, _) => Some(FocusAnchor::StoreContinue(key)),
            Self::Friend(friend) => visit.friend_key(friend.steam_id)
                .map(|key| FocusAnchor::Friend { key, slot }),
        }
    }
}

/// One admitted snapshot drives both the typed All grid and its count.
struct AllProjection<'a> {
    cards: Vec<UnifiedCard<'a>>,
    // Number of distinct current *visible* Store app rows, including proven
    // overlaps with local games/tools. No unreturned page is guessed.
    store_visible: usize,
    friend_offset: usize,
}

impl<'a> AllProjection<'a> {
    #[cfg(test)]
    fn collect(
        library: Option<&'a LibraryPartition>, shortcuts: &'a [ShortcutRow],
        friends: &'a [FriendSearchHit], store: &'a [store::Item],
    ) -> Self {
        Self::collect_without_friends(library, shortcuts, store).with_friends(friends)
    }

    fn collect_without_friends(
        library: Option<&'a LibraryPartition>, shortcuts: &'a [ShortcutRow],
        store: &'a [store::Item],
    ) -> Self {
        let mut cards = Vec::new();
        let mut seen_apps = HashSet::with_capacity(library.map_or(0, |p| p.hits.len()));
        for (id, title) in library.into_iter().flat_map(|p| p.group(&p.games)) {
            if id != 0 && seen_apps.insert(id) {
                cards.push(UnifiedCard::Library { id, title, source: Source::Library });
            }
        }
        // Shortcut keys and SteamIDs are different identity domains, even
        // when their numbers or display names equal a Steam AppID.
        cards.extend(shortcuts.iter().map(UnifiedCard::Shortcut));
        let friend_offset = cards.len();
        let mut store_seen = HashSet::new();
        for item in store {
            if item.app_id == 0 || !store_seen.insert(item.app_id) {
                continue;
            }
            // Retain the local copy's native action/identity for an exact
            // same-AppID overlap, including a matching local tool.
            if !library.is_some_and(|p| p.tool_ids.contains(&item.app_id))
                && seen_apps.insert(item.app_id)
            {
                cards.push(UnifiedCard::Store(item));
            }
        }
        for (id, title) in library.into_iter().flat_map(|p| p.group(&p.tools)) {
            if id != 0 && seen_apps.insert(id) {
                cards.push(UnifiedCard::Library { id, title, source: Source::Library });
            }
        }
        Self { cards, store_visible: store_seen.len(), friend_offset }
    }

    // All's count can be evaluated without allocating any friend's display
    // DTO. Only the actual All body inserts current ordered friend cards,
    // preserving their original position between shortcuts and Store rows.
    fn with_friends<'b>(self, friends: &'b [FriendSearchHit]) -> AllProjection<'b>
    where 'a: 'b {
        let mut view: AllProjection<'b> = self;
        let offset = view.friend_offset;
        let mut seen = HashSet::new();
        drop(view.cards.splice(offset..offset, friends.iter()
            .filter(|fr| seen.insert(fr.steam_id)).map(UnifiedCard::Friend)));
        view
    }

    /// The displayed count is the known visible union plus the part of the
    /// authoritative Store total not represented by current visible rows.
    /// A known duplicate is counted once; unseen overlap is never subtracted.
    /// Partial positive evidence remains useful; only all-complete zero is zero.
    #[cfg(test)]
    fn display_count(&self, store_total: Option<usize>, complete_sources: bool) -> Option<usize> {
        self.display_count_with_friends(store_total, complete_sources, 0)
    }

    fn display_count_with_friends(&self, store_total: Option<usize>, complete_sources: bool,
        additional_friends: usize) -> Option<usize>
    {
        let extra = store_total.map_or(0, |total| total.saturating_sub(self.store_visible));
        let total = self.cards.len().saturating_add(additional_friends).saturating_add(extra);
        (total > 0 || (complete_sources && store_total == Some(0))).then_some(total)
    }

    #[cfg(test)]
    fn rank(&mut self, query: &str, library: Option<&LibraryPartition>, store: &[store::Item]) {
        self.rank_current(query, library, None, store, &mut AdmittedRankCache::default());
    }

    fn rank_current(&mut self, query: &str, library: Option<&LibraryPartition>,
        library_aliases: Option<&LibraryRankAliases>, store: &[store::Item],
        cache: &mut AdmittedRankCache,
    ) {
        Self::rank_cards(&mut self.cards, query, library, library_aliases, store, cache);
    }

    fn library_cards(library: Option<&'a LibraryPartition>, shortcuts: &'a [ShortcutRow],
        query: &str, aliases: Option<&LibraryRankAliases>, cache: &mut AdmittedRankCache,
    ) -> Vec<UnifiedCard<'a>> {
        let mut cards: Vec<_> = library.into_iter().flat_map(|p| p.group(&p.games))
            .map(|(id, title)| UnifiedCard::Library { id, title, source: Source::Library }).collect();
        cards.extend(shortcuts.iter().map(UnifiedCard::Shortcut));
        Self::rank_cards(&mut cards, query, library, aliases, &[], cache);
        cards
    }

    fn rank_cards(cards: &mut Vec<UnifiedCard<'a>>, query: &str, library: Option<&LibraryPartition>,
        library_aliases: Option<&LibraryRankAliases>, store: &[store::Item], cache: &mut AdmittedRankCache,
    ) {
        if query.trim().is_empty() || cards.len() < 2 {
            cache.clear();
            return;
        }
        let installed: HashSet<_> = library.into_iter().flat_map(|p| p.hits.iter())
            .filter_map(|(id, _, installed)| installed.then_some(*id)).collect();
        // Only the currently admitted same AppID may provide a Store alias.
        // Local catalog/copy/history aliases have already been proved by
        // this Library query and cannot spill into another card's identity.
        let mut store_aliases = std::collections::HashMap::<AppId, Vec<&str>>::new();
        for item in store {
            store_aliases.entry(item.app_id).or_default().push(item.name.as_str());
        }
        let order = {
            let mut ids = Vec::with_capacity(cards.len());
            let mut rows = Vec::with_capacity(cards.len());
            for card in cards.iter() {
                let (id, title, aliases, installed) = match card {
                    UnifiedCard::Library { id, title, .. } => {
                        let local = library_aliases.and_then(|aliases| aliases.get(id))
                            .into_iter().flatten().map(String::as_str);
                        let current_store = store_aliases.get(id).into_iter().flatten().copied();
                        (AdmittedRankId::Library(*id), *title,
                            local.chain(current_store).collect(), installed.contains(id))
                    }
                    UnifiedCard::Shortcut(row) => (AdmittedRankId::Shortcut(row.key),
                        row.name.as_str(), Vec::new(), false),
                    UnifiedCard::Friend(fr) => (AdmittedRankId::Friend(fr.steam_id), fr.name.as_str(),
                        fr.rank_aliases.iter().map(String::as_str).collect(), false),
                    UnifiedCard::Store(item) => (AdmittedRankId::Store(item.app_id),
                        item.name.as_str(), Vec::new(), false),
                    // More/Next are appended only after relevance ranking.
                    UnifiedCard::GoToStore(_) | UnifiedCard::ContinueStore(_, _) => {
                        cache.clear();
                        return;
                    }
                };
                ids.push(id);
                rows.push((title, aliases, installed));
            }
            cache.order(query, &ids, &rows,
                || crate::bigpicture::search_rank::ranked_admitted_indices(query, &rows))
        };
        order.apply(cards);
    }
}

fn reorder_admitted<T, I>(rows: &mut Vec<T>, order: I)
where
    I: IntoIterator<Item = usize>,
    I::IntoIter: ExactSizeIterator,
{
    let order = order.into_iter();
    let mut indexed: Vec<_> = std::mem::take(rows).into_iter().map(Some).collect();
    debug_assert_eq!(indexed.len(), order.len());
    rows.extend(order.map(|i| indexed[i].take().expect("unique admitted rank ordinal")));
}

#[derive(Clone)]
struct StoreContinuationFocus {
    tab: SearchTab,
    key: projection::StoreRetryKey,
    provider_generation: u64,
    previous: HashSet<AppId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GridFocusStamp {
    tab: SearchTab,
    anchor: FocusAnchor,
    slot: usize,
}

/// Emitted by a successful local card activation only. A negative slide or
/// a remembered AppID alone is not proof that this Search visit opened it.
#[derive(Clone, Copy)]
struct LocalDetailExit {
    stamp: GridFocusStamp,
    child_epoch: u64,
    parent_depth: usize,
}

impl LocalDetailExit {
    fn capture(bp: &BigPicture, from_epoch: u64, stamp: GridFocusStamp) -> Option<Self> {
        let depth = bp.stack.len().checked_sub(1)?;
        let own_child = match (stamp.anchor, bp.page()) {
            (FocusAnchor::Row(key), Page::Game(id)) => key.app == id
                && (key.source == Source::Library
                    || (key.source == Source::Hidden && stamp.tab == SearchTab::Hidden)),
            (FocusAnchor::Friend { key, .. }, Page::Friend(id) | Page::Chat(ChatTarget::Friend(id))) =>
                key.steam_id == id,
            // The shortcut opener already proved the scoped owner/key and
            // wrote its matching opaque visit token before pushing this page.
            (FocusAnchor::Shortcut(_), Page::Embedded(route, Some(_))) =>
                route == super::super::shortcuts::DETAIL_ROUTE,
            _ => false,
        };
        (own_child && depth > 0 && bp.stack[depth - 1] == Page::Search
            && bp.page_focus_epoch == from_epoch.wrapping_add(1))
            .then_some(Self { stamp, child_epoch: bp.page_focus_epoch, parent_depth: depth })
    }

    fn returned(self, bp: &BigPicture, tab: SearchTab) -> bool {
        bp.page() == Page::Search && bp.slide < 0.0 && bp.stack.len() == self.parent_depth
            && bp.page_focus_epoch == self.child_epoch.wrapping_add(1)
            && self.stamp.tab == tab
    }

    fn focused(self, focus: Option<Id>) -> bool {
        focus == Some(focus_id(self.stamp.anchor))
            || matches!(self.stamp.anchor, FocusAnchor::Shortcut(key) if focus == Some(key.key))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridFocusChange {
    Unchanged,
    Reveal(FocusAnchor),
    Retire,
}

/// An earlier slot is only a geometry hint. Resolve against the current
/// projection by source + identity, never by the occupant of that slot.
fn grid_focus_change(
    previous: Option<GridFocusStamp>, tab: SearchTab, focused: Option<Id>,
    anchors: impl IntoIterator<Item = (usize, FocusAnchor)>,
) -> GridFocusChange {
    let Some(old) = previous.filter(|old| old.tab == tab && focused == Some(focus_id(old.anchor)))
    else { return GridFocusChange::Unchanged };
    match anchors.into_iter().find(|&(_, anchor)| match (old.anchor, anchor) {
        (FocusAnchor::Friend { key: old_key, .. }, FocusAnchor::Friend { key, .. }) => {
            old_key == key
        }
        (old, next) => old == next,
    }) {
        Some((slot, _)) if slot == old.slot => GridFocusChange::Unchanged,
        Some((_, anchor)) => GridFocusChange::Reveal(anchor),
        None => GridFocusChange::Retire,
    }
}

/// All deduplicates a Steam AppID to its admitted Library row. Carry only
/// the selection, never the outgoing Store action or a positional identity.
fn promoted_all_library_anchor(
    stamp: GridFocusStamp, visit: &Visit, owner: &Owner, query: &str, epoch: u64,
    anchors: impl IntoIterator<Item = (usize, FocusAnchor)>,
) -> Option<FocusAnchor> {
    let FocusAnchor::Row(old) = stamp.anchor else { return None };
    if stamp.tab != SearchTab::All || visit.scope != Scope::All
        || old.source != Source::Store || !visit.current(old, owner, query, epoch)
    {
        return None;
    }
    let new = visit.key(Source::Library, old.app);
    let replacement = FocusAnchor::Row(new);
    (visit.current(new, owner, query, epoch)
        && anchors.into_iter().any(|(_, anchor)| anchor == replacement)).then_some(replacement)
}

/// Only Back can leave a missing result's position as a *focus* hint. Stay in
/// the current tab's admitted grid and the same result source: a Library game
/// becoming hidden must not move A to that game's Store card, for example.
fn returned_grid_neighbor(
    visit: &Visit, old: GridFocusStamp, anchors: impl IntoIterator<Item = (usize, FocusAnchor)>,
) -> Option<FocusAnchor> {
    let FocusAnchor::Row(prior) = old.anchor else { return None };
    if visit.key(prior.source, prior.app) != prior {
        return None;
    }
    anchors.into_iter().filter(|&(_, anchor)| {
        matches!(anchor, FocusAnchor::Row(row)
            if row.source == prior.source && visit.key(row.source, row.app) == row)
    }).min_by_key(|&(slot, _)| {
        let rows = (slot / SEARCH_GRID_COLUMNS).abs_diff(old.slot / SEARCH_GRID_COLUMNS);
        let cols = (slot % SEARCH_GRID_COLUMNS).abs_diff(old.slot % SEARCH_GRID_COLUMNS);
        (rows.saturating_add(cols), slot.abs_diff(old.slot), slot)
    }).map(|(_, anchor)| anchor)
}

fn append_store_more(cards: &mut Vec<UnifiedCard<'_>>, tab: SearchTab, visit: &Visit) {
    if matches!(tab, SearchTab::All | SearchTab::Store) {
        if let Some(key) = visit.store_more_key() {
            cards.push(UnifiedCard::GoToStore(key));
        }
        if let Some((key, ticket)) = visit.store_continue() {
            cards.push(UnifiedCard::ContinueStore(key, ticket));
        }
    }
}

fn open_store_more(bp: &mut BigPicture, visit: &mut Visit, key: projection::StoreRetryKey,
    owner: &Owner, now: f64) -> bool {
    let query = bp.query.trim();
    if bp.page() != Page::Search || bp.search_osk_open || bp.submitted != query
        || !visit.more_current(key, owner, query, bp.query_changed.to_bits()) {
        return false;
    }
    let page = Page::Embedded("store".into(), Some(format!("search:{query}")));
    let previous = bp.page_focus_epoch;
    bp.open(page.clone(), now);
    if bp.page() != page || bp.page_focus_epoch == previous {
        return false;
    }
    visit.remember_focus(FocusAnchor::StoreMore(key));
    // The successful, fresh visit cannot adopt the old extension navigation.
    bp.embedded = None;
    true
}

// A zero-card category can be a partition of a *partial* library reply.
// Only complete source evidence certifies that matching category is empty.
fn complete_empty_category<T>(rows: &Projection<T>) -> bool {
    matches!(rows, Projection::Ready(_) | Projection::Empty)
}

/// The blank Store tab has no dispatched query, not a failed search. Its
/// empty grid is neutral unless the current owner has a real access limit.
fn store_access_notice(owner: &Owner, link: client::Link) -> Option<&'static str> {
    if !owner.store_allowed {
        Some(t!("Restricted by Family View PIN"))
    } else if owner.current_offline() {
        match link {
            client::Link::Offline => Some(t!("Offline")),
            client::Link::Reconnecting { .. } => Some(t!("Reconnecting…")),
            client::Link::Online => Some(t!("Store unavailable")),
        }
    } else if !owner.can_read_store() {
        Some(t!("Store unavailable"))
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum StoreLibraryProvenance {
    CurrentLicense,
    BrowseOnly,
    NotInCurrentCatalog,
    Unknown,
}

/// Display and navigation evidence only; this is not a launch permit.
/// A local installation, held display row, or an incomplete publication is
/// not proof of a current license or a reason to offer a purchase.
pub(super) fn store_library_provenance(
    state: &client::State, app: AppId, installed: bool,
) -> StoreLibraryProvenance {
    use StoreLibraryProvenance::*;
    if app == 0 {
        return Unknown;
    }
    if state.has_current_catalog_license(app) {
        return CurrentLicense;
    }
    if installed || state.apps.as_ref().and_then(|apps| apps.get(&app))
        .is_some_and(|row| row.app_id == app)
    {
        return BrowseOnly;
    }
    if state.online() && state.launch_epoch != 0 && state.catalog_license_epoch == state.launch_epoch
        && state.current_catalog_license.as_ref().is_some_and(|receipt|
            crate::offline_ui::session_owner(state) == Some(receipt.owner)
                && receipt.epoch == state.launch_epoch && receipt.turn != 0
                && state.catalog_license_retired_turn != receipt.turn
                && receipt.apps.as_ref().is_some_and(|apps| !apps.contains(&app)))
    {
        return NotInCurrentCatalog;
    }
    Unknown
}

#[test]
fn w52_store_badges_use_live_complete_catalog_not_install_or_display_rows() {
    use StoreLibraryProvenance::*;
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 42, account: "fixture".into() });
    state.apply(&client::Event::LaunchEpoch { owner: 42, epoch: 8 });
    state.apps = Some(std::collections::BTreeMap::from([(
        440, model::OwnedApp { app_id: 440, ..Default::default() }
    )]));
    state.apply(&client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
        owner: 42, epoch: 8, turn: 2, apps: None,
    }));
    assert_eq!(store_library_provenance(&state, 440, false), BrowseOnly);
    assert_eq!(store_library_provenance(&state, 441, false), Unknown);
    assert_eq!(store_library_provenance(&state, 441, true), BrowseOnly);
    state.apply(&client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
        owner: 42, epoch: 8, turn: 2,
        apps: Some(std::sync::Arc::new(std::collections::BTreeSet::from([440]))),
    }));
    assert_eq!(store_library_provenance(&state, 440, false), CurrentLicense);
    assert_eq!(store_library_provenance(&state, 441, false), NotInCurrentCatalog);
    state.apply(&client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
        owner: 42, epoch: 8, turn: 2, apps: None,
    }));
    assert_eq!(store_library_provenance(&state, 440, false), BrowseOnly);
    assert_eq!(store_library_provenance(&state, 441, false), Unknown);
    state.apply(&client::Event::Link(client::Link::Offline));
    assert_eq!(store_library_provenance(&state, 441, true), BrowseOnly);
    assert_eq!(store_library_provenance(&state, 441, false), Unknown);
}

fn empty_store_results_label() -> String {
    let fallback = t!("No results");
    nonblank_search_label(i18n::steam_loc_or("#Search_NoResults", fallback), fallback)
}

/// The official grid displays its shared empty state only for a non-empty
/// search term. A complete empty idle category is neither a failure nor a
/// typed zero-hit result; unavailable/restricted/partial notices remain.
fn complete_search_empty_label(query_empty: bool) -> Option<String> {
    (!query_empty).then(empty_store_results_label)
}

fn store_before_poll<T>(query: &str, editor_fenced: bool) -> Projection<T> {
    // Match the field's dispatch policy. A lone ideograph can auto-submit;
    // a lone Latin/other non-Han character does not have a debounce deadline.
    if !editor_fenced && !query.is_empty() && !super::store_auto_query(query) {
        Projection::AwaitingSubmit
    } else {
        Projection::Loading
    }
}

fn store_submit_notice(query: &str) -> String {
    t!("Search the store for “{q}”", q = query).to_string()
}

fn projected_store_stage<T>(waiting_for_locale: bool, rows: &Projection<T>)
    -> crate::bigpicture::qa_state::SearchStoreStage {
    use crate::bigpicture::qa_state::SearchStoreStage as Stage;
    match rows {
        Projection::Loading if waiting_for_locale => Stage::LocaleWait,
        Projection::Loading | Projection::Partial(_, PartialStatus::Loading) => Stage::Loading,
        Projection::Ready(_) | Projection::Empty => Stage::Ready,
        Projection::Error(_) => Stage::Failed,
        Projection::Unavailable | Projection::AwaitingSubmit
            | Projection::Partial(_, PartialStatus::Offline) => Stage::Unavailable,
    }
}

fn key() -> Id {
    Id::unique("bp-native-search-sources")
}

fn ext_key() -> Id {
    Id::unique("bp-native-search-tab-ext")
}

fn tab_focus_id(tab: SearchTab) -> Id {
    Id::unique(("bp-search-tab", tab))
}

fn search_has_foreground(ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && crate::bigpicture::handoff::focused(ui.ctx())
}

/// A retired category still needs current focus geometry on the transition
/// paint. IME and covered frames, unlike a category change, own the body.
fn search_body_registers(ui: &Ui, browse: bool, editor_fenced: bool) -> bool {
    browse && !editor_fenced && search_has_foreground(ui)
}

fn settle_retired_search_tab_focus(bp: &mut BigPicture, editor_fenced: bool) {
    let header = top_search_id();
    let target = if bp.search_osk_open || editor_fenced || bp.focus.current == Some(header) {
        header
    } else {
        tab_focus_id(SearchTab::All)
    };
    let _ = bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.focus.redirect_direction(target);
    bp.preferred = Some(target);
}

/// A shoulder edge owns this frame's tab action; an old pill cannot consume
/// A and override the destination.
fn begin_shoulder_tab(
    bp: &mut BigPicture, ui: &Ui, tab: SearchTab, tabs: &[SearchTab], lb: bool, rb: bool,
) -> Option<SearchTab> {
    // A shoulder bypasses the painted pill receipt: enforce the same
    // physical input pass and foreground before taking or retargeting A.
    if !ui.is_visible() || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
        || !crate::bigpicture::handoff::focused(ui.ctx())
    {
        return None;
    }
    let next = tab.shoulder(lb, rb, tabs)?;
    if next == tab {
        return None;
    }
    let _ = bp.focus.take_press();
    Some(next)
}

fn selected_search_tab(current: SearchTab, shoulder: Option<SearchTab>, pill: Option<SearchTab>) -> SearchTab {
    // The already admitted shoulder edge owns category changes even when a
    // pointer is simultaneously released on the outgoing pill.
    shoulder.or(pill).unwrap_or(current)
}

fn settle_switched_tab_focus(bp: &mut BigPicture, next: SearchTab, by_shoulder: bool) {
    let target = tab_focus_id(next);
    bp.preferred = Some(target);
    let _ = bp.focus.take_press();
    if by_shoulder || bp.focus.current != Some(target) {
        bp.focus.redirect_direction(target);
    }
}

fn restore_search_result_focus(bp: &mut BigPicture, visit: &Visit) {
    // Same-query Back may lack the ordinary stack's pointer focus. Restore
    // any exact semantic result anchor, not only Friends. The actual
    // registered current grid revalidates it and reveals its current rect.
    // The existing Non-Steam detail opener saves the Library's raw key.
    // Only its exact retained Search anchor may turn that key into a result.
    if let Some(anchor @ FocusAnchor::Shortcut(shortcut)) = visit.focus_anchor()
        && bp.focus.current == Some(shortcut.key)
    {
        bp.focus.current = Some(focus_id(anchor));
    }
    if bp.focus.current.is_none()
        && let Some(anchor) = visit.focus_anchor()
    {
        bp.focus.current = Some(focus_id(anchor));
    }
    if visit.focus_anchor().is_some_and(|anchor| bp.focus.current == Some(focus_id(anchor))) {
        bp.focus.moved = true;
    }
}

fn focus_id(anchor: FocusAnchor) -> Id {
    match anchor {
        FocusAnchor::Row(key) => Id::unique(("bp-search-row", key)),
        FocusAnchor::Shortcut(key) => Id::unique(("bp-search-shortcut-row", key)),
        FocusAnchor::Friend { key, .. } => Id::unique(("bp-search-friend-row", key)),
        FocusAnchor::Retry(key) => Id::unique(("bp-search-store-retry", key)),
        FocusAnchor::StoreMore(key) => Id::unique(("bp-search-store-more", key)),
        FocusAnchor::StoreContinue(key) => Id::unique(("bp-search-store-continue", key)),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FriendGridUpdate {
    Unchanged,
    Reveal,
    Replaced,
}

/// Do not take focus back after the user has moved it. When the selected
/// friend disappears, the nearest current friend is a focus-only fallback.
fn reconcile_friend_grid(
    bp: &mut BigPicture, visit: &Visit, cards: &[UnifiedCard<'_>],
) -> FriendGridUpdate {
    let Some(prior @ FocusAnchor::Friend { key: prior_key, slot }) = visit.focus_anchor()
    else { return FriendGridUpdate::Unchanged };
    if bp.focus.current != Some(focus_id(prior))
        || matches!(cards.get(slot), Some(UnifiedCard::Friend(friend)) if friend.steam_id == prior_key.steam_id)
    {
        return FriendGridUpdate::Unchanged;
    }
    let rows = cards.iter().enumerate().filter_map(|(slot, item)| match item {
        UnifiedCard::Friend(friend) => Some((slot, friend.steam_id)),
        _ => None,
    });
    match visit.restore_friend_focus(prior, rows, SEARCH_GRID_COLUMNS) {
        Some(next @ FocusAnchor::Friend { key, .. }) if key != prior_key => {
            let _ = bp.focus.take_press();
            bp.focus.redirect_direction(focus_id(next));
            FriendGridUpdate::Replaced
        }
        Some(next) if next != prior => {
            // The host reveals the registered Page rect in the new ordering.
            bp.focus.moved = true;
            FriendGridUpdate::Reveal
        }
        _ => FriendGridUpdate::Unchanged,
    }
}

fn is_tool_app_parts(kind: Option<&str>, title: &str) -> bool {
    if let Some(kind) = kind {
        if kind.eq_ignore_ascii_case("tool")
            || kind.eq_ignore_ascii_case("sdk")
            || kind.eq_ignore_ascii_case("driver")
            || kind.eq_ignore_ascii_case("config")
        {
            return true;
        }
        if kind.eq_ignore_ascii_case("game")
            || kind.eq_ignore_ascii_case("demo")
            || kind.eq_ignore_ascii_case("music")
        {
            return false;
        }
    }
    let lower = title.to_ascii_lowercase();
    lower.contains("proton")
        || lower.contains("steam linux runtime")
        || lower.contains("steamworks common redistributables")
        || lower.contains("dedicated server")
        || lower.contains(" sdk")
        || lower.ends_with("sdk")
}

fn is_tool_app(state: &client::State, app_id: AppId, title: &str) -> bool {
    let kind = state
        .apps
        .as_ref()
        .and_then(|apps| apps.get(&app_id))
        .map(|app| app.kind.as_str());
    is_tool_app_parts(kind, title)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct IdleLibraryCounts {
    games: usize,
    tools: usize,
}

#[derive(Clone)]
struct CachedIdleLibraryCounts {
    apps_revision: u64,
    local_revision: u64,
    visibility: LibraryVisibility,
    counts: IdleLibraryCounts,
}

fn library_visibility(owner: &Owner, f: &mut Frame) -> Option<LibraryVisibility> {
    with_library(f.app, f.actions, |lib, cx| {
        if owner.account != cx.state.steam_id {
            return None;
        }
        let hidden = if owner.demo {
            lib.hidden_set()
        } else {
            lib.managed_hidden(owner.account, cx.state.steam_id)?.clone()
        };
        Some(LibraryVisibility::new(cx.state.steam_id, lib.collections_rev(), hidden))
    })
    .flatten()
}

// The ordinary global_library_hits helper deliberately withholds hidden
// games. Keep that cache unchanged; this separately keyed projection uses the
// exact same owner/hidden snapshot, title matching and ranking.
#[derive(Clone)]
struct CachedHiddenRows {
    query: String,
    visibility: LibraryVisibility,
    revisions: (u64, u64, u64),
    prefer_han: bool,
    rows: LibraryHits,
}

fn hidden_library_rows(
    state: &client::State,
    local: &local::LocalState,
    proof: &LibraryVisibility,
    raw: &str,
    prefer_han: bool,
) -> Option<LibraryHits> {
    if state.steam_id == 0 || state.steam_id != proof.owner {
        return None;
    }
    let query = library_search::Query::new(raw);
    if query.is_empty() || proof.hidden.is_empty() {
        return Some(Default::default());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let aliases = library_search::copy_titles(
        local.installations.iter().map(|g| (g.app_id, g.name.as_str())),
    );
    let history: std::collections::HashMap<_, _> = state.player_games
        .get(&state.steam_id).and_then(|r| r.as_ref().ok()).into_iter().flatten()
        .map(|g| (g.app_id, g.name.as_str())).collect();
    let mut rank_aliases = std::collections::HashMap::<AppId, Vec<&str>>::new();
    let mut rows: Vec<_> = crate::builtin::entries(state, local).iter()
        .filter(|e| e.app_id != 0 && proof.hidden.contains(&e.app_id))
        .filter_map(|e| {
            let names = [e.name, e.installed.map_or("", |g| g.name.as_str()),
                history.get(&e.app_id).copied().unwrap_or("")];
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let names = library_search::expand_titles(&names,
                aliases.get(&e.app_id).map(Vec::as_slice));
            let title = super::global_search_title(&query, &names, false, prefer_han)?;
            // Rank only aliases that admitted this same, still-hidden AppID.
            for (i, &name) in names.iter().enumerate() {
                if !name.is_empty() && name != title && !names[..i].contains(&name) {
                    rank_aliases.entry(e.app_id).or_default().push(name);
                }
            }
            Some((e.app_id, title.to_owned(), e.installed.is_some()))
        }).collect();
    library_search::rank_filtered_entries_with_aliases(raw, &mut rows,
        |(id, title, installed)| (*id, title.as_str(), *installed, 0),
        |id| rank_aliases.get(&id).map_or(&[], Vec::as_slice));
    // Same AppID must not produce more than one live hidden card/count.
    let mut seen = std::collections::HashSet::new();
    rows.retain(|(id, _, _)| seen.insert(*id));
    Some(std::sync::Arc::new(rows))
}

fn cached_hidden_rows(owner: &Owner, ui: &Ui, f: &Frame, proof: &LibraryVisibility, raw: &str) -> Option<LibraryHits> {
    if owner.demo || owner.account == 0 || owner.account != f.app.state.steam_id
        || owner.account != proof.owner
    {
        return None;
    }
    if raw.trim().is_empty() { return Some(Default::default()); }
    let revisions = (f.app.apps_rev, f.app.local_rev, f.app.player_games_rev);
    let prefer_han = i18n::language() == i18n::Lang::SimplifiedChinese;
    let id = Id::unique("bp-native-search-hidden");
    if let Some(cached) = ui.ctx().data(|d| d.get_temp::<CachedHiddenRows>(id))
        && cached.query == raw && cached.visibility == *proof
        && cached.revisions == revisions && cached.prefer_han == prefer_han
    {
        return Some(cached.rows);
    }
    let rows = hidden_library_rows(&f.app.state, &f.app.local, proof, raw, prefer_han)?;
    ui.ctx().data_mut(|d| d.insert_temp(id, CachedHiddenRows {
        query: raw.to_owned(), visibility: proof.clone(), revisions, prefer_han, rows: rows.clone(),
    }));
    Some(rows)
}

fn count_idle_library(
    state: &client::State,
    local: &local::LocalState,
    visibility: &LibraryVisibility,
) -> Option<IdleLibraryCounts> {
    if state.steam_id == 0 || state.steam_id != visibility.owner || state.apps.is_none() {
        return None;
    }
    let mut counts = IdleLibraryCounts::default();
    for row in crate::builtin::entries(state, local) {
        if row.app_id == 0 || row.owned.is_none() || visibility.hidden.contains(&row.app_id) {
            continue;
        }
        if is_tool_app(state, row.app_id, row.name) {
            counts.tools += 1;
        } else {
            counts.games += 1;
        }
    }
    Some(counts)
}

// Cache the actual owned projection independently from per-tab counts. The
// Steam read-only sort source has its own poll deadline: editing a local
// preference invalidates only the ordered projection, not the disk cache.
#[derive(Clone, PartialEq, Eq)]
struct IdleRowsKey {
    visibility: LibraryVisibility,
    revisions: (u64, u64, u64),
    session: (u64, u64),
    local_sort_revision: Option<u64>,
}

#[derive(Clone)]
struct CachedIdleRows {
    key: IdleRowsKey,
    steam_names: Arc<SortOverrides>,
    rows: LibraryHits,
}

type SortOverrides = std::collections::HashMap<AppId, String>;
type SortStamp = (u64, std::time::SystemTime);
type SortReceiver = std::sync::mpsc::Receiver<SortObservation>;
const SORT_CACHE_LIMIT: u64 = 4 * 1024 * 1024;
const SORT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
const SORT_RECEIPT_POLL: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
struct SortIdentity {
    account: SteamId,
    session: (u64, u64),
    path: std::path::PathBuf,
}

#[derive(Clone)]
struct SortTicket {
    identity: SortIdentity,
    visit_generation: u64,
    request_generation: u64,
}

struct SortRequest {
    ticket: SortTicket,
    reuse_stamp: Option<SortStamp>,
}

#[derive(Debug)]
enum SortObservation {
    Unchanged,
    // A valid empty map is successful; it replaces the last good contents.
    Ready(SortStamp, SortOverrides),
    Missing,
    Failed,
}

#[derive(Clone)]
struct SortFlight {
    ticket: SortTicket,
    receipt: Arc<std::sync::Mutex<SortReceiver>>,
}

impl SortFlight {
    fn try_observe(&self) -> Option<SortObservation> {
        use std::sync::mpsc::TryRecvError;
        match self.receipt.try_lock().ok()?.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(SortObservation::Failed),
        }
    }
}

// One context-owned slot survives query/page/account changes so a retired slow
// read cannot overlap a replacement. It carries no UI handle into the worker.
#[derive(Clone, Default)]
struct CachedSteamSort {
    identity: Option<SortIdentity>,
    visit: Option<(u64, u64)>,
    visit_generation: u64,
    request_generation: u64,
    stamp: Option<SortStamp>,
    overrides: Arc<SortOverrides>,
    failures: u32,
    next_probe: Option<std::time::Instant>,
    in_flight: Option<SortFlight>,
}

impl CachedSteamSort {
    fn select(&mut self, identity: Option<SortIdentity>, visit: Option<(u64, u64)>) {
        let identity_changed = self.identity != identity;
        if identity_changed {
            self.identity = identity;
            self.stamp = None;
            self.replace_overrides(SortOverrides::new());
            self.failures = 0;
            self.next_probe = None;
        }
        let visit = self.identity.as_ref().and(visit);
        if identity_changed || self.visit != visit {
            self.visit = visit;
            self.visit_generation = self.visit_generation.wrapping_add(1);
        }
    }

    fn replace_overrides(&mut self, names: SortOverrides) {
        if !self.overrides.is_empty() || !names.is_empty() {
            self.overrides = Arc::new(names);
        }
    }

    fn accept(&mut self, ticket: &SortTicket, result: SortObservation, now: std::time::Instant) {
        if self.visit.is_none()
            || self.identity.as_ref() != Some(&ticket.identity)
            || self.visit_generation != ticket.visit_generation
            || self.request_generation != ticket.request_generation
        {
            return;
        }
        let delay = match result {
            SortObservation::Failed => {
                // Stat must not suppress a retry after a failed read, even
                // if the file copied its previous size and timestamp.
                self.failures = (self.failures + 1).min(4);
                SORT_POLL_INTERVAL * (1 << (self.failures - 1))
            }
            observed => {
                self.failures = 0;
                match observed {
                    SortObservation::Ready(stamp, names) => {
                        self.stamp = Some(stamp);
                        self.replace_overrides(names);
                    }
                    SortObservation::Missing => {
                        self.stamp = None;
                        self.replace_overrides(SortOverrides::new());
                    }
                    SortObservation::Unchanged | SortObservation::Failed => {}
                }
                SORT_POLL_INTERVAL
            }
        };
        self.next_probe = Some(now + delay);
    }

    fn tick(
        &mut self,
        now: std::time::Instant,
        launch: impl FnOnce(SortRequest) -> std::io::Result<SortReceiver>,
    ) -> Option<std::time::Duration> {
        if let Some(result) = self.in_flight.as_ref().and_then(SortFlight::try_observe)
            && let Some(flight) = self.in_flight.take()
        {
            self.accept(&flight.ticket, result, now);
        }
        self.visit?;
        if self.in_flight.is_some() {
            return Some(SORT_RECEIPT_POLL);
        }
        if let Some(next) = self.next_probe && next > now {
            return Some(next - now);
        }
        self.request_generation = self.request_generation.wrapping_add(1);
        let ticket = SortTicket {
            identity: self.identity.clone()?,
            visit_generation: self.visit_generation,
            request_generation: self.request_generation,
        };
        let reuse_stamp = if self.failures == 0 { self.stamp } else { None };
        match launch(SortRequest { ticket: ticket.clone(), reuse_stamp }) {
            Ok(receipt) => {
                self.in_flight = Some(SortFlight {
                    ticket, receipt: Arc::new(std::sync::Mutex::new(receipt)),
                });
                Some(SORT_RECEIPT_POLL)
            }
            Err(_) => {
                self.accept(&ticket, SortObservation::Failed, now);
                self.next_probe.map(|next| next - now)
            }
        }
    }
}

fn idle_steam_names(
    ctx: &egui::Context, identity: Option<SortIdentity>, visit: Option<(u64, u64)>,
) -> Arc<SortOverrides> {
    let (names, wake) = ctx.data_mut(|data| {
        let sort = data.get_temp_mut_or_default::<CachedSteamSort>(Id::unique("re5-search-sort-io"));
        sort.select(identity, visit);
        let wake = sort.tick(std::time::Instant::now(), start_sort_reader);
        (Arc::clone(&sort.overrides), wake)
    });
    // Timed, non-blocking receipt collection only while an eligible blank
    // Search owns the result. The worker cannot repaint a departed visit.
    if let Some(delay) = wake { ctx.request_repaint_after(delay); }
    names
}

impl CachedIdleRows {
    fn matching_session(&self, key: &IdleRowsKey) -> bool {
        self.key.visibility.owner == key.visibility.owner && self.key.session == key.session
    }

    fn reconcile(previous: Option<&Self>, key: IdleRowsKey, steam_names: Arc<SortOverrides>,
        rebuild: impl FnOnce(&SortOverrides) -> Option<LibraryHits>) -> Option<Self>
    {
        let rows = if let Some(old) = previous.filter(|old| old.key == key
            && Arc::ptr_eq(&old.steam_names, &steam_names))
        {
            Arc::clone(&old.rows)
        } else {
            rebuild(&steam_names)?
        };
        Some(Self { key, steam_names, rows })
    }
}

// Steam AppStore.GetCustomSortAs reads the decimal AppID's "sa" from
// user-config namespace 3. Its disk envelope is a list of [key, entry]
// pairs; entry.value itself is serialized JSON. Never look at another user.
fn sort_cache_path(root: &std::path::Path, owner: SteamId) -> Option<std::path::PathBuf> {
    (owner != 0 && root.is_absolute()).then(|| root.join("userdata")
        .join(model::account_id(owner).to_string()).join("config/cloud-storage-namespace-3.json"))
}

fn parse_sort_overrides(bytes: &[u8]) -> Option<SortOverrides> {
    let mut out = SortOverrides::new();
    let serde_json::Value::Array(entries) = serde_json::from_slice(bytes).ok()? else {
        return None;
    };
    for pair in entries {
        let Some([key, entry]) = pair.as_array().map(Vec::as_slice) else { continue; };
        let Some(key) = key.as_str() else { continue; };
        let Some(id) = key.parse::<AppId>().ok().filter(|id| *id != 0) else { continue; };
        if entry.get("key").and_then(|k| k.as_str()) != Some(key) { continue; }
        out.remove(&id);
        if entry.get("is_deleted").is_some_and(|v| v.as_bool() != Some(false)) { continue; }
        let Some(raw) = entry.get("value").and_then(|v| v.as_str()) else { continue; };
        let value = serde_json::from_str::<serde_json::Value>(raw).ok()?;
        if let Some(sort_as) = value.get("sa").and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty()) {
            out.insert(id, sort_as.to_owned());
        }
    }
    Some(out)
}

fn sort_stamp(meta: &std::fs::Metadata) -> Option<SortStamp> {
    (meta.is_file() && meta.len() <= SORT_CACHE_LIMIT).then_some((meta.len(), meta.modified().ok()?))
}

fn observe_sort_file(path: &std::path::Path, reuse_stamp: Option<SortStamp>) -> SortObservation {
    use std::io::{ErrorKind, Read};
    let before = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return SortObservation::Missing,
        Err(_) => return SortObservation::Failed,
    };
    let Some(stamp) = sort_stamp(&before) else { return SortObservation::Failed; };
    if reuse_stamp == Some(stamp) {
        return SortObservation::Unchanged;
    }
    let Ok(file) = std::fs::File::open(path) else { return SortObservation::Failed; };
    if file.metadata().ok().as_ref().and_then(sort_stamp) != Some(stamp) {
        return SortObservation::Failed;
    }
    let mut bytes = Vec::new();
    if file.take(SORT_CACHE_LIMIT + 1).read_to_end(&mut bytes).is_err()
        || bytes.len() as u64 != stamp.0
        || std::fs::symlink_metadata(path).ok().as_ref().and_then(sort_stamp) != Some(stamp)
    {
        return SortObservation::Failed;
    }
    match parse_sort_overrides(&bytes) {
        Some(overrides) => SortObservation::Ready(stamp, overrides),
        None => SortObservation::Failed,
    }
}

fn start_sort_reader(request: SortRequest) -> std::io::Result<SortReceiver> {
    let (reply, receipt) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new().name("search-sort-read".into()).spawn(move || {
        let result = observe_sort_file(&request.ticket.identity.path, request.reuse_stamp);
        let _ = reply.send(result);
    })?;
    Ok(receipt)
}

fn idle_sort_key<'a>(app: AppId, display: &'a str, local_names: Option<&'a BTreeMap<AppId, String>>,
    steam_names: &'a SortOverrides) -> &'a str
{
    local_names.and_then(|names| names.get(&app)).map(String::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| steam_names.get(&app).map(String::as_str))
        .unwrap_or(display)
}

fn idle_rows(state: &client::State, local: &local::LocalState, proof: &LibraryVisibility,
    local_names: Option<&BTreeMap<AppId, String>>, overrides: &SortOverrides) -> Option<LibraryHits> {
    if state.steam_id == 0 || state.steam_id != proof.owner || state.apps.is_none() {
        return None;
    }
    let mut rows: Vec<_> = crate::builtin::entries(state, local).into_iter()
        .filter(|row| row.app_id != 0 && row.owned.is_some() && !proof.hidden.contains(&row.app_id))
        .map(|row| (row.app_id, row.name.to_owned(), row.installed.is_some()))
        .collect();
    rows.sort_unstable_by(|a, b| {
        let ka = idle_sort_key(a.0, &a.1, local_names, overrides);
        let kb = idle_sort_key(b.0, &b.1, local_names, overrides);
        crate::bigpicture::search_rank::cmp_normalized(ka, kb).then_with(|| a.0.cmp(&b.0))
    });
    Some(std::sync::Arc::new(rows))
}

fn idle_sort_authority(state: &client::State, demo: bool, exiting: bool, requested: SteamId) -> Option<SteamId> {
    // Use the same authenticated viewer contract as the ordinary native
    // Library. Connecting can keep the previous SteamID and catalog intact,
    // so equality of the cached ID alone is not authority to read sort names.
    super::library_sort_name_owner(state, demo, exiting).filter(|owner| *owner == requested)
}

fn cached_idle_rows(owner: &Owner, ui: &Ui, f: &Frame, visibility: LibraryVisibility,
    sort_owner: Option<SteamId>, steam_names: Arc<SortOverrides>,
) -> Option<LibraryHits> {
    let id = Id::unique("re5-search-owned-idle");
    if owner.demo || owner.account == 0 || owner.account != f.app.state.steam_id
        || owner.account != visibility.owner || f.app.state.apps.is_none()
    {
        ui.ctx().data_mut(|d| d.remove::<CachedIdleRows>(id));
        return None;
    }
    let key = IdleRowsKey {
        visibility,
        revisions: (f.app.apps_rev, f.app.local_rev, f.app.player_games_rev),
        session: search_session(f),
        // C09's owner-specific monotonic stamp changes for real edits including
        // clearing the last key. None differs from a genuine revision zero
        // so losing authority immediately retires the previous sort order.
        // No map cloning/equality/hash in a hot frame.
        local_sort_revision: sort_owner.map(|owner| f.app.prefs.bp_library_sort_revision(owner)),
    };
    let cached = ui.ctx().data(|d| d.get_temp::<CachedIdleRows>(id))
        .filter(|old| old.matching_session(&key));
    let current = CachedIdleRows::reconcile(cached.as_ref(), key.clone(), steam_names, |overrides| {
        idle_rows(&f.app.state, &f.app.local, &key.visibility,
            sort_owner.and_then(|owner| f.app.prefs.bp_library_sort_names(owner)), overrides)
    })?;
    let rows = Arc::clone(&current.rows);
    ui.ctx().data_mut(|d| d.insert_temp(id, current));
    Some(rows)
}

fn friends_source_ready(state: &client::State) -> bool {
    // Only a current actor-published roster distinguishes authenticated
    // empty from an unknown or retired population snapshot.
    state.steam_id != 0 && state.friend_request_roster_ready()
}

#[cfg(test)]
fn count_idle_friends(state: &client::State) -> Option<usize> {
    friends_source_ready(state).then(|| state.friend_count())
}

fn idle_library_counts(owner: &Owner, ui: &Ui, f: &mut Frame) -> Option<IdleLibraryCounts> {
    f.app.state.apps.as_ref()?;
    let visibility = library_visibility(owner, f)?;
    let apps_revision = f.app.apps_rev;
    let local_revision = f.app.local_rev;
    let id = Id::unique("bp-native-search-idle-library-counts");
    if let Some(cached) = ui.ctx().data(|d| d.get_temp::<CachedIdleLibraryCounts>(id))
        && cached.apps_revision == apps_revision
        && cached.local_revision == local_revision
        && cached.visibility == visibility
    {
        return Some(cached.counts);
    }
    let counts = count_idle_library(&f.app.state, &f.app.local, &visibility)?;
    ui.ctx().data_mut(|d| d.insert_temp(id, CachedIdleLibraryCounts {
        apps_revision, local_revision, visibility, counts,
    }));
    Some(counts)
}

// Partial is evidence for visible positive counts only. A zero requires a
// complete source, independently for each category and the unified library.
fn filtered_library_counts(
    rows: &Projection<LibraryHits>, partition: Option<&LibraryPartition>,
) -> (Option<usize>, Option<usize>, Option<usize>) {
    match (rows, partition) {
        (Projection::Empty, _) => (Some(0), Some(0), Some(0)),
        (Projection::Ready(_) | Projection::Partial(_, _), Some(p)) => {
            let complete = matches!(rows, Projection::Ready(_));
            let witnessed = |n| (complete || n > 0).then_some(n);
            (witnessed(p.hits.len()), witnessed(p.games.len()), witnessed(p.tools.len()))
        }
        _ => (None, None, None),
    }
}

fn merge_library_count(steam: Option<usize>, shortcuts: Option<usize>) -> Option<usize> {
    match (steam, shortcuts) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (Some(n), None) | (None, Some(n)) if n > 0 => Some(n),
        _ => None,
    }
}

fn read_idle_counts(owner: &Owner, ui: &Ui, f: &mut Frame, shortcuts: Option<usize>,
    friends: Option<usize>) -> SearchCounts {
    if owner.demo || owner.account == 0 || owner.account != f.app.state.steam_id {
        return SearchCounts::idle(None, None, None);
    }
    let library = idle_library_counts(owner, ui, f);
    // Never request a blank query or reuse matches/recommendations from another view.
    SearchCounts::idle(
        merge_library_count(library.map(|counts| counts.games), shortcuts),
        friends,
        library.map(|counts| counts.tools),
    )
}

fn matching_shortcut_rows(mut rows: Vec<ShortcutRow>, raw: &str) -> Vec<ShortcutRow> {
    let mut seen = HashSet::new();
    let duplicates: HashSet<_> = rows.iter()
        .filter_map(|row| (!seen.insert(row.key)).then_some(row.key))
        .collect();
    rows.retain(|row| !duplicates.contains(&row.key) && library_search::usable_title(&row.name));
    // Keep deterministic identity order for blank queries and rank equal
    // names by stable key; typed queries use the shared Library/Pinyin tiers.
    rows.sort_by(|a, b| crate::bigpicture::search_rank::cmp_normalized(&a.name, &b.name)
        .then_with(|| a.key.value().cmp(&b.key.value())));
    if raw.trim().is_empty(){return rows;}
    let ordered=crate::bigpicture::search_rank::ranked_shortcut_indices(raw,
        rows.iter().enumerate().map(|(i,row)|(i,row.name.as_str(),"")));
    let mut rows:Vec<_>=rows.into_iter().map(Some).collect();
    ordered.into_iter().filter_map(|index|rows.get_mut(index).and_then(Option::take)).collect()
}

fn current_shortcut_rows(owner: &Owner, f: &mut Frame, query: &str) -> Option<Vec<ShortcutRow>> {
    if owner.demo || f.app.exiting || owner.account == 0
        || super::super::identity::viewer(&f.app.state) != Some(owner.account)
    {
        return None;
    }
    // Same projection and dual owner guard used by the native Library. Do
    // not import or discover new entries, and never infer rows from AppIDs.
    with_library(f.app, f.actions, |lib, cx| {
        if super::super::identity::viewer(cx.state) != Some(owner.account) {
            return None;
        }
        lib.bp_shortcut_count_for(owner.account)?;
        Some(lib.shortcut_rows(cx))
    }).flatten().map(|rows| matching_shortcut_rows(rows, query))
}

fn same_shortcut_card(painted: &ShortcutRow, live: &ShortcutRow) -> bool {
    painted.key == live.key && painted.name == live.name && painted.custom_cover == live.custom_cover
}

/// The server total is independent of the ranked (capped) result page and of
/// individual rows' local visibility classification. Only the current success
/// response can establish a total; never turn a missing total into items.len().
fn counted_store_projection(
    response: Option<Result<store::query::SearchPage, String>>,
    shown: impl FnMut(AppId) -> Option<bool>,
) -> (Projection<Vec<store::Item>>, Option<usize>) {
    let total = response.as_ref().and_then(|result| result.as_ref().ok())
        .and_then(|page| page.store_total).and_then(|total| usize::try_from(total).ok());
    let rows = store_projection(response.map(|result| result.map(|page| page.items)),
        |item| item.app_id, shown);
    (rows, total)
}

// A Store answer can retire or change during a horizontal tab animation
// without changing the submitted text or the owned-library visibility proof.
// Fence outgoing paint by the current capped, visible Store projection. This
// reads the already-polled result and never issues another request.
fn store_motion_witness<T>(
    rows: Option<&Projection<Vec<T>>>, total: Option<usize>, app_id: impl Fn(&T) -> AppId,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut stamp = std::collections::hash_map::DefaultHasher::new();
    total.hash(&mut stamp);
    if let Some(rows) = rows {
        std::mem::discriminant(rows).hash(&mut stamp);
        if let Projection::Partial(_, status) = rows {
            matches!(status, PartialStatus::Loading).hash(&mut stamp);
        }
        if let Projection::Ready(items) | Projection::Partial(items, _) = rows {
            items.len().hash(&mut stamp);
            for item in items {
                app_id(item).hash(&mut stamp);
            }
        }
    }
    stamp.finish()
}

// Cover snapshots are leases over ordered live source identities, not
// their counts. The Library partition has an exact Arc-backed generation;
// only the shorter already-projected auxiliary identities are hashed here.
fn ordered_motion_witness<T: std::hash::Hash>(rows: impl ExactSizeIterator<Item = T>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut stamp = std::collections::hash_map::DefaultHasher::new();
    rows.len().hash(&mut stamp);
    for row in rows {
        row.hash(&mut stamp);
    }
    stamp.finish()
}

/// Current-pass identities and the same ordered rank witness used by the
/// animation. No Persona, display/status/URL strings, or source authority
/// is retained across frames.
struct FriendSelection {
    ids: Vec<SteamId>,
    distinct: usize,
    motion: u64,
}

impl FriendSelection {
    fn empty() -> Self {
        Self { ids: Vec::new(), distinct: 0,
            motion: ordered_motion_witness(std::iter::empty::<SteamId>()) }
    }

    fn paint_for<T>(&self, tab: SearchTab, build: impl FnMut(SteamId) -> T) -> Vec<T> {
        if matches!(tab, SearchTab::All | SearchTab::Friends) {
            self.ids.iter().copied().map(build).collect()
        } else {
            Vec::new()
        }
    }
}

fn friend_body_tab(current: SearchTab, next: SearchTab, outgoing: bool) -> SearchTab {
    if outgoing { current } else { next }
}

fn current_friend_selection(state: &client::State, owner: &Owner, raw_query: &str,
    allow_idle: bool) -> Option<FriendSelection>
{
    (!owner.demo && owner.account == state.steam_id && friends_source_ready(state))
        .then(|| search_friend_selection(state, raw_query, allow_idle))
}

fn friend_aliases(persona: Option<&model::Persona>) -> [Option<&str>; 3] {
    persona.map_or([None; 3], |fr| [
        Some(fr.name.as_str()), fr.nickname.as_deref(), fr.game_name.as_deref(),
    ].map(|name| name.filter(|name| !name.is_empty())))
}

fn borrowed_friend_name(id: SteamId, persona: Option<&model::Persona>) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if let Some(fr) = persona {
        // Exactly Persona::display_name's fallback order, without copying
        // either known name. Unknown/nameless identities keep the numeric fallback.
        if let Some(name) = fr.nickname.as_deref().filter(|n| !n.is_empty()) {
            return Cow::Borrowed(name);
        }
        if !fr.name.is_empty() {
            return Cow::Borrowed(&fr.name);
        }
        return Cow::Owned(fr.steam_id.to_string());
    }
    Cow::Owned(id.to_string())
}

fn search_friend_selection(state: &client::State, raw_query: &str, allow_idle: bool) -> FriendSelection {
    struct Match<'a> {
        lookup_id: SteamId,
        steam_id: SteamId,
        name: std::borrow::Cow<'a, str>,
        aliases: [Option<&'a str>; 3],
    }
    let q = library_search::Query::new(raw_query);
    if q.is_empty() && !allow_idle {
        return FriendSelection::empty();
    }
    // friend_refs preserves the provider's raw-name idle order including
    // missing personas; no accepted Persona is cloned, even on a non-friend tab.
    let mut matches: Vec<_> = state.friend_refs().into_iter().filter_map(|(id, persona)| {
        let name = borrowed_friend_name(id, persona);
        let aliases = friend_aliases(persona);
        if !q.is_empty() {
            // Each term can use a different alias, but only for this peer.
            let names = [name.as_ref(), aliases[0].unwrap_or_default(),
                aliases[1].unwrap_or_default(), aliases[2].unwrap_or_default()];
            if !q.matches_any(&names) {
                return None;
            }
        }
        Some(Match { lookup_id: id, steam_id: persona.map_or(id, |fr| fr.steam_id),
            name, aliases: if q.is_empty() { [None; 3] } else { aliases } })
    }).collect();

    if !q.is_empty() {
        // Same stable typed rank order, including full SteamID tie-break.
        matches.sort_by(|a, b| crate::bigpicture::search_rank::cmp_normalized(&a.name, &b.name)
            .then_with(|| a.name.cmp(&b.name)).then_with(|| a.steam_id.cmp(&b.steam_id)));
        let order = {
            let rows: Vec<_> = matches.iter().map(|fr| (fr.name.as_ref(),
                fr.aliases.iter().flatten().copied().collect(), false)).collect();
            crate::bigpicture::search_rank::ranked_admitted_indices(raw_query, &rows)
        };
        reorder_admitted(&mut matches, order);
    }
    let motion = ordered_motion_witness(matches.iter().map(|fr|
        (fr.steam_id, fr.name.as_ref(), fr.aliases)));
    // Matching relationship keys are unique; preserve All's original
    // dedup by projected SteamID even if malformed provider data repeats one.
    let distinct = matches.iter().map(|fr| fr.steam_id).collect::<HashSet<_>>().len();
    let ids = matches.into_iter().map(|fr| fr.lookup_id).collect();
    FriendSelection { ids, distinct, motion }
}

/// Paint data is read from the current State after selecting the actual body;
/// the synchronous pass does not retain a borrow while polling Store or
/// changing tab/focus. No repeated matching or ranking of friend rows.
fn friend_search_hit(state: &client::State, id: SteamId, include_rank_aliases: bool) -> FriendSearchHit {
    let placeholder;
    let fr = match state.personas.get(&id) {
        Some(fr) => fr,
        None => {
            placeholder = model::Persona { steam_id: id, ..Default::default() };
            &placeholder
        },
    };
    let accent = if fr.in_game() {
        ssv::STEAM_FRIEND_IN_GAME
    } else if matches!(fr.state, model::PersonaState::Offline | model::PersonaState::Invisible) {
        ssv::STEAM_FRIEND_OFFLINE
    } else {
        ssv::STEAM_FRIEND_ONLINE
    };
    FriendSearchHit {
        steam_id: fr.steam_id,
        name: fr.display_name(),
        status: crate::shell::status_text(state, fr),
        avatar_url: model::art::avatar_full(fr.avatar_hash.as_deref()),
        accent,
        rank_aliases: if include_rank_aliases {
            friend_aliases(Some(fr)).into_iter().flatten().map(str::to_owned).collect()
        } else { Vec::new() },
    }
}

#[cfg(test)]
fn search_friends(state: &client::State, raw_query: &str) -> Vec<FriendSearchHit> {
    search_friend_selection(state, raw_query, false)
        .paint_for(SearchTab::Friends, |id| friend_search_hit(state, id, true))
}

fn search_session(f: &Frame) -> (u64,u64) {
    (f.app.state.launch_epoch, f.app.qam_identity_epochs().0)
}

fn owner(bp: &BigPicture, f: &Frame) -> Owner {
    let state = &f.app.state;
    Owner {
        account: state.steam_id,
        language: i18n::language().steam_name(),
        country: model::store_country(state.wallet.map(|w| w.1), state.country.trim()),
        online: state.online(),
        demo: f.app.demo,
        store_allowed: !bp.is_surface_pin_restricted(RestrictedSurface::Store),
    }
}

// The page Focus keeps every card reachable, including off-screen rows. That
// is a navigation contract, not permission to open a destination. Keep this
// witness local to the three Search card actions and the actual painted grid.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CardContactId {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy)]
struct CardContact(CardContactId, egui::Pos2);

fn card_contact(
    events: &[egui::Event], rect: Rect, mut down: Option<CardContact>,
) -> (Option<CardContact>, bool) {
    use egui::{Event, PointerButton, TouchPhase};
    let touch = down.is_some_and(|c| matches!(c.0, CardContactId::Touch(..)))
        || events.iter().any(|e| matches!(e, Event::Touch { .. }));
    let mut released = false;
    let inside = |c: CardContact, id, pos| c.0 == id && rect.contains(pos)
        && c.1.distance(pos) <= 12.0;
    for event in events {
        let (id, phase, pos) = match *event {
            Event::Touch { device_id, id, phase, pos, .. } =>
                (CardContactId::Touch(device_id, id), phase, pos),
            Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } if !touch =>
                (CardContactId::Mouse, if pressed { TouchPhase::Start } else { TouchPhase::End }, pos),
            Event::PointerMoved(pos) if !touch && down.is_some() =>
                (CardContactId::Mouse, TouchPhase::Move, pos),
            Event::WindowFocused(false) => return (None, false),
            Event::PointerGone if !touch && down.is_some() => return (None, false),
            _ => continue,
        };
        match phase {
            TouchPhase::Start if !released && down.is_none() && rect.contains(pos) =>
                down = Some(CardContact(id, pos)),
            TouchPhase::Move if down.is_some_and(|c| inside(c, id, pos)) => (),
            TouchPhase::End if !released && down.is_some_and(|c| inside(c, id, pos)) => {
                down = None;
                released = true;
            }
            _ => return (None, false),
        }
    }
    (down, released)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchActionAnchor {
    Result(FocusAnchor),
    Shortcut(projection::ShortcutKey, Id),
    Pill(SearchTab, u64),
    StoreContinue(projection::StoreRetryKey, NativeSearchNext),
}

impl From<FocusAnchor> for SearchActionAnchor {
    fn from(anchor: FocusAnchor) -> Self { Self::Result(anchor) }
}

impl SearchActionAnchor {
    fn id(self) -> Id {
        match self {
            Self::Result(anchor) => focus_id(anchor),
            Self::Shortcut(key, _) => focus_id(FocusAnchor::Shortcut(key)),
            Self::Pill(tab, _) => tab_focus_id(tab),
            Self::StoreContinue(key, _) => focus_id(FocusAnchor::StoreContinue(key)),
        }
    }
}

#[derive(Clone, Copy)]
struct PaintedCard {
    anchor: SearchActionAnchor,
    rect: Rect,
    focused_since: Option<std::time::Instant>,
    contact: Option<CardContact>,
}

#[derive(Clone)]
struct SearchCardPaint {
    frame: u64,
    visit: u64,
    tab: SearchTab,
    clip: Rect,
    scale: u32,
    text_pct: u8,
    pad_tap: Option<std::time::Instant>,
    cards: Vec<PaintedCard>,
}

impl SearchCardPaint {
    fn same_next_visit(&self,next:&Self)->bool {
        self.frame.checked_add(1)==Some(next.frame)&&self.visit==next.visit&&self.tab==next.tab
    }

    fn viewport_changed(&self,next:&Self)->bool {
        self.same_next_visit(next)&&(self.clip!=next.clip||self.scale!=next.scale||self.text_pct!=next.text_pct)
    }

    fn continuous_with(&self, next: &Self) -> bool {
        self.same_next_visit(next)&&self.clip==next.clip&&self.scale==next.scale&&self.text_pct==next.text_pct
    }

    fn shown(&self, anchor: impl Into<SearchActionAnchor>, rect: Rect) -> Option<PaintedCard> {
        let anchor = anchor.into();
        self.cards.iter().copied().find(|card| card.anchor == anchor && card.rect == rect)
    }
}


/// A controller result from a layout pass that may still be discarded is
/// not an open receipt. The next physical pass can prove that the source
/// pass was retained (no intervening cumulative pass), then revalidate the
/// exact selected row/geometry against the live projection.
#[derive(Clone, Copy)]
struct SearchControllerResult {
    frame: u64,
    pass: u64,
    visit: u64,
    tab: SearchTab,
    anchor: SearchActionAnchor,
    rect: Rect,
}

struct SearchCardActivation {
    previous: Option<SearchCardPaint>,
    current: SearchCardPaint,
    active: bool,
    settled: bool,
    viewport_changed: bool,
    controller_owner: Option<Id>,
    repeated_confirm: bool,
    pad_release: Option<std::time::Instant>,
    sampled_at: std::time::Instant,
}

impl SearchCardActivation {
    fn new(bp: &mut BigPicture, ui: &Ui, f: &Frame, tab: SearchTab, active: bool) -> Self {
        Self::new_for(bp, ui, f, tab, active, Self::cache())
    }

    fn new_for(bp: &mut BigPicture, ui: &Ui, f: &Frame, tab: SearchTab, active: bool, cache: Id) -> Self {
        let ctx = ui.ctx();
        let current = SearchCardPaint {
            frame: ctx.cumulative_frame_nr(),
            visit: bp.page_focus_epoch,
            tab,
            // The content painter can extend under stationary chrome; the
            // actual page viewport excludes the reserved header and footer.
            clip: f.view.intersect(ui.clip_rect()).intersect(ctx.content_rect()),
            // Equal egui points can cover different physical pixels after a scale change.
            scale: ctx.pixels_per_point().to_bits(),
            text_pct: native_text_scale_pct(ctx),
            pad_tap: bp.handoff_tap,
            cards: Vec::new(),
        };
        let old = ctx.data(|d| d.get_temp::<SearchCardPaint>(cache));
        let pad_release = current.pad_tap.filter(|tap| old.as_ref().and_then(|p| p.pad_tap) != Some(*tap));
        let viewport_changed=old.as_ref().is_some_and(|prev|prev.viewport_changed(&current));
        let previous = old.filter(|prev| prev.continuous_with(&current));
        let (wheel, repeated_confirm) = ui.input(|i| (
            i.smooth_scroll_delta.y,
            i.events.iter().any(|event| matches!(event, egui::Event::Key {
                key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, ..
            })),
        ));
        let scroll = bp.scroller("page");
        let settled = scroll.pos == scroll.target && f.stick_scroll == 0.0 && wheel == 0.0;
        if active && !settled {
            // Scroller::step can snap after painting without requesting the
            // final pose. Ensure that pose is actually sampled before A.
            ctx.request_repaint();
        }
        Self {
            previous, current, active: active && search_has_foreground(ui), settled, viewport_changed, controller_owner: bp.focus.current,
            repeated_confirm, pad_release, sampled_at: std::time::Instant::now(),
        }
    }

    fn cache() -> Id {
        Id::unique("bp-search-card-activation-paint")
    }

    fn accept(&mut self, bp: &mut BigPicture, ui: &Ui, anchor: impl Into<SearchActionAnchor>, rect: Rect,
        hit: &crate::bigpicture::focus::Hit) -> bool
    {
        let anchor = anchor.into();
        let id = anchor.id();
        let controller = self.controller_owner == Some(id) && hit.focused;
        let response = hit.response.as_ref();
        let pointer_click = response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let ambiguous_click = response.is_some_and(egui::Response::clicked) && !pointer_click;
        if !self.active || ui.ctx().will_discard() || (hit.activated && !search_has_foreground(ui)) {
            return false;
        }

        let clip = self.current.clip;
        let full = self.settled && rect.is_finite() && rect.is_positive()
            && clip.is_finite() && clip.contains_rect(rect)
            && response.is_some_and(|r| r.enabled() && r.interact_rect == rect);
        // Scale or a returning editor can change the usable height while
        // retaining this exact selected identity. Reveal it without claiming
        // a press or moving a current pointer/user-controlled scroller.
        if self.viewport_changed&&self.settled&&controller&&!bp.focus.by_pointer&&!hit.activated
            && !clip.contains_rect(rect)&&ui.ctx().current_pass_index()==0
        {
            self.reveal(bp,ui,rect);
        }
        let prior = self.previous.as_ref().and_then(|p| p.shown(anchor, rect)).filter(|_| full);
        let (contact, released) = prior.map_or((None, false), |old|
            ui.input(|i| card_contact(&i.events, rect, old.contact)));
        if full {
            let focused_since = controller.then(||
                prior.and_then(|p| p.focused_since).unwrap_or(self.sampled_at));
            self.current.cards.push(PaintedCard { anchor, rect, focused_since, contact });
        }
        if !hit.activated || ui.ctx().current_pass_index() != 0 {
            return false;
        }
        if pointer_click {
            return released;
        }
        if !controller || ambiguous_click || self.repeated_confirm {
            return false;
        }
        // An ordinary A/Enter also belongs to the previous focused paint.
        // A direction and confirm can arrive together; a merely visible
        // neighbour must not inherit that press. A timed tap additionally
        // has to have started after this focus and geometry were established.
        if prior.and_then(|p| p.focused_since)
            .is_some_and(|visible| self.pad_release.is_none_or(|start| start >= visible))
        {
            return true;
        }
        self.reveal(bp, ui, rect);
        false
    }

    /// A pointer release is not a focus change until the same painted
    /// identity, contact and settled geometry have authorized it. Focus::item
    /// otherwise assigns focus before this local receipt can reject the click.
    fn focus_hit(
        &mut self, bp: &mut BigPicture, ui: &Ui, anchor: impl Into<SearchActionAnchor>, rect: Rect,
        register: impl FnOnce(&mut BigPicture) -> crate::bigpicture::focus::Hit,
    ) -> (crate::bigpicture::focus::Hit, bool) {
        let anchor = anchor.into();
        let prior = (bp.focus.current, bp.focus.by_pointer);
        let mut hit = register(bp);
        let accepted = self.accept(bp, ui, anchor, rect, &hit);
        if !accepted && hit.response.as_ref().is_some_and(egui::Response::clicked) {
            (bp.focus.current, bp.focus.by_pointer) = prior;
            hit.focused = prior.0 == Some(anchor.id());
            hit.activated = false;
            if !hit.focused {
                // Focus::item may have set its ring target to the stale hit.
                bp.focus.hide_ring();
            }
            ui.ctx().request_repaint();
        }
        (hit, accepted)
    }


    fn result_ready(
        &self, bp: &BigPicture, ui: &Ui, anchor: impl Into<SearchActionAnchor>,
        rect: Rect, hit: &crate::bigpicture::focus::Hit, accepted: bool,
    ) -> bool {
        let ctx = ui.ctx();
        // Production's one-pass host cannot discard into a later pass. Keep
        // the ordinary single-pass action timing and all pointer handling.
        if ctx.options(|o| o.max_passes.get()) == 1
            || hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))
        {
            return accepted;
        }
        let anchor = anchor.into();
        let id = anchor.id();
        let key = Id::unique("bp-search-controller-result-pending");
        let current = SearchControllerResult {
            frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr(),
            visit: self.current.visit, tab: self.current.tab, anchor, rect,
        };
        if !self.active || !self.settled || ctx.current_pass_index() != 0
            || ctx.will_discard() || bp.focus.current != Some(id) || bp.focus.moved
            || self.controller_owner != Some(id) || !hit.focused
            || !search_has_foreground(ui) || self.repeated_confirm
        {
            return false;
        }
        let shown = self.current.shown(anchor, rect).is_some()
            && self.previous.as_ref().and_then(|p| p.shown(anchor, rect))
                .is_some_and(|p| p.focused_since.is_some());
        let pending = ctx.data(|d| d.get_temp::<SearchControllerResult>(key));
        if shown && pending.is_some_and(|old| {
            old.frame.checked_add(1) == Some(current.frame)
                && old.pass.checked_add(1) == Some(current.pass)
                && old.visit == current.visit && old.tab == current.tab
                && old.anchor == anchor && old.rect == rect
        }) {
            ctx.data_mut(|d| d.remove::<SearchControllerResult>(key));
            return true;
        }
        if accepted && shown {
            ctx.data_mut(|d| d.insert_temp(key, current));
            // An actual committed frame, not an arbitrary timeout, grants
            // permission to consider this intent against its next live row.
            ctx.request_repaint();
        }
        false
    }

    /// The independent Y shortcut still belongs to the same focused,
    /// fully settled card as A, not a partially painted or relocated row.
    fn focused_shortcut_ready(&self, anchor: FocusAnchor, rect: Rect, hit: &crate::bigpicture::focus::Hit) -> bool {
        self.active && self.settled && self.controller_owner == Some(focus_id(anchor))
            && hit.focused && self.current.shown(anchor, rect).is_some()
            && self.previous.as_ref().and_then(|p|p.shown(anchor,rect))
                .is_some_and(|p|p.focused_since.is_some())
    }

    fn reveal(&self, bp: &mut BigPicture, ui: &Ui, rect: Rect) {
        let clip = self.current.clip;
        if !rect.is_finite() || !rect.is_positive() || !clip.is_finite() || !clip.is_positive() {
            return;
        }
        let sc = bp.scroller("page");
        let start = rect.top() - clip.top() + sc.pos;
        sc.reveal(start, start + rect.height(), clip.height(), 0.0);
        ui.ctx().request_repaint();
    }

    fn save(self, ui: &Ui) {
        self.save_to(ui, Self::cache());
    }

    fn save_to(self, ui: &Ui, cache: Id) {
        if !ui.ctx().will_discard() {
            ui.ctx().data_mut(|d| d.insert_temp(cache, self.current));
        }
    }
}

#[cfg(test)]
mod card_activation_tests {
    use super::*;

    #[test]
    fn m53h_controller_result_requires_retained_pass_across_async_reorder_tab_and_clear() {
        use egui::{pos2, vec2, RawInput};
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut visit = visit();
        let who = Owner { account: 1, language: "english", country: None, online: true,
            demo: false, store_allowed: true };
        let mut tab = SearchTab::Library;
        let mut anchor = FocusAnchor::Row(visit.key(Source::Library, 42));
        let mut rect = Rect::from_min_size(pos2(200., 260.), vec2(150., 80.));
        let clip = Rect::from_min_max(pos2(0., 50.), pos2(900., 750.));
        let mut prior: Option<SearchCardPaint> = None;
        let mut opens = Vec::new();
        let mut tick = 0u64;
        let mut run = |bp: &mut BigPicture, tab: SearchTab, anchor: FocusAnchor, rect: Rect,
                       press: bool, discard: bool, active: bool,
                       opens: &mut Vec<FocusAnchor>| {
            tick += 1;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(clip),
                focused: true, time: Some(tick as f64), ..Default::default() }, |ui| {
                // A competing layout can replace Search on the alternate pass.
                if discard && ctx.current_pass_index() != 0 { return; }
                bp.focus.current = Some(focus_id(anchor));
                bp.focus.begin(ui, None, press);
                let current = SearchCardPaint { frame: ctx.cumulative_frame_nr(), visit: 5,
                    tab, clip, scale: ctx.pixels_per_point().to_bits(), text_pct: 100,
                    pad_tap: None, cards: Vec::new() };
                let mut gate = SearchCardActivation {
                    previous: prior.clone().filter(|p| p.continuous_with(&current)),
                    current, active, settled: true, viewport_changed: false,
                    controller_owner: bp.focus.current, repeated_confirm: false,
                    pad_release: None, sampled_at: std::time::Instant::now(),
                };
                let (hit, accepted) = gate.focus_hit(bp, ui, anchor, rect, |bp| {
                    bp.focus.item(ui, focus_id(anchor), rect, clip, Place::Page)
                });
                if gate.result_ready(bp, ui, anchor, rect, &hit, accepted) {
                    opens.push(anchor);
                }
                bp.focus.end(&[focus_id(anchor)], top_search_id());
                // Search saves before the downstream host requests discard.
                if !ctx.will_discard() { prior = Some(gate.current); }
                if discard && ctx.current_pass_index() == 0 {
                    ctx.request_discard("late search host layout change");
                }
            });
            textures.finish(&mut out);
        };
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        run(&mut bp,tab,anchor,rect,true,true,true,&mut opens);
        assert!(opens.is_empty(), "discarded controller frame navigated");
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        assert!(opens.is_empty(), "discarded intent survived into retained frame");
        // A real new input on identical retained focus still works once.
        run(&mut bp,tab,anchor,rect,true,false,true,&mut opens);
        assert!(opens.is_empty());
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        assert_eq!(opens, vec![anchor]);
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        assert_eq!(opens, vec![anchor]);
        // Simulated Back has exact row but no old input authority. The
        // asynchronous rank moves it to a different physical slot.
        run(&mut bp,tab,anchor,rect,true,false,true,&mut opens);
        rect = rect.translate(vec2(170., 140.));
        run(&mut bp,tab,anchor,rect,false,false,false,&mut opens);
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        assert_eq!(opens, vec![anchor]);
        run(&mut bp,tab,anchor,rect,true,false,true,&mut opens);
        tab = SearchTab::Store;
        let previous = anchor;
        anchor = FocusAnchor::Row(visit.key(Source::Store, 42)); // same app, new source
        run(&mut bp,tab,anchor,rect,false,false,false,&mut opens);
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        assert_eq!(opens, vec![previous]);
        run(&mut bp,tab,anchor,rect,true,false,true,&mut opens);
        // Clear retires both the query generation and the previous target.
        visit.sync(who, "", 2, 1, false);
        anchor = FocusAnchor::Row(visit.key(Source::Store, 42));
        run(&mut bp,tab,anchor,rect,false,false,false,&mut opens);
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        assert_eq!(opens, vec![previous]);
        run(&mut bp,tab,anchor,rect,true,false,true,&mut opens);
        run(&mut bp,tab,anchor,rect,false,false,true,&mut opens);
        assert_eq!(opens, vec![previous, anchor]);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        run(&mut bp,tab,anchor,rect,true,false,true,&mut opens);
        assert_eq!(opens, vec![previous, anchor, anchor], "single-pass action remains immediate");
    }

    #[test]
    fn m52d_same_frame_other_field_does_not_inherit_native_terminal_or_back() {
        use egui::{Event, ImeEvent};
        let old = SearchImeScope { visit: 7, account: 42, session: (3, 4),
            language: "schinese", edit_epoch: 5 };
        let header = Some(top_search_id());
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "xing".into(), active_range_chars: None });
        let terminal = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));
        for next in [
            SearchImeScope { visit: 8, ..old },
            SearchImeScope { account: 43, ..old },
            SearchImeScope { session: (3, 5), ..old },
            SearchImeScope { language: "english", ..old },
        ] {
            let mut ime = SearchIme::default();
            assert_eq!(ime.take(old, 1, true, &mut vec![]), (String::new(), false));
            assert_eq!(ime.take(old, 2, true, &mut vec![]), (String::new(), false));
            // The second layout pass sees a different Search field and has
            // no current native input authority (as in Entry::prepare).
            let _ = ime.take(next, 2, false, &mut vec![]);
            let mut late = vec![terminal("\u{65e7}")];
            let (text, fenced) = ime.take(next, 3, search_field_owns_ime(false, false, header), &mut late);
            assert!(text.is_empty(), "old direct terminal inherited a different field: {next:?}");
            assert!(fenced && late.is_empty());
            // A later genuine fresh candidate still commits exactly once.
            assert_eq!(ime.take(next, 4, true, &mut vec![preedit()]), (String::new(), true));
            assert_eq!(ime.take(next, 5, true, &mut vec![terminal("\u{661f}")]), ("\u{661f}".into(), true));
            assert_eq!(ime.take(next, 5, false, &mut vec![terminal("duplicate")]), (String::new(), true));

            let mut ime = SearchIme::default();
            ime.take(old, 1, true, &mut vec![]);
            ime.take(old, 2, true, &mut vec![]);
            ime.take(next, 2, false, &mut vec![]);
            // B is processed by the parent before this new field's physical
            // paint. An old editor cannot consume it as candidate cancellation.
            assert!(!ime.cancel_candidate_on_back(next, 3, true));
            assert_eq!(ime.take(next, 3, true, &mut vec![preedit()]), (String::new(), true));
            assert!(ime.cancel_candidate_on_back(next, 4, false));
            assert_eq!(ime.take(next, 4, true, &mut vec![terminal("retired")]), (String::new(), true));
            assert!(!ime.cancel_candidate_on_back(next, 5, false));
        }
    }

    #[test]
    fn m52d_scope_replacement_fences_five_tab_submission_and_keeps_current_back_identity() {
        use egui::{Event, ImeEvent};
        let owner = Owner { account: 42, language: "schinese", country: Some("US".into()),
            online: true, demo: false, store_allowed: true };
        let terminal = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));
        for tab in SearchTab::ALL {
            let mut visit = Visit::default();
            let old = SearchImeScope { visit: 10, account: owner.account, session: (3, 4),
                language: owner.language, edit_epoch: 1 };
            let now = SearchImeScope { visit: 11, ..old };
            visit.sync_session(old.session);
            visit.sync(owner.clone(), "ab", old.edit_epoch, 1, false);
            visit.scope = tab.projection_scope();
            let old_store = visit.key(Source::Store, 17);
            let old_friend = visit.friend_key(17);
            visit.store_polled();
            visit.set_source_count(Source::Store, Some(2));

            let mut ime = SearchIme::default();
            let mut established = None;
            let mut submitted = "ab".to_owned();
            ime.take(old, 1, true, &mut vec![]);
            fence_search_submission(&mut established, old, false, "ab", &mut submitted);
            ime.take(old, 2, true, &mut vec![]);
            let (_, fenced) = ime.take(now, 2, false, &mut vec![]);
            fence_search_submission(&mut established, now, fenced, "ab", &mut submitted);
            assert!(submitted.is_empty(), "{tab:?}: old submit survived the field boundary");
            visit.sync(owner.clone(), "ab", now.edit_epoch, 2, false);
            visit.scope = tab.projection_scope();
            assert!(!visit.current(old_store, &owner, "ab", now.edit_epoch));
            if let Some(old_friend) = old_friend { assert!(!visit.friend_current(old_friend, &owner, "ab", now.edit_epoch)); }
            assert!(visit.pill_count(Scope::Store).is_none());
            assert_eq!(visit.store_poll(&owner, now.session, "ab", now.edit_epoch, &submitted, fenced), None);
            assert_eq!(ime.take(now, 3, true, &mut vec![terminal("old response")]), (String::new(), true));
            let label = match tab {
                SearchTab::Friends => "\u{661f}\u{6cb3} Friend",
                SearchTab::Tools => "\u{661f}\u{6cb3} SDK",
                SearchTab::Store => "\u{661f}\u{6cb3} Store title",
                _ => "\u{661f}\u{6cb3} Game",
            };
            assert!(!library_search::Query::new("ab").matches(label));
            let candidate = Event::Ime(ImeEvent::Preedit { text: "xing".into(), active_range_chars: None });
            assert_eq!(ime.take(now, 4, true, &mut vec![candidate]), (String::new(), true));
            let (query, fenced) = ime.take(now, 5, true, &mut vec![terminal("\u{661f}\u{6cb3}")]);
            assert_eq!(query, "\u{661f}\u{6cb3}");
            assert!(fenced);
            assert!(library_search::Query::new(&query).matches(label));
            assert!(!library_search::Query::new(&query).matches("Unrelated synthetic title"));
            let committed = SearchImeScope { edit_epoch: 2, ..now };
            visit.sync(owner.clone(), &query, committed.edit_epoch, 2, false);
            visit.scope = tab.projection_scope();
            assert_eq!(visit.store_poll(&owner, now.session, &query, committed.edit_epoch, "", fenced), None);
            // A real fresh submit can expose the selected source's row. No
            // network or action dispatch; test the actual Visit admission.
            assert_eq!(visit.store_poll(&owner, now.session, &query, committed.edit_epoch, &query, false), Some(true));
            visit.observe_store(true, &Projection::Ready(vec![17u32]));
            let anchor = match tab {
                SearchTab::Friends => FocusAnchor::Friend { key: visit.friend_key(17).unwrap(), slot: 2 },
                SearchTab::Store => FocusAnchor::Row(visit.key(Source::Store, 17)),
                _ => FocusAnchor::Row(visit.key(Source::Library, 17)),
            };
            visit.remember_focus(anchor);
            assert_eq!(visit.sync(owner.clone(), &query, committed.edit_epoch, 3, true), (false, true));
            assert_eq!(visit.focus_anchor(), Some(anchor));

            // Each committed deletion is a separate edit, including blank.
            // Old result keys never resolve to a same-slot idle row.
            let mut raw = query;
            let old_anchor = anchor;
            let old_editor = visit.editor_result().unwrap();
            for edit in [3, 4] {
                raw.pop();
                assert!(visit.sync(owner.clone(), &raw, edit, 3, false).0);
                assert!(visit.focus_anchor().is_none());
                assert!(visit.resolve_editor_result(old_editor, [old_anchor]).is_none());
                assert_eq!(visit.store_poll(&owner, now.session, &raw, edit, "", false), None);
            }
            assert!(raw.is_empty() && library_search::Query::new(&raw).is_empty());
            assert_eq!(SearchTab::visible(&raw, 0), &SearchTab::ALL);
        }
    }

    #[test]
    fn m52d_same_field_commit_replay_does_not_revoke_next_fresh_edit() {
        use egui::{Event, ImeEvent};
        let initial = SearchImeScope { visit: 1, account: 42, session: (3, 4),
            language: "schinese", edit_epoch: 1 };
        let edited = SearchImeScope { edit_epoch: 2, ..initial };
        let terminal = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));
        let mut ime = SearchIme::default();
        ime.take(initial, 1, true, &mut vec![]);
        assert_eq!(ime.take(initial, 2, true, &mut vec![terminal("\u{661f}")]), ("\u{661f}".into(), true));
        assert_eq!(ime.take(edited, 2, false, &mut vec![terminal("replay")]), (String::new(), true));
        assert_eq!(ime.take(edited, 3, true, &mut vec![terminal("\u{6cb3}")]), ("\u{6cb3}".into(), true));
    }

    #[test]
    fn w41_system_ime_claims_one_frame_and_commits_literal_unicode_only_once() {
        use egui::{Event, ImeEvent};
        let scope = SearchImeScope { visit: 10, account: 42, session: (1, 2), language: "japanese", edit_epoch: 1 };
        let mut ime = SearchIme::default();
        assert_eq!(ime.take(scope, 1, true, &mut vec![]), (String::new(), false));

        let mut preedit = vec![Event::Ime(ImeEvent::Preedit {
            text: "fixture".into(), active_range_chars: None,
        })];
        assert_eq!(ime.take(scope, 2, true, &mut preedit), (String::new(), true));
        assert!(preedit.is_empty());
        assert!(ime.preediting);
        assert_eq!(ime.take(scope, 2, false, &mut vec![]), (String::new(), true));
        assert!(ime.preediting); // a second egui pass cannot retire the editor
        assert_eq!(ime.take(scope, 3, true, &mut vec![]), (String::new(), true));

        let literal = format!("{}{}", "界\u{1f980}e\u{301}", "長い".repeat(400));
        let text = format!("{literal}\n\u{2028}");
        let mut committed = vec![Event::Ime(ImeEvent::Commit(text.clone()))];
        assert_eq!(ime.take(scope, 4, true, &mut committed), (literal, true));
        assert!(committed.is_empty());
        assert_eq!(ime.take(scope, 4, true, &mut vec![Event::Ime(ImeEvent::Commit(text))]),
            (String::new(), true));
        let edited = SearchImeScope { edit_epoch: 2, ..scope };
        assert_eq!(ime.take(edited, 5, true, &mut vec![]), (String::new(), true));
        assert_eq!(ime.take(edited, 5, false, &mut vec![]), (String::new(), true));
        assert_eq!(ime.take(edited, 6, true, &mut vec![]), (String::new(), false));
    }

    #[test]
    fn w44_search_ime_commit_epoch_cannot_release_the_same_physical_frame() {
        use egui::{Event, ImeEvent};
        let old = SearchImeScope { visit: 10, account: 42, session: (1, 2), language: "japanese", edit_epoch: 1 };
        let next = SearchImeScope { edit_epoch: 2, ..old };
        let mut ime = SearchIme::default();
        assert_eq!(ime.take(old, 1, true, &mut vec![]), (String::new(), false));
        let mut events = vec![Event::Ime(ImeEvent::Commit("\u{65e5}".into()))];
        assert_eq!(ime.take(old, 2, true, &mut events), ("\u{65e5}".into(), true));
        // The committed field has a new epoch on the next layout pass.
        assert_eq!(ime.take(next, 2, false, &mut vec![]), (String::new(), true));
        assert_eq!(ime.take(next, 2, true, &mut vec![Event::Ime(ImeEvent::Commit("duplicate".into()))]),
            (String::new(), true));
        // Delayed footer confirm is still owned by the edit, not the result.
        assert_eq!(ime.take(next, 3, true, &mut vec![]), (String::new(), true));
        assert_eq!(ime.take(next, 4, true, &mut vec![]), (String::new(), false));
    }

    #[test]
    fn w41_late_ime_commit_cannot_cross_the_search_owner_language_login_visit_or_edit() {
        use egui::{Event, ImeEvent};
        let old = SearchImeScope { visit: 5, account: 42, session: (1, 2), language: "english", edit_epoch: 1 };
        for next in [
            SearchImeScope { account: 43, ..old },
            SearchImeScope { language: "schinese", ..old },
            SearchImeScope { session: (1, 3), ..old },
            SearchImeScope { visit: 6, ..old },
            SearchImeScope { edit_epoch: 2, ..old },
        ] {
            let mut ime = SearchIme::default();
            let mut preedit = vec![Event::Ime(ImeEvent::Preedit {
                text: "fixture".into(), active_range_chars: None,
            })];
            assert!(ime.take(old, 1, true, &mut preedit).1);
            // The context changed before the delayed commit, not in its frame.
            assert!(ime.take(next, 2, true, &mut vec![]).1);
            assert_eq!(ime.take(next, 3, true, &mut vec![Event::Ime(ImeEvent::Commit("old".into()))]),
                (String::new(), true));
            assert_eq!(ime.take(next, 4, true, &mut vec![Event::Ime(ImeEvent::Commit("今".into()))]),
                ("今".into(), true));
        }
    }


    #[test]
    fn w52_search_ime_retired_terminal_cannot_write_into_paste_or_back_visit() {
        use egui::{Event, ImeEvent};
        let old = SearchImeScope { visit: 9, account: 42, session: (1, 2), language: "schinese", edit_epoch: 7 };
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "ni hao".into(), active_range_chars: None });
        for next in [
            SearchImeScope { edit_epoch: 8, ..old }, // paste, history selection or clear
            SearchImeScope { visit: 10, ..old }, // return from a different page
        ] {
            let mut ime = SearchIme::default();
            assert_eq!(ime.take(old, 1, true, &mut vec![preedit()]), (String::new(), true));
            assert!(ime.take(next, 2, true, &mut vec![]).1);
            assert_eq!(ime.take(next, 3, true, &mut vec![Event::Ime(ImeEvent::Disabled)]),
                (String::new(), true));
            let mut stale = vec![
                Event::Ime(ImeEvent::Enabled),
                Event::Ime(ImeEvent::Commit("stale A".into())),
                Event::Ime(ImeEvent::Commit("stale B".into())),
            ];
            assert_eq!(ime.take(next, 4, true, &mut stale), (String::new(), true));
            assert!(stale.is_empty());
            assert_eq!(ime.take(next, 4, true, &mut vec![Event::Ime(ImeEvent::Commit("replay".into()))]),
                (String::new(), true));
            assert_eq!(ime.take(next, 5, true, &mut vec![preedit()]), (String::new(), true));
            let candidate = "\u{4f60}\u{597d}e\u{301}";
            assert_eq!(ime.take(next, 6, true, &mut vec![Event::Ime(ImeEvent::Commit(candidate.into()))]),
                (candidate.into(), true));
        }
    }

    #[test]
    fn m24s_explicit_replacement_retires_candidate_echoes_and_allows_new_preedit() {
        use egui::{Event, ImeEvent};
        let scope = SearchImeScope { visit: 5, account: 42, session: (1, 2),
            language: "schinese", edit_epoch: 3 };
        let changed = SearchImeScope { edit_epoch: 4, ..scope };
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "fixture".into(), active_range_chars: None });
        let terminal = || Event::Ime(ImeEvent::Commit("\u{65e7}".into()));
        let mut ext = SearchTabExt::default();
        ext.ime.take(scope, 0, true, &mut vec![]);
        assert!(ext.ime.take(scope, 1, true, &mut vec![preedit()]).1);
        ext.ime.retire_explicit_replacement(2);
        ext.ime.fenced = true;
        ext.ime.frame = Some(2);
        assert_eq!(ext.ime.take(changed, 2, true, &mut vec![terminal()]), (String::new(), true));
        assert_eq!(ext.ime.take(changed, 3, true, &mut vec![terminal()]), (String::new(), true));
        assert_eq!(ext.ime.take(changed, 4, true, &mut vec![terminal()]), (String::new(), true));
        let candidate = "\u{65b0}\u{4eba}";
        assert_eq!(ext.ime.take(changed, 5, true, &mut vec![preedit(), Event::Ime(ImeEvent::Commit(candidate.into()))]),
            (candidate.into(), true));
    }

    #[test]
    fn m28o_clear_without_preedit_keeps_next_ime_candidate_fenced_and_commits_on_reopen() {
        use egui::{Event, ImeEvent};
        let initial = SearchImeScope { visit: 5, account: 42, session: (1, 2),
            language: "schinese", edit_epoch: 3 };
        let cleared = SearchImeScope { edit_epoch: 4, ..initial };
        let reopened = SearchImeScope { visit: 6, edit_epoch: 5, ..initial };
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None });
        let commit = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));

        // Case 1: X Clear while idle (no active preedit) fences the Clear frame
        // and its one-frame drain, then properly fences and commits the next CJK preedit.
        let mut ext = SearchTabExt::default();
        assert_eq!(ext.ime.take(initial, 1, true, &mut vec![]), (String::new(), false));
        ext.ime.retire_explicit_replacement(2);
        assert_eq!(ext.ime.take(cleared, 2, true, &mut vec![commit("\u{65e7}")]), (String::new(), true));
        assert_eq!(ext.ime.take(cleared, 3, true, &mut vec![]), (String::new(), true)); // drain frame
        assert_eq!(ext.ime.take(cleared, 4, true, &mut vec![preedit()]), (String::new(), true));
        assert!(ext.ime.preediting, "fresh preedit after idle Clear must remain fenced");
        assert_eq!(ext.ime.take(cleared, 5, true, &mut vec![]), (String::new(), true));
        assert_eq!(ext.ime.take(cleared, 6, true, &mut vec![commit("\u{4f60}")]), ("\u{4f60}".into(), true));

        // Case 2: Clear -> exit Search -> reopen Search (new visit) still accepts
        // fresh composition and direct commit without dropping the first entry.
        let mut ext = SearchTabExt::default();
        assert_eq!(ext.ime.take(initial, 1, true, &mut vec![]), (String::new(), false));
        ext.ime.retire_explicit_replacement(2);
        assert_eq!(ext.ime.take(cleared, 2, true, &mut vec![]), (String::new(), true));
        assert_eq!(ext.ime.take(reopened, 10, true, &mut vec![]), (String::new(), false));
        assert_eq!(ext.ime.take(reopened, 11, true, &mut vec![commit("\u{661f}")]), ("\u{661f}".into(), true));

        // Case 3: Chinese blur protection during active preedit remains intact.
        let mut ext = SearchTabExt::default();
        assert_eq!(ext.ime.take(reopened, 1, true, &mut vec![]), (String::new(), false));
        assert_eq!(ext.ime.take(reopened, 2, true, &mut vec![preedit()]), (String::new(), true));
        assert!(ext.ime.preediting);
        assert_eq!(ext.ime.take(reopened, 3, true, &mut vec![Event::WindowFocused(false)]), (String::new(), true));
        assert!(!ext.ime.preediting);
        assert_eq!(ext.ime.take(reopened, 4, true, &mut vec![commit("\u{65e7}")]), (String::new(), true));
    }

    #[test]
    fn m28o_multitab_fast_switch_slow_network_empty_and_clear_reopen_counts_and_focus() {
        let who = Owner { account: 42, language: "schinese", country: Some("CN".into()),
            online: true, demo: false, store_allowed: true };
        let session = (3, 7);
        let mut visit = Visit::default();
        let mut ext = SearchTabExt::default();
        visit.sync_session(session);

        // 1. Fast query switch A -> B -> A with Store loading (slow network) then 0 results.
        visit.sync(who.clone(), "alpha", 1, 10, false);
        ext.tab = SearchTab::Store;
        visit.scope = ext.tab.projection_scope();
        assert_eq!(visit.store_poll(&who, session, "alpha", 1, "alpha", false), Some(true));
        visit.update_store_response(true, &Projection::<Vec<u32>>::Ready(vec![101]), Some(25));
        let old_store_key = visit.key(Source::Store, 101);
        let old_store = FocusAnchor::Row(old_store_key);
        visit.remember_focus(old_store);

        // Switch quickly to "beta" before Store finishes, then back to "alpha":
        // old Store slot and counts must retire immediately.
        assert_eq!(visit.sync(who.clone(), "beta", 2, 10, false), (true, false));
        ext.clear_counts();
        assert!(visit.store_poll(&who, session, "beta", 2, "alpha", false).is_none());
        assert_eq!(visit.sync(who.clone(), "alpha", 3, 10, false), (true, false));
        assert!(visit.fresh_store_slot());
        assert!(!visit.current(old_store_key, &who, "alpha", 3));
        assert!(visit.focus_anchor().is_none());

        // 2. While IME candidate is unconfirmed (editor_fenced=true), Store is not polled
        // and All/Store pill counts show "—" rather than stale 25 or fake 0.
        assert!(visit.store_poll(&who, session, "alpha", 3, "alpha", true).is_none());
        ext.library_games_count = Some(0);
        ext.friends_count = Some(0);
        ext.tools_count = Some(0);
        let loading_counts = search_pill_counts(false, || SearchCounts::default(),
            || ext.filtered_counts(&visit, false));
        assert_eq!(re5_count_text(loading_counts), ["\u{2014}", "0", "0", "\u{2014}", "0"]);

        // 3. Slow network resolves to 0 Store results: all 5 tabs settle to "0"
        // and retired card focus falls back to the active tab pill, not a stale card.
        assert_eq!(visit.store_poll(&who, session, "alpha", 3, "alpha", false), Some(true));
        visit.update_store_response(true, &Projection::<Vec<u32>>::Empty, Some(0));
        let empty_counts = search_pill_counts(false, || SearchCounts::default(),
            || ext.filtered_counts(&visit, true));
        assert_eq!(re5_count_text(empty_counts), ["0", "0", "0", "0", "0"]);
        assert_eq!(complete_search_empty_label(false), Some(empty_store_results_label()));

        // 4. Clear -> Reopen resets scope/tab to All, clears stale counts, and
        // preserves idle 5-tab layout bounds across 100% and 150% scale.
        assert_eq!(visit.sync(who.clone(), "", 4, 10, false), (true, false));
        ext.clear_counts();
        assert_eq!(visit.sync(who, "", 4, 11, false), (true, false));
        assert_eq!(visit.scope, Scope::All);
        if visit.scope != ext.tab.projection_scope() {
            ext.tab = SearchTab::All;
        }
        assert_eq!(ext.tab, SearchTab::All);
        let idle = search_pill_counts(true,
            || SearchCounts::idle(Some(12), Some(3), Some(2)),
            || SearchCounts::default());
        assert_eq!(re5_count_text(idle), ["17", "12", "3", "0", "2"]);
        for scale in [1.0f32, 1.5] {
            let bounds = Rect::from_min_size(pos2(38.0 * scale, 52.0 * scale), vec2(1277.5 * scale, 34.0 * scale));
            let rects = re5_pill_layout(bounds, [90.0 * scale; 5], scale);
            assert_eq!(rects.len(), 5);
            assert!(rects.iter().all(|r| bounds.contains_rect(*r)));
        }
    }

    #[test]
    fn m28z_search_ime_unverified_surrounding_delete_never_inserts_half_replacement() {
        use egui::{Event, ImeEvent};
        let scope = SearchImeScope { visit: 5, account: 42, session: (1, 2),
            language: "schinese", edit_epoch: 3 };
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "ni hao".into(), active_range_chars: None });
        let terminal = || Event::Ime(ImeEvent::Commit("\u{65e7}".into()));
        let deletion = || Event::Ime(ImeEvent::DeleteSurrounding { before_chars: 1, after_chars: 0 });
        for coalesced in [false, true] {
            let mut ime = SearchIme::default();
            let mut bp = BigPicture::default();
            bp.query = "\u{539f}\u{6587}\u{1f469}\u{200d}\u{1f680}".into();
            let before = bp.query.clone();
            ime.take(scope, 1, true, &mut vec![]);
            assert!(ime.take(scope, 2, true, &mut vec![preedit()]).1);
            let mut batch = if coalesced { vec![terminal(), deletion()] } else { vec![deletion()] };
            let (text, fenced) = ime.take(scope, 3, true, &mut batch);
            assert!(text.is_empty() && fenced && batch.is_empty());
            assert_eq!(ime.take(scope, 4, true, &mut vec![terminal()]), (String::new(), true));
            assert_eq!(ime.take(scope, 5, true, &mut vec![terminal()]), (String::new(), true));
            assert_eq!(bp.query, before);
            let fresh = "\u{65b0}\u{4eba}";
            assert!(ime.take(scope, 6, true, &mut vec![preedit()]).1);
            let (text, fenced) = ime.take(scope, 7, true, &mut vec![Event::Ime(ImeEvent::Commit(fresh.into()))]);
            assert!(fenced && text == fresh);
            bp.osk.caret = bp.query.chars().count();
            assert!(crate::bigpicture::osk::insert_text_at_caret(&mut bp.osk, &mut bp.query, &text, None, false));
            assert_eq!(bp.query, format!("{before}{fresh}"));
        }
    }

    #[test]
    fn m24s_reopened_search_replaces_long_cjk_emoji_selection_without_scalar_offset() {
        use crate::bigpicture::osk::ActivityCursor;
        let prefix = "\u{4f60}\u{597d}".repeat(60);
        let tail = "\u{1f469}\u{200d}\u{1f680}\u{6587}";
        let mut bp = BigPicture::default();
        bp.query = format!("{prefix}{tail}Z");
        let start = prefix.chars().count();
        // Restore the exact committed selection, not a candidate generated
        // in a prior editor. Select the whole joined emoji plus one Han glyph.
        let cursor = ActivityCursor::capture(&bp.query, start + tail.chars().count(), Some(start), false);
        let target = Id::unique("bp-osk-search");
        bp.osk.sync_target(target, &bp.query);
        bp.osk.restore_activity_cursor(&bp.query, cursor);
        let replacement = "\u{65b0}\u{1f642}";
        assert!(crate::bigpicture::osk::insert_text_at_caret(
            &mut bp.osk, &mut bp.query, replacement, None, false));
        assert_eq!(bp.query, format!("{prefix}{replacement}Z"));
        assert_eq!(bp.osk.caret, start + replacement.chars().count());
        assert!(bp.osk.activity_selection_range(&bp.query).is_none());
        bp.osk.reset_focus();
        bp.osk.sync_target(target, &bp.query);
        assert_eq!(bp.osk.caret, start + replacement.chars().count());
        crate::bigpicture::osk::apply_overlay_action(&mut bp.osk, &mut bp.query,
            crate::bigpicture::osk::OverlayAction::CaretLeft, None, false);
        assert_eq!(bp.osk.caret, start + 1);
    }

    #[test]
    fn m21_search_candidate_back_owns_one_frame_and_discards_late_commit() {
        use egui::{Event, ImeEvent};
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None });
        for (language, candidate) in [("schinese", "\u{4f60}"), ("japanese", "\u{306b}"), ("french", "e\u{301}")] {
            let scope = SearchImeScope { visit: 5, account: 42, session: (1, 2), language, edit_epoch: 3 };
            let mut ime = SearchIme::default();
            ime.take(scope, 0, true, &mut vec![]);
            assert!(!ime.cancel_candidate_on_back(scope, 1, false));
            assert!(ime.take(scope, 1, true, &mut vec![preedit()]).1);
            for foreign in [SearchImeScope { visit: 6, ..scope }, SearchImeScope { edit_epoch: 4, ..scope },
                SearchImeScope { account: 43, ..scope }, SearchImeScope { session: (1, 3), ..scope }] {
                assert!(!ime.cancel_candidate_on_back(foreign, 2, false));
            }
            assert!(ime.cancel_candidate_on_back(scope, 2, false));
            let terminal = || Event::Ime(ImeEvent::Commit(candidate.into()));
            assert_eq!(ime.take(scope, 2, true, &mut vec![terminal()]), (String::new(), true));
            assert!(ime.cancel_candidate_on_back(scope, 2, false)); // repeated layout pass
            assert!(!ime.cancel_candidate_on_back(scope, 3, false)); // ordinary next B
            assert_eq!(ime.take(scope, 3, true, &mut vec![terminal()]), (String::new(), true));
            assert_eq!(ime.take(scope, 4, true, &mut vec![terminal()]), (String::new(), true)); // another late echo
            assert_eq!(ime.take(scope, 5, true, &mut vec![preedit(), terminal()]), (candidate.into(), true));
        }
    }

    #[test]
    fn m21_search_same_query_tab_switch_rejects_unwitnessed_or_retired_commit() {
        use egui::{Event, ImeEvent};
        let scope = SearchImeScope { visit: 9, account: 42, session: (1, 2), language: "schinese", edit_epoch: 7 };
        let mut ime = SearchIme::default();
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None });
        let terminal = || Event::Ime(ImeEvent::Commit("\u{4f60}".into()));
        ime.take(scope, 1, true, &mut vec![]);
        // All -> Library -> All; the literal, account, visit and epoch are identical.
        for frame in [2, 3] {
            ime.leave_tab();
            assert_eq!(ime.take(scope, frame, true, &mut vec![terminal()]), (String::new(), true));
        }
        assert!(ime.take(scope, 4, true, &mut vec![preedit()]).1);
        ime.leave_tab(); // forced fallback from a disappearing Hidden column
        assert_eq!(ime.take(scope, 5, true, &mut vec![]), (String::new(), true));
        assert_eq!(ime.take(scope, 6, true, &mut vec![terminal()]), (String::new(), true));
        assert!(ime.take(scope, 7, true, &mut vec![preedit()]).1);
        assert_eq!(ime.take(scope, 8, true, &mut vec![terminal()]), ("\u{4f60}".into(), true));
        assert!(ime.take(scope, 9, true, &mut vec![]).1); // delayed footer A cannot open a row
        assert!(!ime.take(scope, 10, true, &mut vec![]).1);
        assert!(ime.cancel_candidate_on_back(scope, 11, true)); // B with first preedit batch
        assert_eq!(ime.take(scope, 11, true, &mut vec![preedit(), terminal()]), (String::new(), true));
    }

    #[test]
    fn m27y_retired_hidden_tab_keeps_current_focus_and_retires_confirm() {
        for scale in [1.0, 1.5] {
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0) * scale);
            let field = Rect::from_min_size(pos2(12.0, 12.0) * scale, vec2(400.0, 28.0) * scale);
            let pill = Rect::from_min_size(pos2(100.0, 52.0) * scale, vec2(70.0, 34.0) * scale);
            let all = tab_focus_id(SearchTab::All);
            let hidden = tab_focus_id(SearchTab::Hidden);
            let header = top_search_id();
            let query = "\u{4f60}\u{597d}";
            assert!(SearchTab::visible(query, 1).contains(&SearchTab::Hidden));
            assert_eq!(SearchTab::visible(query, 0), &SearchTab::ALL);
            for frame in 0..4 {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(clip), focused: true, ..Default::default()
                }, |ui| {
                    let browsing = search_body_registers(ui, true, frame == 3);
                    match frame {
                        0 => bp.focus.current = Some(hidden),
                        2 => assert_eq!(bp.focus.current, Some(all)),
                        3 => bp.focus.current = Some(header),
                        _ => (),
                    }
                    bp.focus.begin(ui, None, frame == 1 || frame == 3);
                    if frame == 1 || frame == 3 {
                        settle_retired_search_tab_focus(&mut bp, frame == 3);
                    }
                    let field = bp.focus.item(ui, header, field, clip, Place::Bar);
                    assert!(!field.activated);
                    let hit = shelf_hit(browsing, || bp.focus.item(ui, all, pill, clip, Place::Page));
                    assert!(!hit.activated);
                    if frame == 0 {
                        bp.focus.item(ui, hidden, pill.translate(vec2(300.0 * scale, 0.0)), clip, Place::Page);
                    }
                    let target = match frame { 0 => hidden, 3 => header, _ => all };
                    assert!(bp.focus.exists(target), "target must be registered on frame {frame}");
                    assert!(!bp.focus.end(&[target], header));
                    assert_eq!(bp.focus.current, Some(target));
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn m21_search_shoulder_same_word_does_not_transfer_touch_to_new_column_or_row() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        let visit = visit();
        let lib = FocusAnchor::Row(visit.key(Source::Library, 42));
        let store = FocusAnchor::Row(visit.key(Source::Store, 42)); // equal title and numeric app
        let rect = Rect::from_min_size(pos2(1.0, 1.0), vec2(96.0, 40.0));
        let pos = rect.center();
        let touch = |phase| Event::Touch { device_id: TouchDeviceId(3), id: TouchId(7), phase, pos, force: None };
        let (down, _) = card_contact(&[touch(TouchPhase::Start)], rect, None);
        assert!(down.is_some());
        let previous = SearchCardPaint { frame: 8, visit: 2, tab: SearchTab::All, clip: rect,
            scale: 1.42f32.to_bits(), text_pct: 100, pad_tap: None,
            cards: vec![PaintedCard { anchor: lib.into(), rect, contact: down, focused_since: None }] };
        let following = |tab| SearchCardPaint { frame: 9, tab, cards: Vec::new(), ..previous.clone() };
        let accepts_release = |next: SearchTab, row: FocusAnchor| {
            let contact = previous.continuous_with(&following(next)).then(|| previous.shown(row, rect))
                .flatten().and_then(|old| old.contact);
            card_contact(&[touch(TouchPhase::End)], rect, contact).1
        };
        let tabs = SearchTab::visible("same", 0);
        assert!(accepts_release(SearchTab::All, lib));
        assert!(!accepts_release(SearchTab::All, store)); // late different source arrived at same rect
        for dest in [SearchTab::All.shoulder(false, true, tabs), SearchTab::All.shoulder(true, false, tabs)] {
            assert!(!accepts_release(dest.unwrap(), lib)); // neither RB nor LB inherits the outgoing touch
        }
    }

    fn visit() -> Visit {
        let mut visit = Visit::default();
        visit.sync(Owner {
            account: 1, language: "english", country: None, online: true,
            demo: false, store_allowed: true,
        }, "synthetic", 1, 1, false);
        visit
    }

    #[test]
    fn m48h_search_fast_rewrite_across_five_tabs_keeps_the_current_back_anchor() {
        use std::{cell::RefCell, rc::Rc};
        type Receiver = Rc<RefCell<Option<Projection<Vec<AppId>>>>>;

        fn poll(visit: &mut Visit, owner: &Owner, query: &str, edit: u64, submitted: &str,
                receiver: &mut Receiver) -> bool {
            let Some(fresh) = visit.store_poll(owner, (4, 5), query, edit, submitted, false)
            else { return false; };
            if fresh {
                *receiver = Receiver::default();
            }
            let result = receiver.borrow();
            let (result, count) = match result.as_ref() {
                Some(result @ Projection::Ready(ids)) => (result, Some(ids.len())),
                Some(result @ Projection::Empty) => (result, Some(0)),
                _ => (&Projection::Loading, None),
            };
            visit.update_store_response(true, result, count);
            true
        }

        let owner = Owner {
            account: 42, language: "english", country: Some("US".into()),
            online: true, demo: false, store_allowed: true,
        };
        let a = "station flight";
        let b = "station beta flight";
        let tabs = SearchTab::visible(a, 0);
        let mut tab = SearchTab::All;
        let mut visit = Visit::default();
        let mut receiver = Receiver::default();
        visit.sync_session((4, 5));
        visit.sync(owner.clone(), a, 1, 10, false);
        assert!(poll(&mut visit, &owner, a, 1, a, &mut receiver));
        let late = receiver.clone();
        let old = FocusAnchor::Row(visit.key(Source::Store, 17));

        for expected in [SearchTab::Library, SearchTab::Friends, SearchTab::Store,
            SearchTab::Tools, SearchTab::All]
        {
            let shoulder = tab.shoulder(false, true, tabs);
            tab = selected_search_tab(tab, shoulder, None);
            assert_eq!(tab, expected);
            visit.scope = tab.projection_scope();
            if tab == SearchTab::Library {
                visit.sync(owner.clone(), b, 2, 10, false);
                assert!(!poll(&mut visit, &owner, b, 2, a, &mut receiver));
            } else if tab == SearchTab::Friends {
                visit.sync(owner.clone(), a, 3, 10, false);
                assert!(!poll(&mut visit, &owner, a, 3, "", &mut receiver));
            }
        }
        assert!(poll(&mut visit, &owner, a, 3, a, &mut receiver));
        assert!(!Rc::ptr_eq(&late, &receiver));
        let local = FocusAnchor::Row(visit.key(Source::Library, 17));
        visit.remember_focus(local);
        let stamp = GridFocusStamp { tab, anchor: local, slot: 1 };
        let focused = Some(focus_id(local));

        // An old provider response even reusing this AppID is not the
        // current result, and an unanswered current slot is not zero.
        *late.borrow_mut() = Some(Projection::Ready(vec![17]));
        assert!(poll(&mut visit, &owner, a, 3, a, &mut receiver));
        assert_eq!(visit.pill_count(Scope::Store), None);
        assert_eq!(visit.resolve_editor_result(EditorResult::App(Source::Store, 17), [old, local]), None);
        let FocusAnchor::Row(old_key) = old else { unreachable!() };
        assert!(!visit.current(old_key, &owner, a, 3));

        // A confirmed empty Store must not remove an admitted local card,
        // and Back relocates its semantic focus rather than its former slot.
        *receiver.borrow_mut() = Some(Projection::Empty);
        assert!(poll(&mut visit, &owner, a, 3, a, &mut receiver));
        assert_eq!(visit.pill_count(Scope::Store), Some(0));
        assert_eq!(visit.sync(owner.clone(), a, 3, 11, true), (false, true));
        assert_eq!(visit.focus_anchor(), Some(local));
        assert_eq!(grid_focus_change(Some(stamp), tab, focused, [(7, local)]),
            GridFocusChange::Reveal(local));
        // Later this AppID is Store-only. The previous Library position
        // must retire rather than transfer selection to the new source.
        *receiver.borrow_mut() = Some(Projection::Ready(vec![17]));
        assert!(poll(&mut visit, &owner, a, 3, a, &mut receiver));
        assert_eq!(visit.pill_count(Scope::Store), Some(1));
        let new_store = FocusAnchor::Row(visit.key(Source::Store, 17));
        assert_eq!(grid_focus_change(Some(stamp), tab, focused, [(1, new_store)]),
            GridFocusChange::Retire);
        assert_eq!(returned_grid_neighbor(&visit, stamp, [(1, new_store)]), None);
        assert_eq!(grid_focus_change(Some(stamp), SearchTab::Store, focused, [(7, local)]),
            GridFocusChange::Unchanged);
    }

    #[test]
    fn w52_search_keyboard_clip_retires_press_then_reveals_exact_focused_row_after_resize() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d|d.insert_temp(Id::unique("aurora_active_skin"),
            crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1353.5,761.5));
        let host=Rect::from_min_max(pos2(0.0,90.0),pos2(1353.5,700.0));
        let mut bp=BigPicture::default();
        bp.open(Page::Search,1.0);
        let mut visit=visit();
        let anchor=FocusAnchor::Row(visit.key(Source::Library,42));
        let neighbour=FocusAnchor::Row(visit.key(Source::Library,43));
        visit.remember_focus(anchor);
        let id=focus_id(anchor);
        let mut ext=SearchTabExt::default();
        // Synthetic context prefs only, no filesystem or OS input. The
        // dedicated OSK test checks the actual candidate strip and both docks.
        let prefs=crate::bigpicture::osk_prefs::OskPreferences {
            position:crate::bigpicture::osk_prefs::OskPositionMode::DockBottom,..Default::default()
        };
        bp.osk.apply_preferences(prefs.clone());
        ctx.data_mut(|d|d.insert_temp(Id::unique("aurora_osk_prefs"),prefs));
        let header=Rect::from_min_max(screen.min,pos2(screen.right(),host.top()));
        let closed=search_result_clip(screen,host,screen,None);
        let band=bp.osk.search_results_band(&ctx,screen,1.5,header).expect("actual bottom dock body");
        let keyboard=search_result_clip(screen,host,screen,Some(band));
        assert!(keyboard.is_positive()&&keyboard.bottom()<closed.bottom());
        // A synthetic larger candidate strip contracts the available body
        // again; actual composing geometry is exercised by the OSK fixture.
        let expanded=search_result_clip(screen,host,screen,
            Some(Rect::from_min_max(band.min,pos2(band.right(),band.bottom()-24.0))));
        assert!(expanded.bottom()<keyboard.bottom()&&expanded.top()==host.top());
        assert_eq!(closed,host);
        let row=Rect::from_min_size(pos2(100.0,closed.bottom()-85.0),vec2(150.0,70.0));
        assert!(closed.contains_rect(row)&&!keyboard.contains_rect(row));
        let smaller=search_result_clip(screen,
            Rect::from_min_max(host.min,pos2(host.right(),closed.bottom()-45.0)),screen,None);
        assert!(!smaller.contains_rect(row)&&row.intersects(smaller));
        let mut previous:Option<SearchCardPaint>=None;
        let now=std::time::Instant::now();
        bp.focus.current=Some(id);
        for (tick,(tab,clip,open,press,rect,expected,scope_id)) in [
            (SearchTab::All,closed,false,false,row,false,id),
            (SearchTab::All,keyboard,true,true,row,false,id),
            (SearchTab::All,expanded,true,true,row,false,id),
            (SearchTab::All,closed,false,true,row,false,id), // close fence
            (SearchTab::All,closed,false,false,row,false,id),
            (SearchTab::All,smaller,false,false,row,false,id), // passive resize; exact row reveal
            (SearchTab::All,smaller,false,true,row.translate(vec2(0.0,-45.0)),false,id),
            (SearchTab::All,smaller,false,true,row.translate(vec2(0.0,-45.0)),true,id),
            (SearchTab::Library,smaller,false,true,row.translate(vec2(0.0,-45.0)),false,tab_focus_id(SearchTab::Library)),
        ].into_iter().enumerate() {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                ui.set_clip_rect(clip);
                bp.search_osk_open=open;
                if open {
                    bp.focus.current=Some(top_search_id());
                }else if tick==3 {
                    // Production closes through a one-shot semantic result
                    // hint, not the old direct restore helper. An admitted
                    // current paint can replace the provisional tab focus.
                    assert_eq!(bp.focus.current,Some(top_search_id()));
                    assert_eq!(ext.tab,tab);
                    let hint=ext.observe_keyboard_result(false,true,true,None)
                        .expect("keyboard return").expect("retained result hint");
                    assert_eq!(hint,EditorResult::App(Source::Library,42));
                    let fallback=tab_focus_id(ext.tab);
                    bp.preferred=Some(fallback);
                    bp.focus.redirect_direction(fallback);
                    assert_eq!(bp.focus.current,Some(fallback));
                    let store_twin=FocusAnchor::Row(visit.key(Source::Store,42));
                    assert_eq!(visit.resolve_editor_result(hint,[neighbour,store_twin]),None);
                    let restored=visit.resolve_editor_result(hint,[neighbour,store_twin,anchor])
                        .expect("current exact result");
                    bp.focus.redirect_direction(focus_id(restored));
                    assert_eq!(bp.focus.current,Some(id));
                    assert_eq!(ext.observe_keyboard_result(false,true,true,None),None,
                        "a later reply cannot restore the one-shot editor result");
                }else if tick==8{
                    let next=selected_search_tab(SearchTab::All,Some(tab),None);
                    settle_switched_tab_focus(&mut bp,next,true);
                    ext.tab=next;
                    visit.clear_focus();
                    assert_eq!(ext.observe_keyboard_result(false,true,true,None),None);
                }else{
                    bp.focus.current=Some(scope_id);
                }
                if open {
                    assert_eq!(ext.observe_keyboard_result(true,false,true,
                        if tick==1 {visit.editor_result()}else{None}),None);
                }
                // After the explicit close frame, no stale A is accepted
                // until one actual newly settled paint. On resize reveal the
                // same controller-focused row, not its neighbouring slot.
                if tick==6 {
                    bp.scroller("page").pos=45.0;
                    bp.scroller("page").target=45.0;
                }
                bp.focus.begin(ui,None,press);
                let current=SearchCardPaint{frame:tick as u64,visit:1,tab,clip,
                    scale:1.5f32.to_bits(), text_pct: 100,pad_tap:None,cards:Vec::new()};
                let viewport_changed=previous.as_ref().is_some_and(|p|p.viewport_changed(&current));
                let mut gate=SearchCardActivation {
                    previous:previous.take().filter(|p|p.continuous_with(&current)),
                    current,active:!open&&tick!=3,settled:true,viewport_changed,
                    controller_owner:bp.focus.current,repeated_confirm:false,pad_release:None,
                    sampled_at:now+std::time::Duration::from_millis(tick as u64),
                };
                let hit=shelf_hit(!open,||bp.focus.item(ui,id,rect,clip,Place::Page));
                assert_eq!(gate.accept(&mut bp,ui,anchor,rect,&hit),expected,"tick {tick}");
                if open||tick==3{assert!(gate.current.cards.is_empty());}
                if tick==5{
                    assert!(viewport_changed&&bp.scroller("page").target>bp.scroller("page").pos);
                    assert_eq!(bp.focus.current,Some(id));
                }
                if tick==8 {
                    assert!(!viewport_changed&&gate.previous.is_none());
                    assert_eq!(bp.focus.current,Some(scope_id));
                    assert!(visit.focus_anchor().is_none());
                }
                assert!(gate.current.shown(neighbour,rect).is_none());
                previous=Some(gate.current);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w25_a_reveals_clipped_card_without_replaying_hold_or_release() {
        let anchor = FocusAnchor::Row(visit().key(Source::Library, 42));
        let id = focus_id(anchor);
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let now = std::time::Instant::now();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0));
        let rect = |x, y| Rect::from_min_size(pos2(x, y), vec2(40.0, 30.0));
        let at = |tick| now + std::time::Duration::from_millis(tick);
        let frames = [
            (rect(40.0, 225.0), true, true, None, false), // fully off-screen
            (rect(40.0, 185.0), false, true, None, false), // partially clipped, scrolling
            (rect(285.0, 80.0), true, true, None, false), // clipped on X alone
            (rect(40.0, 80.0), false, true, None, false), // visible but still scrolling
            (rect(40.0, 80.0), true, false, None, false), // settled paint; no new A
            (rect(40.0, 80.0), true, true, Some(at(0)), false), // old physical tap release
            (rect(40.0, 80.0), true, false, None, false), // no replay
            (rect(40.0, 80.0), true, true, Some(at(6)), true), // a new tap on this card
        ];
        let mut previous: Option<SearchCardPaint> = None;
        for (tick, (rect, settled, press, release, opens)) in frames.into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, press);
                let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                let current = SearchCardPaint {
                    frame: tick as u64, visit: 1, tab: SearchTab::All,
                    clip, scale: 1.0f32.to_bits(), text_pct: 100, pad_tap: release, cards: Vec::new(),
                };
                let mut gate = SearchCardActivation {
                    previous: previous.take().filter(|p| p.continuous_with(&current)),
                    current, active: true, settled, viewport_changed:false, controller_owner: Some(id),
                    repeated_confirm: false, pad_release: release, sampled_at: at(tick as u64),
                };
                assert_eq!(gate.accept(&mut bp, ui, anchor, rect, &hit), opens, "tick {tick}");
                if tick == 0 {
                    assert!(bp.scroller("page").target > 0.0);
                    assert!(!bp.focus.take_press());
                }
                previous = Some(gate.current);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w36_friend_profile_and_y_share_exact_focused_visible_card_receipt() {
        let visit = visit();
        let key = visit.friend_key(0x1_0000_0042).unwrap();
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0,0.0),vec2(300.0,200.0));
        let visible = Rect::from_min_size(pos2(40.0,40.0),vec2(100.0,65.0));
        let clipped = visible.translate(vec2(0.0,130.0));
        let now = std::time::Instant::now();
        let mut previous: Option<SearchCardPaint> = None;
        for (tick,(rect,slot,press,profile,chat)) in [
            (clipped,7,true,false,false),  // first A merely reveals
            (visible,7,false,false,false), // first visible neutral registration
            (visible,7,true,true,true),   // exact new A; Y is also now eligible
            (visible,8,true,false,false), // async reorder within current visit
            (visible,8,false,false,true), // fresh exact focused row after reorder
        ].into_iter().enumerate() {
            let anchor = FocusAnchor::Friend { key, slot };
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(clip),..Default::default()},|ui| {
                let id=focus_id(anchor);
                bp.focus.current=Some(id);
                bp.focus.begin(ui,None,press);
                let hit=bp.focus.item(ui,id,rect,clip,Place::Page);
                let current=SearchCardPaint {frame:tick as u64,visit:1,tab:SearchTab::Friends,clip,
                    scale:1.0f32.to_bits(), text_pct: 100,pad_tap:None,cards:Vec::new()};
                let mut gate=SearchCardActivation {previous:previous.take().filter(|p|p.continuous_with(&current)),
                    current,active:true,settled:true, viewport_changed:false,controller_owner:Some(id),repeated_confirm:false,
                    pad_release:None,sampled_at:now+std::time::Duration::from_millis(tick as u64)};
                assert_eq!(gate.accept(&mut bp,ui,anchor,rect,&hit),profile,"profile tick {tick}");
                assert_eq!(gate.focused_shortcut_ready(anchor,rect,&hit),chat,"Y tick {tick}");
                previous=Some(gate.current);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_search_card_loses_foreground_receipt_and_needs_fresh_visible_frame() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let anchor = FocusAnchor::Row(visit().key(Source::Library, 42));
        let id = focus_id(anchor);
        let clip = Rect::from_min_size(pos2(0.0,0.0), vec2(300.0,200.0));
        let rect = Rect::from_min_size(pos2(40.0,40.0), vec2(90.0,55.0));
        let now = std::time::Instant::now();
        let mut previous: Option<SearchCardPaint> = None;
        for (tick,(foreground,press,expected,recorded)) in [
            (true,false,false,true),
            (false,true,false,false),
            (true,true,false,true),
            (true,true,true,true),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(clip), focused:foreground,..Default::default()},|ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui,None,press);
                let hit=bp.focus.item(ui,id,rect,clip,Place::Page);
                assert_eq!(search_has_foreground(ui), foreground);
                let current=SearchCardPaint {frame:tick as u64,visit:1,tab:SearchTab::All,clip,
                    scale:1.0f32.to_bits(), text_pct: 100,pad_tap:None,cards:Vec::new()};
                // The real pass samples foreground before registering
                // card input; no old admitted paint survives focus loss.
                let mut gate=SearchCardActivation {
                    previous:previous.take().filter(|p| p.continuous_with(&current)),
                    current,active:search_has_foreground(ui),settled:true, viewport_changed:false,controller_owner:Some(id),
                    repeated_confirm:false,pad_release:None,sampled_at:now,
                };
                assert_eq!(gate.accept(&mut bp,ui,anchor,rect,&hit),expected,"frame {tick}");
                assert_eq!(gate.current.shown(anchor,rect).is_some(),recorded);
                previous=Some(gate.current);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w25_painted_identity_never_transfers_between_sources_visits_or_queries() {
        let mut visit = visit();
        let anchor = |v: &Visit| FocusAnchor::Row(v.key(Source::Library, 42));
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0));
        let rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(40.0, 30.0));
        let previous = SearchCardPaint {
            frame: 10, visit: 4, tab: SearchTab::All, clip, scale: 1.0f32.to_bits(), text_pct: 100, pad_tap: None,
            cards: vec![PaintedCard { anchor: anchor(&visit).into(), rect, focused_since: None, contact: None }],
        };
        assert!(previous.shown(anchor(&visit), rect).is_some());
        assert!(previous.shown(FocusAnchor::Row(visit.key(Source::Store, 42)), rect).is_none());
        assert!(previous.shown(anchor(&visit), rect.translate(vec2(1.0, 0.0))).is_none());
        let mut next = SearchCardPaint { frame: 11, ..previous.clone() };
        assert!(previous.continuous_with(&next));
        next.visit = 5;
        assert!(!previous.continuous_with(&next));
        visit.sync(Owner {
            account: 1, language: "english", country: None, online: true,
            demo: false, store_allowed: true,
        }, "new query", 2, 1, false);
        assert!(previous.shown(anchor(&visit), rect).is_none());
    }

    #[test]
    fn w39_search_pills_reject_clipped_or_relaid_out_confirm_and_keep_exact_keys() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(250.0, 160.0));
        let full = Rect::from_min_size(pos2(24.0, 30.0), vec2(90.0, 40.0));
        let shifted = full.translate(vec2(8.0, 0.0));
        let clipped = full.translate(vec2(0.0, -40.0));
        let now = std::time::Instant::now();
        let mut previous: Option<SearchCardPaint> = None;
        for (frame, (tab, generation, rect, confirm, expected)) in [
            (SearchTab::Friends, 1, clipped, true, false),
            (SearchTab::Friends, 1, full, false, false),
            (SearchTab::Friends, 1, shifted, true, false),
            (SearchTab::Friends, 1, shifted, true, true),
            (SearchTab::Store, 1, shifted, true, false),
            (SearchTab::Store, 2, shifted, true, false),
            (SearchTab::Store, 2, shifted, true, true),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                let anchor = SearchActionAnchor::Pill(tab, generation);
                let id = tab_focus_id(tab);
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, confirm);
                let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                let current = SearchCardPaint {
                    frame: frame as u64, visit: 1, tab: SearchTab::All, clip,
                    scale: 1.0f32.to_bits(), text_pct: 100, pad_tap: None, cards: Vec::new(),
                };
                let mut gate = SearchCardActivation {
                    previous: previous.take().filter(|old| old.continuous_with(&current)),
                    current, active: true, settled: true, viewport_changed:false, controller_owner: Some(id),
                    repeated_confirm: false, pad_release: None, sampled_at: now,
                };
                assert_eq!(gate.accept(&mut bp, ui, anchor, rect, &hit), expected, "frame {frame}");
                previous = Some(gate.current);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_relocated_result_rejects_stale_click_without_stealing_focus() {
        use egui::{Event, Modifiers, PointerButton};
        let anchor = FocusAnchor::Row(visit().key(Source::Store, 42));
        let id = focus_id(anchor);
        let prior_focus = tab_focus_id(SearchTab::All);
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 200.0));
        let rect = Rect::from_min_size(pos2(46.0, 40.0), vec2(100.0, 60.0));
        let shifted = rect.translate(vec2(10.0, 0.0));
        let now = std::time::Instant::now();
        let ptr = rect.center();
        let button = |pressed| Event::PointerButton {
            pos: ptr, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut previous: Option<SearchCardPaint> = None;
        // A result keeps its identity, but its rectangle moves between down
        // and release. The pointer is within both rectangles, so egui still
        // delivers a click to this ID. A new, stable click should work.
        // Then hold across 100% -> 150% with the same logical rectangle:
        // even its otherwise identical contact/rect is a retired gesture.
        let short_clip=search_result_clip(clip,Rect::from_min_max(clip.min,pos2(clip.right(),150.0)),clip,None);
        assert!(short_clip.contains_rect(shifted)&&short_clip!=clip);
        for (tick, (current_rect, scale, view_clip, events, clicks, opens)) in [
            (rect, 1.0f32, clip, vec![Event::PointerMoved(ptr)], false, false),
            (rect, 1.0, clip, vec![button(true)], false, false),
            (shifted, 1.0, clip, vec![button(false)], true, false),
            (shifted, 1.0, clip, vec![button(true)], false, false),
            (shifted, 1.0, clip, vec![button(false)], true, true),
            (shifted, 1.0, clip, vec![button(true)], false, false),
            (shifted, 1.5, clip, vec![button(false)], true, false),
            (shifted, 1.5, clip, vec![button(true)], false, false),
            (shifted, 1.5, clip, vec![button(false)], true, true),
            // A keyboard/footer viewport change retires contact even when
            // the same result remains fully visible at the same coordinates.
            (shifted, 1.5, clip, vec![button(true)], false, false),
            (shifted, 1.5, short_clip, vec![button(false)], true, false),
            (shifted, 1.5, short_clip, vec![button(true)], false, false),
            (shifted, 1.5, short_clip, vec![button(false)], true, true),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events, ..Default::default() }, |ui| {
                ui.set_clip_rect(view_clip);
                bp.focus.begin(ui, None, false);
                bp.focus.current = Some(prior_focus);
                bp.focus.by_pointer = false;
                let current = SearchCardPaint {
                    frame: tick as u64, visit: 1, tab: SearchTab::All,
                    clip:view_clip, scale: scale.to_bits(), text_pct: 100, pad_tap: None, cards: Vec::new(),
                };
                let viewport_changed=previous.as_ref().is_some_and(|p|p.viewport_changed(&current));
                let mut gate = SearchCardActivation {
                    previous: previous.take().filter(|old| old.continuous_with(&current)),
                    current, active: true, settled: true, viewport_changed, controller_owner: Some(prior_focus),
                    repeated_confirm: false, pad_release: None, sampled_at: now,
                };
                let (hit, accepted) = gate.focus_hit(&mut bp, ui, anchor, current_rect, |bp| {
                    bp.focus.item(ui, id, current_rect, view_clip, Place::Page)
                });
                assert_eq!(hit.response.as_ref().is_some_and(egui::Response::clicked), clicks, "tick {tick}");
                assert_eq!(accepted, opens, "tick {tick}");
                if clicks {
                    assert_eq!(bp.focus.current, Some(if opens { id } else { prior_focus }), "tick {tick}");
                    assert_eq!(hit.focused, opens, "tick {tick}");
                    assert_eq!(hit.activated, opens, "tick {tick}");
                }
                previous = Some(gate.current);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_old_confirm_does_not_follow_tentative_focus_to_visible_neighbour() {
        let visit = visit();
        let previous_row = FocusAnchor::Row(visit.key(Source::Store, 41));
        let current_row = FocusAnchor::Row(visit.key(Source::Library, 42));
        let id = focus_id(current_row);
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 200.0));
        let rect = Rect::from_min_size(pos2(140.0, 40.0), vec2(100.0, 60.0));
        let old_rect = rect.translate(vec2(-110.0, 0.0));
        let now = std::time::Instant::now();
        let mut previous: Option<SearchCardPaint> = None;

        for (frame, (selected, confirm, accepts)) in [
            (focus_id(previous_row), false, false),
            // Focus has moved, but the exact unchanged neighbour was only visible
            // on the last paint. The one-shot A must not open it yet.
            (id, true, false),
            (id, false, false),
            (id, true, true),
        ].into_iter().enumerate() {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(clip), ..Default::default()
            }, |ui| {
                bp.focus.current = Some(selected);
                bp.focus.begin(ui, None, confirm);
                let current = SearchCardPaint {
                    frame: frame as u64, visit: 1, tab: SearchTab::All, clip,
                    scale: 1.0f32.to_bits(), text_pct: 100, pad_tap: None, cards: Vec::new(),
                };
                let mut gate = SearchCardActivation {
                    previous: previous.take().filter(|p| p.continuous_with(&current)),
                    current, active: true, settled: true, viewport_changed:false, controller_owner: Some(selected),
                    repeated_confirm: false, pad_release: None,
                    sampled_at: now + std::time::Duration::from_millis(frame as u64),
                };
                if frame == 0 {
                    let hit = bp.focus.item(ui, focus_id(previous_row), old_rect, clip, Place::Page);
                    assert!(!gate.accept(&mut bp, ui, previous_row, old_rect, &hit));
                }
                let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                assert_eq!(gate.accept(&mut bp, ui, current_row, rect, &hit), accepts, "frame {frame}");
                assert_eq!(bp.focus.current, Some(selected));
                assert!(!bp.focus.take_press());
                previous = Some(gate.current);
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w52_rekeyed_friend_follows_exact_steam_id_or_retires_to_tab() {
        let visit = visit();
        let key = visit.friend_key(0x1_0000_0042).unwrap();
        let neighbour = visit.friend_key(0x2_0000_0042).unwrap();
        let old = FocusAnchor::Friend { key, slot: 4 };
        let moved = FocusAnchor::Friend { key, slot: 9 };
        let occupying_old_slot = FocusAnchor::Friend { key: neighbour, slot: 4 };
        let stamp = Some(GridFocusStamp { tab: SearchTab::Friends, anchor: old, slot: 4 });
        let focused = Some(focus_id(old));

        assert_eq!(grid_focus_change(stamp, SearchTab::Friends, focused,
            [(4, occupying_old_slot), (9, moved)]), GridFocusChange::Reveal(moved));
        assert_eq!(grid_focus_change(stamp, SearchTab::Friends, focused,
            [(4, occupying_old_slot)]), GridFocusChange::Retire);
        assert_eq!(grid_focus_change(stamp, SearchTab::Friends,
            Some(tab_focus_id(SearchTab::Friends)), [(9, moved)]), GridFocusChange::Unchanged);
        assert_eq!(grid_focus_change(stamp, SearchTab::All, focused,
            [(9, moved)]), GridFocusChange::Unchanged);
    }

    #[test]
    fn w52_continuation_touch_requires_fresh_ticket_and_same_visible_contact() {
        use egui::{Event,Modifiers,PointerButton};
        let mut visit=visit();
        visit.store_polled();
        let first=NativeSearchNext::fixture(1,0,38,NativeSearchNextKind::Load);
        let second=NativeSearchNext::fixture(1,1,38,NativeSearchNextKind::Retry);
        visit.set_native_store_actions(true,Some(first),Some(1));
        let mut cards=vec![];
        append_store_more(&mut cards,SearchTab::All,&visit);
        assert!(matches!(cards.as_slice(),[UnifiedCard::GoToStore(_),UnifiedCard::ContinueStore(_,ticket)] if *ticket==first));
        let (key,_)=visit.store_continue().unwrap();
        let anchor=FocusAnchor::StoreContinue(key);
        let id=focus_id(anchor);
        let prior=tab_focus_id(SearchTab::All);
        let clip=Rect::from_min_size(pos2(0.0,0.0),vec2(300.0,200.0));
        let rect=Rect::from_min_size(pos2(40.0,40.0),vec2(100.0,60.0));
        let ptr=rect.center();
        let button=|pressed|Event::PointerButton{pos:ptr,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let now=std::time::Instant::now();
        let mut bp=BigPicture::default();
        let mut previous:Option<SearchCardPaint>=None;
        for (tick,(ticket,events,click,opens)) in [
            (first,vec![Event::PointerMoved(ptr)],false,false),
            (first,vec![button(true)],false,false),
            (second,vec![button(false)],true,false),
            (second,vec![button(true)],false,false),
            (second,vec![button(false)],true,true),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(clip),events,..Default::default()},|ui| {
                bp.focus.begin(ui,None,false);
                bp.focus.current=Some(prior);
                bp.focus.by_pointer=false;
                let current=SearchCardPaint{frame:tick as u64,visit:1,tab:SearchTab::All,
                    clip,scale:1.0f32.to_bits(), text_pct: 100,pad_tap:None,cards:Vec::new()};
                let mut gate=SearchCardActivation{previous:previous.take().filter(|old|old.continuous_with(&current)),
                    current,active:true,settled:true, viewport_changed:false,controller_owner:Some(prior),repeated_confirm:false,pad_release:None,sampled_at:now};
                let (hit,accepted)=gate.focus_hit(&mut bp,ui,SearchActionAnchor::StoreContinue(key,ticket),rect,|bp|
                    bp.focus.item(ui,id,rect,clip,Place::Page));
                assert_eq!(hit.response.as_ref().is_some_and(egui::Response::clicked),click,"tick {tick}");
                assert_eq!(accepted,opens,"tick {tick}");
                if click { assert_eq!(bp.focus.current,Some(if opens{id}else{prior})); }
                previous=Some(gate.current);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w39_search_late_sources_reveal_exact_key_not_old_slot_or_same_app_other_source() {
        let visit = visit();
        let library = FocusAnchor::Row(visit.key(Source::Library, 42));
        let store = FocusAnchor::Row(visit.key(Source::Store, 42));
        let other = FocusAnchor::Row(visit.key(Source::Store, 43));
        let focused = Some(focus_id(store));
        let old = Some(GridFocusStamp { tab: SearchTab::All, anchor: store, slot: 2 });
        assert_eq!(
            grid_focus_change(old, SearchTab::All, focused, [(2, other), (9, store)]),
            GridFocusChange::Reveal(store),
        );
        assert_eq!(
            grid_focus_change(old, SearchTab::All, focused, [(2, library), (9, other)]),
            GridFocusChange::Retire,
        );
        assert_eq!(
            grid_focus_change(old, SearchTab::All, focused, []),
            GridFocusChange::Retire,
        );
        assert_eq!(
            grid_focus_change(old, SearchTab::Library, focused, [(9, store)]),
            GridFocusChange::Unchanged,
        );
        assert_eq!(
            grid_focus_change(old, SearchTab::All, Some(focus_id(library)), [(9, store)]),
            GridFocusChange::Unchanged,
        );
    }

    #[test]
    fn w52_availability_reveals_exact_local_row_and_retires_if_only_old_slot_survives() {
        let online = Owner {
            account: 7, language: "schinese", country: Some("CN".into()),
            online: true, demo: false, store_allowed: true,
        };
        let offline = Owner { online: false, ..online.clone() };
        let mut visit = Visit::default();
        visit.sync(online, "xing", 1, 1, false);
        let prior = FocusAnchor::Row(visit.key(Source::Library, 42));
        visit.remember_focus(prior);
        let (_, _, anchor) = visit.sync_with_local_focus(offline, "xing", 1, 1, false, Some(prior));
        let anchor = anchor.expect("exact local focus needs a fresh paint key");
        let stamp = GridFocusStamp { tab: SearchTab::All, anchor, slot: 9 };
        let old_slot_occupant = FocusAnchor::Row(visit.key(Source::Library, 43));
        let same_app_other_source = FocusAnchor::Row(visit.key(Source::Store, 42));
        let focus = Some(focus_id(anchor));

        assert_eq!(
            grid_focus_change(Some(stamp), SearchTab::All, focus, [(9, old_slot_occupant), (2, anchor)]),
            GridFocusChange::Reveal(anchor),
        );
        assert_eq!(
            grid_focus_change(Some(stamp), SearchTab::All, focus, [(9, old_slot_occupant), (2, same_app_other_source)]),
            GridFocusChange::Retire,
        );
        assert_eq!(
            grid_focus_change(Some(stamp), SearchTab::Store, focus, [(2, anchor)]),
            GridFocusChange::Unchanged,
            "an old tab's focus operation cannot retarget the current tab",
        );
    }

    #[test]
    fn m24j_search_ime_async_store_return_uses_current_same_source_neighbor_only() {
        use egui::{Event, ImeEvent};
        let who = Owner { account: 7, language: "schinese", country: Some("CN".into()),
            online: true, demo: false, store_allowed: true };
        let mut visit = Visit::default();
        let session = (2, 3);
        visit.sync_session(session);
        let scope = SearchImeScope { visit: 1, account: who.account, session,
            language: who.language, edit_epoch: 4 };
        let mut ime = SearchIme::default();
        let committed = "\u{4f60}\u{597d}";
        let mut submitted = committed.to_owned();
        let mut vetted = Some(scope);
        visit.sync(who.clone(), committed, 4, 1, false);
        assert!(ime.take(scope, 1, true, &mut vec![]).0.is_empty());
        let preedit = Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None });
        assert!(ime.take(scope, 2, true, &mut vec![preedit]).1);
        assert!(ime.cancel_candidate_on_back(scope, 3, false));
        let late = Event::Ime(ImeEvent::Commit("late".into()));
        let (text, fenced) = ime.take(scope, 3, true, &mut vec![late]);
        assert_eq!((text.as_str(), fenced), ("", true));
        fence_search_submission(&mut vetted, scope, fenced, committed, &mut submitted);
        assert_eq!(submitted, committed);
        assert!(visit.store_poll(&who, session, committed, 4, &submitted, fenced).is_none());
        assert_eq!(visit.store_poll(&who, session, committed, 4, &submitted, false), Some(true));
        visit.update_store_response(true, &Projection::<Vec<u32>>::Empty, Some(0));
        assert_eq!(visit.pill_count(Scope::Store), Some(0));
        visit.observe_store(true, &Projection::Ready(vec![42_u32, 43]));
        visit.set_source_count(Source::Store, Some(2));
        visit.scope = SearchTab::Store.projection_scope();
        let old = FocusAnchor::Row(visit.key(Source::Store, 42));
        let stamp = GridFocusStamp { tab: SearchTab::Store, anchor: old, slot: 9 };
        visit.remember_focus(old);
        assert_eq!(visit.sync(who.clone(), committed, 4, 2, true), (false, true));
        assert_eq!(visit.focus_anchor(), Some(old));
        assert_eq!(visit.scope, Scope::Store);
        let near = FocusAnchor::Row(visit.key(Source::Store, 43));
        let far = FocusAnchor::Row(visit.key(Source::Store, 44));
        let now_hidden = FocusAnchor::Row(visit.key(Source::Hidden, 42));
        let wrong = FocusAnchor::Row(visit.key(Source::Library, 42));
        assert_eq!(grid_focus_change(Some(stamp), SearchTab::Store, Some(focus_id(old)),
            [(3, old), (8, near)]), GridFocusChange::Reveal(old));
        let changed = [(9, now_hidden), (10, wrong), (8, near), (20, far)];
        assert_eq!(grid_focus_change(Some(stamp), SearchTab::Store, Some(focus_id(old)), changed),
            GridFocusChange::Retire);
        assert_eq!(returned_grid_neighbor(&visit, stamp, changed), Some(near));
        assert_eq!(returned_grid_neighbor(&visit, stamp, [(9, now_hidden), (10, wrong)]), None);
        visit.sync(who, "edited", 5, 2, false);
        assert_eq!(returned_grid_neighbor(&visit, stamp, [(8, near)]), None);
    }

    #[test]
    fn w39_search_store_more_reorders_then_retires_on_blank_or_replaced_response() {
        let mut visit = visit();
        visit.observe_store(true, &Projection::<()>::Ready(()));
        visit.set_source_count(Source::Store, Some(54));
        let more = FocusAnchor::StoreMore(visit.store_more_key().unwrap());
        let old = Some(GridFocusStamp { tab: SearchTab::All, anchor: more, slot: 19 });
        let focused = Some(focus_id(more));
        assert_eq!(
            grid_focus_change(old, SearchTab::All, focused, [(25, more)]),
            GridFocusChange::Reveal(more),
        );

        visit.observe_store(false, &Projection::<()>::Unavailable);
        assert!(visit.store_more_key().is_none(), "no old pagination during replacement");
        visit.observe_store(true, &Projection::<()>::Ready(()));
        visit.set_source_count(Source::Store, Some(54));
        let new = FocusAnchor::StoreMore(visit.store_more_key().unwrap());
        assert_ne!(new, more);
        assert_eq!(
            grid_focus_change(old, SearchTab::All, focused, [(19, new)]),
            GridFocusChange::Retire,
        );

        visit.sync(Owner {
            account: 1, language: "english", country: None, online: true,
            demo: false, store_allowed: true,
        }, "", 2, 1, false);
        visit.observe_store(true, &Projection::<()>::Ready(()));
        visit.set_source_count(Source::Store, Some(54));
        assert!(visit.store_more_key().is_none(), "blank edit cannot reuse a late page");
    }

    #[test]
    fn w25_same_card_contact_accepts_once_and_rejects_outside_drag_or_new_contact() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        let rect = Rect::from_min_max(pos2(40.0, 40.0), pos2(150.0, 100.0));
        let center = rect.center();
        let touch = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
        };
        let down = touch(1, TouchPhase::Start, center);
        let up = touch(1, TouchPhase::End, center);
        let (held, opened) = card_contact(&[down.clone()], rect, None);
        assert!(held.is_some() && !opened);
        let (done, opened) = card_contact(&[up.clone()], rect, held);
        assert!(done.is_none() && opened);
        assert!(!card_contact(&[up.clone()], rect, done).1);
        assert!(!card_contact(&[touch(2, TouchPhase::End, center)], rect, held).1);
        assert!(!card_contact(&[down.clone(), touch(1, TouchPhase::Move, center + vec2(20.0, 0.0)), up.clone()], rect, None).1);
        assert!(!card_contact(&[down, touch(1, TouchPhase::End, pos2(155.0, 75.0))], rect, None).1);
    }
}

pub(in crate::bigpicture::screens) struct Entry {
    owner: Owner,
    visit: Visit,
    ext: SearchTabExt,
    transitioned: bool,
    editor_fenced: bool,
    store_scope_changed: bool,
    return_from_result: bool,
    keyboard_result: Option<EditorResult>,
    prepared_edit_epoch: u64,
}

impl BigPicture {
    pub(in crate::bigpicture) fn take_native_search_candidate_back(
        &mut self, ctx: &egui::Context, app: &crate::app::SteamApp,
    ) -> bool {
        if self.page() != Page::Search || !self.active || self.in_game() || self.osk_open()
            || !search_field_owns_ime(self.search_osk_open, false, self.focus.current)
            || self.guide_chord_sheet || self.launch_modal_owns_input() || self.is_lock_screen_active()
            || self.shortcut_picker.is_some() || ctx.viewport_id() != egui::ViewportId::ROOT
            || !crate::bigpicture::handoff::focused(ctx)
        {
            return false;
        }
        let scope = SearchImeScope {
            visit: self.page_focus_epoch, account: app.state.steam_id,
            session: (app.state.launch_epoch, app.qam_identity_epochs().0),
            language: i18n::language().steam_name(), edit_epoch: self.query_changed.to_bits(),
        };
        let frame = ctx.cumulative_frame_nr();
        let preedit = ctx.input(|i| i.events.iter().any(|e| matches!(e,
            egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) if !text.is_empty())));
        let claimed = ctx.data_mut(|d| {
            let Some(mut ext) = d.get_temp::<SearchTabExt>(ext_key()) else { return false };
            if ext.keyboard_return_pending || !ext.ime.cancel_candidate_on_back(scope, frame, preedit) {
                return false;
            }
            d.insert_temp(ext_key(), ext);
            true
        });
        if claimed {
            // Do not leave the physical/footer editor fenced forever if the
            // compositor never supplies a Disabled event after this button.
            self.editor_footer_ime.composing = false;
        }
        claimed
    }
}

impl Entry {
    /// Called before the existing field: returning from a native result should
    /// not reopen the editor and replace the stack-restored result focus.
    pub(in crate::bigpicture::screens) fn prepare(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> Self {
        let owner = owner(bp, f);
        let mut visit = ui.ctx().data(|d| d.get_temp::<Visit>(key())).unwrap_or_default();
        let mut ext = ui.ctx().data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap_or_default();
        let account_changed = visit.account_changed(&owner);
        let session_changed = visit.sync_session(search_session(f));
        let local_detail_back = ext.local_detail.take().filter(|exit| exit.returned(bp, ext.tab));
        if account_changed || session_changed {
            bp.query.clear();
            bp.submitted.clear();
            // Only a verified local detail Back can keep the blank keyboard
            // already opened by arrive; never retain the retired editor state.
            bp.search_osk_open = bp.search_osk_open && local_detail_back.is_some();
            bp.osk.reset_focus();
            bp.query_changed=f.now;
        }
        let ctx = ui.ctx();
        let composing = bp.osk.composing();
        let owns_editor = !account_changed && !session_changed && !composing
            && bp.page() == Page::Search && ui.is_enabled() && ctx.current_pass_index() == 0
            && !ctx.will_discard() && crate::bigpicture::handoff::focused(ctx)
            && !bp.in_game() && bp.menu.is_none() && bp.quick_access.is_none()
            && bp.game_gear_menu.is_none() && !bp.cloud_conflict.is_open()
            && !bp.activate_product.is_open() && !bp.pin_modal_open()
            && !bp.launch_dialog && bp.shortcut_picker.is_none();
        let ime_scope = SearchImeScope {
            visit: bp.page_focus_epoch,
            account: owner.account,
            session: search_session(f),
            language: owner.language,
            edit_epoch: bp.query_changed.to_bits(),
        };
        let frame = ctx.cumulative_frame_nr();
        let replacement = owns_editor
            && BigPicture::native_search_replacement_frame(ctx, bp.page_focus_epoch);
        if replacement && ext.ime.frame != Some(frame) {
            // The physical editor already applied the explicit replacement;
            // a late candidate from the previous field must not amend it.
            ext.ime.retire_explicit_replacement(frame);
        }
        let field_owns_ime = search_field_owns_ime(
            bp.search_osk_open, ext.keyboard_return_pending, bp.focus.current,
        );
        let ((committed, ime_fenced), surrounding_rejected) = ctx.input_mut(|input| {
            let surrounding = input.events.iter().any(|event| matches!(
                event, egui::Event::Ime(egui::ImeEvent::DeleteSurrounding { .. })
            ));
            (ext.ime.take(ime_scope, frame, owns_editor && field_owns_ime, &mut input.events), surrounding)
        });
        if surrounding_rejected || !field_owns_ime {
            // The host saw DeleteSurrounding before Search retired the batch.
            // Likewise, focus leaving the field must not leave the page's
            // physical shortcuts fenced until a terminal event arrives.
            bp.editor_footer_ime.composing = false;
        }
        let ime_fenced = ime_fenced || replacement;
        if !committed.is_empty()
            && crate::bigpicture::osk::insert_text_at_caret(
                &mut bp.osk, &mut bp.query, &committed, None, false,
            )
        {
            bp.submitted.clear();
            bp.query_changed = f.now;
            ctx.request_repaint();
        }
        if ime_fenced && !ext.ime.preediting {
            // One fresh frame re-arms shortcuts after commit or cancel, even
            // if the platform does not send another event.
            ctx.request_repaint();
        }
        let editor_fenced = composing || ime_fenced;
        let prepared_edit_epoch = bp.query_changed.to_bits();
        fence_search_submission(
            &mut ext.submitted_scope, SearchImeScope { edit_epoch: prepared_edit_epoch, ..ime_scope },
            editor_fenced, bp.query.trim(), &mut bp.submitted,
        );
        let arrival = bp.page_since.to_bits();
        let detail_back = local_detail_back.filter(|_|
            !account_changed && !session_changed
            && visit.store_authority_changed(&owner, bp.query.trim(), prepared_edit_epoch));
        if detail_back.is_some() {
            // arrive opens the editor for a new Search. This pop is instead
            // restoring Search's own detail; missing/deleted focus goes to
            // the selected pill, never to the editor or a neighboring card.
            bp.search_osk_open = false;
            ext.continuation_focus = None;
        }
        let focused_grid = ext.grid_focus
            .filter(|stamp| bp.focus.current == Some(focus_id(stamp.anchor)))
            .or_else(|| {
                // Ordinary Friend reorder uses Visit's same-source resolver,
                // not the app grid stamp. A Store-only authority change
                // still needs its exact selected SteamID as a reveal hint.
                let anchor @ FocusAnchor::Friend { slot, .. } = visit.focus_anchor()? else {
                    return None;
                };
                Some(GridFocusStamp { tab: ext.tab, anchor, slot })
            })
            .filter(|stamp| {
                ui.is_enabled()
                    && !bp.search_osk_open
                    && !editor_fenced
                    && stamp.tab == ext.tab
                    && bp.focus.current == Some(focus_id(stamp.anchor))
            });
        let focused_grid = if let Some(exit) = detail_back {
            (ui.is_enabled() && !editor_fenced && exit.focused(bp.focus.current)
                && visit.focus_anchor() == Some(exit.stamp.anchor)).then_some(exit.stamp)
        } else { focused_grid };
        let prior_focus = bp.focus.current;
        let same_editor_visit = visit.same_editor_visit(&owner, arrival);
        let keyboard_return = ext.observe_keyboard_owner(bp.search_osk_open,
            owns_editor && !editor_fenced, same_editor_visit, &visit, &owner,
            bp.query.trim(), prepared_edit_epoch, arrival);
        // The persistent expanded field, not the selected category, owns
        // continuing physical/IME edits even as the result keys are retired.
        let retain_header = owns_editor && prior_focus == Some(top_search_id())
            && (same_editor_visit || (!editor_fenced && visit.only_store_authority_changed(
                &owner, bp.query.trim(), prepared_edit_epoch, arrival,
            )));
        let (changed, return_from_result, retained_local) = visit.sync_local(
            owner.clone(),
            bp.query.trim(),
            prepared_edit_epoch,
            bp.page_since.to_bits(),
            bp.slide < 0.0,
            focused_grid.map(|stamp| stamp.anchor),
            detail_back.is_some(),
        );
        if visit.scope != ext.tab.projection_scope() {
            ext.tab = SearchTab::All;
        }
        visit.scope = ext.tab.projection_scope();
        if changed {
            ext.grid_back = None;
            ext.clear_counts();
            *bp.scroller("global-library-hits") = Default::default();
            *bp.scroller("global-store-hits") = Default::default();
            // Preserve the scroller only for a still-selected non-Store
            // result. The current grid resolves its new key before input;
            // a disappeared row retires to the selected pill, never its slot.
            ext.grid_focus = focused_grid.zip(retained_local).map(|(prior, anchor)| {
                GridFocusStamp { anchor, ..prior }
            });
            if ext.grid_focus.is_none() {
                *bp.scroller("page") = Default::default();
            }
            bp.focus.current = Some(if bp.search_osk_open || retain_header {
                top_search_id()
            } else if let Some(stamp) = ext.grid_focus.filter(|stamp| {
                // A Hidden detail hint stays on the pill until this paint proves
                // that the same AppID is still in the owner-checked projection.
                !matches!(stamp.anchor, FocusAnchor::Row(key) if key.source == Source::Hidden)
            }) {
                focus_id(stamp.anchor)
            } else {
                tab_focus_id(ext.tab)
            });
            bp.focus.moved = true;
        } else if return_from_result {
            bp.search_osk_open = false;
            // Keep exact base-result focus, not an unpublished continuation's
            // right to redirect a later selection across the departed page.
            ext.continuation_focus = None;
            visit.cancel_native_store_next();
            restore_search_result_focus(bp, &visit);
            ext.grid_back = ext.grid_focus.filter(|stamp|
                stamp.tab == ext.tab && visit.focus_anchor() == Some(stamp.anchor));
        }
        let mut keyboard_result = None;
        if let Some(candidate) = keyboard_return {
            if prior_focus.is_none() || prior_focus == Some(top_search_id()) {
                let fallback = tab_focus_id(ext.tab);
                bp.preferred = Some(fallback);
                bp.focus.redirect_direction(fallback);
                // One current paint may replace the provisional category
                // focus. A later remote reply must never take it back.
                keyboard_result = candidate;
            }
            ctx.request_repaint();
        }
        let transitioned = ext.transition_in_frame(frame, changed || return_from_result || keyboard_return.is_some());
        if transitioned || editor_fenced {
            // Keep page geometry registered for the restored entity/scroll,
            // but the old A/Enter/pointer edge must not move or activate focus.
            let _ = bp.focus.take_press();
            bp.focus.suppress_drawer_pointer();
        }
        Self {
            owner,
            visit,
            ext,
            transitioned,
            editor_fenced,
            store_scope_changed: changed,
            return_from_result,
            keyboard_result,
            prepared_edit_epoch,
        }
    }

    /// An explicit Clear is a new edit, not a continuation of the previous
    /// system candidate or a pending keyboard/result return. Save the fence
    /// before the parent prepares a second pass for the blank query.
    pub(in crate::bigpicture::screens) fn fence_clear(&mut self, ctx: &egui::Context) {
        let frame = ctx.cumulative_frame_nr();
        self.ext.ime.retire_explicit_replacement(frame);
        self.ext.ime.fenced = true;
        self.ext.ime.frame = Some(frame);
        self.ext.keyboard_result = None;
        self.ext.keyboard_return_pending = false;
        self.ext.grid_focus = None;
        self.ext.transition_in_frame(ctx.cumulative_frame_nr(), true);
        ctx.data_mut(|data| data.insert_temp(ext_key(), self.ext.clone()));
    }

    /// A query/Back transition or IME owns the old A, X and click edges.
    pub(in crate::bigpicture::screens) fn accepts_inputs(&self) -> bool {
        !self.transitioned && !self.editor_fenced
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::bigpicture::screens) fn draw(
        self,
        bp: &mut BigPicture,
        ui: &mut Ui,
        f: &mut Frame,
        top: f32,
        _y: f32,
        browse: bool,
        search_store: impl FnOnce(&mut Store, &extensions::Ctx, &str, bool)
            -> Option<Result<store::query::SearchPage, String>>,
    ) -> f32 {
        // The host intentionally keeps the body painter available below the
        // OSK in Search, unlike Library's page_view shrink. The keyboard's
        // actual scale/raised candidate strip is known before it paints.
        // Use that same geometry for this body only; never arm content under
        // the editor and never change the host's stored page scroll extent.
        let original_clip=ui.clip_rect();
        let screen=ui.max_rect();
        let keyboard_band=bp.search_osk_open.then(|| {
            let header=Rect::from_min_max(screen.min,pos2(screen.right(),f.view.top()));
            bp.osk.search_results_band(ui.ctx(),screen,f.s,header)
                .unwrap_or(Rect::from_min_max(screen.min,screen.min))
        });
        let clip=search_result_clip(original_clip.intersect(ui.ctx().content_rect()),f.view,screen,keyboard_band);
        ui.set_clip_rect(clip);
        let height=self.draw_visible(bp,ui,f,top,browse&&clip.is_positive()&&keyboard_band.is_none(),
            search_store, Store::shown);
        // Also restore the host clip on the early result/navigation returns.
        ui.set_clip_rect(original_clip);
        height
    }

    fn draw_visible(
        mut self,
        bp: &mut BigPicture,
        ui: &mut Ui,
        f: &mut Frame,
        top: f32,
        browse: bool,
        search_store: impl FnOnce(&mut Store, &extensions::Ctx, &str, bool)
            -> Option<Result<store::query::SearchPage, String>>,
        mut shown: impl FnMut(&mut Store, AppId) -> Option<bool>,
    ) -> f32 {
        // SteamOS design coordinates: 1353.5 CSS-wide viewport, independent
        // of accessibility floors / legacy native frame scale.
        let viewport = ui.ctx().content_rect();
        let s = viewport.width() / 1353.5;
        if !s.is_finite() || s <= 0.0 { return 0.0; }
        let origin_y = re5_search_origin_y(viewport, f.view, top, s)
            + if bp.search_osk_open {(ui.clip_rect().top()-f.view.top()).max(0.0)} else {0.0};
        let left = viewport.left() + 38.0 * s;
        let content = (viewport.width() - 76.0 * s).max(1.0);
        let query = bp.query.trim().to_owned();
        let query_empty = query.is_empty();
        // Recompute visibility before painting tabs, not from a previous frame's
        // counts. A replaced provider can repeat a revision; the full proof
        // and query/owner are part of the hidden cache key.
        let visibility = library_visibility(&self.owner, f);
        let hidden_hits = visibility.as_ref()
            .and_then(|proof| cached_hidden_rows(&self.owner, ui, f, proof, &query))
            .unwrap_or_default();
        self.visit.set_hidden_matches(hidden_hits.iter().map(|(id, _, _)| *id));
        let tabs = SearchTab::visible(&query, hidden_hits.len());
        let forced_switch = !tabs.contains(&self.ext.tab);
        if forced_switch {
            self.ext.ime.leave_tab();
            self.ext.tab = SearchTab::All;
            self.ext.grid_focus = None;
            self.ext.grid_back = None;
            self.ext.keyboard_result = None;
            self.keyboard_result = None;
            self.visit.scope = Scope::All;
            self.visit.clear_focus();
            self.transitioned = self.ext.transition_in_frame(ui.ctx().cumulative_frame_nr(), true);
            settle_retired_search_tab_focus(bp, self.editor_fenced);
            ui.ctx().request_repaint();
        }
        // Register the new tab on this very paint so Focus::end cannot
        // replace its unregistered ID with chrome when Hidden disappears.
        // transitioned still fences shoulder, pill and card activation.
        let browse = search_body_registers(ui, browse, self.editor_fenced);
        let epoch = bp.query_changed.to_bits();
        let active_search = bp.page() == Page::Search;
        let live_owner = owner(bp, f);
        let session = search_session(f);
        if self.return_from_result && self.store_scope_changed && self.ext.tab == SearchTab::Hidden {
            let proved = self.ext.grid_focus.filter(|stamp| {
                browse && active_search && stamp.tab == SearchTab::Hidden
                    && bp.focus.current == Some(tab_focus_id(SearchTab::Hidden))
                    && self.visit.session_current(session)
                    && matches!(stamp.anchor, FocusAnchor::Row(key)
                        if key.source == Source::Hidden
                            && self.visit.current(key, &live_owner, &query, epoch))
            });
            self.ext.grid_focus = proved;
            if let Some(stamp) = proved {
                // The normal grid compares the old slot with the same current
                // key; repaint/reveal uses the current rectangle, not old input.
                bp.focus.redirect_direction(focus_id(stamp.anchor));
            }
        }
        if active_search && (self.store_scope_changed || self.prepared_edit_epoch != epoch
            || self.owner != live_owner || !self.visit.session_current(session))
        {
            // Invalidate the provider before the debounce, including a clear
            // to blank. A first admitted response must never recover old A on
            // an A → B → A edit for which no B was dispatched.
            with_store(f.app, f.actions, |st, _| st.retire_native_search());
        } else if active_search && self.return_from_result {
            // The page exit can miss a provider frame boundary. Revoke any
            // response never published in Search and any pending extension
            // before Back polls again, but retain an already drawn base.
            with_store(f.app, f.actions, |st, _| st.retire_unpublished_native_search());
        }
        let poll = self.visit.store_poll(
            &live_owner, session, &query, epoch, &bp.submitted, self.editor_fenced,
        ).filter(|_| active_search);
        let store_poll_current = poll.is_some();
        let shortcut_rows = current_shortcut_rows(&self.owner, f, &query);
        // Demo intentionally has no private shortcuts. On a real account an
        // unavailable owner/provider is unknown, not a confirmed zero.
        let shortcut_count = if self.owner.demo { Some(0) }
            else { shortcut_rows.as_ref().map(Vec::len) };
        // The header and card grid must describe the same admitted paint.
        // Reuse the one existing source poll and current cached Library
        // partition, before pill measurement, not last frame's totals.
        let mut counts_changed=false;
        // 1. Evaluate verified Library & Tools partition (in-memory, fast).
        let visibility_ready = visibility.is_some();
        let catalog_complete = f.app.state.apps.is_some();
        let sort_owner = idle_sort_authority(&f.app.state, f.app.demo, f.app.exiting, self.owner.account);
        let sort_identity = sort_owner.and_then(|account| {
            sort_cache_path(&f.app.local.steam_root, account)
                .map(|path| SortIdentity { account, session, path })
        });
        let sort_visit = (active_search && query_empty && visibility_ready && catalog_complete
            && self.owner == live_owner && self.visit.session_current(session))
            .then_some((bp.page_focus_epoch, epoch));
        let steam_names = idle_steam_names(ui.ctx(), sort_identity, sort_visit);
        let mut library_aliases = None;
        let lib_rows: Projection<LibraryHits> = library_projection(
            visibility_ready,
            catalog_complete,
            self.owner.online,
            || visibility.clone().and_then(|proof| if query_empty {
                cached_idle_rows(&self.owner, ui, f, proof, sort_owner, Arc::clone(&steam_names))
            } else {
                global_library_hits_verified(bp, ui, f, &query, proof, session).map(|current| {
                    library_aliases = Some(current.aliases);
                    current.hits
                })
            }),
            |hits| hits.is_empty(),
        );
        let lib_partial = lib_rows.partial_status();
        let lib_unavailable = matches!(&lib_rows, Projection::Unavailable);
        let partition_key = LibraryPartitionKey::new(
            &self.visit, self.owner.account, f.app.state.launch_epoch,
            f.app.apps_rev, catalog_complete,
        );
        let lib_partition = self.ext.current_library_partition(
            partition_key, &lib_rows,
            |id, title| is_tool_app(&f.app.state, id, title),
        );
        let (lib_count, game_count, tool_count) =
            filtered_library_counts(&lib_rows, lib_partition.as_deref());
        counts_changed |= self.visit.set_source_count(Source::Library, lib_count);
        let games_with_shortcuts = merge_library_count(game_count, shortcut_count);
        if self.ext.library_games_count != games_with_shortcuts || self.ext.tools_count != tool_count {
            self.ext.library_games_count = games_with_shortcuts;
            self.ext.tools_count = tool_count;
            counts_changed = true;
        }

        // 2. Evaluate real Friends matches from `f.app.state.friends` / `personas`.
        let friends = current_friend_selection(&f.app.state, &self.owner, &query, query_empty);
        let friend_ready = friends.is_some();
        let friend_count = friends.as_ref().map(|rows| rows.ids.len());
        let friends = friends.unwrap_or_else(FriendSelection::empty);
        if self.ext.friends_count != friend_count {
            self.ext.friends_count = friend_count;
            counts_changed = true;
        }

        // 3. Poll the exact typed Store query for live counts on every tab.
        let mut store_provider_generation = None;
        let store_rows: Option<Projection<Vec<store::Item>>> =
            if !query_empty {
                // Observe the existing provider poll; never dispatch a second QA request.
                use crate::bigpicture::qa_state::{self, SearchStoreStage as Stage};
                let mut stage = Stage::Unavailable;
                let mut total = None;
                let mut next = None;
                let mut full_entry = false;
                let (polled, rows) = store_source(self.owner.can_read_store()
                    && self.visit.session_current(session) && self.owner == live_owner, || {
                    with_store(f.app, f.actions, |st, cx| {
                        let Some(fresh) = poll else {
                            // Neither an editor-owned edge nor an old submission
                            // can advance the Store slot. Short explicit queries
                            // are still issued once their live submission matches.
                            if self.editor_fenced { st.cancel_native_search_next(); }
                            if super::store_auto_query(&query) { stage = Stage::Debounce; }
                            return (false, store_before_poll(&query, self.editor_fenced));
                        };
                        let result = search_store(st, cx, &query, fresh);
                        if let Some(Ok(page)) = &result {
                            store_provider_generation = st.native_search_provider_generation();
                            if page.suggestion_window.is_some() {
                                next = st.native_search_next();
                                full_entry = st.native_search_has_full_entry();
                            }
                        }
                        let waiting_for_locale = result.is_none() && self.owner.country.is_none();
                        let (rows, server_total) = counted_store_projection(result, |id| shown(st, id));
                        stage = projected_store_stage(waiting_for_locale, &rows);
                        total = server_total;
                        (true, rows)
                    })
                });
                qa_state::record_search_store(bp, stage, total);
                counts_changed |= self.visit.update_store_response(polled, &rows, total);
                counts_changed |= self.visit.set_native_store_actions(full_entry, next, store_provider_generation);
                Some(rows)
            } else {
                None
            };

        let store_items: &[store::Item] = match store_rows.as_ref() {
            Some(Projection::Ready(items) | Projection::Partial(items, _)) => items.as_slice(),
            _ => &[],
        };
        let shortcuts = shortcut_rows.as_deref().unwrap_or_default();
        // Blank search keeps its existing lightweight cached counts and
        // idle sort. A typed All projection is assembled from this pass's
        // already-admitted rows, even while another tab is selected.
        let mut typed_all = (!query_empty).then(||
            AllProjection::collect_without_friends(lib_partition.as_deref(), shortcuts, store_items));
        let mut pill_counts = search_pill_counts(
            query_empty,
            || read_idle_counts(&self.owner, ui, f, shortcut_count, friend_count),
            || self.ext.filtered_counts(&self.visit, store_poll_current),
        );
        let current_store_total = pill_counts[3];
        if let Some(all) = typed_all.as_ref() {
            let complete_sources = matches!(&lib_rows, Projection::Ready(_) | Projection::Empty)
                && shortcut_count.is_some() && friend_count.is_some()
                && matches!(store_rows.as_ref(), Some(Projection::Ready(_) | Projection::Empty));
            pill_counts[0] = all.display_count_with_friends(current_store_total, complete_sources,
                friends.distinct);
        }
        let text_pct = native_text_scale_pct(ui.ctx());
        let text_factor = text_scale_factor(text_pct);
        let text_s = s * text_factor;
        let pill_font = w::font_bold(12.0 * text_s);
        let p = ui.painter().clone();
        // Same QA-only paint gate as the Home/Library cover probe; no extra
        // requests or graphics inspection on an ordinary search pass.
        let mut qa_covers = paint::qa_paint_enabled().then(|| SearchCoverPass {
            pass: ui.ctx().cumulative_pass_nr(),
            counts: SearchCoverCounts::default(),
        });
        let labels: Vec<_> = tabs.iter().copied().map(SearchTab::label).collect();
        let mut count_text = re5_count_text(pill_counts).to_vec();
        if tabs.contains(&SearchTab::Hidden) {
            count_text.push(hidden_hits.len().to_string());
        }
        let pill_widths: Vec<_> = (0..tabs.len()).map(|i| {
            paint::text_width(&p, &labels[i], pill_font.clone()) +
                paint::text_width(&p, &count_text[i], pill_font.clone()) + 30.0 * s
        }).collect();
        let pill_bounds = Rect::from_min_size(
            pos2(left, origin_y + 52.0 * s), vec2(content, 34.0 * s),
        );
        let (pill_bounds,pill_rects)=re5_measured_pills(&p,pill_bounds,pill_widths,
            &labels,&count_text,s);
        if self.editor_fenced {
            bp.preferred = Some(top_search_id());
        } else if !bp.search_osk_open {
            bp.preferred = Some(tab_focus_id(self.ext.tab));
        }

        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let mut qa_tool = qa_tools::enabled(ui, bp, f).then(qa_tools::Draw::default);
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let owned_visible = qa_tool.is_some() && !self.owner.demo && self.owner.account != 0
            && self.owner.account == f.app.state.steam_id && visibility.as_ref().is_some_and(|v|
                v.owner == self.owner.account && !v.hidden.contains(&qa_tools::TARGET));
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let qa_stamp = visibility.as_ref().filter(|_| owned_visible && bp.query.is_empty() && self.ext.tab == SearchTab::Tools)
            .map(|v| qa_tools::ScopeStamp::new(self.owner.clone(), v.clone(), bp.page_focus_epoch,
                bp.page_since.to_bits(), epoch, self.visit.key(Source::Library, qa_tools::TARGET).generation));
        let shoulder_tab = if browse && self.accepts_inputs() {
            begin_shoulder_tab(bp, ui, self.ext.tab, tabs, f.lb, f.rb)
        } else {
            None
        };
        let mut picked_pill = None;
        let pill_cache = Id::unique("bp-search-pill-activation-paint");
        let mut pill_activation = SearchCardActivation::new_for(
            bp, ui, f, self.ext.tab, browse && self.accepts_inputs() && shoulder_tab.is_none(), pill_cache,
        );
        let pill_clip = pill_activation.current.clip;
        let pill_painter = p.with_clip_rect(pill_clip);
        let generation = self.visit.key(Source::Library, 0).generation;
        // Paint-only under the OSK. Do not register a background focus item
        // (even a disabled egui widget still reaches Focus::item).
        for (i, tab) in tabs.iter().copied().enumerate() {
            let pill_rect = pill_rects[i];
            let (hit, accepted) = pill_activation.focus_hit(
                bp, ui, SearchActionAnchor::Pill(tab, generation), pill_rect, |bp| {
                    shelf_hit(browse && pill_rect.is_finite() && pill_rect.is_positive(), || {
                        bp.focus.item(ui, tab_focus_id(tab), pill_rect, pill_clip, Place::Page)
                    })
                },
            );
            if accepted {
                picked_pill = Some(tab);
            }
            let focused = hit.focused && bp.focus.current == Some(tab_focus_id(tab));
            if focused {
                bp.focus.hide_ring();
            }
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            let qa_pill = (qa_tool.is_some() && tab == self.ext.tab).then(|| qa_tools::cursor(&p));
            re5_paint_pill(
                &pill_painter,
                pill_rect,
                &labels[i],
                &count_text[i],
                tab == self.ext.tab,
                focused,
                s,
            );
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            if let (Some(q),Some(start))=(qa_tool.as_mut(),qa_pill) { q.pill(&p,start,pill_rect); }
        }
        pill_activation.save_to(ui, pill_cache);
        let next_tab = selected_search_tab(self.ext.tab, shoulder_tab, picked_pill);
        let switched = next_tab != self.ext.tab;
        let switch = switched.then(|| {
            let from = tabs.iter().position(|t| *t == self.ext.tab).unwrap_or(0);
            let to = tabs.iter().position(|t| *t == next_tab).unwrap_or(from);
            (next_tab as u32, content_transition::direction(from, to, tabs.len(), f.lb, f.rb))
        });
        let uncovered = browse && self.accepts_inputs() && !bp.in_game()
            && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
            && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
            && !bp.pin_modal_open() && !bp.osk_open() && bp.shortcut_picker.is_none()
            && !bp.launch_dialog && ui.opacity() >= 0.99 && bp.slide.abs() < 0.001
            && crate::bigpicture::handoff::focused(ui.ctx())
            && !f.app.prefs.bigpicture_instant_menus && !paint::is_reduced_motion_ctx(ui.ctx());
        let scope = uncovered.then(|| Id::new(("mt14-search", self.owner.account, search_session(f),
            self.owner.language, self.owner.country.as_deref(), self.owner.online, self.owner.demo,
            self.owner.store_allowed, bp.page_since.to_bits(), epoch, &query,
            (text_pct, visibility.as_ref().map(|v| (v.owner, v.revision)),
                self.visit.key(Source::Store, 0), self.visit.store_continue(),
                store_motion_witness(store_rows.as_ref(), self.visit.pill_count(Scope::Store), |item| item.app_id),
                self.ext.library_paint_generation,
                // Relevance can change without an ID changing. Bind a tab
                // transition's outgoing paint to the actual rank inputs.
                ordered_motion_witness(store_items.iter().map(|item| (item.app_id, item.name.as_str()))),
                friends.motion,
                shortcut_rows.as_deref().map(|rows| ordered_motion_witness(rows.iter().map(|row|
                    (row.key, row.name.as_str())))),
                ordered_motion_witness(hidden_hits.iter().map(|(id, _, _)| *id))))));
        let interrupt = bp.focus.moved
            || bp.focus.current.is_some_and(|id| bp.focus.controller_press_on(id))
            || content_transition::pointer_or_key(ui.ctx())
            || f.x || f.y || f.lt || f.rt || f.start || f.stick_scroll.abs() > 0.0;
        let body = ui.clip_rect().intersect(Rect::from_min_max(
            pos2(viewport.left(), pill_bounds.bottom()), viewport.right_bottom()));
        let (transition, block_pointer) = BodyPaint::begin(ui, Id::new("mt14-search"), scope,
            visibility.as_ref().map(|v| &v.hidden), viewport, body,
            f.now, self.ext.tab as u32, switch, interrupt);
        let outgoing = switched && transition.as_ref().is_some_and(BodyPaint::is_start);
        let painted_tab = friend_body_tab(self.ext.tab, next_tab, outgoing);
        if switched {
            self.ext.ime.leave_tab();
            with_store(f.app, f.actions, |st, _| st.cancel_native_search_next());
            self.visit.cancel_native_store_next();
            self.ext.continuation_focus = None;
            // Redirect after capturing the transition's input state. The old
            // pill is still registered, so a preferred fallback alone cannot
            // dislodge it (and A on the next frame would select it again).
            settle_switched_tab_focus(bp, next_tab, shoulder_tab.is_some());
            self.transitioned = self.ext.transition_in_frame(ui.ctx().cumulative_frame_nr(), true);
            bp.focus.suppress_drawer_pointer();
            self.ext.grid_focus = None;
            self.ext.grid_back = None;
            self.visit.clear_focus();
            // Paint the exiting tab once with its own original projection
            // and no body activation. Commit selection once, before save.
            if !outgoing {
                self.ext.tab = next_tab;
                self.visit.scope = next_tab.projection_scope();
            }
            ui.ctx().request_repaint();
        }

        let browse = browse && !switched && !block_pointer;
        let mut activate = browse && self.accepts_inputs();
        let frame = ui.ctx().cumulative_frame_nr();
        let previous_all_store_focus = self.ext.all_store_focus.take();
        let previous_anchor = self.visit.focus_anchor();
        let mut focus_candidates: [Option<FocusAnchor>; 3] = [None, None, None];
        // Standard pill bottom is y86 CSS. If a long localized label
        // actually needs a second line, start exactly eighteen CSS below
        // the measured shared band instead of covering the first results.
        let mut y = pill_bounds.bottom() + 18.0 * s;

        {
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            if let Some(q) = &mut qa_tool {
                q.partition(owned_visible && matches!(&lib_rows, Projection::Ready(_) | Projection::Empty));
            }
            // Store is not requested for the idle projection. For an active
            // query a missing answer is unknown, never an empty response.
            use projection::AllSourceState as All;
            let library_source = match (All::from_projection(&lib_rows), shortcut_count) {
                (All::Empty | All::Matches, None) => All::Unknown,
                (All::Empty, Some(n)) if n > 0 => All::Matches,
                (state, _) => state,
            };
            let friends_source = match friend_count {
                None => All::Unknown,
                Some(0) => All::Empty,
                Some(_) => All::Matches,
            };
            let store_awaits_submit = matches!(store_rows.as_ref(), Some(Projection::AwaitingSubmit));
            let store_source_state = if query_empty { All::Empty } else {
                // A capped/filtered current page may contain no visible
                // rows even when its full count is positive or unknown.
                // Only a proven zero may certify the typed All empty state.
                match store_rows.as_ref() {
                    Some(Projection::Empty) if current_store_total != Some(0) => All::Unknown,
                    other => other.map_or(All::Unknown, All::from_projection),
                }
            };
            let aggregate = projection::all_sources_state([library_source, friends_source, store_source_state]);
            // A current signed-in offline owner is different from a missing
            // extension, unclassified rows, a restriction or an empty query.
            let store_reason = store_access_notice(&self.owner, f.app.state.link);
            let friends_offline = !friend_ready && self.owner.current_offline()
                && f.app.state.link == client::Link::Offline;

            // 4. Build unified continuous card list for the actual paint tab.
            // When a transition really paints an outgoing body, ext.tab is
            // still that tab; otherwise it is already the incoming selection.
            // No display/status/avatar allocation for a non-friend body.
            debug_assert_eq!(self.ext.tab, painted_tab);
            let friend_hits = friends.paint_for(painted_tab, |id| {
                friend_search_hit(&f.app.state, id, painted_tab == SearchTab::All && !query_empty)
            });
            let mut cards: Vec<UnifiedCard<'_>> = Vec::new();
            let lib_tools = lib_partition.as_deref().into_iter().flat_map(|p| p.group(&p.tools));
            // An unchanged visit may return from another tab without sorting
            // All again. prepare clears on edits/owner changes; the memo still
            // requires exact live identities and rank inputs before applying.
            if query_empty {
                self.ext.all_rank.clear();
            }
            match self.ext.tab {
                SearchTab::All => {
                    let mut all = typed_all.take().unwrap_or_else(||
                        AllProjection::collect_without_friends(lib_partition.as_deref(), shortcuts, store_items))
                        .with_friends(&friend_hits);
                    all.rank_current(&query, lib_partition.as_deref(), library_aliases.as_ref(),
                        store_items, &mut self.ext.all_rank);
                    cards = all.cards;
                }
                SearchTab::Library => {
                    cards = AllProjection::library_cards(lib_partition.as_deref(), shortcuts, &query,
                        library_aliases.as_ref(), &mut self.ext.all_rank);
                }
                SearchTab::Friends => {
                    for fr in &friend_hits {
                        cards.push(UnifiedCard::Friend(fr));
                    }
                }
                SearchTab::Store => {
                    for item in store_items {
                        cards.push(UnifiedCard::Store(item));
                    }
                }
                SearchTab::Tools => {
                    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                    if let Some(q) = &mut qa_tool { q.tools_branch(); }
                    for (id, title) in lib_tools {
                        cards.push(UnifiedCard::Library { id, title, source: Source::Library });
                    }
                }
                SearchTab::Hidden => {
                    for (id, title, _) in hidden_hits.iter() {
                        cards.push(UnifiedCard::Library { id: *id, title, source: Source::Hidden });
                    }
                }
            }

            append_store_more(&mut cards, self.ext.tab, &self.visit);

            let before_reveal = bp.focus.current;
            // An explicitly requested continuation keeps the old visible
            // grid while loading. Once a genuine appended card is present,
            // reveal the first new Store identity if (and only if) the
            // user still selected the continuation control. No old index.
            if browse && let Some(pending) = self.ext.continuation_focus.as_ref() {
                if pending.tab != self.ext.tab || store_provider_generation != Some(pending.provider_generation)
                    || bp.focus.current != Some(focus_id(FocusAnchor::StoreContinue(pending.key))) {
                    self.ext.continuation_focus = None;
                } else if !self.visit.store_continue().is_some_and(|(_, ticket)| ticket.kind == NativeSearchNextKind::Loading) {
                    let pending = self.ext.continuation_focus.take().expect("current continuation focus");
                    let target = cards.iter().find_map(|card| match card {
                        UnifiedCard::Store(item) if !pending.previous.contains(&item.app_id) =>
                            Some(FocusAnchor::Row(self.visit.key(Source::Store, item.app_id))),
                        _ => None,
                    }).or_else(|| {
                        self.visit.store_continue().is_none()
                            .then(|| self.visit.store_more_key().map(FocusAnchor::StoreMore)).flatten()
                    });
                    if let Some(anchor) = target {
                        let _ = bp.focus.take_press();
                        bp.focus.suppress_drawer_pointer();
                        bp.focus.redirect_direction(focus_id(anchor));
                        ui.ctx().request_repaint();
                    }
                }
            }

            if let Some(anchor) = self.keyboard_result.take().filter(|_| {
                browse && bp.focus.current == Some(tab_focus_id(self.ext.tab))
            }).and_then(|result| self.visit.resolve_editor_result(result, cards.iter().enumerate()
                .filter_map(|(slot, card)| card.retained_grid_anchor(&self.visit, slot))))
            {
                // Register and reveal the current rect at the actual zoom;
                // focus only. The close frame has no card activation.
                bp.focus.redirect_direction(focus_id(anchor));
                ui.ctx().request_repaint();
            }

            // A Back qualifying during an IME or covered frame is resolved only
            // on the first current interactive projection. A later reply must
            // not reopen this one-shot fallback or steal explicit user focus.
            let grid_back = if browse {
                self.ext.grid_back.take().filter(|old|
                    old.tab == self.ext.tab && previous_anchor == Some(old.anchor)
                        && bp.focus.current == Some(focus_id(old.anchor)))
            } else {
                None
            };
            let unchanged_slot = self.ext.grid_focus.is_some_and(|old|
                cards.get(old.slot).and_then(|card| card.retained_grid_anchor(&self.visit, old.slot)) == Some(old.anchor));
            if browse && !unchanged_slot {
                let visit = &self.visit;
                let anchors = || cards.iter().enumerate()
                    .filter_map(move |(slot, card)| card.retained_grid_anchor(visit, slot).map(|anchor| (slot, anchor)));
                let preferred = match grid_focus_change(self.ext.grid_focus, self.ext.tab, bp.focus.current, anchors()) {
                    GridFocusChange::Unchanged => None,
                    GridFocusChange::Reveal(anchor) => Some(focus_id(anchor)),
                    GridFocusChange::Retire => {
                        // Retire means the still-selected old row actually
                        // disappeared. An overlay/IME frame records no active
                        // selection, and a Back remains same-source.
                        let promoted = self.ext.grid_focus.filter(|old| {
                            activate && active_search && !query_empty && bp.submitted == query
                                && self.ext.tab == SearchTab::All && grid_back.is_none()
                                && self.visit.session_current(session)
                                && previous_all_store_focus.is_some_and(|(prior_frame, visit, stamp)|
                                    prior_frame.checked_add(1) == Some(frame)
                                        && visit == bp.page_focus_epoch && stamp == *old)
                        }).and_then(|old| promoted_all_library_anchor(old, &self.visit,
                            &live_owner, &query, epoch, anchors()));
                        let replacement = promoted.or_else(|| grid_back.and_then(|old|
                            returned_grid_neighbor(&self.visit, old, anchors())));
                        if replacement.is_some() {
                            // A new focus target cannot inherit the old result's
                            // click/confirm receipt, including a held contact.
                            bp.focus.suppress_drawer_pointer();
                            activate = false;
                        }
                        Some(replacement.map_or_else(|| tab_focus_id(self.ext.tab), focus_id))
                    }
                };
                if let Some(id) = preferred {
                    // Focus::end sees a surviving ID and otherwise does not
                    // mark movement after an async row insertion. Reveal the
                    // same current row; never replay old controller A.
                    let _ = bp.focus.take_press();
                    bp.focus.redirect_direction(id);
                    ui.ctx().request_repaint();
                }
            }
            let friend_update = if browse {
                reconcile_friend_grid(bp, &self.visit, &cards)
            } else {
                FriendGridUpdate::Unchanged
            };
            if friend_update != FriendGridUpdate::Unchanged {
                ui.ctx().request_repaint();
            }

            // Snapshot the directional input owner before in-loop pointer
            // hover can change focus. A simultaneous hover must not reroute Y.
            let friend_y_owner = bp.focus.current;
            let mut card_activation = SearchCardActivation::new(bp, ui, f, self.ext.tab, activate);
            let mut painted_grid_focus = None;

            // Keep all seven-column logical slots and full scroll extent.
            // Only materialize the clipped window and exact navigation anchors.
            if !cards.is_empty() {
                let clip = ui.clip_rect();
                let grid = SearchGridMetrics::measured(&p, left, y, s);
                let grid_bottom = grid.bottom(cards.len());
                let visible = grid.visible_slots(cards.len(), clip);
                let current = bp.focus.current;
                let anchor = search_grid_anchor(
                    &cards,
                    &self.visit,
                    self.ext.tab,
                    tabs,
                    self.ext.grid_focus,
                    visible.clone(),
                    browse,
                    current,
                    current != before_reveal || grid_back.is_some()
                        || friend_update != FriendGridUpdate::Unchanged || bp.focus.moved,
                );
                let slots = search_grid_slots(cards.len(), visible, browse, anchor);
                for &slot in &slots {
                    let item = &cards[slot];
                    let card = &grid.card(slot);
                    match *item {
                        UnifiedCard::Library { id, title, source } => {
                            let identity = self.visit.key(source, id);
                            let anchor = FocusAnchor::Row(identity);
                            let (hit, accepted) = card_activation.focus_hit(bp, ui, anchor, card.container, |bp| {
                                shelf_hit(browse, || {
                                    bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                                })
                            });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[0] = Some(anchor);
                                painted_grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                                if hit.focused && let Some(q) = &mut qa_tool {
                                    q.tools_focus(focus_id(anchor), card.container);
                                }
                            }
                            if hit.focused {
                                bp.focus.hide_ring();
                                bp.bg_want = Some(id);
                            }
                            if card.container.intersects(clip) {
                                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                                let qa_start = (qa_tool.is_some() && matches!(&lib_rows, Projection::Ready(_))
                                    && qa_tools::Draw::is_target(bp.query.is_empty(), self.ext.tab, id, source, owned_visible))
                                    .then(|| qa_tools::cursor(&p));
                                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                                let qa_grid_start = (qa_stamp.is_some() && self.ext.tab == SearchTab::Tools
                                    && source == Source::Library && matches!(&lib_rows, Projection::Ready(_))
                                    && qa_tool.as_ref().is_some_and(qa_tools::Draw::needs_grid_paint)
                                    && clip.contains_rect(card.container))
                                    .then(|| qa_tools::cursor(&p));
                                re5_paint_game_art(&p, card.art_rect, title, s, qa_covers.as_mut().map(|q| &mut q.counts), || {
                                    w::paint_cover_state(ui, card.art_rect, &model::art::header(id), CornerRadius::ZERO)
                                });
                                let current = store_library_provenance(&f.app.state, id, false)
                                    == StoreLibraryProvenance::CurrentLicense;
                                let label = if current { in_library_badge(i18n::language()) }
                                    else if f.app.state.link == client::Link::Offline { t!("Offline").to_owned() }
                                    else { t!("License not confirmed").to_owned() };
                                re5_paint_status(&p, card, current.then_some(SearchStatusIcon::Library),
                                    &label, hit.focused, s);
                                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                                if let (Some(q),Some(start))=(qa_tool.as_mut(),qa_start) {
                                    q.card(&p,start,card,focus_id(anchor),hit.focused,
                                        activate && self.allowed(bp, f, identity, epoch));
                                }
                                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                                if let (Some(q),Some(start))=(qa_tool.as_mut(),qa_grid_start) {
                                    q.grid_paint(&p,start,card,focus_id(anchor));
                                }
                            }
                            if self.allowed(bp, f, identity, epoch)
                                && card_activation.result_ready(bp, ui, anchor, card.container, &hit, accepted)
                            {
                                if self.open_game_result(bp, id, GridFocusStamp { tab: self.ext.tab, anchor, slot }, f.now) {
                                    self.save_exit(ui, f);
                                    return grid_bottom - top + 24.0 * s;
                                }
                            }
                        }
                        UnifiedCard::Shortcut(row) => {
                            let Some(key) = self.visit.shortcut_key(row.key) else { continue; };
                            let anchor = FocusAnchor::Shortcut(key);
                            // A label/cover replacement may reuse the Library key.
                            // Keep focus on the logical row, but retire its old press.
                            let witness = Id::new((&row.name, &row.custom_cover));
                            let (hit, accepted) = card_activation.focus_hit(bp, ui,
                                SearchActionAnchor::Shortcut(key, witness), card.container, |bp| {
                                    shelf_hit(browse, || {
                                        bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                                    })
                                });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[0] = Some(anchor);
                                painted_grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                            }
                            if hit.focused { bp.focus.hide_ring(); }
                            if card.container.intersects(clip) {
                                re5_paint_game_art(&p, card.art_rect, &row.name, s,
                                    qa_covers.as_mut().map(|q| &mut q.counts), || {
                                        row.custom_cover.as_deref().map_or(w::ImageState::Missing, |url|
                                            w::paint_cover_state(ui, card.art_rect, url, CornerRadius::ZERO))
                                    });
                                re5_paint_status(&p, card, Some(SearchStatusIcon::Library),
                                    t!("Non-Steam game"), hit.focused, s);
                            }
                            let from = bp.page_focus_epoch;
                            if matches!(self.ext.tab, SearchTab::All | SearchTab::Library)
                                && bp.page() == Page::Search && !bp.osk_open()
                                && self.visit.session_current(search_session(f))
                                && self.visit.shortcut_current(key, &owner(bp, f),
                                    bp.query.trim(), bp.query_changed.to_bits())
                                && card_activation.result_ready(bp, ui, SearchActionAnchor::Shortcut(key, witness),
                                    card.container, &hit, accepted)
                                && super::super::shortcuts::scoped_shortcut_row(f, key.owner, key.key)
                                    .is_some_and(|live| same_shortcut_card(row, &live))
                                && super::super::shortcuts::open_shortcut_detail(bp, ui, f, key.owner, key.key)
                                && bp.page() != Page::Search
                            {
                                self.ext.local_detail = LocalDetailExit::capture(bp, from,
                                    GridFocusStamp { tab: self.ext.tab, anchor, slot });
                                self.ext.grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                                self.visit.remember_focus(anchor);
                                self.save_exit(ui, f);
                                return grid_bottom - top + 24.0 * s;
                            }
                        }
                        UnifiedCard::Friend(fr) => {
                            let Some(key) = self.visit.friend_key(fr.steam_id) else { continue };
                            let anchor = FocusAnchor::Friend { key, slot };
                            let fid = focus_id(anchor);
                            // Profile, Y, and visual focus use the same current card.
                            let (hit, profile_ready) = card_activation.focus_hit(bp, ui, anchor, card.container, |bp| {
                                shelf_hit(browse, || bp.focus.item(ui, fid, card.container, clip, Place::Page))
                            });
                            if browse && bp.focus.current == Some(fid) {
                                focus_candidates[2] = Some(anchor);
                            }
                            if hit.focused {
                                bp.focus.hide_ring();
                            }
                            if card.container.intersects(clip) {
                                p.rect_filled(card.art_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
                                let av_side = (card.art_rect.height() - 10.0 * s).max(24.0);
                                let av_rect = Rect::from_min_size(
                                    pos2(
                                        card.art_rect.left() + 8.0 * s,
                                        card.art_rect.center().y - av_side * 0.5,
                                    ),
                                    vec2(av_side, av_side),
                                );
                                p.rect_filled(av_rect, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
                                if !fr.avatar_url.is_empty() {
                                    let _ = w::paint_cover(ui, av_rect, &fr.avatar_url, CornerRadius::ZERO);
                                }
                                // Status accent strip along the left edge of the friend card art.
                                p.rect_filled(
                                    Rect::from_min_size(
                                        card.art_rect.min,
                                        vec2((3.0 * s).max(2.0), card.art_rect.height()),
                                    ),
                                    CornerRadius::ZERO,
                                    fr.accent,
                                );
                                let tx = av_rect.right() + 8.0 * s;
                                let tw = (card.art_rect.right() - 6.0 * s - tx).max(1.0);
                                paint::line(
                                    &p,
                                    pos2(tx, card.art_rect.center().y),
                                    Align2::LEFT_CENTER,
                                    &fr.name,
                                    w::font_semibold(12.5 * text_s),
                                    fr.accent,
                                    tw,
                                );
                                re5_paint_status(
                                    &p,
                                    card,
                                    Some(SearchStatusIcon::Friend),
                                    &fr.status,
                                    hit.focused,
                                    s,
                                );
                            }
                            let allowed = activate && friend_update != FriendGridUpdate::Replaced
                                && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
                                && self.friend_allowed(bp, f, key, epoch, &hit);
                            let chat_ready = allowed && !bp.focus.moved && friend_y_owner == Some(fid)
                                && card_activation.focused_shortcut_ready(anchor, card.container, &hit);
                            super::publish_search_friend_y(bp, ui, fid, chat_ready);
                            if allowed && f.y && !hit.activated && friend_y_owner == Some(fid) && !chat_ready {
                                card_activation.reveal(bp, ui, card.container);
                            }
                            let profile_ready = allowed && card_activation.result_ready(bp, ui, anchor,
                                card.container, &hit, profile_ready);
                            if allowed && (profile_ready || (f.y && !hit.activated && chat_ready)) {
                                // Both pointer and controller opens store the
                                // same scoped source before the stack saves it.
                                self.visit.remember_focus(anchor);
                                let page = if profile_ready {
                                    Page::Friend(key.steam_id)
                                } else {
                                    Page::Chat(ChatTarget::Friend(key.steam_id))
                                };
                                let from = bp.page_focus_epoch;
                                bp.open(page, f.now);
                                self.ext.local_detail = LocalDetailExit::capture(bp, from,
                                    GridFocusStamp { tab: self.ext.tab, anchor, slot });
                                self.save_exit(ui, f);
                                return grid_bottom - top + 24.0 * s;
                            }
                        }
                        UnifiedCard::ContinueStore(key, ticket) => {
                            let anchor = FocusAnchor::StoreContinue(key);
                            let (hit, accepted) = card_activation.focus_hit(bp, ui,
                                SearchActionAnchor::StoreContinue(key, ticket), card.container, |bp| {
                                    shelf_hit(browse, || bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page))
                                });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[1] = Some(anchor);
                                painted_grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                            }
                            if hit.focused { bp.focus.hide_ring(); }
                            if card.container.intersects(clip) {
                                let label = match ticket.kind {
                                    NativeSearchNextKind::Load => t!("Load more"),
                                    NativeSearchNextKind::Loading => t!("Loading…"),
                                    NativeSearchNextKind::Retry => t!("Try again"),
                                    NativeSearchNextKind::Refresh => t!("Refresh"),
                                };
                                re5_paint_store_link(&p, card.art_rect, label, s, None);
                                re5_paint_status(&p, card, None, "", hit.focused, s);
                            }
                            if accepted && ticket.kind != NativeSearchNextKind::Loading
                                && bp.page() == Page::Search && !bp.osk_open()
                                && self.visit.session_current(search_session(f))
                                && bp.submitted == bp.query.trim()
                                && self.visit.continue_current(key, ticket, &owner(bp,f),
                                    bp.query.trim(), bp.query_changed.to_bits())
                                && with_store(f.app, f.actions, |st, cx|
                                    st.start_native_search_next(cx, &query, ticket)).unwrap_or(false)
                            {
                                if ticket.kind == NativeSearchNextKind::Refresh {
                                    self.visit.refresh_native_store();
                                    self.ext.continuation_focus = None;
                                    *bp.scroller("page") = Default::default();
                                    bp.focus.redirect_direction(tab_focus_id(self.ext.tab));
                                } else {
                                    self.visit.remember_focus(anchor);
                                    self.ext.continuation_focus = Some(StoreContinuationFocus {
                                        tab: self.ext.tab, key, provider_generation: ticket.generation,
                                        previous: cards.iter().filter_map(|row| match row {
                                            UnifiedCard::Store(item) => Some(item.app_id),
                                            _ => None,
                                        }).collect(),
                                    });
                                }
                                ui.ctx().request_repaint();
                            }
                        }
                        UnifiedCard::GoToStore(key) => {
                            let anchor = FocusAnchor::StoreMore(key);
                            let (hit, accepted) = card_activation.focus_hit(bp, ui, anchor, card.container, |bp| {
                                shelf_hit(browse, || {
                                    bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                                })
                            });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[1] = Some(anchor);
                                painted_grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                            }
                            if hit.focused { bp.focus.hide_ring(); }
                            if card.container.intersects(clip) {
                                let label = i18n::steam_loc("#GamepadHome_GoToStore");
                                re5_paint_store_link(&p, card.art_rect, &label, s, qa_covers.as_mut().map(|q| &mut q.counts));
                                re5_paint_status(&p, card, None, "", hit.focused, s);
                            }
                            if accepted {
                                let current_owner = owner(bp, f);
                                if self.visit.session_current(search_session(f))
                                    && open_store_more(bp, &mut self.visit, key, &current_owner, f.now) {
                                    self.ext.grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                                    self.save_exit(ui, f);
                                    return grid_bottom - top + 24.0 * s;
                                }
                            }
                        }
                        UnifiedCard::Store(store_item) => {
                            let identity = self.visit.key(Source::Store, store_item.app_id);
                            let anchor = FocusAnchor::Row(identity);
                            let (hit, accepted) = card_activation.focus_hit(bp, ui, anchor, card.container, |bp| {
                                shelf_hit(browse, || {
                                    bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                                })
                            });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[1] = Some(anchor);
                                painted_grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                            }
                            if hit.focused {
                                bp.focus.hide_ring();
                                bp.bg_want = Some(store_item.app_id);
                            }
                            if card.container.intersects(clip) {
                                let ownership = store_library_provenance(&f.app.state, store_item.app_id,
                                    f.app.local.games.iter().any(|game| game.app_id == store_item.app_id));
                                let owned = ownership == StoreLibraryProvenance::CurrentLicense;
                                let price = store_tile_price(owned, &store_item.price);
                                re5_paint_game_art(&p, card.art_rect, &store_item.name, s, qa_covers.as_mut().map(|q| &mut q.counts), || {
                                    w::paint_cover_state(ui, card.art_rect, store_item.header.as_str(), CornerRadius::ZERO)
                                });
                                if let Some(discount) = (ownership == StoreLibraryProvenance::NotInCurrentCatalog)
                                    .then(|| store_tile_discount(false, &store_item.price)).flatten()
                                {
                                    let badge = Rect::from_min_size(
                                        card.art_rect.right_bottom() - vec2(52.0 * s, 22.0 * s),
                                        vec2(48.0 * s, 18.0 * s),
                                    );
                                    p.rect_filled(
                                        badge,
                                        paint::radius(2.0 * s),
                                        steam_skin_store_extra::STEAM_STORE_PALETTE.discount_bg,
                                    );
                                    p.text(
                                        badge.center(),
                                        Align2::CENTER_CENTER,
                                        discount,
                                        w::font_bold(11.0 * s),
                                        steam_skin_store_extra::DISCOUNT_BADGE_TEXT,
                                    );
                                }
                                let owned_label = in_library_badge(i18n::language());
                                re5_paint_status(
                                    &p,
                                    card,
                                    owned.then_some(SearchStatusIcon::Library),
                                    if owned { owned_label.as_str() }
                                    else if ownership == StoreLibraryProvenance::NotInCurrentCatalog { price.as_str() }
                                    else { t!("License not confirmed") },
                                    hit.focused,
                                    s,
                                );
                            }
                            if self.allowed(bp, f, identity, epoch)
                                && card_activation.result_ready(bp, ui, anchor, card.container, &hit, accepted)
                            {
                                let page = Page::StoreApp(store_item.app_id);
                                let previous = bp.page_focus_epoch;
                                bp.open(page.clone(), f.now);
                                if bp.page() == page && bp.page_focus_epoch != previous {
                                    self.ext.grid_focus = Some(GridFocusStamp { tab: self.ext.tab, anchor, slot });
                                    self.visit.remember_focus(anchor);
                                    self.save_exit(ui, f);
                                    return grid_bottom - top + 24.0 * s;
                                }
                            }
                        }
                    }
                }
                #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                if let Some(q) = &mut qa_tool {
                    let cells: Vec<_> = slots.iter().map(|&slot| grid.card(slot)).collect();
                    q.observe_grid(bp, &cells);
                }
                y = grid_bottom + 24.0 * s;
            }
            if cards.is_empty() {
                // Empty / status notices for the active tab when zero unified cards exist.
                match self.ext.tab {
                    SearchTab::Friends => {
                        if friend_ready {
                            if let Some(text) = complete_search_empty_label(query_empty) {
                                notice(ui, left, s, &mut y, &text, false);
                            }
                        } else {
                            notice(ui, left, s, &mut y,
                                if friends_offline { t!("Offline") } else { t!("Unavailable") }, false);
                        }
                    }
                    SearchTab::Library => match lib_rows {
                        status if complete_empty_category(&status) && shortcut_count.is_none() =>
                            notice(ui, left, s, &mut y, t!("Some search results are unavailable"), false),
                        status if complete_empty_category(&status) => {
                            if let Some(text) = complete_search_empty_label(query_empty) {
                                notice(ui, left, s, &mut y, &text, false);
                            }
                        }
                        Projection::Partial(_, _) => (), // Common partial notice below; the category is not known empty.
                        status => status_notice(ui, left, s, &mut y, status, false),
                    },
                    SearchTab::Tools => match lib_rows {
                        status if complete_empty_category(&status) => {
                            if let Some(text) = complete_search_empty_label(query_empty) {
                                notice(ui, left, s, &mut y, &text, false);
                            }
                        }
                        Projection::Partial(_, _) => (), // Partial catalog cannot certify zero matching tools.
                        status => status_notice(ui, left, s, &mut y, status, false),
                    },
                    SearchTab::Store => {
                        if let Some(text) = store_reason {
                            notice(ui, left, s, &mut y, text, false);
                        } else if let Some(hint) = store_empty_query_hint(query_empty) {
                            notice(ui, left, s, &mut y, hint, false);
                        } else if let Some(status) = store_rows.as_ref() {
                            match status {
                                Projection::Error(_) => {
                                    notice(ui, left, s, &mut y, t!("The store didn't load"), true);
                                }
                                Projection::AwaitingSubmit => {
                                    notice(ui, left, s, &mut y, &store_submit_notice(&query), false);
                                }
                                Projection::Empty if current_store_total != Some(0) => {
                                    notice(ui, left, s, &mut y, t!("Some search results are unavailable"), false);
                                }
                                other => status_notice_ref(ui, left, s, &mut y, other, true),
                            }
                        }
                    }
                    SearchTab::Hidden => {
                        // Normally unreachable: an empty current projection
                        // removes this tab before painting or accepting input.
                        if let Some(text) = complete_search_empty_label(query_empty) {
                            notice(ui, left, s, &mut y, &text, false);
                        }
                    }
                    SearchTab::All => match aggregate {
                        All::Empty => {
                            if let Some(text) = complete_search_empty_label(query_empty) {
                                notice(ui, left, s, &mut y, &text, false);
                            }
                        },
                        All::Loading => notice(ui, left, s, &mut y, t!("Loading…"), false),
                        All::Failed if store_source_state == All::Failed =>
                            notice(ui, left, s, &mut y, t!("The store didn't load"), true),
                        All::Unknown if friends_offline =>
                            notice(ui, left, s, &mut y, t!("Offline"), false),
                        All::Unknown if store_reason.is_some()
                            && ![library_source, friends_source].contains(&All::Unknown) => (),
                        All::Unknown if store_awaits_submit && library_source == All::Empty
                            && friends_source == All::Empty =>
                            notice(ui, left, s, &mut y, &store_submit_notice(&query), false),
                        All::Failed | All::Unknown | All::Matches =>
                            notice(ui, left, s, &mut y, t!("Some search results are unavailable"), false),
                    },
                }
            }

            if self.ext.tab == SearchTab::All && !query_empty && let Some(reason) = store_reason {
                let text = format!("{} · {reason}", t!("Store"));
                notice(ui, left, s, &mut y, &text, false);
            }
            if self.ext.tab == SearchTab::All && !cards.is_empty()
                && ([library_source, friends_source].contains(&All::Unknown)
                    || (store_reason.is_none() && !store_awaits_submit && store_source_state == All::Unknown))
            {
                // A partial Library projection already paints its own literal
                // offline reason below. Do not duplicate the status.
                if !friends_offline || lib_partial != Some(PartialStatus::Offline) {
                    notice(ui, left, s, &mut y,
                        if friends_offline { t!("Offline") } else { t!("Some search results are unavailable") }, false);
                }
            }

            if self.ext.tab == SearchTab::Library && !cards.is_empty()
                && (shortcut_count.is_none() || lib_unavailable)
            {
                notice(ui, left, s, &mut y, t!("Some search results are unavailable"), false);
            }
            if matches!(self.ext.tab, SearchTab::All | SearchTab::Library | SearchTab::Tools)
                && let Some(status) = lib_partial
            {
                partial_notice(ui, left, s, &mut y, status, false);
            }
            if matches!(self.ext.tab, SearchTab::All | SearchTab::Store)
                && let Some(store_ref) = store_rows.as_ref()
            {
                if let Some(status) = store_ref.partial_status() {
                    partial_notice(ui, left, s, &mut y, status, true);
                }
                if matches!(store_ref, Projection::Error(_))
                    && let Some(retry_key) = self.visit.store_retry_key()
                {
                    if !cards.is_empty() {
                        notice(ui, left, s, &mut y, t!("The store didn't load"), true);
                    }
                    let label = t!("Try again");
                    let font = w::font_bold(16.0 * text_s);
                    let galley = p.layout_no_wrap(label.to_owned(), font.clone(), SpPalette::HIGH_EMPHASIS);
                    let retry_h = (44.0 * s).max(ssv::MIN_INTERACTIVE_HEIGHT)
                        .max(galley.size().y + 12.0 * s);
                    let extra = if text_pct == 100 { 36.0 } else { 54.0 };
                    let retry_w = (galley.size().x + extra * s)
                        .max(140.0 * s)
                        .min(content);
                    let rect = Rect::from_min_size(pos2(left, y), vec2(retry_w, retry_h));
                    let anchor = FocusAnchor::Retry(retry_key);
                    let (_, accepted) = card_activation.focus_hit(bp, ui, anchor, rect, |bp| {
                        shelf_hit(browse, || {
                            sp_button_with_text_scale(
                                ui,
                                &mut bp.focus,
                                focus_id(anchor),
                                rect,
                                ui.clip_rect(),
                                Some(icons::REFRESH),
                                label,
                                SpButtonKind::Neutral,
                                s,
                                text_factor,
                            )
                        })
                    });
                    if !browse {
                        let r = paint::radius(2.0 * s);
                        p.rect_filled(rect, r, SpPalette::GREYNEUTRAL_7);
                        paint::line(
                            &p,
                            rect.center(),
                            Align2::CENTER_CENTER,
                            label,
                            font,
                            SpPalette::HIGH_EMPHASIS,
                            (rect.width() - 16.0 * s).max(1.0),
                        );
                    }
                    if browse && bp.focus.current == Some(focus_id(anchor)) {
                        focus_candidates[1] = Some(anchor);
                    }
                    if accepted
                        && bp.page() == Page::Search
                        && !bp.search_osk_open
                        && self.visit.session_current(search_session(f))
                        && self.visit.retry_store(
                            retry_key,
                            &owner(bp, f),
                            bp.query.trim(),
                            bp.query_changed.to_bits(),
                            bp.submitted == bp.query.trim(),
                        )
                    {
                        *bp.scroller("global-store-hits") = Default::default();
                        bp.focus.current = Some(tab_focus_id(self.ext.tab));
                        bp.focus.moved = true;
                        ui.ctx().request_repaint();
                    }
                    y = rect.bottom() + 14.0 * s;
                }
            }
            if browse {
                self.ext.grid_focus = painted_grid_focus.filter(|stamp|
                    bp.focus.current == Some(focus_id(stamp.anchor)));
                // Selection proof does not require an activation-ready rect:
                // the old exact row might have been partly clipped or scrolling.
                self.ext.all_store_focus = self.ext.grid_focus.filter(|stamp| {
                    activate && active_search && !query_empty && bp.submitted == query
                        && stamp.tab == SearchTab::All
                        && matches!(stamp.anchor, FocusAnchor::Row(row) if row.source == Source::Store)
                }).map(|stamp| (frame, bp.page_focus_epoch, stamp));
            }
            card_activation.save(ui);
        }

        if counts_changed {
            ui.ctx().request_repaint();
        }
        if browse && bp.page() == Page::Search {
            let focused = bp.focus.current;
            let actual = focus_candidates
                .into_iter()
                .flatten()
                .find(|anchor| focused == Some(focus_id(*anchor)));
            let old_still_focused = previous_anchor
                .is_some_and(|anchor| focused == Some(focus_id(anchor)));
            if self.visit.reconcile_focus(actual, old_still_focused).is_some() {
                let _ = bp.focus.take_press();
                let fallback = tab_focus_id(self.ext.tab);
                bp.focus.redirect_direction(fallback);
                bp.preferred = Some(fallback);
                ui.ctx().request_repaint();
            }
        }
        if outgoing {
            self.ext.tab = next_tab;
            self.visit.scope = next_tab.projection_scope();
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if let Some(q)=qa_tool && !switched && transition.is_none() && qa_tools::enabled(ui,bp,f) {
            let stamp = qa_stamp.filter(|_| self.owner == owner(bp,f)
                && self.visit.session_current(search_session(f))
                && bp.query_changed.to_bits() == epoch && !self.transitioned);
            q.finish(ui,bp,self.ext.tab,tabs,activate,stamp);
        }
        if let Some(transition) = transition {
            transition.finish(ui, bp.page() != Page::Search || bp.search_osk_open);
        }
        let height = y - top + 20.0 * s;
        if bp.page() == Page::Search {
            let sc = bp.scroller("page");
            if self.ext.scroll_pose_changed(top, f.view, height, sc.pos, sc.target) {
                ui.ctx().request_repaint();
            }
        }
        self.save(ui);
        height
    }

    fn open_game_result(&mut self, bp: &mut BigPicture, id: AppId, stamp: GridFocusStamp, now: f64) -> bool {
        let from = bp.page_focus_epoch;
        bp.open(Page::Game(id), now);
        if bp.page() != Page::Game(id) || bp.page_focus_epoch == from { return false; }
        self.ext.grid_focus = Some(stamp);
        self.visit.remember_focus(stamp.anchor);
        self.ext.local_detail = LocalDetailExit::capture(bp, from, stamp);
        true
    }

    fn save_exit(&self, ui: &Ui, f: &mut Frame) {
        with_store(f.app, f.actions, |st, _| st.retire_unpublished_native_search());
        self.save(ui);
    }

    fn save(&self, ui: &Ui) {
        ui.ctx().data_mut(|d| {
            d.insert_temp(key(), self.visit.clone());
            d.insert_temp(ext_key(), self.ext.clone());
        });
    }

    fn friend_allowed(
        &self, bp: &BigPicture, f: &Frame, key: projection::FriendKey, epoch: u64,
        hit: &crate::bigpicture::focus::Hit,
    ) -> bool {
        // Semantic eligibility only; the shared card paint witness separately
        // admits full, fresh A/pointer/Y events.
        hit.focused && bp.page() == Page::Search
            && !bp.search_osk_open && bp.query_changed.to_bits() == epoch
            && self.visit.session_current(search_session(f))
            && self.visit.friend_current(key, &owner(bp, f), bp.query.trim(), epoch)
            && f.app.state.friends.get(&key.steam_id) == Some(&model::Relationship::Friend)
    }

    fn allowed(&self, bp: &BigPicture, f: &Frame, key: projection::RowKey, epoch: u64) -> bool {
        bp.page() == Page::Search
            && !bp.search_osk_open
            && bp.query_changed.to_bits() == epoch
            && self.visit.session_current(search_session(f))
            && self.visit.current(key, &owner(bp, f), bp.query.trim(), epoch)
    }
}

const RE5_STATUS_INK: Color32 = Color32::from_rgb(0x8B, 0x92, 0x9A);

fn re5_count_text(counts: [Option<usize>; 5]) -> [String; 5] {
    std::array::from_fn(|i| match counts[i] {
        Some(n) if i == 0 && counts[1..].iter().any(Option::is_none) => format!("{n}+"),
        Some(n) => n.to_string(),
        None => "\u{2014}".into(),
    })
}

/// The identical clip is used for paint, focus registration and the
/// consecutive-frame activation witness. It excludes actual stationary
/// header/footer and the measured local keyboard/IME candidate band.
fn search_result_clip(clip:Rect,view:Rect,screen:Rect,keyboard_band:Option<Rect>)->Rect {
    let mut result=clip.intersect(view).intersect(screen);
    if let Some(band)=keyboard_band {
        if !band.is_finite(){return Rect::from_min_max(screen.min,screen.min);}
        result=result.intersect(band);
    }
    if !result.is_finite() || !result.is_positive() {
        return Rect::from_min_max(screen.min,screen.min);
    }
    result
}

fn re5_search_origin_y(viewport: Rect, view: Rect, top: f32, s: f32) -> f32 {
    // Standard Search keeps its reference 52 px top. The launcher can
    // reserve a larger header at accessibility scale; lay out below that
    // actual clip while preserving the ordinary page scroller.
    let extra = (view.top() + 2.0 * s - (viewport.top() + 52.0 * s)).max(0.0);
    viewport.top() + extra - (view.top() - top)
}

fn re5_pill_layout(bounds: Rect, widths: impl AsRef<[f32]>, s: f32) -> Vec<Rect> {
    let widths = widths.as_ref();
    let gap_count = widths.len().saturating_sub(1) as f32;
    let gap = (8.0 * s).min(bounds.width() / (2.0 * gap_count.max(1.0)));
    let gap_total = gap_count * gap;
    let sum: f32 = widths.iter().sum();
    let fit = ((bounds.width() - gap_total) / sum.max(1.0)).clamp(0.0, 1.0);
    let mut x = bounds.center().x - (sum * fit + gap_total) * 0.5;
    widths.iter().map(|w| {
        // Full containment is also required for the visible hit receipt:
        // fractional scale/rounding must not clip the trailing action.
        let left = x.clamp(bounds.left(), bounds.right());
        let right = (x + *w * fit).clamp(left, bounds.right());
        x = right + gap;
        Rect::from_min_max(pos2(left, bounds.top()), pos2(right, bounds.bottom()))
    }).collect()
}

// Only a genuinely compressed pill uses a stacked label/count. Measure
// exactly the full galleys that will be painted, at the same font size as
// the ordinary official single-line tabs.
fn re5_pill_wrap(p:&egui::Painter,rect:Rect,label:&str,count:&str,s:f32,ink:Color32)
    ->Option<(Arc<egui::Galley>,Arc<egui::Galley>)>
{
    let font=w::font_bold(12.0 * search_text_scale(p, s));
    let inner=rect.width()-2.0*(12.0*s).min(rect.width()*0.25);
    if paint::text_width(p,label,font.clone())+paint::text_width(p,count,font.clone())+6.0*s<=inner+0.001 {
        return None;
    }
    let layout=|text:&str,color| {
        let mut job=egui::text::LayoutJob::simple(text.to_owned(),font.clone(),color,(inner-1.0).max(1.0));
        job.wrap.break_anywhere=true;
        job.wrap.overflow_character=None;
        p.layout_job(job)
    };
    Some((layout(label,ink),layout(count,RE5_STATUS_INK)))
}

fn re5_measured_pills(p:&egui::Painter,mut bounds:Rect,widths:impl AsRef<[f32]>,
    labels:&[String],counts:&[String],s:f32)->(Rect,Vec<Rect>)
{
    let mut rects=re5_pill_layout(bounds,widths,s);
    let height=rects.iter().zip(labels.iter().zip(counts)).map(|(r,(label,count))|
        re5_pill_wrap(p,*r,label,count,s,ssv::STEAM_TEXT_PRIMARY)
            .map_or_else(|| {
                let font = w::font_bold(12.0 * search_text_scale(p, s));
                let label = p.layout_no_wrap(label.to_owned(), font.clone(), Color32::WHITE);
                let count = p.layout_no_wrap(count.to_owned(), font, Color32::WHITE);
                label.size().y.max(count.size().y) + 12.0 * s
            }, |(label,count)| label.size().y + count.size().y + 12.0 * s))
        .fold(bounds.height(),f32::max);
    bounds.max.y=bounds.top()+height;
    for rect in &mut rects {rect.max.y=bounds.bottom();}
    (bounds,rects)
}

fn re5_paint_pill(p: &egui::Painter, rect: Rect, label: &str, count: &str, active: bool, focused: bool, s: f32) {
    if !rect.is_finite() || !rect.is_positive() { return; }
    let pill = p.with_clip_rect(p.clip_rect().intersect(rect));
    let p = &pill;
    let (bg, ink) = if focused {
        (ssv::STEAM_FOCUS_RING, ssv::STEAM_TEXT_ON_FOCUS)
    } else if active {
        (Color32::from_white_alpha(38), ssv::STEAM_TEXT_PRIMARY)
    } else {
        (Color32::TRANSPARENT, ssv::STEAM_TEXT_MUTED)
    };
    p.rect_filled(rect, paint::radius(17.0 * s), bg);
    if let Some((label_text,count_text))=re5_pill_wrap(p,rect,label,count,s,ink) {
        let gap=4.0*s;
        let start=rect.center().y-(label_text.size().y+gap+count_text.size().y)*0.5;
        let label_bottom=start+label_text.size().y;
        paint::line_galley(p,pos2(rect.center().x,start),Align2::CENTER_TOP,label,label_text,ink);
        paint::line_galley(p,pos2(rect.center().x,label_bottom+gap),Align2::CENTER_TOP,
            count,count_text,RE5_STATUS_INK);
        return;
    }
    let font = w::font_bold(12.0 * search_text_scale(p, s));
    let padding = (12.0 * s).min(rect.width() * 0.25);
    let inner = rect.width() - 2.0 * padding;
    let cw = paint::text_width(p, count, font.clone()).min(inner);
    let gap = (6.0 * s).min((inner - cw) * 0.5);
    let lw = paint::text_width(p, label, font.clone()).min(inner - cw - gap);
    let x = rect.center().x - (lw + gap + cw) * 0.5;
    if lw >= 1.0 {
        paint::line(p, pos2(x, rect.center().y), Align2::LEFT_CENTER, label, font.clone(), ink, lw);
    }
    if cw >= 1.0 {
        paint::line(p, pos2(x + lw + gap, rect.center().y), Align2::LEFT_CENTER, count, font, RE5_STATUS_INK, cw + 2.0);
    }
}

const SEARCH_GRID_COLUMNS: usize = 7;

fn search_text_scale(p: &egui::Painter, s: f32) -> f32 {
    s * text_scale_factor(native_text_scale_pct(p.ctx()))
}

#[derive(Clone, Copy)]
struct SearchGridMetrics {
    left: f32,
    top: f32,
    scale: f32,
    caption_h: f32,
}

impl SearchGridMetrics {
    fn reference(left: f32, top: f32, scale: f32) -> Self {
        Self { left, top, scale, caption_h: 22.0 * scale }
    }

    fn measured(p: &egui::Painter, left: f32, top: f32, scale: f32) -> Self {
        let mut m = Self::reference(left, top, scale);
        let text_s = search_text_scale(p, scale);
        if text_s > scale {
            let g = p.layout_no_wrap("Ag".into(), w::font_bold(12.0 * text_s), Color32::WHITE);
            m.caption_h = m.caption_h.max(2.0 * g.size().y + 4.0 * scale);
        }
        m
    }

    fn stride(self) -> f32 {
        140.0 * self.scale + (self.caption_h - 22.0 * self.scale).max(0.0)
    }

    fn card(self, slot: usize) -> ssv::SearchCardLayout {
        const X: [f32; SEARCH_GRID_COLUMNS] = [0.0, 184.0, 368.5, 552.5, 737.0, 921.0, 1105.5];
        let s = self.scale;
        let pos = pos2(self.left + X[slot % SEARCH_GRID_COLUMNS] * s,
            self.top + (slot / SEARCH_GRID_COLUMNS) as f32 * self.stride());
        let art_rect = Rect::from_min_size(pos, vec2(172.0 * s, 80.5 * s));
        let caption_rect = Rect::from_min_size(pos + vec2(0.0, 86.5 * s),
            vec2(172.0 * s, self.caption_h));
        ssv::SearchCardLayout { container: art_rect.union(caption_rect), art_rect, caption_rect }
    }

    fn bottom(self, count: usize) -> f32 {
        count.checked_sub(1).map_or(self.top, |slot| self.card(slot).container.bottom())
    }

    // Include one row on either side for directional navigation, without
    // creating a hit or accepted paint witness outside the activation clip.
    fn visible_slots(self, count: usize, clip: Rect) -> std::ops::Range<usize> {
        if !clip.is_finite() || !clip.is_positive() || clip.bottom() < self.top
            || clip.top() > self.bottom(count)
        {
            return 0..0;
        }
        let stride = self.stride();
        let first = ((clip.top() - self.top) / stride).floor() as usize;
        let last = ((clip.bottom() - self.top) / stride).floor() as usize;
        first.saturating_sub(1).saturating_mul(SEARCH_GRID_COLUMNS).min(count)
            ..last.saturating_add(2).saturating_mul(SEARCH_GRID_COLUMNS).min(count)
    }
}

fn search_grid_anchor(
    cards: &[UnifiedCard<'_>],
    visit: &Visit,
    tab: SearchTab,
    tabs: &[SearchTab],
    grid_focus: Option<GridFocusStamp>,
    visible: std::ops::Range<usize>,
    browse: bool,
    current: Option<Id>,
    allow_full_scan: bool,
) -> Option<usize> {
    let id = current.filter(|_| browse)?;
    if visit.store_retry_key().is_some_and(|key| id == focus_id(FocusAnchor::Retry(key))) {
        // A controller backing up from the action below the
        // grid still has the last result row as its neighbour.
        return cards.len().checked_sub(1);
    }
    if id == top_search_id() || tabs.iter().any(|&t| id == tab_focus_id(t)) {
        return None;
    }
    let anchor_at = |slot: usize| cards.get(slot)
        .and_then(|card| card.retained_grid_anchor(visit, slot))
        .map(focus_id);
    // Routine inertial scrolling keeps even a deep, exact
    // anchor in O(1). Only explicit relocations search past
    // the window, and do not allocate offscreen geometry.
    if let Some(old) = grid_focus.filter(|old| old.tab == tab
        && focus_id(old.anchor) == id && anchor_at(old.slot) == Some(id))
    {
        return Some(old.slot);
    }
    // Friend cards live in Visit's focus anchor instead of grid_focus; check
    // their exact slot in O(1) and fall back to identity scan if shifted.
    if let Some(prior @ FocusAnchor::Friend { slot, .. }) = visit.focus_anchor()
        && focus_id(prior) == id
    {
        return if anchor_at(slot) == Some(id) {
            Some(slot)
        } else {
            (0..cards.len()).find(|&s| anchor_at(s) == Some(id))
        };
    }
    if let Some(slot) = visible.clone().find(|slot| anchor_at(*slot) == Some(id)) {
        return Some(slot);
    }
    allow_full_scan.then(|| (0..cards.len()).find(|slot| anchor_at(*slot) == Some(id))).flatten()
}

fn search_grid_slots(
    count: usize, visible: std::ops::Range<usize>, browse: bool, anchor: Option<usize>,
) -> Vec<usize> {
    let mut slots: Vec<_> = visible.collect();
    if browse {
        slots.extend(0..count.min(SEARCH_GRID_COLUMNS));
        if let Some(slot) = anchor.filter(|&slot| slot < count) {
            let row = slot / SEARCH_GRID_COLUMNS;
            slots.extend(row.saturating_sub(1) * SEARCH_GRID_COLUMNS
                ..row.saturating_add(2).saturating_mul(SEARCH_GRID_COLUMNS).min(count));
        }
        slots.sort_unstable();
        slots.dedup();
    }
    slots
}

#[cfg(test)]
fn re5_grid_layout(left: f32, top: f32, count: usize, s: f32) -> ssv::SearchGridLayout {
    let m = SearchGridMetrics::reference(left, top, s);
    ssv::SearchGridLayout { columns: SEARCH_GRID_COLUMNS, cards: (0..count).map(|slot| m.card(slot)).collect(),
        bottom: m.bottom(count) }
}

// Anonymous counts describe actual clipped card paint output, not query text,
// app/account IDs, artwork URLs or inferred state from the result list.
#[derive(Default)]
struct SearchCoverCounts {
    ready_count: u64,
    loading_count: u64,
    missing_count: u64,
    title_count: u64,
    title_during_loading_count: u64,
    store_link_count: u64,
    store_link_title_count: u64,
}

struct SearchCoverPass {
    pass: u64,
    counts: SearchCoverCounts,
}

impl Drop for SearchCoverPass {
    fn drop(&mut self) {
        // Also emit the pass on navigation from a card (early return).
        let q = &self.counts;
        tracing::info!(
            pass = self.pass,
            card_count = q.ready_count + q.loading_count + q.missing_count,
            ready_count = q.ready_count,
            loading_count = q.loading_count,
            missing_count = q.missing_count,
            title_count = q.title_count,
            title_during_loading_count = q.title_during_loading_count,
            store_link_count = q.store_link_count,
            store_link_title_count = q.store_link_title_count,
            "qa_search_cover_pass"
        );
    }
}

struct SearchCoverProbe {
    first: usize,
    clip: Rect,
}

impl SearchCoverProbe {
    fn start(p: &egui::Painter, art: Rect) -> Option<Self> {
        let clip = p.clip_rect().intersect(art);
        if !clip.is_positive() { return None; }
        let first = p.ctx().graphics(|g| g.get(p.layer_id()).map_or(0, |l| l.next_idx().0));
        Some(Self { first, clip })
    }

    fn emitted_title(self, p: &egui::Painter) -> bool {
        fn visible_text(shape: &egui::Shape, clip: Rect) -> bool {
            match shape {
                egui::Shape::Vec(parts) => parts.iter().any(|part| visible_text(part, clip)),
                egui::Shape::Text(text) => text.galley.num_vertices > 0
                    && text.visual_bounding_rect().intersect(clip).is_positive(),
                _ => false,
            }
        }
        p.ctx().graphics(|g| {
            g.get(p.layer_id()).is_some_and(|list| {
                list.all_entries().skip(self.first).any(|entry| {
                    let clip = self.clip.intersect(entry.clip_rect);
                    clip.is_positive() && visible_text(&entry.shape, clip)
                })
            })
        })
    }
}

// Exactly one lookup/paint returns the cover state. Only a terminal miss
// permits the result title; pending artwork never takes the missing path.
fn re5_paint_game_art(
    p: &egui::Painter, art: Rect, title: &str, s: f32,
    qa: Option<&mut SearchCoverCounts>, draw_cover: impl FnOnce() -> w::ImageState,
) -> w::ImageState {
    let probe = qa.as_ref().and_then(|_| SearchCoverProbe::start(p, art));
    p.rect_filled(art, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
    let state = draw_cover();
    if state == w::ImageState::Missing {
        re5_paint_art_title(p, art, title, s);
    }
    if let (Some(probe), Some(q)) = (probe, qa) {
        let title = probe.emitted_title(p);
        q.title_count += u64::from(title);
        match state {
            w::ImageState::Ready => q.ready_count += 1,
            w::ImageState::Loading => {
                q.loading_count += 1;
                q.title_during_loading_count += u64::from(title);
            }
            w::ImageState::Missing => q.missing_count += 1,
        }
    }
    state
}

// The official GoToStore entry is a textual action, not a failed image.
fn re5_paint_store_link(
    p: &egui::Painter, art: Rect, label: &str, s: f32, qa: Option<&mut SearchCoverCounts>,
) {
    let probe = qa.as_ref().and_then(|_| SearchCoverProbe::start(p, art));
    p.rect_filled(art, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
    re5_paint_art_title(p, art, label, s);
    if let (Some(probe), Some(q)) = (probe, qa) {
        q.store_link_count += 1;
        q.store_link_title_count += u64::from(probe.emitted_title(p));
    }
}

fn re5_paint_art_title(p: &egui::Painter, art: Rect, title: &str, s: f32) {
    let inner = art.shrink(8.0 * s);
    let clip = p.clip_rect().intersect(inner);
    if !inner.is_positive() || !clip.is_positive() {
        return;
    }
    let title = title.trim();
    let text = if title.is_empty() { t!("Unknown game") } else { title };
    let ink = Color32::from_rgb(0xDC, 0xE1, 0xE8);
    let label = p.with_clip_rect(clip);
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(), w::font_semibold(14.0 * search_text_scale(p, s)), ink, (inner.width() - 4.0 * s).max(1.0),
    );
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = search_text_scale(p, s) > s;
    job.wrap.overflow_character = Some('\u{2026}');
    job.halign = egui::Align::Center;
    let galley = label.layout_job(job);
    // Include font overhangs and snap the ink, not just its logical box, to pixels.
    let bounds = if galley.mesh_bounds.is_positive() { galley.mesh_bounds } else { galley.rect };
    let origin = inner.center() - bounds.center().to_vec2();
    let ppp = p.pixels_per_point();
    let pos = pos2((origin.x * ppp).round() / ppp, (origin.y * ppp).round() / ppp);
    label.galley(pos, galley, ink);
}

enum SearchStatusIcon { Library, Friend }

// The reference is four filled 7 CSS px cells with a 2 CSS px gutter.
fn re5_library_icon_cells(caption: Rect, s: f32, ppp: f32) -> [Rect; 4] {
    let snap = |v: f32| (v * ppp).round() / ppp;
    let start = pos2(snap(caption.left()), snap(caption.center().y - 8.0 * s));
    let side = snap(7.0 * s);
    let stride = snap(16.0 * s) - side;
    std::array::from_fn(|i| Rect::from_min_size(
        start + vec2((i % 2) as f32, (i / 2) as f32) * stride, vec2(side, side),
    ))
}

fn re5_paint_status(p: &egui::Painter, card: &ssv::SearchCardLayout, icon: Option<SearchStatusIcon>, status: &str, focused: bool, s: f32) {
    let rect = card.caption_rect;
    let mut x = rect.left();
    if let Some(icon) = icon {
        match icon {
            SearchStatusIcon::Library => {
                for cell in re5_library_icon_cells(rect, s, p.pixels_per_point()) {
                    p.rect_filled(cell, CornerRadius::ZERO, RE5_STATUS_INK);
                }
            }
            SearchStatusIcon::Friend => {
                p.text(pos2(x + 8.0 * s, rect.center().y), Align2::CENTER_CENTER,
                    icons::USER, w::font(16.0 * s), RE5_STATUS_INK);
            }
        }
        x += 25.5 * s;
    }
    let text_s = search_text_scale(p, s);
    let font = w::font_bold(12.0 * text_s);
    if text_s > s && !status.is_empty() {
        let content = Rect::from_min_max(pos2(x, rect.top()), rect.right_bottom());
        let label = p.with_clip_rect(p.clip_rect().intersect(content));
        let mut job = egui::text::LayoutJob::simple(
            status.to_owned(), font, RE5_STATUS_INK, (content.width() - s).max(1.0),
        );
        job.wrap.max_rows = 2;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        let galley = label.layout_job(job);
        label.galley(pos2(x, content.center().y - galley.size().y * 0.5), galley, RE5_STATUS_INK);
    } else {
        paint::line(p, pos2(x, rect.center().y), Align2::LEFT_CENTER, status, font,
            RE5_STATUS_INK, (rect.right() - x).max(1.0));
    }
    if focused {
        p.rect_stroke(card.art_rect, CornerRadius::ZERO,
            egui::Stroke::new(2.0 * s, ssv::STEAM_FOCUS_RING), egui::StrokeKind::Outside);
    }
}

fn paint_search_notice(p: &egui::Painter, left: f32, right: f32, s: f32,
    y: f32, text: &str, error: bool) -> f32
{
    let width = (right - left).max(1.0);
    let ink = if error { SpPalette::DANGER } else { SpPalette::GREYNEUTRAL_11 };
    // A wrapped localized reason owns real content height; it may not
    // overlap the following retry or another source's status at large scale.
    let galley = p.layout(text.to_owned(), w::font(16.0 * search_text_scale(p, s)), ink, width);
    let height = galley.rect.height();
    let bounds = Rect::from_min_size(pos2(left, y), vec2(width, height));
    p.with_clip_rect(p.clip_rect().intersect(bounds)).galley(bounds.min, galley, ink);
    (height + 12.0 * s).max(34.0 * s)
}

fn notice(ui: &Ui, left: f32, s: f32, y: &mut f32, text: &str, error: bool) {
    let right = ui.ctx().content_rect().right() - 38.0 * s;
    *y += paint_search_notice(ui.painter(), left, right, s, *y, text, error);
}

fn partial_notice(ui: &Ui, left: f32, s: f32, y: &mut f32, status: PartialStatus, store: bool) {
    let label = match status {
        PartialStatus::Loading if !store => t!("Loading your library…"),
        PartialStatus::Loading => t!("Loading…"),
        PartialStatus::Offline => t!("Offline"),
    };
    notice(ui, left, s, y, label, false);
}

fn status_notice<T>(ui: &Ui, left: f32, s: f32, y: &mut f32, status: Projection<T>, store: bool) {
    status_notice_ref(ui, left, s, y, &status, store);
}

fn status_notice_ref<T>(ui: &Ui, left: f32, s: f32, y: &mut f32, status: &Projection<T>, store: bool) {
    match status {
        Projection::Unavailable => notice(
            ui,
            left,
            s,
            y,
            if store { t!("Store unavailable") } else { t!("Unavailable") },
            false,
        ),
        Projection::Loading => notice(ui, left, s, y, t!("Loading…"), false),
        Projection::Error(_) => notice(
            ui,
            left,
            s,
            y,
            if store { t!("The store didn't load") } else { t!("Could not load library") },
            true,
        ),
        Projection::Empty => {
            let label = if store {
                empty_store_results_label()
            } else {
                t!("No matching games").to_owned()
            };
            notice(ui, left, s, y, &label, false);
        },
        Projection::Ready(_) | Projection::Partial(_, _) | Projection::AwaitingSubmit => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w32_search_partition_cold_then_hot_does_not_revisit_rows_or_clone_titles() {
        let hits: LibraryHits = Arc::new((1..=12_000)
            .map(|id| (id, format!("Title {id}"), false)).collect());
        let rows = Projection::Ready(Arc::clone(&hits));
        let key = LibraryPartitionKey {
            account: 1, login_epoch: 2, generation: 3, apps_revision: 4, catalog_complete: true,
        };
        let mut slot = None;
        let mut classifications = 0;
        let cold = LibraryPartition::current(&mut slot, key, &rows, |id, _| {
            classifications += 1;
            id % 3 == 0
        }).unwrap();
        assert_eq!(classifications, 12_000);
        assert_eq!(cold.games.len(), 8_000);
        assert_eq!(cold.tools.len(), 4_000);
        let mut games = cold.group(&cold.games);
        let (id, title) = games.next().unwrap();
        assert_eq!(id, 1);
        assert_eq!(title.as_ptr(), hits[0].1.as_ptr());
        assert_eq!(games.next().map(|(id, _)| id), Some(2));
        assert_eq!(games.next().map(|(id, _)| id), Some(4));
        assert!(cold.tool_ids.contains(&3));
        assert!(!cold.tool_ids.contains(&2));
        // Same immutable ranked result on each frame, across the UI tabs.
        for _ in 0..120 {
            let hot = LibraryPartition::current(&mut slot, key, &rows, |_, _| {
                panic!("a hot frame must not classify any hit")
            }).unwrap();
            assert!(Arc::ptr_eq(&hot, &cold));
        }
    }

    #[test]
    fn w32_search_partition_rebuilds_for_same_length_source_order_or_type_revision() {
        let key = LibraryPartitionKey {
            account: 1, login_epoch: 2, generation: 3, apps_revision: 4, catalog_complete: true,
        };
        let first = Projection::Ready(Arc::new(vec![(9, "old game".into(), true), (7, "old title".into(), false)]));
        let next = Projection::Ready(Arc::new(vec![(7, "new title".into(), false), (8, "new game".into(), true)]));
        let mut slot = None;
        let old = LibraryPartition::current(&mut slot, key, &first, |_, _| false).unwrap();
        let new = LibraryPartition::current(&mut slot, key, &next, |_, _| false).unwrap();
        assert!(!Arc::ptr_eq(&old, &new));
        assert_eq!(new.group(&new.games).collect::<Vec<_>>(), [(7, "new title"), (8, "new game")]);

        let kinds_changed = LibraryPartitionKey { apps_revision: 5, ..key };
        let typed = LibraryPartition::current(&mut slot, kinds_changed, &next,
            |id, title| is_tool_app_parts((id == 7).then_some("tool"), title)).unwrap();
        assert_eq!(typed.group(&typed.tools).collect::<Vec<_>>(), [(7, "new title")]);
        assert_eq!(typed.group(&typed.games).collect::<Vec<_>>(), [(8, "new game")]);
    }

    #[test]
    fn w32_search_partition_retires_for_input_account_login_or_unavailable_projection() {
        let mut visit = Visit::default();
        let owner = Owner { account: 1, language: "english", country: None,
            online: true, demo: false, store_allowed: true };
        visit.sync(owner.clone(), "title", 1, 1, false);
        let first_key = LibraryPartitionKey::new(&visit, 1, 1, 7, true);
        let hits = Arc::new(vec![(9, "same rank source".into(), true)]);
        let ready = Projection::Ready(Arc::clone(&hits));
        let partial = Projection::Partial(hits, PartialStatus::Offline);
        let mut slot = None;
        let old = LibraryPartition::current(&mut slot, first_key, &ready, |_, _| false).unwrap();

        // Even if an upstream provider returns the identical Arc again, an
        // input successor, a login successor or another owner is not a hit.
        visit.sync(owner.clone(), "different input", 2, 1, false);
        let edit = LibraryPartitionKey::new(&visit, 1, 1, 7, true);
        assert_ne!(edit, first_key);
        let edited = LibraryPartition::current(&mut slot, edit, &ready, |_, _| false).unwrap();
        assert!(!Arc::ptr_eq(&old, &edited));
        let relogin = LibraryPartitionKey::new(&visit, 1, 2, 7, true);
        let relogged = LibraryPartition::current(&mut slot, relogin, &ready, |_, _| false).unwrap();
        assert!(!Arc::ptr_eq(&edited, &relogged));
        visit.sync(Owner { account: 2, ..owner }, "title", 2, 1, false);
        let switched = LibraryPartitionKey::new(&visit, 2, 2, 7, true);
        let current = LibraryPartition::current(&mut slot, switched, &partial, |_, _| false).unwrap();
        assert!(!Arc::ptr_eq(&relogged, &current));
        for unavailable in [Projection::Loading, Projection::Unavailable, Projection::Empty, Projection::Error("fixture".into())] {
            assert!(LibraryPartition::current(&mut slot, switched, &unavailable,
                |_, _| panic!("no current proof")).is_none());
            assert!(slot.is_none());
        }
    }

    #[test]
    fn re3_search_tabs_match_official_5_tab_order_and_shoulder_wrap() {
        assert_eq!(
            SearchTab::ALL,
            [
                SearchTab::All,
                SearchTab::Library,
                SearchTab::Friends,
                SearchTab::Store,
                SearchTab::Tools,
            ]
        );
        assert_eq!(SearchTab::All.shoulder(false, true, &SearchTab::ALL), Some(SearchTab::Library));
        assert_eq!(SearchTab::Library.shoulder(false, true, &SearchTab::ALL), Some(SearchTab::Friends));
        assert_eq!(SearchTab::Friends.shoulder(false, true, &SearchTab::ALL), Some(SearchTab::Store));
        assert_eq!(SearchTab::Store.shoulder(false, true, &SearchTab::ALL), Some(SearchTab::Tools));
        assert_eq!(SearchTab::Tools.shoulder(false, true, &SearchTab::ALL), Some(SearchTab::All));
        assert_eq!(SearchTab::All.shoulder(true, false, &SearchTab::ALL), Some(SearchTab::Tools));
    }

    #[test]
    fn w36_search_shoulder_wins_outgoing_pointer_pill_and_partial_is_not_empty() {
        assert_eq!(selected_search_tab(SearchTab::Library,Some(SearchTab::Friends),Some(SearchTab::Library)),SearchTab::Friends);
        assert_eq!(selected_search_tab(SearchTab::All,Some(SearchTab::Tools),Some(SearchTab::Store)),SearchTab::Tools);
        assert_eq!(selected_search_tab(SearchTab::Library,None,Some(SearchTab::Store)),SearchTab::Store);
        assert!(complete_empty_category(&Projection::<Vec<u32>>::Empty));
        assert!(complete_empty_category(&Projection::Ready(vec![1_u32])));
        for status in [PartialStatus::Loading,PartialStatus::Offline] {
            assert!(!complete_empty_category(&Projection::Partial(vec![1_u32],status)));
        }
        assert!(!complete_empty_category(&Projection::<Vec<u32>>::Loading));
        assert!(!complete_empty_category(&Projection::<Vec<u32>>::Unavailable));
    }

    #[test]
    fn w36_search_back_recovers_exact_library_and_store_anchor_without_resetting_scroll() {
        let (mut visit, who) = w19_friend_visit(42);
        let mut bp = BigPicture::default();
        for source in [Source::Library,Source::Store] {
            let anchor=FocusAnchor::Row(visit.key(source,99));
            visit.remember_focus(anchor);
            assert_eq!(visit.focus_anchor(),Some(anchor));
            bp.focus.current=None;
            bp.scroller("page").pos=123.0;
            bp.scroller("page").target=123.0;
            restore_search_result_focus(&mut bp,&visit);
            assert_eq!(bp.focus.current,Some(focus_id(anchor)));
            assert!(bp.focus.moved);
            assert_eq!((bp.scroller("page").pos,bp.scroller("page").target),(123.0,123.0));
        }
        assert_eq!(visit.sync(who,"same",1,2,true),(false,true));
        assert_eq!(visit.focus_anchor(),Some(FocusAnchor::Row(visit.key(Source::Store,99))));
        bp.focus.current=Some(tab_focus_id(SearchTab::Library));
        restore_search_result_focus(&mut bp,&visit);
        assert_eq!(bp.focus.current,Some(tab_focus_id(SearchTab::Library))); // user moved, do not steal focus
    }

    #[test]
    fn w51_search_keyboard_returns_to_exact_result_or_tab_after_foreground_recovery() {
        let mut ext = SearchTabExt { tab: SearchTab::Tools, ..Default::default() };
        let (mut visit, who) = w19_friend_visit(42);
        visit.scope = Scope::Library;
        let old_key = visit.key(Source::Library, 99);
        visit.remember_focus(FocusAnchor::Row(old_key));
        let hint = visit.editor_result();
        assert_eq!(hint, Some(EditorResult::App(Source::Library, 99)));
        assert_eq!(ext.observe_keyboard_result(true, false, true, hint), None);
        visit.sync(who.clone(), "edited", 2, 1, false);
        assert!(!visit.current(old_key, &who, "edited", 2));
        assert_eq!(visit.focus_anchor(), None);
        assert_eq!(ext.observe_keyboard_result(true, true, true, None), None);
        assert_eq!(ext.observe_keyboard_result(false, false, true, None), None);
        let hint = ext.observe_keyboard_result(false, true, true, None).unwrap().unwrap();
        let other = FocusAnchor::Row(visit.key(Source::Library, 77));
        let current = FocusAnchor::Row(visit.key(Source::Library, 99));
        assert_eq!(visit.resolve_editor_result(hint, [other]), None);
        assert_eq!(visit.resolve_editor_result(hint, [other, current]), Some(current));
        assert_eq!(ext.observe_keyboard_result(false, true, true, None), None,
            "a later response does not reopen the one-shot focus return");

        assert_eq!(ext.observe_keyboard_result(true, true, true, Some(hint)), None);
        ext.tab = SearchTab::Friends;
        assert_eq!(ext.observe_keyboard_result(false, true, true, None), Some(None));
        assert_eq!(ext.observe_keyboard_result(true, true, true, Some(hint)), None);
        assert_eq!(ext.observe_keyboard_result(false, true, false, None), None,
            "no old keyboard return on a new owner or visit");
    }

    #[test]
    fn w52_short_unsubmitted_store_is_not_loading_or_confirmed_empty() {
        use projection::AllSourceState as All;
        for query in ["v", "\u{ff56}", "\u{436}"] {
            let waiting = store_before_poll::<Vec<u32>>(query, false);
            assert_eq!(waiting, Projection::AwaitingSubmit);
            assert!(!complete_empty_category(&waiting));
            assert_eq!(projection::all_sources_state([
                All::Empty, All::Empty, All::from_projection(&waiting),
            ]), All::Unknown);
        }
        for (query, fenced) in [("英", false), ("ying", false), ("v", true)] {
            assert_eq!(store_before_poll::<Vec<u32>>(query, fenced), Projection::Loading);
        }
    }

    #[test]
    fn w52_search_mixes_unique_nonsteam_keys_without_faking_empty_or_merging_titles() {
        let row = |id, name: &str| ShortcutRow {
            key: Id::new(id), name: name.to_owned(), running: false, custom_cover: None,
        };
        let rows = matching_shortcut_rows(vec![
            row(1, "星海"), row(2, "星海"), row(3, "星海"), row(3, "Ocean"), row(4, "Other"),
        ], "xh");
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].key, rows[1].key);
        assert!(!same_shortcut_card(&rows[0], &rows[1]));
        assert!(!same_shortcut_card(&rows[0], &ShortcutRow {
            key: rows[0].key, name: "Replaced".into(), running: false, custom_cover: None,
        }));
        assert_eq!(merge_library_count(Some(3), Some(rows.len())), Some(5));
        assert_eq!(merge_library_count(Some(0), None), None);
        assert_eq!(merge_library_count(None, Some(rows.len())), Some(2));
    }

    #[test]
    fn w52_shortcut_query_uses_literal_before_pinyin_and_empty_keeps_deterministic_keys(){
        let row=|id,name:&str|ShortcutRow{key:Id::new(id),name:name.into(),running:false,custom_cover:None};
        let list=||vec![row(1,"夜晚星河"),row(2,"星河冒险"),row(3,"XH Classic"),row(4,"Other"),row(9,"XH"),row(9,"Duplicate")];
        let rows=matching_shortcut_rows(list(),"xH");
        assert_eq!(rows.iter().map(|r|r.key).collect::<Vec<_>>(),vec![Id::new(3),Id::new(2),Id::new(1)]);
        assert_eq!(matching_shortcut_rows(list()," ").len(),4);
        assert!(matching_shortcut_rows(list(),"no-match").is_empty());
    }

    #[test]
    fn w52_search_empty_clamp_and_prepared_reset_wake_the_real_next_pose_once() {
        let mut bp = BigPicture::default();
        let view = Rect::from_min_size(pos2(15.0, 64.0), vec2(900.0, 500.0));
        let mut ext = SearchTabExt::default();
        // A same-count or unavailable response can remove the old deep grid
        // and leave a short empty state. The root clamps after the old paint.
        let sc = bp.scroller("page");
        sc.pos = 680.0; sc.target = 680.0;
        let top = view.top() - sc.pos;
        assert!(ext.scroll_pose_changed(top, view, 150.0, sc.pos, sc.target));
        // A covered frame cannot keep asking for that unchanged stale pose.
        assert!(!ext.scroll_pose_changed(top, view, 150.0, sc.pos, sc.target));
        sc.clamp(150.0, view.height());
        assert_eq!((sc.pos, sc.target), (0.0, 0.0));
        assert!(!ext.scroll_pose_changed(view.top(), view, 150.0, sc.pos, sc.target));

        // Query preparation can reset the real scroller after the root
        // captured top, even if the replacement grid itself is still large.
        sc.pos = 420.0; sc.target = 420.0;
        let captured = view.top() - sc.pos;
        *sc = Default::default();
        assert!(ext.scroll_pose_changed(captured, view, 2000.0, sc.pos, sc.target));
        assert!(!ext.scroll_pose_changed(view.top(), view, 2000.0, sc.pos, sc.target));
        // Clamp to a nonzero last scroll position when a long list shrinks.
        sc.pos = 800.0; sc.target = 800.0;
        let captured = view.top() - sc.pos;
        assert!(ext.scroll_pose_changed(captured, view, 700.0, sc.pos, sc.target));
        sc.clamp(700.0, view.height());
        assert_eq!((sc.pos, sc.target), (200.0, 200.0));
        assert!(!ext.scroll_pose_changed(view.top() - sc.pos, view, 700.0, sc.pos, sc.target));
    }

    #[test]
    fn w52_blank_bundle_value_keeps_current_locale_control_label() {
        for value in ["", " \t", "\u{3000}\u{a0}"] {
            assert_eq!(nonblank_search_label(value.into(), "Biblioth\u{e8}que"), "Biblioth\u{e8}que");
        }
        assert_eq!(nonblank_search_label("Todos".into(), "All"), "Todos");
    }

    #[test]
    fn w51_blank_empty_grid_is_neutral_but_typed_empty_uses_official_notice() {
        assert!(complete_search_empty_label(true).is_none());
        assert_eq!(complete_search_empty_label(false), Some(empty_store_results_label()));
        assert!(!complete_empty_category(&Projection::<()>::Unavailable));
        assert!(!complete_empty_category(&Projection::<()>::Loading));
        assert!(!complete_empty_category(&Projection::Partial((), PartialStatus::Offline)));
    }

    #[test]
    fn w41_touch_tab_settles_on_the_clicked_control_and_pad_back_still_leaves_search() {
        let mut bp = BigPicture::default();
        let (mut visit, _) = w19_friend_visit(42);
        bp.open(Page::Search, 1.0);
        let old = FocusAnchor::Row(visit.key(Source::Store, 99));
        visit.remember_focus(old);
        bp.focus.current = Some(focus_id(old)); // concurrent focus on the outgoing view
        let next = selected_search_tab(SearchTab::All, None, Some(SearchTab::Tools));
        settle_switched_tab_focus(&mut bp, next, false);
        visit.clear_focus();
        assert_eq!(bp.focus.current, Some(tab_focus_id(SearchTab::Tools)));
        assert_eq!(bp.preferred, bp.focus.current);
        assert!(visit.focus_anchor().is_none());
        bp.back(2.0);
        assert_ne!(bp.page(), Page::Search);
    }

    #[test]
    fn library_search_shoulder_switch_drops_old_pill_press_and_focus_in_both_directions() {
        let mut bp = BigPicture::default();
        let tabs = &SearchTab::ALL;
        let mut tab = SearchTab::All;
        bp.focus.current = Some(tab_focus_id(tab));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (lb, rb, expected) in [
            (false, true, SearchTab::Library),
            (false, true, SearchTab::Friends),
            (false, true, SearchTab::Store),
            (false, true, SearchTab::Tools),
            (false, true, SearchTab::All),
            (true, false, SearchTab::Tools),
            (true, false, SearchTab::Store),
            (true, false, SearchTab::Friends),
            (true, false, SearchTab::Library),
            (true, false, SearchTab::All),
        ] {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let rect = Rect::from_min_size(ui.min_rect().min, vec2(20.0, 20.0));
                let next_rect = rect.translate(vec2(30.0, 0.0));
                bp.focus.begin(ui, None, true);
                let next = begin_shoulder_tab(&mut bp, ui, tab, tabs, lb, rb).unwrap();
                assert_eq!(next, expected);
                assert!(!bp.focus.item(ui, tab_focus_id(tab), rect, rect, Place::Page).activated);
                let next_id = tab_focus_id(next);
                bp.focus.item(ui, next_id, next_rect, next_rect, Place::Page);
                settle_switched_tab_focus(&mut bp, next, true);
                assert!(!bp.focus.end(&[next_id], tab_focus_id(tab)));
                assert_eq!(bp.focus.current, Some(next_id));
                assert_eq!(bp.preferred, Some(next_id));
            });
            textures.finish(&mut out);
            tab = expected;
        }
    }

    #[test]
    fn w52_search_shoulder_never_switches_on_discard_replay_or_focus_loss() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let current = SearchTab::All;
        bp.focus.current = Some(tab_focus_id(current));
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let mut passes = 0;
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            passes += 1;
            if ui.ctx().current_pass_index() == 0 {
                ui.ctx().request_discard("search tab synthetic reflow");
            }
            assert_eq!(begin_shoulder_tab(&mut bp, ui, current, &SearchTab::ALL, false, true), None);
            assert_eq!(bp.focus.current, Some(tab_focus_id(current)));
        });
        textures.finish(&mut out);
        assert_eq!(passes, 2);
        let mut out = ctx.run_ui(egui::RawInput { focused: false, ..Default::default() }, |ui| {
            assert_eq!(begin_shoulder_tab(&mut bp, ui, current, &SearchTab::ALL, false, true), None);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            assert_eq!(begin_shoulder_tab(&mut bp, ui, current, &SearchTab::ALL, false, true),
                Some(SearchTab::Library));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_search_tab_motion_retires_changed_store_answer_even_at_equal_count() {
        let id = |id: &u32| *id;
        let ready = Projection::Ready(vec![11, 22]);
        let first = store_motion_witness(Some(&ready), Some(22), id);
        assert_eq!(first, store_motion_witness(Some(&Projection::Ready(vec![11, 22])), Some(22), id));
        assert_ne!(first, store_motion_witness(Some(&Projection::Ready(vec![11, 33])), Some(22), id));
        assert_ne!(first, store_motion_witness(Some(&Projection::Ready(vec![22, 11])), Some(22), id));
        assert_ne!(first, store_motion_witness(Some(&Projection::Ready(vec![11, 22])), Some(18), id));
        assert_ne!(first, store_motion_witness(Some(&Projection::Unavailable), None, id));
        assert_ne!(store_motion_witness(None, None, id),
            store_motion_witness(Some(&Projection::Empty), Some(0), id));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = Id::new("w52-search-store-motion-test");
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let retired = store_motion_witness(Some(&Projection::Unavailable), None, id);
        for (now, tab, switch, witness, has_motion) in [
            (1.0, SearchTab::All, Some((SearchTab::Store as u32, 1.0)), first, true),
            (1.03, SearchTab::Store, None, first, true),
            (1.05, SearchTab::Store, None, retired, false),
        ] {
            let frame = egui::RawInput { screen_rect: Some(area), time: Some(now), ..Default::default() };
            let mut out = ctx.run_ui(frame, |ui| {
                let (motion, _) = BodyPaint::begin(ui, key, Some(Id::new(witness)), None,
                    area, area, now, tab as u32, switch, false);
                assert_eq!(motion.is_some(), has_motion);
                ui.painter().rect_filled(area.shrink(30.0), 0.0, Color32::GREEN);
                if let Some(motion) = motion { motion.finish(ui, false); }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn re3_tools_filter_matches_tool_sdk_and_proton_apps() {
        assert!(is_tool_app_parts(Some("tool"), "Steamworks Common Redistributables"));
        assert!(is_tool_app_parts(Some("sdk"), "Source SDK Base 2013"));
        assert!(is_tool_app_parts(None, "Proton Experimental (ARM64)"));
        assert!(is_tool_app_parts(None, "Steam Linux Runtime 3.0 (sniper)"));
        assert!(!is_tool_app_parts(Some("game"), "Portal 2"));
        assert!(!is_tool_app_parts(Some("music"), "Half-Life 2 Soundtrack"));
        assert!(!is_tool_app_parts(None, "Hades"));
    }

    fn w19_friend(id: u64) -> FriendSearchHit {
        FriendSearchHit {
            steam_id: id, name: "Same Name".into(), status: String::new(),
            avatar_url: String::new(), accent: Color32::GRAY, rank_aliases: Vec::new(),
        }
    }

    #[test]
    fn w52_all_rank_count_uses_current_typed_identity_union_and_known_store_overlap() {
        let hits = Projection::Ready(Arc::new(vec![
            (10, "Side Alpha".into(), false),
            (12, "Tool Alpha".into(), true),
            (10, "Duplicate row".into(), false),
        ]));
        let key = LibraryPartitionKey { account: 42, login_epoch: 1, generation: 1,
            apps_revision: 1, catalog_complete: true };
        let lib = LibraryPartition::current(&mut None, key, &hits, |id, _| id == 12).unwrap();
        let shortcuts = [ShortcutRow { key: Id::new(10u32), name: "Alpha".into(),
            running: false, custom_cover: None }];
        let mut friend = w19_friend(10);
        friend.name = "Friend".into();
        friend.rank_aliases = vec!["Alpha".into()];
        let friends = [friend];
        let item = |id, name: &str| store::Item { app_id: id, name: name.into(),
            header: String::new(), large: None, price: Default::default(), windows: false };
        let store = [item(10, "Alpha"), item(11, "Alpha"), item(12, "Tool Alpha")];
        let mut all = AllProjection::collect(Some(&lib), &shortcuts, &friends, &store);
        assert_eq!(all.store_visible, 3);
        assert_eq!(all.cards.len(), 5);
        assert_eq!(all.display_count(Some(3), false), Some(5)); // complete union, not raw sum 7
        assert_eq!(all.display_count(Some(81), false), Some(83)); // no unseen duplicate deduction
        assert_eq!(all.display_count(None, false), Some(5)); // unknown Store total, visible positive proof
        assert_eq!(all.display_count(Some(0), false), Some(5)); // inconsistent total does not erase real rows
        // Idle retains original source order; exact Store alias ranks the
        // duplicate's local *identity*, not a new Store activation.
        all.rank("", Some(&lib), &store);
        assert!(matches!(all.cards[0], UnifiedCard::Library { id: 10, .. }));
        all.rank("alpha", Some(&lib), &store);
        assert!(matches!(all.cards[0], UnifiedCard::Shortcut(_)));
        assert!(matches!(all.cards[1], UnifiedCard::Store(item) if item.app_id == 11));
        assert!(matches!(all.cards[2], UnifiedCard::Friend(fr) if fr.steam_id == 10));
        assert!(matches!(all.cards[3], UnifiedCard::Library { id: 10, .. }));
        assert!(matches!(all.cards[4], UnifiedCard::Library { id: 12, .. }));
        assert_eq!(all.display_count(Some(3), false), Some(5));

        let empty = AllProjection::collect(None, &[], &[], &[]);
        assert_eq!(empty.display_count(None, false), None);
        assert_eq!(empty.display_count(None, true), None); // absent server count is still unknown
        assert_eq!(empty.display_count(Some(0), false), None);
        assert_eq!(empty.display_count(Some(0), true), Some(0));
        assert_eq!(empty.display_count(Some(19), false), Some(19));
    }

    #[test]
    fn w52_all_keeps_admitted_bilingual_library_rank_through_incremental_sources() {
        let key = LibraryPartitionKey { account: 42, login_epoch: 1, generation: 1,
            apps_revision: 1, catalog_complete: true };
        let project = |installed| {
            let hits = Projection::Ready(Arc::new(vec![
                (21, "星海".into(), false),
                (22, "星海".into(), false),
                (23, "星海".into(), installed),
            ]));
            LibraryPartition::current(&mut None, key, &hits, |_, _| false).unwrap()
        };
        let lib = project(false);
        let aliases: LibraryRankAliases = Arc::new([
            (22, vec!["Blue".into()]),
            (23, vec!["Blue".into()]),
        ].into_iter().collect());
        let item = |id, name: &str| store::Item { app_id: id, name: name.into(),
            header: String::new(), large: None, price: Default::default(), windows: false };
        let shortcuts = [ShortcutRow { key: Id::new(22u32), name: "星海".into(),
            running: false, custom_cover: None }];
        let mut friend = w19_friend(22);
        friend.name = "星海".into();
        let friends = [friend];
        let query = "星海 blue";
        let mut cache = AdmittedRankCache::default();
        let cross_source = [item(22, "Unrelated Store Copy"), item(50, "星海 Blue")];
        let mut current = AllProjection::collect(Some(&lib), &shortcuts, &friends, &cross_source);
        let mut red = AllProjection::collect(Some(&lib), &shortcuts, &friends, &cross_source);
        red.rank(query, Some(&lib), &cross_source);
        assert!(matches!(red.cards[1], UnifiedCard::Library { id: 21, .. }),
            "old All projection sorted split-alias local hits as an unscored group");
        current.rank_current(query, Some(&lib), Some(&aliases), &cross_source, &mut cache);
        assert!(matches!(current.cards[0], UnifiedCard::Store(item) if item.app_id == 50));
        assert!(matches!(current.cards[1], UnifiedCard::Library { id: 22, .. }));
        assert!(matches!(current.cards[2], UnifiedCard::Library { id: 23, .. }));
        assert_eq!(current.display_count(Some(2), true), Some(6));
        assert_eq!(current.cards.iter().filter(|card| matches!(card,
            UnifiedCard::Shortcut(_) | UnifiedCard::Friend(_))).count(), 2);

        // Same query, new install fact, no current Store rows. Dynamic
        // readiness changes never erase a witnessed Library result or
        // give the equally named shortcut/friend a Library-only alias.
        let refreshed = project(true);
        let mut next = AllProjection::collect(Some(&refreshed), &shortcuts, &friends, &[]);
        next.rank_current(query, Some(&refreshed), Some(&aliases), &[], &mut cache);
        assert!(matches!(next.cards[0], UnifiedCard::Library { id: 23, .. }));
        assert!(matches!(next.cards[1], UnifiedCard::Library { id: 22, .. }));
        assert_eq!(next.display_count(None, false), Some(5));
        next = AllProjection::collect(Some(&refreshed), &shortcuts, &friends, &[]);
        next.rank_current("blue", Some(&refreshed), Some(&aliases), &[], &mut cache);
        assert!(matches!(next.cards[0], UnifiedCard::Library { id: 23, .. }));
        assert!(matches!(next.cards[1], UnifiedCard::Library { id: 22, .. }));
    }

    #[test]
    fn w52_all_async_exact_insertion_keeps_old_identity_and_invalidates_old_paint() {
        let hits = Projection::Ready(Arc::new(vec![(10, "Side Alpha".into(), false)]));
        let key = LibraryPartitionKey { account: 42, login_epoch: 1, generation: 1,
            apps_revision: 1, catalog_complete: true };
        let lib = LibraryPartition::current(&mut None, key, &hits, |_, _| false).unwrap();
        let (mut visit, who) = w19_friend_visit(42);
        visit.sync(who, "alpha", 2, 1, false);
        let previous = AllProjection::collect(Some(&lib), &[], &[], &[]);
        let old = previous.cards[0].retained_grid_anchor(&visit, 0).unwrap();
        let stamp = GridFocusStamp { tab: SearchTab::All, anchor: old, slot: 0 };
        let store = [store::Item { app_id: 11, name: "Alpha".into(), header: String::new(),
            large: None, price: Default::default(), windows: false }];
        let mut next = AllProjection::collect(Some(&lib), &[], &[], &store);
        next.rank("alpha", Some(&lib), &store);
        let newcomer = next.cards[0].retained_grid_anchor(&visit, 0).unwrap();
        assert_ne!(old, newcomer);
        assert_eq!(next.cards[1].retained_grid_anchor(&visit, 1), Some(old));
        let anchors = next.cards.iter().enumerate().filter_map(|(slot, card)|
            card.retained_grid_anchor(&visit, slot).map(|anchor| (slot, anchor)));
        assert_eq!(grid_focus_change(Some(stamp), SearchTab::All, Some(focus_id(old)), anchors),
            GridFocusChange::Reveal(old));

        // The actual activation paint requires both exact current identity
        // and its old geometry. A newly inserted card cannot inherit A.
        let grid = re5_grid_layout(0.0, 0.0, 2, 1.0);
        let old_rect = grid.cards[0].container;
        let moved_rect = grid.cards[1].container;
        let paint = SearchCardPaint { frame: 1, visit: 1, tab: SearchTab::All,
            clip: Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.0, 250.0)),
            scale: 1.0f32.to_bits(), text_pct: 100, pad_tap: None,
            cards: vec![PaintedCard { anchor: old.into(), rect: old_rect,
                focused_since: Some(std::time::Instant::now()), contact: None }] };
        assert!(paint.shown(old, old_rect).is_some());
        assert!(paint.shown(newcomer, old_rect).is_none());
        assert!(paint.shown(old, moved_rect).is_none());
    }

    #[test]
    fn w53_all_owned_promotion_keeps_only_exact_current_steam_identity() {
        let (mut visit, owner) = w19_friend_visit(42);
        visit.sync(owner.clone(), "alpha", 2, 1, false);
        let old = FocusAnchor::Row(visit.key(Source::Store, 10));
        let local = FocusAnchor::Row(visit.key(Source::Library, 10));
        let unrelated = FocusAnchor::Row(visit.key(Source::Library, 11));
        let stamp = GridFocusStamp { tab: SearchTab::All, anchor: old, slot: 0 };
        let mut friend = w19_friend(10);
        friend.name = "Alpha".into();
        let shortcut = ShortcutRow { key: Id::new(10u32), name: "Alpha".into(),
            running: false, custom_cover: None };
        let typed = [
            (0, unrelated),
            (1, UnifiedCard::Shortcut(&shortcut).retained_grid_anchor(&visit, 1).unwrap()),
            (2, UnifiedCard::Friend(&friend).retained_grid_anchor(&visit, 2).unwrap()),
        ];
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "alpha", 2, typed), None);
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "alpha", 2, [(0, local)]), Some(local));
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "alpha", 2, [(24, local)]), Some(local));
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "alpha", 2, []), None);
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "beta", 2, [(0, local)]), None);
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "alpha", 3, [(0, local)]), None);
        let mut other_owner = owner.clone();
        other_owner.account += 1;
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &other_owner, "alpha", 2, [(0, local)]), None);
        let reverse = GridFocusStamp { anchor: local, ..stamp };
        assert_eq!(promoted_all_library_anchor(reverse, &visit, &owner, "alpha", 2, [(0, old)]), None);
        assert_eq!(grid_focus_change(Some(stamp), SearchTab::All, Some(top_search_id()), [(0, local)]),
            GridFocusChange::Unchanged);
        visit.scope = Scope::Store;
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "alpha", 2, [(0, local)]), None);
        visit.sync_session((1, 1));
        assert!(visit.sync_session((2, 1)));
        visit.sync(owner.clone(), "alpha", 2, 1, false);
        let current = FocusAnchor::Row(visit.key(Source::Library, 10));
        assert_eq!(promoted_all_library_anchor(stamp, &visit, &owner, "alpha", 2, [(0, current)]), None);
    }

    pub(super) fn w19_friend_visit(account: u64) -> (Visit, Owner) {
        let owner = Owner {
            account, language: "english", country: None, online: true,
            demo: false, store_allowed: true,
        };
        let mut visit = Visit::default();
        visit.sync(owner.clone(), "same", 1, 1, false);
        (visit, owner)
    }

    #[test]
    fn w19_friend_search_back_reveals_exact_cross_row_target_not_equal_name() {
        let id = 0x1_0000_0123_u64;
        let (mut visit, owner) = w19_friend_visit(42);
        let target = w19_friend(id);
        let namesake = w19_friend(0x2_0000_0123);
        let prior = FocusAnchor::Friend { key: visit.friend_key(id).unwrap(), slot: 1 };
        let target_id = focus_id(prior);
        visit.remember_focus(prior);
        let mut bp = BigPicture::default();
        bp.open(Page::Search, 1.0);
        bp.focus.current = Some(target_id);
        bp.open(Page::Chat(ChatTarget::Friend(id)), 2.0);
        bp.back(3.0);
        assert!(bp.page() == Page::Search);
        assert_eq!(bp.focus.current, Some(target_id));
        assert_eq!(visit.sync(owner, "same", 1, 3, true), (false, true));

        let mut cards = vec![UnifiedCard::Friend(&namesake)];
        cards.extend((1..15).map(|id| UnifiedCard::Library {
            id, title: "synthetic", source: Source::Library,
        }));
        cards.push(UnifiedCard::Friend(&target));
        let grid = re5_grid_layout(0.0, 0.0, cards.len(), 1.0);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.0, 190.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            assert_eq!(reconcile_friend_grid(&mut bp, &visit, &cards), FriendGridUpdate::Reveal);
            let rect = grid.cards[15].container;
            let hit = bp.focus.item(ui, target_id, rect, clip, Place::Page);
            assert!(hit.focused && !hit.activated && bp.focus.moved);
            let (primed, _) = bp.focus.focused().unwrap();
            assert_eq!(primed, rect);
            let sc = bp.scroller("page");
            sc.reveal(primed.top(), primed.bottom(), clip.height(), 20.0);
            assert!(sc.target > 0.0);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w19_friend_search_removed_anchor_falls_back_without_consuming_a_as_open() {
        let (mut visit, _) = w19_friend_visit(42);
        let old = FocusAnchor::Friend { key: visit.friend_key(70).unwrap(), slot: 7 };
        let near = w19_friend(80);
        let far = w19_friend(90);
        visit.remember_focus(old);
        let mut cards = vec![UnifiedCard::Friend(&far)];
        cards.extend((1..8).map(|id| UnifiedCard::Library {
            id, title: "synthetic", source: Source::Library,
        }));
        cards.push(UnifiedCard::Friend(&near));
        let target = FocusAnchor::Friend { key: visit.friend_key(near.steam_id).unwrap(), slot: 8 };
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            bp.focus.current = Some(focus_id(old));
            bp.focus.begin(ui, None, true);
            assert_eq!(reconcile_friend_grid(&mut bp, &visit, &cards), FriendGridUpdate::Replaced);
            assert_eq!(bp.focus.current, Some(focus_id(target)));
            let rect = Rect::from_min_size(ui.min_rect().min, vec2(20.0, 20.0));
            assert!(!bp.focus.item(ui, focus_id(target), rect, rect, Place::Page).activated);
            bp.focus.current = Some(tab_focus_id(SearchTab::Friends));
            assert_eq!(reconcile_friend_grid(&mut bp, &visit, &cards), FriendGridUpdate::Unchanged);
            assert_eq!(bp.focus.current, Some(tab_focus_id(SearchTab::Friends)));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w19_friend_search_pointer_release_from_previous_owner_cannot_open_same_id() {
        let (mut visit, owner) = w19_friend_visit(42);
        let id = 0x1_0000_0123;
        let prior = FocusAnchor::Friend { key: visit.friend_key(id).unwrap(), slot: 7 };
        let initial = focus_id(prior);
        let switched = Owner { account: 43, ..owner };
        let mut focus = BigPicture::default().focus;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 300.0));
        let rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(100.0, 70.0));
        let at = rect.center();
        let click = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (tick, events) in [vec![], vec![egui::Event::PointerMoved(at), click(true)],
            vec![click(false)], vec![click(true)], vec![click(false)]].into_iter().enumerate()
        {
            if tick == 2 {
                visit.sync(switched.clone(), "same", 1, 1, false);
            }
            let anchor = FocusAnchor::Friend { key: visit.friend_key(id).unwrap(), slot: 7 };
            assert_eq!(focus_id(anchor) == initial, tick < 2);
            let input = egui::RawInput {
                events, screen_rect: Some(screen), time: Some(1.0 + tick as f64 * 0.025),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                focus.begin(ui, None, false);
                let hit = focus.item(ui, focus_id(anchor), rect, rect, Place::Page);
                assert_eq!(hit.activated, tick == 4,
                    "only a new scoped press/release may activate the current contact");
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_friend_projection_large_non_friend_tabs_and_real_outgoing_only() {
        let mut state = client::State::default();
        for id in 1..=1000u64 {
            state.friends.insert(id, model::Relationship::Friend);
            state.personas.insert(id, model::Persona {
                steam_id: id, name: format!("Fixture {id:04}"),
                game_name: (id <= 250).then(|| "Target game".into()),
                ..Default::default()
            });
        }
        state.friends.insert(2000, model::Relationship::Blocked);
        state.personas.insert(2000, model::Persona { steam_id: 2000,
            name: "Target blocked".into(), ..Default::default() });
        let matches = search_friend_selection(&state, "target", false);
        assert_eq!(matches.ids.len(), 250);
        assert_eq!(matches.distinct, 250);
        let mut built = 0;
        for _ in 0..120 {
            for tab in [SearchTab::Library, SearchTab::Store, SearchTab::Tools, SearchTab::Hidden] {
                let rows = matches.paint_for(tab, |id| { built += 1; id });
                assert!(rows.is_empty());
            }
        }
        assert_eq!(built, 0);
        for (old, next, outgoing, expected) in [
            (SearchTab::Friends, SearchTab::Library, true, 250),
            (SearchTab::Friends, SearchTab::Library, false, 0),
            (SearchTab::Library, SearchTab::Friends, true, 0),
            (SearchTab::Library, SearchTab::Friends, false, 250),
            (SearchTab::All, SearchTab::Store, true, 250),
            (SearchTab::All, SearchTab::Store, false, 0),
        ] {
            let mut calls = 0;
            let painted = friend_body_tab(old, next, outgoing);
            let rows = matches.paint_for(painted, |id| { calls += 1; id });
            assert_eq!(calls, expected);
            if expected != 0 { assert_eq!(rows, matches.ids); } else { assert!(rows.is_empty()); }
        }
        let store = [store::Item { app_id: 1, name: "Target".into(), header: String::new(),
            large: None, price: Default::default(), windows: false }];
        let all = AllProjection::collect_without_friends(None, &[], &store);
        let count = all.display_count_with_friends(Some(1), true, matches.distinct);
        let hits = matches.paint_for(SearchTab::All, |id| friend_search_hit(&state, id, true));
        let all = all.with_friends(&hits);
        // SteamID 1 and AppID 1 are independent identity domains.
        assert_eq!(count, Some(251));
        assert_eq!(all.display_count(Some(1), true), count);
        assert!(matches!(all.cards[0], UnifiedCard::Friend(_)));
        assert!(matches!(all.cards[250], UnifiedCard::Store(_)));
    }

    #[test]
    fn w52_friend_projection_alias_rank_live_fields_and_unknown_persona() {
        let mut state = client::State::default();
        state.friends.extend((11..=14).map(|id| (id, model::Relationship::Friend)));
        for (id, name, alias, game) in [
            (11, "Alpha", "", ""),
            (12, "Unrelated", "Alpha", ""),
            (13, "Another", "", "Alpha Arena"),
        ] {
            state.personas.insert(id, model::Persona { steam_id: id, name: name.into(),
                nickname: Some(alias.into()), game_name: (!game.is_empty()).then(|| game.into()),
                ..Default::default() });
        }
        let reference = |state: &client::State, query: &str| {
            let q = library_search::Query::new(query);
            let mut old: Vec<_> = state.friend_list().into_iter().filter(|fr| {
                q.matches(&fr.display_name()) || q.matches(&fr.name)
                    || fr.nickname.as_deref().is_some_and(|name| q.matches(name))
                    || fr.game_name.as_deref().is_some_and(|name| !name.is_empty() && q.matches(name))
            }).collect();
            old.sort_by(|a, b| crate::bigpicture::search_rank::cmp_normalized(&a.display_name(), &b.display_name())
                .then_with(|| a.display_name().cmp(&b.display_name())).then_with(|| a.steam_id.cmp(&b.steam_id)));
            let names: Vec<_> = old.iter().map(model::Persona::display_name).collect();
            let rows: Vec<_> = old.iter().zip(&names).map(|(fr, name)| (name.as_str(),
                friend_aliases(Some(fr)).into_iter().flatten().collect(), false)).collect();
            crate::bigpicture::search_rank::ranked_admitted_indices(query, &rows).into_iter()
                .map(|i| old[i].steam_id).collect::<Vec<_>>()
        };
        let first = search_friend_selection(&state, "Alpha", false);
        assert_eq!(first.ids, reference(&state, "Alpha"));
        assert_eq!(first.ids.len(), 3);
        assert_eq!(search_friend_selection(&state, "14", false).ids, [14]);
        let idle = search_friend_selection(&state, "", true);
        assert_eq!(idle.ids, state.friend_list().iter().map(|fr| fr.steam_id).collect::<Vec<_>>());
        assert!(search_friend_selection(&state, " ", false).ids.is_empty());

        let old = first.paint_for(SearchTab::Friends, |id| friend_search_hit(&state, id, false));
        assert!(old.iter().all(|fr| fr.rank_aliases.is_empty()));
        let persona = state.personas.get_mut(&13).unwrap();
        persona.game_name = Some("Alpha Other".into());
        persona.state = model::PersonaState::Online;
        persona.avatar_hash = Some("0123456789012345678901234567890123456789".into());
        let new = search_friend_selection(&state, "Alpha", false);
        assert_eq!(new.ids, reference(&state, "Alpha"));
        assert_eq!(new.ids.len(), first.ids.len());
        assert_ne!(new.motion, first.motion); // same count/ID, changed rank input
        let drawn = new.paint_for(SearchTab::All, |id| friend_search_hit(&state, id, true));
        let friend = drawn.iter().find(|fr| fr.steam_id == 13).unwrap();
        assert!(friend.rank_aliases.iter().any(|x| x == "Alpha Other"));
        assert_ne!(friend.avatar_url, old.iter().find(|fr| fr.steam_id == 13).unwrap().avatar_url);
        assert_eq!(friend.accent, ssv::STEAM_FRIEND_IN_GAME);
        let placeholder = friend_search_hit(&state, 14, false);
        assert_eq!(placeholder.name, "14");
        assert!(search_friend_selection(&state, "no match", false).ids.is_empty());
        assert_eq!(search_friend_selection(&state, "Alpha", false).ids, new.ids);
        assert_eq!(search_friend_selection(&state, "Alpha", false).motion, new.motion);

        // Search admits terms across the same current identity only.
        let persona = state.personas.get_mut(&12).unwrap();
        persona.name = "Beta".into();
        assert_eq!(search_friend_selection(&state, "Alpha Beta", false).ids, [12]);
        state.personas.get_mut(&12).unwrap().nickname = None;
        assert!(search_friend_selection(&state, "Alpha Beta", false).ids.is_empty());
    }

    #[test]
    fn w52_friend_projection_exact_live_owner_and_unknown_empty() {
        // Reserved non-public synthetic identities (no live accounts or fixture exposure).
        let owner = 0x7f10_0001_0000_000b;
        let peer = 0x7f10_0001_0000_0063;

        // Non-debug test builds intentionally hide desktop_chat_restore_fixture;
        // exercise the real production roster gate against synthetic reducer states
        // on both debug and non-debug builds without depending on the debug-only fixture.
        let mut state = client::State::default();
        let (_, who) = w19_friend_visit(owner);
        let login_session = |state: &mut client::State, steam_id: u64, account: &str, epoch: u64| {
            state.apply(&client::Event::LoggedIn { steam_id, account: account.into() });
            state.apply(&client::Event::LaunchEpoch { owner: steam_id, epoch });
            state.apply(&client::Event::Link(client::Link::Online));
        };

        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &who, "", true).is_none());
        assert!(current_friend_selection(&state, &Owner { account: 0, ..who.clone() }, "", true).is_none());

        login_session(&mut state, owner, "synthetic", 7);
        assert!(!state.friend_request_roster_ready());
        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &who, "", true).is_none());
        assert!(current_friend_selection(&state, &who, "Synthetic", false).is_none());

        // Raw Event::Friends updates the underlying projection inputs, but never
        // supplies the typed FriendRequestRoster witness required for admission.
        state.personas.insert(
            peer,
            model::Persona {
                steam_id: peer,
                name: "Synthetic Peer".into(),
                state: model::PersonaState::Online,
                ..Default::default()
            },
        );
        state.apply(&client::Event::Friends(vec![(peer, model::Relationship::Friend)]));
        assert_eq!(search_friend_selection(&state, "", true).ids, [peer]);
        assert_eq!(search_friend_selection(&state, "Synthetic", false).ids, [peer]);
        assert!(!state.friend_request_roster_ready());
        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &who, "", true).is_none());
        assert!(current_friend_selection(&state, &who, "Synthetic", false).is_none());

        for raw in [
            vec![],
            vec![(peer, model::Relationship::Blocked)],
            vec![(peer, model::Relationship::Ignored)],
            vec![(peer, model::Relationship::RequestRecipient)],
            vec![(peer, model::Relationship::RequestInitiator)],
            vec![(peer, model::Relationship::Friend)],
        ] {
            state.apply(&client::Event::Friends(raw));
            assert!(!state.friend_request_roster_ready());
            assert!(current_friend_selection(&state, &who, "", true).is_none());
            assert!(current_friend_selection(&state, &who, "Synthetic", false).is_none());
            assert!(current_friend_selection(&state, &Owner { demo: true, ..who.clone() }, "", true).is_none());
            assert!(current_friend_selection(&state, &Owner { account: owner + 1, ..who.clone() }, "", true).is_none());
        }

        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &who, "", true).is_none());
        state.apply(&client::Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 3 }));
        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &who, "", true).is_none());

        login_session(&mut state, owner, "synthetic", 8);
        state.apply(&client::Event::Friends(vec![(peer, model::Relationship::Friend)]));
        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &who, "", true).is_none());

        login_session(&mut state, owner, "demo", 9);
        state.apply(&client::Event::Friends(vec![(peer, model::Relationship::Friend)]));
        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &who, "", true).is_none());

        let (_, other) = w19_friend_visit(owner + 1);
        login_session(&mut state, owner + 1, "synthetic-other", 10);
        assert!(current_friend_selection(&state, &who, "", true).is_none());
        assert!(current_friend_selection(&state, &other, "", true).is_none());

        state.apply(&client::Event::LoggedOut { reason: "synthetic".into() });
        assert!(!friends_source_ready(&state));
        assert!(current_friend_selection(&state, &other, "", true).is_none());

        #[cfg(debug_assertions)]
        {
            // Debug builds additionally replay the closed actor trace to verify
            // positive projection once Event::FriendRequestRoster attests the roster.
            use client::session::desktop_chat_restore_fixture::replay_search_roster;

            let mut seen = Vec::new();
            replay_search_roster(|stage, state| {
                let (_, who) = w19_friend_visit(state.steam_id);
                let current = current_friend_selection(state, &who, "", true);
                match stage {
                    "empty-typed" | "removed-typed" => {
                        assert!(current.unwrap().ids.is_empty(), "{stage}");
                        seen.push(stage);
                    }
                    "added-typed" | "reconnect-typed" => {
                        let actual = current.unwrap();
                        let peer = *state.friends.keys().next().expect("one synthetic peer");
                        assert_eq!(actual.ids, [peer], "{stage}");
                        seen.push(stage);
                    }
                    _ => assert!(current.is_none(), "{stage}"),
                }
                assert!(current_friend_selection(state, &Owner { demo: true, ..who.clone() }, "", true).is_none());
                assert!(current_friend_selection(state, &Owner { account: 43, ..who }, "", true).is_none());
            });
            assert_eq!(seen, ["empty-typed", "added-typed", "reconnect-typed", "removed-typed"]);
        }
    }

    #[test]
    fn re3_friends_search_matches_real_state_personas() {
        let mut state = client::State::default();
        state.friends.insert(101, model::Relationship::Friend);
        state.friends.insert(102, model::Relationship::Friend);
        state.friends.insert(103, model::Relationship::Blocked);
        state.personas.insert(
            101,
            model::Persona {
                steam_id: 101,
                name: "Gordon Freeman".into(),
                state: model::PersonaState::Online,
                game_app_id: Some(220),
                game_name: Some("Half-Life 2".into()),
                ..Default::default()
            },
        );
        state.personas.insert(
            102,
            model::Persona {
                steam_id: 102,
                name: "Alyx Vance".into(),
                state: model::PersonaState::Offline,
                ..Default::default()
            },
        );
        state.personas.insert(
            103,
            model::Persona {
                steam_id: 103,
                name: "Gordon Blocked".into(),
                state: model::PersonaState::Online,
                ..Default::default()
            },
        );

        let hits = search_friends(&state, "gordon");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].steam_id, 101);
        assert_eq!(hits[0].accent, ssv::STEAM_FRIEND_IN_GAME);

        let by_game = search_friends(&state, "half-life");
        assert_eq!(by_game.len(), 1);
        assert_eq!(by_game[0].steam_id, 101);

        assert!(search_friends(&state, "   ").is_empty());
    }

    #[test]
    fn w53_search_sparse_window_retains_offscreen_friend_anchor_across_scroll_and_late_store() {
        let (mut visit, _owner) = w19_friend_visit(42);
        let target_steam = 0x1_0000_0555_u64;
        let namesake_steam = 0x2_0000_0555_u64;
        let target_friend = w19_friend(target_steam);
        let namesake_friend = w19_friend(namesake_steam);

        let mut cards: Vec<UnifiedCard<'_>> = (1..=60)
            .map(|id| UnifiedCard::Library { id, title: "synthetic", source: Source::Library })
            .collect();
        cards.push(UnifiedCard::Friend(&target_friend));
        cards.push(UnifiedCard::Friend(&namesake_friend));
        cards.extend((62..=100).map(|id| UnifiedCard::Library {
            id,
            title: "synthetic",
            source: Source::Library,
        }));

        let target_key = visit.friend_key(target_steam).unwrap();
        let initial_anchor = FocusAnchor::Friend { key: target_key, slot: 60 };
        let target_id = focus_id(initial_anchor);
        visit.remember_focus(initial_anchor);

        let mut bp = BigPicture::default();
        bp.open(Page::Search, 1.0);
        bp.focus.current = Some(target_id);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(38.0, 96.0), vec2(1277.5, 300.0));
        let grid = SearchGridMetrics::reference(38.0, 104.0, 1.0);
        let visible = grid.visible_slots(cards.len(), clip);
        assert!(!visible.contains(&60), "deep friend starts outside visible window");

        // Opening the page has not painted its logical opener yet. The
        // recovery frame requests a reveal, not a direction or activation.
        let target_rect = grid.card(60).container;
        let mut cold = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, Some(crate::bigpicture::focus::Dir::Right), true);
            let update = reconcile_friend_grid(&mut bp, &visit, &cards);
            let hit = bp.focus.item(ui, target_id, target_rect, clip, Place::Page);
            cold = Some((update, bp.focus.moved, hit.focused, hit.activated, bp.focus.current));
        });
        textures.finish(&mut out);
        assert_eq!(cold, Some((FriendGridUpdate::Unchanged, true, true, false, Some(target_id))));

        // Model the host revealing the opener. A logical registration while
        // clipped does not satisfy the live visible registration fence.
        let reveal_clip = clip.translate(vec2(0.0, target_rect.top() - clip.top() - 8.0));
        let mut revealed = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(reveal_clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            let hit = bp.focus.item(ui, target_id, target_rect, reveal_clip, Place::Page);
            revealed = Some((hit.focused, hit.activated, bp.focus.current));
        });
        textures.finish(&mut out);
        assert_eq!(revealed, Some((true, false, Some(target_id))));

        // Frame 1: scroll away from the now-registered opener without input.
        // The friend has no painted_grid_focus, so use retained identity.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            assert_eq!(reconcile_friend_grid(&mut bp, &visit, &cards), FriendGridUpdate::Unchanged);
            assert!(!bp.focus.moved);
            let anchor = search_grid_anchor(
                &cards,
                &visit,
                SearchTab::All,
                &SearchTab::ALL,
                None,
                visible.clone(),
                true,
                bp.focus.current,
                false,
            );
            assert_eq!(anchor, Some(60));
            let slots = search_grid_slots(cards.len(), visible.clone(), true, anchor);
            assert!(slots.contains(&60) && slots.len() <= 70, "sparse upper bound: {}", slots.len());
            let mut actual = None;
            for &slot in &slots {
                if let Some(card_anchor) = cards[slot].retained_grid_anchor(&visit, slot) {
                    let fid = focus_id(card_anchor);
                    let _ = bp.focus.item(ui, fid, grid.card(slot).container, clip, Place::Page);
                    if bp.focus.current == Some(fid) {
                        actual = Some(card_anchor);
                    }
                }
            }
            assert_eq!(actual, Some(initial_anchor));
            assert_eq!(visit.reconcile_focus(actual, true), None);
            assert_eq!(bp.focus.current, Some(target_id));
            assert_eq!(visit.focus_anchor(), Some(initial_anchor));
        });
        textures.finish(&mut out);

        // Frame 2: late Store results insert ahead of the friend, moving it
        // from slot 60 to slot 68 while a namesake occupies slot 67.
        let late_store: Vec<store::Item> = (1000..1008)
            .map(|app_id| store::Item {
                app_id,
                name: format!("Late Store {app_id}"),
                header: String::new(),
                large: None,
                price: Default::default(),
                windows: false,
            })
            .collect();
        let mut shifted_cards: Vec<UnifiedCard<'_>> = (1..=59)
            .map(|id| UnifiedCard::Library { id, title: "synthetic", source: Source::Library })
            .collect();
        shifted_cards.extend(late_store.iter().map(UnifiedCard::Store));
        shifted_cards.push(UnifiedCard::Friend(&namesake_friend)); // slot 67
        shifted_cards.push(UnifiedCard::Friend(&target_friend));   // slot 68
        shifted_cards.extend((62..=100).map(|id| UnifiedCard::Library {
            id,
            title: "synthetic",
            source: Source::Library,
        }));
        let shifted_visible = grid.visible_slots(shifted_cards.len(), clip);
        assert!(!shifted_visible.contains(&68));

        let moved_anchor = FocusAnchor::Friend { key: target_key, slot: 68 };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            // Even before allow_full_scan, FocusAnchor::Friend falls back to
            // exact steam_id identity scan when the cached slot shifted.
            assert_eq!(
                search_grid_anchor(
                    &shifted_cards,
                    &visit,
                    SearchTab::All,
                    &SearchTab::ALL,
                    None,
                    shifted_visible.clone(),
                    true,
                    bp.focus.current,
                    false,
                ),
                Some(68),
            );
            assert_eq!(reconcile_friend_grid(&mut bp, &visit, &shifted_cards), FriendGridUpdate::Reveal);
            assert!(bp.focus.moved, "a real live slot change requests exactly this reveal");
            let slots = search_grid_slots(shifted_cards.len(), shifted_visible.clone(), true, Some(68));
            assert!(slots.contains(&68) && slots.len() <= 70, "sparse upper bound: {}", slots.len());
            let mut actual = None;
            for &slot in &slots {
                if let Some(card_anchor) = shifted_cards[slot].retained_grid_anchor(&visit, slot) {
                    let fid = focus_id(card_anchor);
                    let _ = bp.focus.item(ui, fid, grid.card(slot).container, clip, Place::Page);
                    if bp.focus.current == Some(fid) {
                        actual = Some(card_anchor);
                    }
                }
            }
            assert_eq!(actual, Some(moved_anchor));
            assert_eq!(visit.reconcile_focus(actual, true), None);
            assert_eq!(visit.focus_anchor(), Some(moved_anchor));
            assert_eq!(bp.focus.current, Some(target_id));
        });
        textures.finish(&mut out);

        // Frame 3: next smooth-scroll frame uses O(1) fast path at slot 68.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            assert_eq!(reconcile_friend_grid(&mut bp, &visit, &shifted_cards), FriendGridUpdate::Unchanged);
            assert!(!bp.focus.moved);
            let anchor = search_grid_anchor(
                &shifted_cards,
                &visit,
                SearchTab::All,
                &SearchTab::ALL,
                None,
                shifted_visible.clone(),
                true,
                bp.focus.current,
                false,
            );
            assert_eq!(anchor, Some(68));
            let slots = search_grid_slots(shifted_cards.len(), shifted_visible.clone(), true, anchor);
            assert!(slots.contains(&68) && slots.len() <= 70);
            let mut actual = None;
            for &slot in &slots {
                if let Some(card_anchor) = shifted_cards[slot].retained_grid_anchor(&visit, slot) {
                    let fid = focus_id(card_anchor);
                    let _ = bp.focus.item(ui, fid, grid.card(slot).container, clip, Place::Page);
                    if bp.focus.current == Some(fid) {
                        actual = Some(card_anchor);
                    }
                }
            }
            assert_eq!(actual, Some(moved_anchor));
            assert_eq!(visit.reconcile_focus(actual, true), None);
            assert_eq!(bp.focus.current, Some(target_id));
        });
        textures.finish(&mut out);

        // Frame 4: if all friends disappear, focus cleanly retires to the tab.
        let no_friends: Vec<UnifiedCard<'_>> = (1..=80)
            .map(|id| UnifiedCard::Library { id, title: "synthetic", source: Source::Library })
            .collect();
        let no_friend_visible = grid.visible_slots(no_friends.len(), clip);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            assert_eq!(reconcile_friend_grid(&mut bp, &visit, &no_friends), FriendGridUpdate::Unchanged);
            assert_eq!(
                search_grid_anchor(
                    &no_friends,
                    &visit,
                    SearchTab::All,
                    &SearchTab::ALL,
                    None,
                    no_friend_visible.clone(),
                    true,
                    bp.focus.current,
                    false,
                ),
                None,
            );
            assert!(visit.reconcile_focus(None, true).is_some());
            assert_eq!(visit.focus_anchor(), None);
            assert_eq!(visit.reconcile_focus(None, true), None, "retirement is not replayed");
        });
        textures.finish(&mut out);
    }
}

#[cfg(test)]
mod search_idle_count_tests {
    use super::*;

    #[test]
    fn idle_library_and_tools_use_owned_visible_loaded_rows() {
        let mut state = client::State::default();
        state.steam_id = 7;
        let local = local::LocalState::default();
        let proof = LibraryVisibility::new(7, 1, [22].into_iter().collect());
        assert_eq!(count_idle_library(&state, &local, &proof), None);

        state.apps = Some(
            [(11, "game"), (22, "tool"), (33, "dlc"), (44, "tool")]
                .into_iter()
                .map(|(app_id, kind)| {
                    let mut app = model::OwnedApp::default();
                    app.app_id = app_id;
                    app.kind = kind.into();
                    (app_id, app)
                })
                .collect(),
        );
        assert_eq!(
            count_idle_library(&state, &local, &proof),
            Some(IdleLibraryCounts { games: 1, tools: 1 }),
        );
        state.steam_id = 8;
        assert_eq!(count_idle_library(&state, &local, &proof), None);
        state.apps = Some(Default::default());
        assert_eq!(
            count_idle_library(&state, &local, &LibraryVisibility::new(8, 2, Default::default())),
            Some(IdleLibraryCounts::default()),
        );
    }

    #[test]
    fn idle_friends_count_only_loaded_accepted_current_account_relationships() {
        // Non-debug test builds intentionally hide desktop_chat_restore_fixture;
        // exercise the real production idle count gate against synthetic reducer
        // states on both debug and non-debug builds without depending on the debug-only fixture.
        let mut state = client::State::default();
        assert_eq!(count_idle_friends(&state), None);
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
        assert_eq!(count_idle_friends(&state), None);
        state.apply(&client::Event::Friends(vec![(22, model::Relationship::Blocked)]));
        assert_eq!(count_idle_friends(&state), None, "raw nonempty is not a receipt");

        for (raw, accepted) in [
            (vec![(11, model::Relationship::Friend), (22, model::Relationship::Blocked)], 1),
            (vec![(22, model::Relationship::Ignored), (23, model::Relationship::RequestRecipient)], 0),
            (vec![], 0),
            (vec![(11, model::Relationship::Friend)], 1),
        ] {
            state.apply(&client::Event::Friends(raw));
            assert_eq!(state.friend_count(), accepted);
            assert!(!state.friend_request_roster_ready());
            assert_eq!(count_idle_friends(&state), None);
        }

        state.apply(&client::Event::Link(client::Link::Offline));
        assert_eq!(count_idle_friends(&state), None);
        state.apply(&client::Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 3 }));
        assert_eq!(count_idle_friends(&state), None);

        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 12 });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::Friends(vec![(11, model::Relationship::Friend)]));
        assert_eq!(state.friend_count(), 1);
        assert_eq!(count_idle_friends(&state), None);

        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "fixture2".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 8, epoch: 13 });
        assert_eq!(state.friend_count(), 0);
        assert_eq!(count_idle_friends(&state), None);

        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "demo".into() });
        state.apply(&client::Event::Friends(vec![(11, model::Relationship::Friend)]));
        assert_eq!(count_idle_friends(&state), None);

        state.apply(&client::Event::LoggedOut { reason: "synthetic".into() });
        assert_eq!(count_idle_friends(&state), None);

        #[cfg(debug_assertions)]
        {
            // Debug builds additionally replay the closed actor trace to verify
            // positive idle counts once Event::FriendRequestRoster attests the roster.
            use client::session::desktop_chat_restore_fixture::replay_search_roster;

            let mut seen = Vec::new();
            replay_search_roster(|stage, state| {
                let count = match stage {
                    "empty-typed" | "removed-typed" => Some(0),
                    "added-typed" | "reconnect-typed" => Some(1),
                    _ => None,
                };
                assert_eq!(count_idle_friends(state), count, "{stage}");
                if count.is_some() {
                    seen.push(stage);
                }
            });
            assert_eq!(seen, ["empty-typed", "added-typed", "reconnect-typed", "removed-typed"]);
        }
    }

    #[test]
    fn m29r_search_partial_library_categories_never_certify_zero() {
        let mut visit = Visit::default();
        let mut ext = SearchTabExt::default();
        // Same producer inputs, partition and header functions as the
        // native entry. The two positive rows have different IDs/titles.
        let game = (11, String::from("Caf\u{e9}"), true);
        let tool = (22, String::from("Espa\u{f1}ol"), true);
        for (revision, rows, expected) in [
            (1, Projection::Partial(Arc::new(vec![game.clone()]), PartialStatus::Loading),
                [Some(1), Some(1), Some(0), None, None]),
            (2, Projection::Partial(Arc::new(vec![tool.clone()]), PartialStatus::Offline),
                [Some(1), None, Some(0), None, Some(1)]),
            (3, Projection::Ready(Arc::new(vec![game.clone()])),
                [Some(1), Some(1), Some(0), None, Some(0)]),
            (4, Projection::Ready(Arc::new(vec![tool.clone()])),
                [Some(1), Some(0), Some(0), None, Some(1)]),
            (5, Projection::Empty, [None, Some(0), Some(0), None, Some(0)]),
        ] {
            let key = LibraryPartitionKey::new(&visit, 42, 7, revision,
                matches!(&rows, Projection::Ready(_) | Projection::Empty));
            let partition = ext.current_library_partition(key, &rows, |id, _| id == 22);
            let (all_local, games, tools) = filtered_library_counts(&rows, partition.as_deref());
            visit.set_source_count(Source::Library, all_local);
            ext.library_games_count = merge_library_count(games, Some(0));
            ext.tools_count = tools;
            ext.friends_count = Some(0); // independent current empty roster
            let pills = search_pill_counts(false, || unreachable!(), || ext.filtered_counts(&visit, false));
            assert_eq!(pills, expected);
            let values = re5_count_text(pills);
            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French, i18n::Lang::Spanish] {
                let labels = SearchTab::ALL.map(|tab| tab.label_for_lang(lang));
                assert!(labels.iter().all(|label| !label.is_empty()));
                for scale in [1.0, 1.25, 1.5] {
                    let bounds = Rect::from_min_size(pos2(38.0 * scale, 52.0 * scale),
                        vec2(1277.5 * scale, 34.0 * scale));
                    let widths = std::array::from_fn::<_, 5, _>(|i|
                        (30.0 + 9.0 * (labels[i].chars().count() + values[i].chars().count()) as f32) * scale);
                    let rects = re5_pill_layout(bounds, widths, scale);
                    assert_eq!(rects.len(), 5);
                    assert!(rects.iter().all(|r| bounds.contains_rect(*r)));
                }
            }
            assert_eq!(values[1] == "\u{2014}", expected[1].is_none());
            assert_eq!(values[4] == "\u{2014}", expected[4].is_none());
        }
    }

    #[test]
    fn idle_search_pills_use_known_empty_store_without_reusing_filtered_counts() {
        let idle = || SearchCounts::idle(Some(5), Some(2), Some(1));
        let filtered = || SearchCounts { library: Some(1), friends: None, store: Some(2), tools: Some(0) };
        let counts = search_pill_counts(true, idle, || panic!("stale filtered results"));
        assert_eq!(counts, [Some(8), Some(5), Some(2), Some(0), Some(1)]);
        assert_eq!(re5_count_text(counts), ["8", "5", "2", "0", "1"]);
        assert_eq!(search_pill_counts(false, || panic!("idle scan during typing"), filtered),
            [Some(3), Some(1), None, Some(2), Some(0)]);
        let unknown = search_pill_counts(true, || SearchCounts::idle(None, None, None), filtered);
        assert_eq!(unknown, [None, None, None, Some(0), None]);
    }

    #[test]
    fn w52_current_store_withdrawal_replaces_pill_count_before_paint() {
        let (mut visit, who)=super::tests::w19_friend_visit(42);
        let session=(9,11);
        visit.sync_session(session);
        visit.sync(who.clone(),"fixture",1,1,false);
        let mut ext=SearchTabExt::default();
        ext.library_games_count=Some(2);
        ext.friends_count=Some(1);
        ext.tools_count=Some(0);
        for tab in SearchTab::ALL {
            visit.scope=tab.projection_scope();
            let current=visit.store_poll(&who,session,"fixture",1,"fixture",false).is_some();
            assert!(current);
            assert!(visit.update_store_response(true,&Projection::Ready(vec![1u8]),Some(19)));
            assert_eq!(search_pill_counts(false,||panic!("idle during active query"),
                ||ext.filtered_counts(&visit,current)),[Some(22),Some(2),Some(1),Some(19),Some(0)]);
            assert!(visit.update_store_response(false,&Projection::<Vec<u8>>::Unavailable,None));
            // The same pass must display the remaining verified positive
            // subtotal, not carry the retired Store answer to the header.
            assert_eq!(search_pill_counts(false,||panic!("idle during active query"),
                ||ext.filtered_counts(&visit,current)),[Some(3),Some(2),Some(1),None,Some(0)]);
            assert!(visit.fresh_store_slot());
        }
    }

    #[test]
    fn w50_search_idle_store_truth_distinguishes_no_query_from_offline() {
        let (_, mut owner) = super::tests::w19_friend_visit(42);
        let mut visit = Visit::default();
        let session = (4, 7);
        visit.sync_session(session);
        visit.sync(owner.clone(), "", 1, 1, false);
        visit.scope = Scope::Store;
        assert_eq!(SearchCounts::idle(Some(3), Some(2), Some(1)).pill_count(SearchTab::Store), Some(0));
        assert!(visit.store_poll(&owner, session, "", 1, "", false).is_none());
        assert!(visit.store_retry_key().is_none() && visit.store_more_key().is_none());
        // No provider response was requested. The online blank tab cannot
        // present that intentional idle state as unavailable or as failure.
        assert_eq!(store_access_notice(&owner, client::Link::Online), None);

        owner.online = false;
        assert_eq!(store_access_notice(&owner, client::Link::Offline), Some(t!("Offline")));
        let reconnect = client::Link::Reconnecting { attempt: 1, retry_in: 3 };
        assert_eq!(store_access_notice(&owner, reconnect), Some(t!("Reconnecting…")));
        owner.store_allowed = false;
        for link in [client::Link::Online, client::Link::Offline, reconnect] {
            assert_eq!(store_access_notice(&owner, link), Some(t!("Restricted by Family View PIN")));
        }
        owner.online = true;
        owner.store_allowed = true;
        owner.account = 0;
        assert_eq!(store_access_notice(&owner, client::Link::Online), Some(t!("Store unavailable")));

        // Only a real nonblank empty projection uses the official result
        // label; changing an idle or rejected visit must not poll or enable
        // an old Store action.
        owner.account = 42;
        visit.sync(owner.clone(), "fixture", 2, 1, false);
        assert_eq!(visit.store_poll(&owner, session, "fixture", 2, "fixture", false), Some(true));
        visit.observe_store(true, &Projection::<Vec<store::Item>>::Empty);
        assert!(visit.store_retry_key().is_none() && visit.store_more_key().is_none());
        assert_eq!(empty_store_results_label(),
            i18n::steam_loc_or("#Search_NoResults", t!("No results")));
    }

    #[test]
    fn m28z_search_physical_clear_retires_keyboard_hint_in_all_five_tabs() {
        let (mut visit, who) = super::tests::w19_friend_visit(42);
        let mut ext = SearchTabExt::default();
        for (i, tab) in SearchTab::ALL.into_iter().enumerate() {
            let epoch = (i as u64 + 1) * 10;
            visit.sync(who.clone(), "typed", epoch, 1, false);
            ext.tab = tab;
            visit.scope = tab.projection_scope();
            let old = match tab {
                SearchTab::Friends => FocusAnchor::Friend { key: visit.friend_key(123).unwrap(), slot: 2 },
                SearchTab::Store => FocusAnchor::Row(visit.key(Source::Store, 99)),
                _ => FocusAnchor::Row(visit.key(Source::Library, 99)),
            };
            visit.remember_focus(old);
            assert!(visit.editor_result().is_some());
            assert_eq!(ext.observe_keyboard_for_visit(true, true, true, &visit, "typed"), None);
            assert!(ext.keyboard_result.is_some());
            // The host clear is visible before Visit::sync; close may instead
            // arrive later while covered. Neither path may recover old focus.
            assert_eq!(ext.observe_keyboard_for_visit(true, false, true, &visit, ""), None);
            assert!(ext.keyboard_result.is_none());
            visit.sync(who.clone(), "", epoch + 1, 1, false);
            assert_eq!(ext.observe_keyboard_for_visit(false, false, true, &visit, ""), None);
            assert_eq!(ext.observe_keyboard_for_visit(false, true, true, &visit, ""), Some(None));
            assert_eq!(ext.observe_keyboard_for_visit(false, true, true, &visit, ""), None);
            assert!(visit.focus_anchor().is_none());
            // Back into an empty view cannot recover a previous generation.
            assert!(!visit.current(visit.key(Source::Store, 99), &who, "", epoch + 1));
        }
    }

    #[test]
    fn w44_search_five_tabs_clear_rapid_edit_and_back_keep_current_input_fenced() {
        let (mut visit, who) = super::tests::w19_friend_visit(42);
        let session = (9, 11);
        visit.sync_session(session);
        visit.sync(who.clone(), "alpha", 1, 1, false);
        let mut ext = SearchTabExt::default();
        // All five official tabs share the same input revision, not cached
        // result counts. Tools and Library deliberately share a projection scope.
        for (i, tab) in SearchTab::ALL.into_iter().enumerate() {
            ext.tab = tab;
            visit.scope = tab.projection_scope();
            let frame = i as u64 * 4 + 10;
            let old_epoch = frame - 1;
            visit.sync(who.clone(), "alpha", old_epoch, 1, false);
            let old = visit.key(if tab == SearchTab::Store { Source::Store } else { Source::Library }, 99);
            let old_friend = visit.friend_key(123);
            visit.store_polled();
            visit.set_source_count(Source::Store, Some(21));
            ext.library_games_count = Some(2);
            ext.friends_count = Some(3);
            ext.tools_count = Some(4);
            // Even the preceding verified Store total is not current during
            // an IME fence or an unmatched submission.
            assert_eq!(ext.filtered_counts(&visit, false).store, None);
            assert_eq!(ext.filtered_counts(&visit, true).store, Some(21));
            let (changed, back) = visit.sync(who.clone(), "", frame, 1, false);
            assert!(changed && !back);
            ext.clear_counts();
            assert!(ext.transition_in_frame(frame, changed));
            assert!(ext.transition_in_frame(frame, false));
            assert_eq!(ext.tab, tab);
            assert_eq!(visit.scope, tab.projection_scope());
            assert!(!visit.current(old, &who, "", frame));
            if let Some(key) = old_friend { assert!(!visit.friend_current(key, &who, "", frame)); }
            assert!(visit.store_poll(&who, session, "", frame, "alpha", false).is_none());
            assert_eq!(SearchTab::visible("", 0), &SearchTab::ALL);
            assert!(!ext.transition_in_frame(frame + 1, false));
            // Rapidly replace the text; old Store response/input must not open.
            let (changed, _) = visit.sync(who.clone(), "beta", frame + 2, 1, false);
            assert!(ext.transition_in_frame(frame + 2, changed));
            assert!(visit.store_poll(&who, session, "beta", frame + 2, "alpha", false).is_none());
            assert_eq!(visit.store_poll(&who, session, "beta", frame + 2, "beta", false), Some(true));
            // The fixture now admits a fresh response; no old row is treated
            // as the current beta result merely because its app ID matches.
            visit.observe_store(true, &Projection::Ready(vec![99u32]));
            visit.set_source_count(Source::Store, Some(1));
            let key = match tab {
                SearchTab::Friends => FocusAnchor::Friend { key: visit.friend_key(123).unwrap(), slot: 8 },
                SearchTab::Store => FocusAnchor::Row(visit.key(Source::Store, 99)),
                _ => FocusAnchor::Row(visit.key(Source::Library, 99)),
            };
            visit.remember_focus(key);
            let (changed, back) = visit.sync(who.clone(), "beta", frame + 2, 2, true);
            assert!(!changed && back);
            assert!(ext.transition_in_frame(frame + 3, back));
            assert!(ext.transition_in_frame(frame + 3, false));
            assert_eq!(visit.focus_anchor(), Some(key));
            assert_eq!(visit.scope, tab.projection_scope());
            let mut bp = BigPicture::default();
            bp.focus.current = None;
            bp.scroller("page").pos = 123.0;
            bp.scroller("page").target = 123.0;
            restore_search_result_focus(&mut bp, &visit);
            assert_eq!(bp.focus.current, Some(focus_id(key)));
            assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (123.0, 123.0));
            assert!(!ext.transition_in_frame(frame + 4, false));
            // A new forward visit is distinct from the preceding Back.
            visit.sync(who.clone(), "beta", frame + 2, 1, false);
        }
    }

    #[test]
    fn library_search_idle_uses_account_sort_as_not_recent_while_typed_search_still_ranks() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.apps = Some([(8, "Portal", "game"), (5, "Portal Test", "game"),
            (3, "Portal Tools", "tool"), (17, "Hide me", "game"), (13, "aa", "game")]
            .into_iter().map(|(app_id, name, kind)| (app_id, model::OwnedApp {
                app_id, name: name.into(), kind: kind.into(), ..Default::default()
            })).collect());
        state.apply(&client::Event::PlayerGames { steam_id: 7, result: Ok(vec![
            model::PlayerGame { app_id: 8, playtime_minutes: 999, last_played: Some(999), ..Default::default() },
        ]) });
        let envelope = serde_json::json!([
            ["8", {"key":"8","timestamp":1,"value":"{\"sa\":\"ZZ\"}"}],
            ["5", {"key":"5","timestamp":1,"value":"{\"sa\":\" aa \"}"}],
            ["3", {"key":"3","timestamp":1,"value":"{\"sa\":\"ＡＡ\"}"}],
            ["13", {"key":"13","timestamp":1,"is_deleted":true,"value":"{\"sa\":\"Z\"}"}],
            ["22", {"key":"23","timestamp":1,"value":"{\"sa\":\"not ours\"}"}]
        ]);
        let overrides = parse_sort_overrides(&serde_json::to_vec(&envelope).unwrap()).unwrap();
        assert_eq!(overrides.len(), 3);
        let local = local::LocalState::default();
        let proof = LibraryVisibility::new(7, 1, [17].into_iter().collect());
        let rows = idle_rows(&state, &local, &proof, None, &overrides).unwrap();
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [3, 5, 13, 8]);
        assert!(is_tool_app(&state, rows[0].0, &rows[0].1));
        assert!(idle_rows(&state, &local, &LibraryVisibility::new(9, 1, Default::default()), None, &overrides).is_none());
        let mut typed: Vec<_> = rows.iter().filter(|r| r.1.contains("Portal")).cloned().collect();
        library_search::rank_filtered_entries("portal", &mut typed, |r| (r.0, r.1.as_str(), r.2, 0));
        assert_eq!(typed[0].0, 8, "typed exact match beats the idle override");
        let cache = sort_cache_path(&std::env::temp_dir(), 7).unwrap();
        assert!(cache.ends_with("userdata/7/config/cloud-storage-namespace-3.json"));
    }

    #[test]
    fn w52_sort_failed_same_stamp_backs_off_keeps_last_good_and_recovers() {
        use std::{cell::RefCell, collections::VecDeque, sync::mpsc, time::{Duration, Instant, SystemTime}};

        let identity = SortIdentity {
            account: 7, session: (4, 9), path: "synthetic-sort".into(),
        };
        let start = Instant::now();
        let t = |sec| start + Duration::from_secs(sec);
        let good = (11, SystemTime::UNIX_EPOCH);
        let changed = (7, SystemTime::UNIX_EPOCH);
        let jobs = RefCell::new(VecDeque::new());
        let launch = |request: SortRequest| {
            let (tx, rx) = mpsc::channel();
            jobs.borrow_mut().push_back((request, tx));
            Ok(rx)
        };
        let take = || jobs.borrow_mut().pop_front().expect("one new sort job");
        let mut cache = CachedSteamSort::default();
        cache.select(Some(identity), Some((1, 1)));

        assert!(parse_sort_overrides(b"[]").unwrap().is_empty());
        assert!(parse_sort_overrides(b"[").is_none());
        assert!(parse_sort_overrides(b"{}").is_none());
        assert!(parse_sort_overrides(br#"[["8",{"key":"8","value":"{"}]]"#).is_none());
        cache.tick(t(0), &launch);
        let (req, reply) = take();
        assert_eq!(req.reuse_stamp, None);
        reply.send(SortObservation::Ready(good, SortOverrides::from([(8, "ZZ".into())]))).unwrap();
        cache.tick(t(0), &launch);
        assert_eq!(cache.stamp, Some(good));
        let last_good = Arc::clone(&cache.overrides);
        assert_eq!(idle_sort_key(8, "Display", None, &last_good), "ZZ");

        cache.tick(t(2), &launch);
        let (req, reply) = take();
        assert_eq!(req.reuse_stamp, Some(good));
        // The changed stamped file was unreadable or truncated; don't cache it as empty.
        reply.send(SortObservation::Failed).unwrap();
        assert_eq!(cache.tick(t(2), &launch), Some(Duration::from_secs(2)));
        assert!(Arc::ptr_eq(&cache.overrides, &last_good));
        cache.tick(t(3), &launch);
        assert!(jobs.borrow().is_empty());

        cache.tick(t(4), &launch);
        let (req, reply) = take();
        assert_eq!(req.reuse_stamp, None, "a failure must not permit a stamp-only hit");
        reply.send(SortObservation::Failed).unwrap();
        assert_eq!(cache.tick(t(4), &launch), Some(Duration::from_secs(4)));
        cache.tick(t(7), &launch);
        assert!(jobs.borrow().is_empty());
        assert!(Arc::ptr_eq(&cache.overrides, &last_good));

        cache.tick(t(8), &launch);
        let (req, reply) = take();
        assert_eq!(req.reuse_stamp, None);
        // A successful retry may have the exact stamp observed on the failed attempt.
        reply.send(SortObservation::Ready(changed, parse_sort_overrides(b"[]").unwrap())).unwrap();
        assert_eq!(cache.tick(t(8), &launch), Some(SORT_POLL_INTERVAL));
        assert_eq!(cache.stamp, Some(changed));
        assert!(cache.overrides.is_empty());
        cache.tick(t(10), &launch);
        let (req, reply) = take();
        assert_eq!(req.reuse_stamp, Some(changed), "valid empty behaves like a success");
        reply.send(SortObservation::Missing).unwrap();
        cache.tick(t(10), &launch);
        assert_eq!(cache.stamp, None, "missing isn't a stamped empty file");
        cache.tick(t(12), &launch);
        let (req, _) = take();
        assert_eq!(req.reuse_stamp, None, "reappearance at the old stamp must be read");
    }

    #[test]
    fn w52_sort_single_flight_discards_late_visit_and_scope_receipts() {
        use std::{cell::RefCell, collections::VecDeque, sync::mpsc, time::{Duration, Instant, SystemTime}};

        let a = SortIdentity { account: 7, session: (4, 9), path: "synthetic-a".into() };
        let b = SortIdentity { account: 8, session: (5, 9), path: "synthetic-b".into() };
        let jobs = RefCell::new(VecDeque::new());
        let start = Instant::now();
        let launch = |request: SortRequest| {
            let (tx, rx) = mpsc::channel();
            jobs.borrow_mut().push_back((request, tx));
            Ok(rx)
        };
        let take = || jobs.borrow_mut().pop_front().expect("one new sort job");
        let stamp = (9, SystemTime::UNIX_EPOCH);
        let mut cache = CachedSteamSort::default();
        cache.select(Some(a.clone()), Some((1, 4)));
        cache.tick(start, &launch);
        let (old, delayed) = take();

        // Simulate a slow disk without sleeping: nothing arrives for 120 draws.
        // A typed visit, Back, and A -> B -> A cannot create a second reader.
        for frame in 1..=120 {
            assert_eq!(cache.tick(start + Duration::from_millis(frame), &launch), Some(SORT_RECEIPT_POLL));
            assert_eq!(idle_sort_key(8, "Display", None, &cache.overrides), "Display");
        }
        cache.select(Some(a.clone()), None);
        assert_eq!(cache.tick(start, &launch), None, "departed visit does not schedule repaint");
        cache.select(Some(b), Some((2, 1)));
        cache.tick(start, &launch);
        cache.select(Some(a.clone()), Some((1, 4)));
        cache.tick(start, &launch);
        assert!(jobs.borrow().is_empty(), "one outstanding read across all scopes");

        delayed.send(SortObservation::Ready(stamp, SortOverrides::from([(8, "Old".into())]))).unwrap();
        cache.tick(start, &launch);
        assert!(cache.overrides.is_empty(), "old A cannot overwrite new A");
        let (fresh, reply) = take();
        assert_eq!(fresh.ticket.identity, a);
        assert_ne!(fresh.ticket.visit_generation, old.ticket.visit_generation);
        assert_ne!(fresh.ticket.request_generation, old.ticket.request_generation);
        reply.send(SortObservation::Ready(stamp, SortOverrides::from([(8, "New".into())]))).unwrap();
        cache.tick(start, &launch);
        assert_eq!(idle_sort_key(8, "Display", None, &cache.overrides), "New");

        cache.select(Some(a.clone()), Some((3, 2)));
        assert_eq!(idle_sort_key(8, "Display", None, &cache.overrides), "New",
            "last accepted same-account/session/path order remains usable during a new visit");
        for identity in [
            SortIdentity { account: 8, ..a.clone() },
            SortIdentity { session: (4, 10), ..a.clone() },
            SortIdentity { path: "synthetic-other-root".into(), ..a.clone() },
        ] {
            cache.select(Some(identity), Some((3, 2)));
            assert!(cache.overrides.is_empty(), "no reuse across account, session or path");
            cache.select(Some(a.clone()), Some((3, 2)));
            cache.tick(start, &launch);
            let (_, reply) = take();
            reply.send(SortObservation::Ready(stamp, SortOverrides::from([(8, "New".into())]))).unwrap();
            cache.tick(start, &launch);
        }
        cache.select(None, None);
        assert!(cache.overrides.is_empty(), "revoked authority retires previously accepted names");
        assert_eq!(cache.tick(start, &launch), None);
    }

    #[test]
    fn w50_blank_search_uses_local_sort_revision_without_rescanning_or_polling_steam() {
        use std::{cell::Cell, time::{Duration, Instant, SystemTime}};
        let owner: SteamId = 76561197960265735;
        let other: SteamId = owner + 1;
        let mut state = client::State::default();
        state.steam_id = owner;
        state.apps = Some([(8, "Portal", "game"), (5, "Beta", "game"),
            (3, "Alpha Tool", "tool"), (17, "Hidden", "game"), (19, "DLC", "dlc")]
            .into_iter().map(|(app_id, name, kind)| (app_id, model::OwnedApp {
                app_id, name: name.into(), kind: kind.into(), ..Default::default()
            })).collect());
        let local = local::LocalState::default();
        let visibility = LibraryVisibility::new(owner, 1, [17].into_iter().collect());
        let synthetic_names = SortOverrides::from([(8, "ZZ".into()), (5, "ZZZ".into())]);
        // A synthetic path is passed only to mock stat/read closures. This
        // test does not touch any Steam/root/cache or real user directory.
        let path = std::path::PathBuf::from("synthetic-namespace-3");
        let stats = Cell::new(0);
        let reads = Cell::new(0);
        let builds = Cell::new(0);
        let sort_cache = std::cell::RefCell::new(CachedSteamSort::default());
        let mut prefs = crate::app::Prefs::default();
        let start = Instant::now();
        let observed_stamp = (42, SystemTime::UNIX_EPOCH);
        let project = |previous: Option<&CachedIdleRows>, prefs: &crate::app::Prefs,
            session: (u64, u64), now: Instant, present: bool, authority: Option<SteamId>|
        {
            let key = IdleRowsKey { visibility: visibility.clone(), revisions: (1, 1, 1),
                session, local_sort_revision: authority.map(|owner| prefs.bp_library_sort_revision(owner)) };
            let previous = previous.filter(|old| old.matching_session(&key));
            let identity = authority.map(|account| SortIdentity { account, session, path: path.clone() });
            let mut cache = sort_cache.borrow_mut();
            cache.select(identity, authority.map(|_| (1, 1)));
            let launch = |request: SortRequest| {
                assert_eq!(request.ticket.identity.path, path);
                stats.set(stats.get() + 1);
                let observed = if !present {
                    SortObservation::Missing
                } else if request.reuse_stamp == Some(observed_stamp) {
                    SortObservation::Unchanged
                } else {
                    reads.set(reads.get() + 1);
                    SortObservation::Ready(observed_stamp, synthetic_names.clone())
                };
                let (tx, rx) = std::sync::mpsc::channel();
                tx.send(observed).unwrap();
                Ok(rx)
            };
            cache.tick(now, &launch);
            cache.tick(now, &launch);
            let steam = Arc::clone(&cache.overrides);
            CachedIdleRows::reconcile(previous, key.clone(), steam, |steam_names| {
                builds.set(builds.get()+1);
                idle_rows(&state, &local, &key.visibility,
                    authority.and_then(|owner| prefs.bp_library_sort_names(owner)), steam_names)
            }).unwrap()
        };
        let ids = |v: &CachedIdleRows| v.rows.iter().map(|r| r.0).collect::<Vec<_>>();
        let session = (10, 20);
        let cold = project(None, &prefs, session, start, true, Some(owner));
        assert_eq!(ids(&cold), [3, 8, 5]);
        assert_eq!((stats.get(), reads.get(), builds.get()), (1, 1, 1));
        for frame in 1..=120 {
            let hot = project(Some(&cold), &prefs, session, start+Duration::from_millis(frame), true, Some(owner));
            assert!(Arc::ptr_eq(&hot.rows, &cold.rows));
        }
        assert_eq!((stats.get(), reads.get(), builds.get()), (1, 1, 1));

        // Another account's local name cannot affect this preview, including
        // the same AppID. Local names never replace displayed titles.
        assert!(prefs.set_bp_library_sort_as(other, 8, "AA"));
        let unaffected = project(Some(&cold), &prefs, session, start+Duration::from_millis(130), true, Some(owner));
        assert!(Arc::ptr_eq(&unaffected.rows, &cold.rows));
        assert!(prefs.set_bp_library_sort_as(owner, 8, "AA"));
        let edited = project(Some(&unaffected), &prefs, session, start+Duration::from_millis(140), true, Some(owner));
        assert_eq!(ids(&edited), [8, 3, 5]);
        assert_eq!(edited.rows[0].1, "Portal");
        assert!(!Arc::ptr_eq(&edited.rows, &cold.rows));
        assert!(Arc::ptr_eq(&edited.steam_names, &cold.steam_names));
        assert_eq!((stats.get(), reads.get(), builds.get()), (1, 1, 2));
        assert!(!prefs.set_bp_library_sort_as(owner, 8, "AA"));
        let unchanged = project(Some(&edited), &prefs, session, start+Duration::from_millis(150), true, Some(owner));
        assert!(Arc::ptr_eq(&unchanged.rows, &edited.rows));

        // A same-length edit, then clearing the last local entry, both
        // rebuild immediately without filesystem I/O, and fall back to sa.
        assert!(prefs.set_bp_library_sort_as(owner, 8, "YY"));
        let renamed = project(Some(&unchanged), &prefs, session, start+Duration::from_millis(160), true, Some(owner));
        assert_eq!(ids(&renamed), [3, 8, 5]);
        assert!(!Arc::ptr_eq(&renamed.rows, &unchanged.rows));
        assert!(prefs.set_bp_library_sort_as(owner, 8, ""));
        let cleared = project(Some(&renamed), &prefs, session, start+Duration::from_millis(170), true, Some(owner));
        assert_eq!(ids(&cleared), ids(&cold));
        assert_eq!(idle_sort_key(8, "Portal", prefs.bp_library_sort_names(owner),
            &cleared.steam_names), "ZZ");
        assert!(!Arc::ptr_eq(&cleared.rows, &renamed.rows));
        assert_eq!((stats.get(), reads.get(), builds.get()), (1, 1, 4));

        // Actual Steam stamp polling remains 2s; deletion drops only the
        // sa override and restores display name. Test uses no actual file.
        let poll = project(Some(&cleared), &prefs, session, start+Duration::from_secs(2), false, Some(owner));
        assert_eq!(ids(&poll), [3, 5, 8]);
        assert!(!Arc::ptr_eq(&poll.rows, &cleared.rows));
        assert!(poll.steam_names.is_empty());
        assert_eq!(idle_sort_key(8, "Portal", prefs.bp_library_sort_names(owner),
            &poll.steam_names), "Portal");
        assert_eq!((stats.get(), reads.get(), builds.get()), (2, 1, 5));

        let other_session = project(Some(&poll), &prefs, (11, 20), start+Duration::from_secs(2), false, Some(owner));
        assert!(!Arc::ptr_eq(&other_session.rows, &poll.rows));
        assert_eq!((stats.get(), reads.get(), builds.get()), (3, 1, 6));
        let wrong_owner = IdleRowsKey { visibility: LibraryVisibility::new(other, 1, Default::default()),
            ..other_session.key.clone() };
        assert!(!other_session.matching_session(&wrong_owner));

        // Original typed matcher ranks actual titles only, not override text.
        let mut typed: Vec<_> = edited.rows.iter().filter(|r| r.1.contains("Portal")).cloned().collect();
        library_search::rank_filtered_entries("portal", &mut typed, |r| (r.0, r.1.as_str(), r.2, 0));
        assert_eq!(typed.iter().map(|r| r.0).collect::<Vec<_>>(), [8]);
        assert!(!edited.rows.iter().any(|r| r.1 == "AA"));

        // State::Connecting retains the previous ID/catalog while the
        // authenticated phase is gone. Use the same actual viewer guard as
        // the ordinary Library, even when the session/revision has not
        // changed visibly. No old owner Sort As, no read-only sa disk read.
        let mut auth = client::State::default();
        auth.phase = client::state::Phase::LoggedIn;
        auth.steam_id = owner;
        auth.account = "synthetic".into();
        auth.apps = Some(Default::default());
        let authority = idle_sort_authority(&auth, false, false, owner);
        assert_eq!(authority, Some(owner));
        assert_eq!(idle_sort_authority(&auth, false, false, other), None);
        assert_eq!(idle_sort_authority(&auth, true, false, owner), None);
        assert_eq!(idle_sort_authority(&auth, false, true, owner), None);
        assert!(prefs.set_bp_library_sort_as(owner, 8, "AA"));
        let signed = project(None, &prefs, session, start, true, authority);
        assert_eq!(ids(&signed), [8, 3, 5]);
        auth.apply(&client::Event::Connecting);
        assert_eq!(auth.steam_id, owner);
        assert!(auth.apps.is_some());
        let revoked = idle_sort_authority(&auth, false, false, owner);
        assert_eq!(revoked, None);
        let before_io = (stats.get(), reads.get());
        let fallback = project(Some(&signed), &prefs, session, start, true, revoked);
        assert_eq!(ids(&fallback), [3, 5, 8]);
        assert_eq!(fallback.key.local_sort_revision, None);
        assert!(sort_cache.borrow().identity.is_none() && fallback.steam_names.is_empty());
        assert!(!Arc::ptr_eq(&fallback.rows, &signed.rows));
        assert_eq!((stats.get(), reads.get()), before_io);
        // No new authority is fabricated; after an actual LoggedIn event,
        // the still-current owner's local ordering may be observed again.
        auth.apply(&client::Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
        let authority = idle_sort_authority(&auth, false, false, owner);
        assert_eq!(authority, Some(owner));
        let restored = project(Some(&fallback), &prefs, session, start, true, authority);
        assert_eq!(ids(&restored), [8, 3, 5]);
        assert!(!Arc::ptr_eq(&restored.rows, &fallback.rows));
    }

    #[test]
    fn library_search_store_more_boundaries_use_total_and_actual_store_route_with_current_query() {
        let query = "search:tunic & 雪";
        let owner = Owner { account: 7, language: "english", country: Some("us".into()), online: true,
            demo: false, store_allowed: true };
        let mut visit = Visit::default();
        visit.sync(owner.clone(), query, 1.0_f64.to_bits(), 1, false);
        visit.observe_store(true, &Projection::<()>::Loading);
        for total in [None, Some(18), Some(19), Some(54)] {
            visit.set_source_count(Source::Store, total);
            for tab in SearchTab::WITH_HIDDEN {
                visit.scope = tab.projection_scope();
                let mut cards = Vec::new();
                append_store_more(&mut cards, tab, &visit);
                let expected = matches!(tab, SearchTab::All | SearchTab::Store) && total.is_some_and(|n| n >= 19);
                assert_eq!(cards.len(), usize::from(expected), "{tab:?} total={total:?}");
                if expected { assert!(matches!(cards.as_slice(), [UnifiedCard::GoToStore(_)])); }
            }
        }
        visit.scope = Scope::All;
        let key = visit.store_more_key().unwrap();
        let mut bp = BigPicture::default();
        bp.open(Page::Search, 1.0);
        bp.search_osk_open = false;
        bp.query = format!("  {query}  ");
        bp.submitted = query.into();
        bp.query_changed = 2.0;
        assert!(!open_store_more(&mut bp, &mut visit, key, &owner, 3.0), "stale edit");
        bp.query_changed = 1.0;
        let mut denied = owner.clone(); denied.store_allowed = false;
        assert!(!open_store_more(&mut bp, &mut visit, key, &denied, 3.0), "PIN restriction");
        bp.embedded = Some(("store".into(), Some(format!("search:{query}"))));
        assert!(open_store_more(&mut bp, &mut visit, key, &owner, 3.0));
        assert!(bp.embedded.is_none(), "returning to the same term must forward again");
        let Page::Embedded(page, arg) = bp.page() else { panic!("expected native Store search destination") };
        // Use precisely the registry callback that the real embedded page drives.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut registry = extensions::Registry::default();
        registry.register(Store::new(rt.handle().clone(), egui::Context::default()));
        registry.navigate(&page, arg.as_deref());
        let state = client::State::default();
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut actions = Vec::new();
        let env = extensions::Env { state: &state, local: &local, theme: &theme, zoom: 1.0, client: &client, actions: &mut actions };
        assert_eq!(registry.with_ext::<Store,_>("store", env, |s,_| s.current_search_query().map(str::to_owned)).flatten().as_deref(), Some(query));
        visit.sync(owner, "", 3, 1, false);
        visit.store_polled();
        visit.set_source_count(Source::Store, Some(54));
        assert!(visit.store_more_key().is_none());
    }

    #[test]
    fn library_search_stage_waits_until_every_visible_suggestion_is_classified() {
        use crate::bigpicture::qa_state::SearchStoreStage as Stage;
        let item = |app_id| store::Item { app_id, name: "Title".into(), header: String::new(),
            large: None, price: Default::default(), windows: false };
        let page = || Some(Ok(store::query::SearchPage { items: vec![item(1),item(2)], store_total: Some(54), ..Default::default() }));
        for (classification, expected) in [
            ([None,None], Stage::Loading), ([Some(true),None], Stage::Loading),
            ([Some(true),Some(false)], Stage::Ready), ([Some(false),Some(false)], Stage::Ready),
        ] {
            let (rows, total) = counted_store_projection(page(), |id| classification[(id-1) as usize]);
            assert_eq!(total, Some(54));
            assert_eq!(projected_store_stage(false, &rows), expected);
        }
        assert_eq!(projected_store_stage(true, &Projection::<()>::Loading), Stage::LocaleWait);
        assert_eq!(projected_store_stage(false, &Projection::<()>::Error("offline".into())), Stage::Failed);
    }

    #[test]
    fn typed_search_count_is_current_server_total_not_rendered_page_size() {
        let item = store::Item {
            app_id: 42, name: "Test game".into(), header: String::new(), large: None,
            price: store::Price::default(), windows: false,
        };
        let page = |total| store::query::SearchPage {
            items: vec![item.clone()], store_total: total, ..Default::default()
        };
        let (rows, total) = counted_store_projection(Some(Ok(page(Some(81)))), |_| Some(true));
        assert!(matches!(rows, Projection::Ready(items) if items.len() == 1));
        assert_eq!(total, Some(81));
        let counts = SearchCounts { library: Some(2), friends: Some(0), store: total, tools: Some(0) };
        assert_eq!(re5_count_text(SearchTab::ALL.map(|tab| counts.pill_count(tab))), ["83","2","0","81","0"]);
        // The server count remains available while exact row classification is pending.
        let (rows, total) = counted_store_projection(Some(Ok(page(Some(81)))), |_| None);
        assert!(matches!(rows, Projection::Loading));
        assert_eq!(total, Some(81));
        // Missing metadata, pending network, and actual failure never invent a zero.
        assert_eq!(counted_store_projection(Some(Ok(page(None))), |_| Some(true)).1, None);
        assert_eq!(counted_store_projection(None, |_| Some(true)).1, None);
        assert_eq!(counted_store_projection(Some(Err("offline".into())), |_| Some(true)).1, None);
        let empty = store::query::SearchPage { store_total: Some(0), ..Default::default() };
        let (rows, total) = counted_store_projection(Some(Ok(empty)), |_| Some(true));
        assert!(matches!(rows, Projection::Empty));
        assert_eq!(total, Some(0));
    }
}

#[cfg(test)]
mod re5_search_geometry_tests {
    use super::*;
    // The IME/cover regressions share the existing real search Visit fixture.
    use super::tests::w19_friend_visit;

    #[test]
    fn m48h_search_title_and_hit_use_the_same_visible_card_after_text_scale_reflow() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        let title = "Synthetic station flight private relay ".repeat(6);
        let hit_id = Id::unique("m48h-synthetic-result");
        let mut prior_h = 0.0;
        for pct in [100, 115, 125, 142, 150] {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
            let mut expected = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(screen);
                let grid = SearchGridMetrics::measured(&p, 38.0, 104.0, 1.0);
                assert!(grid.caption_h >= prior_h);
                prior_h = grid.caption_h;
                let card = grid.card(0);
                let adjacent = grid.card(1);
                assert!(card.container.contains_rect(card.art_rect));
                assert!(card.container.right() < adjacent.container.left());
                let partial = Rect::from_min_max(screen.min,
                    pos2(screen.right(), card.art_rect.center().y + 12.0));
                let clip = search_result_clip(screen, partial, screen, None);
                ui.set_clip_rect(clip);
                let hit = ui.interact(card.container, hit_id, egui::Sense::click());
                assert_eq!(hit.interact_rect, card.container.intersect(clip));
                assert!(hit.interact_rect.contains(card.art_rect.center()));
                assert!(!hit.interact_rect.contains(card.caption_rect.center()));
                assert!(!hit.interact_rect.contains(adjacent.art_rect.center()));

                let p = ui.painter().with_clip_rect(clip);
                re5_paint_art_title(&p, card.art_rect, &title, 1.0);
                expected = Some((card.art_rect.shrink(8.0).intersect(clip), hit.interact_rect));
            });
            textures.with_frame(&mut out, |_, output| {
                let (title_clip, hit_box) = expected.unwrap();
                let (shape, clip) = output.shapes.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(shape) if shape.galley.job.text == title.trim() =>
                        Some((shape, entry.clip_rect)),
                    _ => None,
                }).expect("the actual title paint survives clipping");
                assert_eq!(clip, title_clip, "text scale {pct}");
                assert!(hit_box.contains_rect(clip));
                let font_size = shape.galley.job.sections[0].format.font_id.size;
                assert!((font_size - 14.0 * f32::from(pct) / 100.0).abs() < 0.01);
                assert!(shape.galley.elided && shape.galley.rows.len() == 2);
                assert!(shape.visual_bounding_rect().intersect(clip).is_positive());
            });
        }
        assert!(prior_h > 22.0, "larger text must grow the live caption and hit extent");
    }

    #[test]
    fn re5_search_exact_css_grid_and_tabs() {
        for s in [0.5, 1.0, 1.42, 2.0] {
            let grid = re5_grid_layout(38.0*s, 104.0*s, 15, s);
            for (i,x) in [38.0,222.0,406.5,590.5,775.0,959.0,1143.5].into_iter().enumerate() {
                assert!((grid.cards[i].art_rect.left()/s-x).abs()<0.01);
                assert!((grid.cards[i].art_rect.width()/s-172.0).abs()<0.01);
                assert!((grid.cards[i].art_rect.height()/s-80.5).abs()<0.01);
                assert!((grid.cards[i].caption_rect.height()/s-22.0).abs()<0.01);
                assert!((grid.cards[i].caption_rect.top()/s-190.5).abs()<0.01);
            }
            assert!((grid.cards[7].art_rect.top()/s-244.0).abs()<0.01);
            let bounds=Rect::from_min_size(pos2(38.0*s,52.0*s),vec2(1277.5*s,34.0*s));
            let pills=re5_pill_layout(bounds,[95.0*s;5],s);
            assert!((pills[0].top()/s-52.0).abs()<0.01);
            assert!((pills[4].bottom()/s-86.0).abs()<0.01);
            assert!(((pills[0].left()+pills[4].right())/2.0-bounds.center().x).abs()<0.01);
        }
    }

    #[test]
    fn w41_five_long_tabs_and_trailing_zero_stay_inside_the_hit_clip_at_100_to_150_percent() {
        for s in [1.0, 1.25, 1.5] {
            let bounds = Rect::from_min_size(pos2(38.23 * s, 52.0 * s), vec2(1277.5 * s, 34.0 * s));
            let widths = [290.25 * s, 451.9 * s, 510.32 * s, 318.08 * s, 202.82 * s];
            let pills = re5_pill_layout(bounds, widths, s);
            assert_eq!(pills.len(), 5);
            assert!(pills.iter().all(|rect| rect.is_positive() && bounds.contains_rect(*rect)));
            assert!(pills.windows(2).all(|pair| pair[0].right() < pair[1].left()));
            assert_eq!(&re5_count_text([Some(0); 5])[4], "0");
            let grid = re5_grid_layout(bounds.left(), bounds.bottom() + 18.0 * s, 7, s);
            let last = grid.cards.last().unwrap().container;
            let footer_top = 702.0 * s;
            let clip = Rect::from_min_max(bounds.left_top(), pos2(bounds.right(), footer_top));
            assert!(clip.contains_rect(last));
        }
    }

    #[test]
    fn w52_search_scaled_long_tab_ink_wraps_and_moves_actual_first_row_below_shared_band() {
        for scale in [1.0,1.25,1.5] {
            let ctx=search_paint_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(680.0*scale,900.0*scale));
            let bounds=Rect::from_min_size(pos2(20.0*scale,52.0*scale),vec2(640.0*scale,34.0*scale));
            let labels=["All matching categories in this search","Library applications installed or available",
                "Friends with an exceptionally long display category","Store applications and product pages",
                "Tools and utilities in this collection"].map(str::to_owned);
            let counts=(1..=5).map(|n|(10000+n).to_string()).collect::<Vec<_>>();
            let mut band=None;
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui| {
                let p=ui.painter();
                let widths=|labels:&[String]|labels.iter().zip(&counts).map(|(label,count)|
                    paint::text_width(p,label,w::font_bold(12.0*scale))
                    +paint::text_width(p,count,w::font_bold(12.0*scale))+30.0*scale).collect::<Vec<_>>();
                let ordinary=["All","Library","Friends","Store","Tools"].map(str::to_owned);
                // Ordinary official layout at the same viewport width is
                // still the original 34 CSS tab band if the labels fit.
                let normal=Rect::from_min_size(bounds.min,vec2(1277.5*scale,34.0*scale));
                assert_eq!(re5_measured_pills(p,normal,widths(&ordinary),&ordinary,&counts,scale).0,normal);
                let (measured,rects)=re5_measured_pills(p,bounds,widths(&labels),&labels,&counts,scale);
                assert!(measured.height()>34.0*scale);
                assert!(rects.iter().all(|r|r.is_positive()&&measured.contains_rect(*r)));
                assert!(rects.windows(2).all(|r|r[0].right()<r[1].left()));
                let grid=re5_grid_layout(measured.left(),measured.bottom()+18.0*scale,7,scale);
                assert!(grid.cards[0].container.top()>measured.bottom());
                for(i,r)in rects.iter().copied().enumerate(){
                    re5_paint_pill(p,r,&labels[i],&counts[i],i==1,i==3,scale);
                }
                band=Some(rects);
            });
            textures.with_frame(&mut output, |_, output| {
                let rects=band.unwrap();
                for (i,rect) in rects.into_iter().enumerate(){
                    let ink=|wanted:&str|output.shapes.iter().find_map(|shape|match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text==wanted=>{
                            assert!(!t.galley.elided,"full label or count, not a clipped ellipsis");
                            let ink=t.visual_bounding_rect();
                            assert!(rect.expand(0.5).contains_rect(ink));
                            assert!(shape.clip_rect.expand(0.5).contains_rect(ink));
                            Some(ink)
                        },_=>None
                    }).expect("actual tab text painted");
                    let label_ink=ink(&labels[i]);
                    let count_ink=ink(&counts[i]);
                    assert!(label_ink.bottom()<count_ink.top()||label_ink.right()<count_ink.left(),
                        "label and true count cannot overlap");
                }
            });
        }
    }

    #[test]
    fn w53_search_committed_text_reflows_and_limits_live_grid_registration() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        let pills = Rect::from_min_size(pos2(38.0, 52.0), vec2(1277.5, 34.0));
        let labels = [
            "Toutes les applications installées ou disponibles",
            "Résultats de la bibliothèque et raccourcis installés",
            "Доступные друзья и результаты поиска",
            "Pages et applications du magasin",
            "Outils, utilitaires et fonctionnalités supplémentaires",
        ].map(str::to_owned);
        let counts = ["12000+", "10052", "1100", "848", "27"].map(str::to_owned);
        let caption = "État de la licence locale";
        let notice = "Les résultats n'ont pas encore de preuve actuelle.";
        let count = 12_000;
        let mut observed = Vec::new();

        // The same real Context, viewport, DPR and geometry scale; only
        // Accessibility's committed text value changes across these frames.
        for text_pct in [100, 150] {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                let font = w::font_bold(12.0 * search_text_scale(p, 1.0));
                let widths: Vec<_> = labels.iter().zip(&counts).map(|(label,count)|
                    paint::text_width(p, label, font.clone())
                        + paint::text_width(p, count, font.clone()) + 30.0).collect();
                let (band, rects) = re5_measured_pills(p, pills, widths, &labels, &counts, 1.0);
                for (slot, rect) in rects.iter().copied().enumerate() {
                    re5_paint_pill(p, rect, &labels[slot], &counts[slot], slot == 0, false, 1.0);
                }
                let grid = SearchGridMetrics::measured(p, pills.left(), band.bottom() + 18.0, 1.0);
                let card = grid.card(0);
                assert!(card.container.top() > band.bottom());
                assert!(grid.card(7).container.top() > card.container.bottom());
                re5_paint_status(p, &card, Some(SearchStatusIcon::Library), caption, false, 1.0);
                let used = paint_search_notice(p, 38.0, 438.0, 1.0, card.container.bottom()+12.0, notice, false);
                assert!(used >= 34.0);
                observed.push((band, card.art_rect, card.caption_rect, grid.bottom(count)));

                let anchor = 10_185;
                let clip = Rect::from_min_size(pos2(38.0, 96.0), vec2(1277.5, 300.0));
                let head = search_grid_slots(count, grid.visible_slots(count, clip), true, Some(anchor));
                assert!(head.len() <= 70, "not a full-grid pass: {}", head.len());
                for retained in [0, anchor - 7, anchor, anchor + 7] {
                    assert!(head.contains(&retained));
                }

                let tail = SearchGridMetrics { top: clip.bottom() - grid.bottom(count) + grid.top, ..grid };
                let considered = search_grid_slots(count, tail.visible_slots(count, clip), true, Some(count - 1));
                assert!(considered.contains(&(count - 1)) && considered.len() <= 70);
                let osk_clip = Rect::from_min_size(clip.min, vec2(clip.width(), 85.0));
                let paint_only = search_grid_slots(count, tail.visible_slots(count, osk_clip), false, Some(anchor));
                assert!(!paint_only.contains(&anchor) && paint_only.len() < considered.len());
                assert!((tail.bottom(count) - clip.bottom()).abs() < 0.1);
            });
            textures.with_frame(&mut frame, |_, output| {
                let font_size = |literal: &str| output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text == literal =>
                        t.galley.job.sections.first().map(|s| s.format.font_id.size),
                    _ => None
                }).expect("real visible layout text");
                assert_eq!(font_size(&labels[1]), 12.0 * f32::from(text_pct) / 100.0);
                assert_eq!(font_size(caption), 12.0 * f32::from(text_pct) / 100.0);
                assert_eq!(font_size(notice), 16.0 * f32::from(text_pct) / 100.0);
            });
        }
        assert!(observed[1].0.height() > observed[0].0.height());
        assert_eq!(observed[1].1.size(), observed[0].1.size(), "no cover enlargement");
        assert!(observed[1].2.height() > observed[0].2.height());
        assert!(observed[1].3 > observed[0].3, "full scroll extent moves with real caption stride");

        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(70.0, 24.0));
        let prior = SearchCardPaint { frame: 4, visit: 1, tab: SearchTab::All, clip: rect,
            scale: 1.42f32.to_bits(), text_pct: 100, pad_tap: None, cards: Vec::new() };
        let after = SearchCardPaint { frame: 5, text_pct: 150, ..prior.clone() };
        assert!(prior.viewport_changed(&after));
        assert!(!prior.continuous_with(&after), "equal rect must not accept a pre-reflow witness");
    }

    #[test]
    fn w41_five_tabs_clear_scaled_chrome_without_pinning_during_scroll() {
        let s = 1.33;
        let viewport = Rect::from_min_size(pos2(9.25, 14.5), vec2(1353.5 * s, 762.0 * s));
        for scale in [1.0, 1.25, 1.5] {
            let view = Rect::from_min_max(
                pos2(viewport.left(), viewport.top() + 40.0 * s * scale),
                pos2(viewport.right(), viewport.bottom() - 40.0 * s * scale),
            );
            let origin = re5_search_origin_y(viewport, view, view.top(), s);
            let pill_top = origin + 52.0 * s;
            if scale == 1.0 {
                assert_eq!(origin, viewport.top());
            }
            let bounds = Rect::from_min_size(
                pos2(view.left() + 38.0 * s, pill_top),
                vec2(view.width() - 76.0 * s, 34.0 * s),
            );
            let pills = re5_pill_layout(bounds, [110.0 * s; 5], s);
            assert!(pills.iter().all(|rect| view.contains_rect(*rect)));
            assert!((re5_search_origin_y(viewport, view, view.top() - 70.0, s)
                - (origin - 70.0)).abs() < 0.01);
        }
    }

    #[test]
    fn w52_search_ime_no_accidental_short_query_submission_or_offline_loss() {
        let (mut visit, owner) = w19_friend_visit(42);
        let session = (3, 7);
        visit.sync_session(session);
        let scope = SearchImeScope { visit: 1, account: 42, session, language: "schinese", edit_epoch: 2 };
        let raw = "  ab  ".to_owned();
        let query = raw.trim();
        visit.sync(owner.clone(), query, scope.edit_epoch, 1, false);
        let mut established = None;
        let mut submitted = query.to_owned(); // host Enter during uncommitted preedit
        fence_search_submission(&mut established, scope, true, query, &mut submitted);
        assert!(submitted.is_empty());
        assert_eq!(visit.store_poll(&owner, session, query, scope.edit_epoch, &submitted, false), None);
        assert_eq!(raw, "  ab  ");

        // A fresh user submit may still authorize this exact short query.
        submitted = query.to_owned();
        fence_search_submission(&mut established, scope, false, query, &mut submitted);
        fence_search_submission(&mut established, scope, true, query, &mut submitted);
        assert_eq!(&submitted, query);
        assert_eq!(visit.store_poll(&owner, session, query, scope.edit_epoch, &submitted, true), None);
        assert_eq!(visit.store_poll(&owner, session, query, scope.edit_epoch, &submitted, false), Some(true));

        // The same trimmed text after a new edit (A -> clear -> A or
        // an explicit pasting of A) has no authority from that old submit.
        let changed = SearchImeScope { edit_epoch: 3, ..scope };
        fence_search_submission(&mut established, changed, true, query, &mut submitted);
        assert!(submitted.is_empty());
        let old = visit.key(Source::Store, 7);
        let offline = Owner { online: false, ..owner };
        visit.sync(offline.clone(), query, changed.edit_epoch, 2, true);
        assert!(!visit.current(old, &offline, query, changed.edit_epoch));
        assert_eq!(visit.store_poll(&offline, session, query, changed.edit_epoch, query, false), None);
        let local = library_projection(true, false, false, || Some(vec![7]), Vec::is_empty);
        assert!(matches!(local, Projection::Partial(rows, _) if rows == vec![7]));
    }

    #[test]
    fn w52_search_ime_static_capture_retires_same_count_replaced_local_cover() {
        let (visit, _) = w19_friend_visit(42);
        let key = LibraryPartitionKey::new(&visit, 42, 1, 1, true);
        let mut ext = SearchTabExt::default();
        let old_rows: LibraryHits = Arc::new(vec![(7, "old cover".into(), true)]);
        let old = Projection::Ready(Arc::clone(&old_rows));
        let same = Projection::Ready(old_rows);
        let replacement = Projection::Ready(Arc::new(vec![(8, "new cover".into(), true)]));
        ext.current_library_partition(key, &old, |_, _| false);
        let original = ext.library_paint_generation;
        ext.current_library_partition(key, &same, |_, _| false);
        assert_eq!(ext.library_paint_generation, original);
        ext.current_library_partition(key, &replacement, |_, _| false);
        let current = ext.library_paint_generation;
        assert_ne!(original, current);
        assert_ne!(ordered_motion_witness([1_u64, 2].into_iter()), ordered_motion_witness([1_u64, 3].into_iter()));
        assert_ne!(ordered_motion_witness([1_u64, 2].into_iter()), ordered_motion_witness([2_u64, 1].into_iter()));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        for (now, tab, next, witness, kept) in [
            (1.0, SearchTab::All, Some((SearchTab::Library as u32, 1.0)), original, true),
            (1.03, SearchTab::Library, None, original, true),
            (1.05, SearchTab::Library, None, current, false),
        ] {
            let frame = egui::RawInput { screen_rect: Some(area), time: Some(now), ..Default::default() };
            let mut out = ctx.run_ui(frame, |ui| {
                let (motion, _) = BodyPaint::begin(ui, Id::new("w52-ime-live-cover"), Some(Id::new(witness)),
                    None, area, area, now, tab as u32, next, false);
                assert_eq!(motion.is_some(), kept);
                ui.painter().rect_filled(area.shrink(30.0), 0.0, Color32::GREEN);
                if let Some(motion) = motion {
                    motion.finish(ui, false);
                }
            });
            textures.finish(&mut out);
        }
    }

    fn search_paint_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font_semibold(14.0), w::font_bold(12.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn w47_long_localized_search_notice_wraps_without_overlapping_following_control() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let message = "An unavailable source has not produced a current complete response. ".repeat(5);
        for s in [1.0, 1.25, 1.5] {
            let bounds = Rect::from_min_size(pos2(38.0*s, 104.0*s), vec2(180.0*s, 700.0*s));
            let mut consumed = 0.0;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                consumed = paint_search_notice(ui.painter(), bounds.left(), bounds.right(),
                    s, bounds.top(), &message, true);
            });
            textures.with_frame(&mut out, |_, out| {
                let text = out.shapes.iter().find_map(|shape| {
                    if let egui::Shape::Text(t) = &shape.shape {
                        (t.galley.job.text == message).then_some((t, shape.clip_rect))
                    } else { None }
                }).expect("actual status text");
                assert!(text.0.galley.rows.len() > 1);
                assert!(consumed >= text.0.galley.rect.height() + 12.0*s);
                assert!(consumed > 34.0*s);
                assert!(text.1.right() <= bounds.right());
                assert!(text.0.visual_bounding_rect().bottom() < bounds.top() + consumed);
            });
        }
    }

    #[test]
    fn w47_long_missing_header_title_stays_inside_card_at_100_to_150_percent() {
        let ctx = search_paint_context();
        let title = "An exceptionally long synthetic library title ".repeat(12);
        exercise_long_missing_title(&ctx, &title);
    }

    #[test]
    fn m28z_search_long_mixed_visible_title_remains_clipped_inside_card() {
        let ctx = search_paint_context();
        let title = "Synthetic \u{661f}\u{6cb3} \u{ff21}bc \u{1f469}\u{200d}\u{1f680} e\u{301} ".repeat(20);
        exercise_long_missing_title(&ctx, &title);
    }

    fn exercise_long_missing_title(ctx: &egui::Context, title: &str) {
        let mut textures = crate::test_textures::FrameTextures::default();
        for s in [1.0, 1.25, 1.42, 1.5] {
            let art = re5_grid_layout(38.0*s, 104.0*s, 1, s).cards[0].art_rect;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                re5_paint_art_title(ui.painter(), art, title, s);
            });
            textures.with_frame(&mut out, |_, out| {
                let (paint, clip) = out.shapes.iter().find_map(|shape| {
                    if let egui::Shape::Text(text) = &shape.shape {
                        // Production deliberately trims decorative leading and
                        // trailing whitespace, as the missing-art state test also
                        // requires. Identify the exact normalized title, not a
                        // nonexistent padded Galley.
                        (text.galley.job.text == title.trim()).then_some((text, shape.clip_rect))
                    } else { None }
                }).expect("real missing header text");
                assert!(paint.galley.elided && paint.galley.rows.len() == 2);
                assert!(paint.galley.num_vertices > 0);
                let inner = art.shrink(8.0*s);
                assert_eq!(clip, inner);
                assert!(inner.expand(1.0).contains_rect(paint.visual_bounding_rect()));
            });
        }
    }

    #[test]
    fn w52_search_ime_long_literal_and_empty_pills_across_five_scales() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let literal = format!(" \u{661f}\u{6cb3}{}e\u{301} ", " Very long English search text".repeat(30));
        let scope = SearchImeScope { visit: 1, account: 42, session: (3, 7), language: "schinese", edit_epoch: 1 };
        for pct in [100, 115, 125, 142, 150] {
            let s = pct as f32 / 100.0;
            let mut ime = SearchIme::default();
            let mut bp = BigPicture::default();
            let mut frame = vec![egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "xing he".into(), active_range_chars: None,
            })];
            let (text, fenced) = ime.take(scope, 1, true, &mut frame);
            assert!(text.is_empty() && fenced && bp.query.is_empty());
            frame.push(egui::Event::Ime(egui::ImeEvent::Commit(literal.clone())));
            let (text, fenced) = ime.take(scope, 2, true, &mut frame);
            assert!(fenced);
            assert!(crate::bigpicture::osk::insert_text_at_caret(&mut bp.osk, &mut bp.query, &text, None, false));
            assert_eq!(bp.query, literal);
            assert!(!library_search::Query::new(bp.query.trim()).matches("Unrelated game"));
            let tabs = SearchTab::visible(bp.query.trim(), 0);
            assert_eq!(tabs, &SearchTab::ALL);
            assert_eq!(SearchTab::All.shoulder(false, true, tabs), Some(SearchTab::Library));
            assert_eq!(SearchTab::Library.shoulder(true, false, tabs), Some(SearchTab::All));

            let bounds = Rect::from_min_size(pos2(38.23 * s, 52.0 * s), vec2(630.0 * s, 34.0 * s));
            let labels = ["All", "Library", "Friends", "Store", "Tools"];
            let pills = re5_pill_layout(bounds, [290.25 * s, 451.9 * s, 510.32 * s, 318.08 * s, 202.82 * s], s);
            let counts = re5_count_text([Some(0); 5]);
            assert!(pills.iter().all(|rect| rect.is_positive() && bounds.contains_rect(*rect)));
            assert!(pills.windows(2).all(|pair| pair[0].right() < pair[1].left()));
            let mut output = ctx.run_ui(Default::default(), |ui| {
                for (i, rect) in pills.iter().copied().enumerate() {
                    re5_paint_pill(ui.painter(), rect, labels[i], &counts[i], i == 0, i == 0, s);
                }
                let text = empty_store_results_label();
                paint_search_notice(ui.painter(), bounds.left(), bounds.right(), s, bounds.bottom() + 18.0 * s, &text, false);
            });
            textures.with_frame(&mut output, |_, output| {
                assert!(output.shapes.iter().any(|shape|
                    matches!(&shape.shape, egui::Shape::Text(t) if t.galley.job.text == empty_store_results_label())
                        && shape.clip_rect.right() <= bounds.right()));
            });
        }
    }

    #[test]
    fn search_unloaded_header_paints_only_its_real_title_clipped_and_ellipsized() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let art = Rect::from_min_size(pos2(38., 104.), vec2(172., 80.5));
        let title = "A very long real library title ".repeat(8);
        for state in [w::ImageState::Loading, w::ImageState::Missing, w::ImageState::Ready] {
            let mut qa = SearchCoverCounts::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                qa = SearchCoverCounts::default();
                let mut calls = 0;
                let actual = re5_paint_game_art(ui.painter(), art, &title, 1.0, Some(&mut qa), || {
                    calls += 1;
                    if state == w::ImageState::Ready {
                        ui.painter().image(egui::TextureId::User(7), art,
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    state
                });
                assert_eq!(actual, state);
                assert_eq!(calls, 1, "do not query or request the same image twice");
            });
            textures.with_frame(&mut out, |_, out| {
                let text: Vec<_> = out.shapes.iter().filter_map(|shape| {
                    if let egui::Shape::Text(t) = &shape.shape { Some((t, shape.clip_rect)) } else { None }
                }).collect();
                assert_eq!(qa.ready_count, u64::from(state == w::ImageState::Ready));
                assert_eq!(qa.loading_count, u64::from(state == w::ImageState::Loading));
                assert_eq!(qa.missing_count, u64::from(state == w::ImageState::Missing));
                assert_eq!(qa.title_count, u64::from(state == w::ImageState::Missing));
                assert_eq!(qa.title_during_loading_count, 0);
                assert_eq!(qa.store_link_count, 0);
                if state != w::ImageState::Missing {
                    assert!(text.is_empty(), "never put a title over a pending or ready header");
                    if state == w::ImageState::Ready {
                        assert!(out.shapes.iter().any(|entry| matches!(&entry.shape,
                            egui::Shape::Mesh(mesh) if mesh.texture_id == egui::TextureId::User(7))));
                    }
                } else {
                    assert_eq!(text.len(), 1);
                    let (t, clip) = text[0];
                    assert_eq!(t.galley.job.text, title.trim());
                    assert_eq!(t.galley.job.sections[0].format.color, Color32::from_rgb(0xDC, 0xE1, 0xE8));
                    assert_eq!(t.galley.job.wrap.max_rows, 2);
                    assert_eq!(t.galley.job.wrap.overflow_character, Some('\u{2026}'));
                    assert!(t.galley.elided && t.galley.rows.len() == 2);
                    assert!(t.galley.num_vertices > 0, "the title must produce visible ink");
                    assert_eq!(clip, art.shrink(8.0));
                    assert!(clip.expand(1.0).contains_rect(t.visual_bounding_rect()), "clip={clip:?}, ink={:?}", t.visual_bounding_rect());
                }
            });
        }
    }

    #[test]
    fn search_go_to_store_keeps_text_without_counting_a_missing_header() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let art = Rect::from_min_size(pos2(38., 104.), vec2(172., 80.5));
        let mut qa = SearchCoverCounts::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            qa = SearchCoverCounts::default();
            re5_paint_store_link(ui.painter(), art, "Go to Store", 1.0, Some(&mut qa));
        });
        textures.with_frame(&mut out, |_, out| {
            assert!(out.shapes.iter().any(|entry| matches!(&entry.shape,
                egui::Shape::Text(text) if text.galley.job.text == "Go to Store"
                    && text.galley.num_vertices > 0 && entry.clip_rect == art.shrink(8.0))));
        });
        assert_eq!((qa.ready_count, qa.loading_count, qa.missing_count, qa.title_count), (0, 0, 0, 0));
        assert_eq!(qa.title_during_loading_count, 0);
        assert_eq!((qa.store_link_count, qa.store_link_title_count), (1, 1));
    }

    #[test]
    fn search_qa_probe_detects_actual_clipped_text_even_during_loading() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let art = Rect::from_min_size(pos2(38., 104.), vec2(172., 80.5));
        let mut qa = SearchCoverCounts::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            qa = SearchCoverCounts::default();
            // Deliberately misbehaving cover painter: the counter must see
            // emitted text, not simply infer zero from the Loading enum.
            re5_paint_game_art(ui.painter(), art, "Unused", 1.0, Some(&mut qa), || {
                re5_paint_art_title(ui.painter(), art, "Injected visible ink", 1.0);
                w::ImageState::Loading
            });
            // Text emitted outside the visible art must not count.
            let outside = art.translate(vec2(10000.0, 0.0));
            re5_paint_game_art(&ui.painter().with_clip_rect(art), outside, "Outside", 1.0, Some(&mut qa), || {
                w::ImageState::Missing
            });
        });
        textures.finish(&mut out);
        assert_eq!((qa.loading_count, qa.missing_count, qa.title_count, qa.title_during_loading_count), (1, 0, 1, 1));
    }

    #[test]
    fn search_library_icon_is_four_solid_cells_in_a_16_css_square() {
        for s in [1.0, 1.42, 2.0] {
            let card = re5_grid_layout(38.0*s, 104.0*s, 1, s).cards.remove(0);
            let cells = re5_library_icon_cells(card.caption_rect, s, 1.0);
            let ctx = search_paint_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                re5_paint_status(ui.painter(), &card, Some(SearchStatusIcon::Library), "In library", false, s);
            });
            textures.with_frame(&mut out, |_, out| {
                for cell in cells {
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                        if r.rect == cell && r.fill == RE5_STATUS_INK && r.stroke.is_empty())));
                }
            });
            let bounds = cells[0].union(cells[3]);
            assert!((bounds.width() - (16.*s).round()).abs() < 0.001);
            assert!((bounds.height() - (16.*s).round()).abs() < 0.001);
            assert!((cells[1].left() - cells[0].right() - ((16.*s).round() - 2.*(7.*s).round())).abs() < 0.001);
            if s == 1.42 {
                assert_eq!((bounds.left().round(), bounds.top().round(), bounds.right().round(), bounds.bottom().round()),
                    (54., 275., 77., 298.));
            }
        }
    }

    #[test]
    fn re5_search_unknown_count_is_not_zero() {
        let txt=re5_count_text([Some(8),Some(5),Some(2),None,Some(1)]);
        assert_eq!(txt, ["8+","5","2","\u{2014}","1"]);
        let txt=re5_count_text([Some(0),Some(0),Some(0),Some(0),Some(0)]);
        assert_eq!(txt, ["0","0","0","0","0"]);
    }

    #[test]
    fn w53_search_art_title_stays_inside_partial_footer_and_osk_clip_at_100_to_150_percent() {
        let ctx = search_paint_context();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        // Row 5 card geometry matching tb1d1.search.all (y=664, h=80.5; footer at y=719.5).
        let art = Rect::from_min_size(pos2(38.0, 664.0), vec2(172.0, 80.5));
        let inner = art.shrink(8.0);
        let footer_clip = Rect::from_min_max(pos2(0.0, 96.0), pos2(1353.5, 719.5));
        let osk_clip = Rect::from_min_max(pos2(0.0, 96.0), pos2(1353.5, 708.0));
        let header_clip = Rect::from_min_max(pos2(0.0, 700.0), pos2(1353.5, 761.5));
        let outside_clip = Rect::from_min_max(pos2(0.0, 96.0), pos2(1353.5, 670.0));
        assert!(art.intersects(outside_clip) && !outside_clip.intersect(inner).is_positive());

        let go_to_store = i18n::steam_loc("#GamepadHome_GoToStore");
        let continue_store = t!("Load more").to_owned();
        let cases: [(&str, bool); 5] = [
            ("\u{65e0}\u{5c01}\u{9762}\u{8d85}\u{957f}\u{4e2d}\u{6587}\u{6e38}\u{620f}\u{6807}\u{9898}\u{6d4b}\u{8bd5}\u{661f}\u{6cb3}\u{6f2b}\u{6e38}\u{8005}\u{7279}\u{522b}\u{8c6a}\u{534e}\u{5178}\u{85cf}\u{7248}", false),
            ("Titre exceptionnellement long de jeu sans couverture et raccourci non-Steam", false),
            ("\u{041e}\u{0447}\u{0435}\u{043d}\u{044c} \u{0434}\u{043b}\u{0438}\u{043d}\u{043d}\u{043e}\u{0435} \u{043d}\u{0430}\u{0437}\u{0432}\u{0430}\u{043d}\u{0438}\u{0435} \u{0438}\u{0433}\u{0440}\u{044b} \u{0431}\u{0435}\u{0437} \u{043e}\u{0431}\u{043b}\u{043e}\u{0436}\u{043a}\u{0438} \u{0438} \u{044f}\u{0440}\u{043b}\u{044b}\u{043a}\u{0430} \u{0432} \u{0431}\u{0438}\u{0431}\u{043b}\u{0438}\u{043e}\u{0442}\u{0435}\u{043a}\u{0435}", false),
            (go_to_store.as_str(), true),
            (continue_store.as_str(), true),
        ];

        for text_pct in [100, 150] {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, text_pct);
            for (title, store_link) in cases {
                // Record unclipped layout origin to verify partial clipping never causes jitter.
                let mut unclipped = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(screen);
                    if store_link {
                        re5_paint_store_link(&p, art, title, 1.0, None);
                    } else {
                        re5_paint_art_title(&p, art, title, 1.0);
                    }
                });
                let unclipped_pos = textures.with_frame(&mut unclipped, |_, output| {
                    output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == title.trim() => Some(text.pos),
                        _ => None,
                    }).expect("unclipped title shape")
                });

                for viewport_clip in [footer_clip, osk_clip, header_clip] {
                    let expected_clip = viewport_clip.intersect(inner);
                    assert!(expected_clip.is_positive());
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let p = ui.painter().with_clip_rect(viewport_clip);
                        if store_link {
                            re5_paint_store_link(&p, art, title, 1.0, None);
                        } else {
                            re5_paint_art_title(&p, art, title, 1.0);
                        }
                    });
                    textures.with_frame(&mut out, |frame, output| {
                        let mut saw_text = false;
                        for shape in &output.shapes {
                            if let egui::Shape::Text(text) = &shape.shape {
                                saw_text = true;
                                assert_eq!(text.galley.job.text, title.trim());
                                assert_eq!(shape.clip_rect, expected_clip, "text_pct={text_pct}");
                                assert!(viewport_clip.expand(0.01).contains_rect(shape.clip_rect));
                                assert_eq!(text.pos, unclipped_pos, "centering must stay anchored to inner");
                            }
                        }
                        assert!(saw_text, "expected partially visible title for {title}");

                        let mut saw_lit_glyph_pixel = false;
                        for entry in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                            assert!(
                                viewport_clip.expand(0.01).contains_rect(entry.clip_rect),
                                "tessellated primitive clip {:?} escaped viewport {:?}",
                                entry.clip_rect,
                                viewport_clip,
                            );
                            if entry.clip_rect == expected_clip
                                && let egui::epaint::Primitive::Mesh(mesh) = entry.primitive
                            {
                                let img = frame.image(mesh.texture_id).expect("live font atlas texture");
                                let [w, h] = img.size;
                                assert!(w > 0 && h > 0 && !img.pixels.is_empty());
                                for tri in mesh.indices.chunks_exact(3) {
                                    let verts = [
                                        mesh.vertices[tri[0] as usize],
                                        mesh.vertices[tri[1] as usize],
                                        mesh.vertices[tri[2] as usize],
                                    ];
                                    let tri_rect = Rect::from_points(&[verts[0].pos, verts[1].pos, verts[2].pos]);
                                    if !tri_rect.intersects(entry.clip_rect) {
                                        continue;
                                    }
                                    let uv_min = pos2(
                                        verts[0].uv.x.min(verts[1].uv.x).min(verts[2].uv.x),
                                        verts[0].uv.y.min(verts[1].uv.y).min(verts[2].uv.y),
                                    );
                                    let uv_max = pos2(
                                        verts[0].uv.x.max(verts[1].uv.x).max(verts[2].uv.x),
                                        verts[0].uv.y.max(verts[1].uv.y).max(verts[2].uv.y),
                                    );
                                    let x0 = ((uv_min.x * w as f32).floor() as isize).clamp(0, w as isize - 1) as usize;
                                    let x1 = ((uv_max.x * w as f32).ceil() as isize).clamp(0, w as isize - 1) as usize;
                                    let y0 = ((uv_min.y * h as f32).floor() as isize).clamp(0, h as isize - 1) as usize;
                                    let y1 = ((uv_max.y * h as f32).ceil() as isize).clamp(0, h as isize - 1) as usize;
                                    for py in y0..=y1 {
                                        for px in x0..=x1 {
                                            if img.pixels[py * w + px].a() > 0 {
                                                saw_lit_glyph_pixel = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        assert!(
                            saw_lit_glyph_pixel,
                            "clipped text mesh must carry visible atlas pixels inside {:?}",
                            expected_clip,
                        );
                    });
                }

                // When art intersects viewport_clip but inner is completely outside,
                // re5_paint_art_title must early-return and emit zero Text shapes.
                let mut hidden = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(outside_clip);
                    if store_link {
                        re5_paint_store_link(&p, art, title, 1.0, None);
                    } else {
                        re5_paint_art_title(&p, art, title, 1.0);
                    }
                });
                textures.with_frame(&mut hidden, |_, output| {
                    assert!(!output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(_))));
                });
            }
        }
    }

    #[test]
    fn m42b_search_ime_result_focus_retires_terminal_and_same_literal_refocus_commits_once() {
        use egui::{Event, ImeEvent};
        let scope = SearchImeScope { visit: 23, account: 42, session: (3, 7),
            language: "schinese", edit_epoch: 5 };
        let editor = Some(top_search_id());
        let result = Some(Id::new("library-result"));
        let preedit = || Event::Ime(ImeEvent::Preedit { text: "shi".into(), active_range_chars: None });
        let commit = |text: &str| Event::Ime(ImeEvent::Commit(text.into()));
        let literal = format!("{}e\u{301}", "\u{661f}\u{6d77}".repeat(320));

        assert!(search_field_owns_ime(true, false, result));
        assert!(search_field_owns_ime(true, true, result));
        assert!(!search_field_owns_ime(false, true, editor));
        for terminal in [commit("retired"), Event::Ime(ImeEvent::Disabled)] {
            let mut ime = SearchIme::default();
            let take = |ime: &mut SearchIme, frame, focus, mut events| {
                let result = ime.take(scope, frame, search_field_owns_ime(false, false, focus), &mut events);
                assert!(events.is_empty());
                result
            };
            assert_eq!(take(&mut ime, 1, editor, vec![]), (String::new(), false));
            assert_eq!(take(&mut ime, 2, editor, vec![preedit()]), (String::new(), true));
            assert_eq!(take(&mut ime, 3, result, vec![terminal]), (String::new(), true));
            assert!(!ime.preediting);
            assert!(!ime.cancel_candidate_on_back(scope, 3, false));
            // A refocus carrying only an old terminal cannot write or rearm.
            assert_eq!(take(&mut ime, 4, editor, vec![commit("old echo")]), (String::new(), true));
            // Lose the same field once more. No query or epoch has changed.
            take(&mut ime, 5, result, vec![]);
            assert_eq!(take(&mut ime, 6, editor,
                vec![preedit(), commit(&literal), commit(&literal)]), (literal.clone(), true));
            assert_eq!(take(&mut ime, 6, editor, vec![commit("extra pass")]), (String::new(), true));
        }
    }
    #[test]
    fn w53_search_ime_coalesced_boundary_and_fresh_preedit_commits_without_leaking_stale_terminal() {
        use egui::{Event, ImeEvent};
        let base = SearchImeScope {
            visit: 11,
            account: 42,
            session: (3, 7),
            language: "schinese",
            edit_epoch: 5,
        };
        let preedit = |s: &str| Event::Ime(ImeEvent::Preedit { text: s.into(), active_range_chars: None });
        let commit = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));

        #[derive(Clone, Copy)]
        enum Trigger { BackCancel, ExplicitReplace, TabSwitch }

        let retire = |trigger: Trigger| -> (SearchIme, SearchImeScope) {
            let mut ime = SearchIme::default();
            ime.take(base, 0, true, &mut vec![]);
            assert_eq!(ime.take(base, 1, true, &mut vec![preedit("ni")]), (String::new(), true));
            assert!(ime.preediting);
            match trigger {
                Trigger::BackCancel => {
                    assert!(ime.cancel_candidate_on_back(base, 2, false));
                    assert_eq!(ime.take(base, 2, true, &mut vec![]), (String::new(), true));
                    (ime, base)
                }
                Trigger::ExplicitReplace => {
                    let next = SearchImeScope { edit_epoch: base.edit_epoch + 1, ..base };
                    ime.retire_explicit_replacement(2);
                    assert_eq!(ime.take(next, 2, true, &mut vec![]), (String::new(), true));
                    (ime, next)
                }
                Trigger::TabSwitch => {
                    ime.leave_tab();
                    assert_eq!(ime.take(base, 2, true, &mut vec![]), (String::new(), true));
                    (ime, base)
                }
            }
        };

        for trigger in [Trigger::BackCancel, Trigger::ExplicitReplace, Trigger::TabSwitch] {
            // 1. Coalesced Preedit("") + fresh Preedit("wo") in one frame, then Commit("我") next frame.
            let (mut ime, scope) = retire(trigger);
            assert_eq!(
                ime.take(scope, 3, true, &mut vec![preedit(""), preedit("wo")]),
                (String::new(), true),
            );
            assert!(ime.preediting, "fresh preedit after same-frame boundary must arm");
            assert_eq!(
                ime.take(scope, 4, true, &mut vec![commit("\u{6211}")]),
                ("\u{6211}".into(), true),
            );

            // 2. Coalesced Disabled + fresh Preedit("wo") + Commit("我") in one frame.
            let (mut ime, scope) = retire(trigger);
            assert_eq!(
                ime.take(scope, 3, true, &mut vec![Event::Ime(ImeEvent::Disabled), preedit("wo"), commit("\u{6211}")]),
                ("\u{6211}".into(), true),
            );

            // 3. Coalesced stale Commit("旧") + fresh Preedit("wo") + Commit("我"):
            // stale terminal is dropped while the fresh candidate commits.
            let (mut ime, scope) = retire(trigger);
            assert_eq!(
                ime.take(scope, 3, true, &mut vec![commit("\u{65e7}"), preedit("wo"), commit("\u{6211}")]),
                ("\u{6211}".into(), true),
            );

            // 4. Stale Commit / duplicate terminal WITHOUT a fresh non-empty Preedit
            // must still be rejected.
            for stale_batch in [
                vec![preedit(""), commit("\u{65e7}")],
                vec![Event::Ime(ImeEvent::Disabled), commit("\u{65e7}")],
                vec![commit("\u{65e7}1"), commit("\u{65e7}2")],
                vec![preedit("echo"), commit("\u{65e7}")],
            ] {
                let (mut ime, scope) = retire(trigger);
                let mut batch = stale_batch;
                assert_eq!(ime.take(scope, 3, true, &mut batch), (String::new(), true));
                assert!(batch.is_empty());
                assert!(!ime.preediting);
            }
        }
    }
}

#[cfg(test)]
mod w53_search_frames {
    use super::*;

    // A real SteamApp is created only in a separate demo/no-local/no-login
    // process with a disposable profile. No live provider, image loader or
    // account is needed to exercise Entry's actual page stack and painter.
    fn isolated(name: &str, run: impl FnOnce(&mut crate::app::SteamApp)) {
        const FLAG: &str = "AURORA_W53_M33I_SYNTHETIC_SEARCH";
        if std::env::var_os(FLAG).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let full = format!("{module}::{name}");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &full, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(FLAG, name).env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for var in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
                child.env(var, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("M33I_SEARCH_FIXTURE_PASS"),
                "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        assert_eq!(std::env::var(FLAG).ok().as_deref(), Some(name));
        let profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let mut app = crate::app::SteamApp::new(
            &eframe::CreationContext::_new_kittest(egui::Context::default()), None);
        assert!(app.demo);
        app.state = Default::default();
        app.state.steam_id = 42;
        app.state.launch_epoch = 1;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.link = client::Link::Online;
        app.local = Default::default();
        app.local.steam_root = profile.path().to_owned();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx);
        run(&mut app);
        println!("M33I_SEARCH_FIXTURE_PASS");
    }

    struct Frames {
        ctx: egui::Context,
        textures: crate::test_textures::FrameTextures,
        now: f64,
        stale_release: bool,
        width: f32,
    }
    impl Frames {
        fn new(pct: u8) -> Self {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&ctx, pct);
            Self { ctx, textures: Default::default(), now: 10.0, stale_release: false, width: 1280.0 }
        }
        fn frame(&mut self, app: &mut crate::app::SteamApp, bp: &mut BigPicture,
            press: bool, mut paint: impl FnMut(&mut BigPicture, &mut Ui, &mut Frame),
        ) -> Vec<String> {
            self.now += 1.0;
            let now = self.now;
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(self.width, 800.));
            let view = Rect::from_min_max(pos2(0., 64.), pos2(self.width, 750.));
            let events = if std::mem::take(&mut self.stale_release) {
                vec![egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase: egui::TouchPhase::End, pos: pos2(300., 260.), force: None }]
            } else { Vec::new() };
            let mut out = self.ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                time: Some(now), focused: true, events, ..Default::default() }, |ui| {
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.0, view, pad: 24., now, x: false, y: false, lt: false, rt: false,
                    lb: false, rb: false, start: false, stick_scroll: 0. };
                bp.focus.begin(ui, None, press);
                paint(bp, ui, &mut f);
            });
            self.textures.with_frame(&mut out, |_, output| {
                fn collect(shape: &egui::Shape, labels: &mut Vec<String>) {
                    match shape {
                        egui::Shape::Text(t) => labels.push(t.galley.job.text.clone()),
                        egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, labels)),
                        _ => (),
                    }
                }
                let mut labels = Vec::new();
                for clipped in &output.shapes { collect(&clipped.shape, &mut labels); }
                labels
            })
        }
        fn entry(&mut self, app: &mut crate::app::SteamApp, bp: &mut BigPicture, press: bool,
            tab: SearchTab, answer: Option<Result<store::query::SearchPage, String>>,
        ) -> (Vec<String>, usize) {
            let mut polls = 0;
            let mut answer = answer;
            let labels = self.frame(app, bp, press, |bp, ui, f| {
                let mut e = Entry::prepare(bp, ui, f);
                e.ext.tab = tab;
                e.visit.scope = tab.projection_scope();
                let browse = !bp.search_osk_open;
                let top = f.view.top() - bp.scroller("page").pos;
                e.draw(bp, ui, f, top, top + 10., browse, |_, _, _, _| {
                    polls += 1;
                    answer.take()
                });
                if bp.page() == Page::Search { bp.focus.end(&[tab_focus_id(tab)], top_search_id()); }
            });
            (labels, polls)
        }
        fn visit(&self) -> Visit { self.ctx.data(|d| d.get_temp::<Visit>(key())).unwrap() }
    }

    fn owned(id: AppId, name: String) -> model::OwnedApp {
        model::OwnedApp { app_id: id, kind: "game".into(), name, ..Default::default() }
    }

    #[test]
    fn m53h_actual_host_result_open_requires_retained_controller_pass() {
        isolated("m53h_actual_host_result_open_requires_retained_controller_pass", |app| {
            w53_seed_collection(app, &[]);
            app.state.apps = Some((1..=21).map(|id|
                (id, owned(id, format!("Fixture {id:02}")))).collect());
            app.apps_rev += 1;
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open(Page::Search, 1.);
            bp.search_osk_open = false;
            bp.query = "Fixture".into();
            bp.query_changed = 1.;
            bp.submitted = bp.query.clone();
            let mut frames = Frames::new(100);
            frames.ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
            let tab = SearchTab::Library;
            frames.entry(app, &mut bp, false, tab, None);
            let target = 2;
            let anchor = FocusAnchor::Row(frames.visit().key(Source::Library, target));
            bp.focus.current = Some(focus_id(anchor));
            frames.entry(app, &mut bp, false, tab, None);
            frames.entry(app, &mut bp, false, tab, None);
            frames.frame(app, &mut bp, true, |bp, ui, f| {
                let mut e = Entry::prepare(bp, ui, f);
                e.ext.tab = tab;
                e.visit.scope = tab.projection_scope();
                let top = f.view.top() - bp.scroller("page").pos;
                e.draw(bp, ui, f, top, top + 10., true, |_,_,_,_| None);
                if ui.ctx().current_pass_index() == 0 {
                    ui.ctx().request_discard("after actual Search draw");
                }
                if bp.page() == Page::Search {
                    bp.focus.end(&[tab_focus_id(tab)], top_search_id());
                }
            });
            assert_eq!(bp.page(), Page::Search, "a later-discarded actual result must not open");
            frames.entry(app, &mut bp, false, tab, None);
            assert_eq!(bp.page(), Page::Search);
            assert_eq!(bp.focus.current, Some(focus_id(anchor)));
            frames.entry(app, &mut bp, true, tab, None);
            assert_eq!(bp.page(), Page::Search);
            frames.entry(app, &mut bp, false, tab, None);
            assert_eq!(bp.page(), Page::Game(target), "fresh retained A opens once");
        });
    }

    #[test]
    fn w53_search_back_during_store_authority_change_preserves_current_local_focus() {
        isolated("w53_search_back_during_store_authority_change_preserves_current_local_focus", |app| {
            w53_seed_collection(app, &[]);
            // This is the normal owner-checked Library against the synthetic
            // collection and mocked transport, not the demo privacy exception.
            for case in 0..7 {
                let lang = [i18n::Lang::SimplifiedChinese, i18n::Lang::English,
                    i18n::Lang::French, i18n::Lang::Russian, i18n::Lang::Spanish][case % 5];
                i18n::set_language(lang);
                app.state.link = if case == 1 { client::Link::Offline } else { client::Link::Online };
                app.state.wallet = None;
                app.state.country = if case == 0 { String::new() } else { "CN".into() };
                app.state.apps = Some((1..=50).map(|id| (id, owned(id, format!("Fixture {id:02}")))).collect());
                app.apps_rev += 1;
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.open(Page::Search, 1.);
                bp.search_osk_open = false;
                bp.query = "Fixture".into();
                bp.query_changed = 1.;
                bp.submitted = bp.query.clone();
                let mut frames = Frames::new(if case % 2 == 0 { 100 } else { 150 });
                let tab = if case % 2 == 0 { SearchTab::Library } else { SearchTab::All };
                frames.entry(app, &mut bp, false, tab, None);
                let target = 26;
                let old = frames.visit().key(Source::Library, target);
                let old_store = frames.visit().key(Source::Store, target);
                bp.focus.current = Some(focus_id(FocusAnchor::Row(old)));
                bp.scroller("page").pos = 220.;
                bp.scroller("page").target = 220.;
                frames.entry(app, &mut bp, false, tab, None);
                let stamp = frames.ctx.data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap().grid_focus
                    .expect("the real grid admitted and registered the selected deep card");
                assert_eq!(stamp.anchor, FocusAnchor::Row(old));
                assert!(stamp.slot >= SEARCH_GRID_COLUMNS);
                frames.frame(app, &mut bp, false, |bp, ui, f| {
                    let mut e = Entry::prepare(bp, ui, f);
                    assert!(e.open_game_result(bp, target, stamp, f.now));
                    e.save_exit(ui, f);
                });
                assert_eq!(bp.page(), Page::Game(target));
                match case {
                    0 => app.state.country = "CN".into(),
                    1 => app.state.link = client::Link::Online,
                    2 => {
                        use crate::bigpicture::system::family_pin::{LockScreenPolicy, PinCode, PinLockController, PinLockRecord};
                        let code = PinCode::from_digits("1234").unwrap();
                        bp.pin_controller = Some(PinLockController::from_record(PinLockRecord::with_salt(
                            &code, "abcdef0123456789", LockScreenPolicy::default())));
                    }
                    3 => { // removed; even the same ordinal/AppID in another source is not proof
                        app.state.apps.as_mut().unwrap().remove(&target);
                        app.apps_rev += 1;
                        app.state.link = client::Link::Offline;
                    }
                    4 => { app.state.country = "US".into(); } // known -> other known is a new authority
                    _ => { app.state.link = client::Link::Offline; } // new visit or missing selected focus
                }
                bp.back(frames.now + 0.1);
                assert_eq!(bp.page(), Page::Search);
                if case == 5 {
                    bp.back(frames.now + 0.2);
                    bp.open(Page::Search, frames.now + 0.3);
                }
                if case == 6 {
                    bp.focus.current = None;
                    let mut lost = frames.visit(); lost.clear_focus();
                    frames.ctx.data_mut(|d| d.insert_temp(key(), lost));
                }
                frames.stale_release = true;
                frames.frame(app, &mut bp, true, |bp, ui, f| {
                    let e = Entry::prepare(bp, ui, f);
                    assert!(!e.accepts_inputs(), "the old A/release never acts on the first frame");
                    assert!(e.store_scope_changed);
                    assert_ne!(e.visit.key(Source::Store, target), old_store);
                    assert!(!e.visit.current(old_store, &e.owner, &bp.query, bp.query_changed.to_bits()));
                    if case == 4 || case == 5 {
                        assert!(bp.search_osk_open && e.ext.grid_focus.is_none());
                    } else {
                        assert!(e.return_from_result && !bp.search_osk_open);
                        assert_eq!(e.ext.tab, tab);
                        assert_ne!(old, e.visit.key(Source::Library, target));
                        assert_eq!(bp.scroller("page").pos, if case == 6 { 0.0 } else { 220.0 });
                    }
                    let top = f.view.top() - bp.scroller("page").pos;
                    let browse = !bp.search_osk_open;
                    e.draw(bp, ui, f, top, top + 10., browse, |_,_,_,_| None);
                });
                assert_eq!(bp.page(), Page::Search);
                if case == 3 || case == 6 {
                    assert_eq!(bp.focus.current, Some(tab_focus_id(tab)));
                    assert!(frames.visit().focus_anchor().is_none());
                } else if case < 3 {
                    let current = FocusAnchor::Row(frames.visit().key(Source::Library, target));
                    assert_eq!(frames.visit().focus_anchor(), Some(current));
                    assert_eq!(bp.focus.current, Some(focus_id(current)));
                    assert_eq!(frames.ctx.data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap()
                        .grid_focus.unwrap().slot, stamp.slot);
                    if case <= 1 {
                        frames.entry(app, &mut bp, false, tab, None);
                        frames.entry(app, &mut bp, false, tab, None);
                        frames.entry(app, &mut bp, true, tab, None);
                        assert_eq!(bp.page(), Page::Game(target), "a fresh A on the restored row works");
                    }
                }
            }
            hidden_detail_back_during_store_authority_change(app);
        });
    }

    /// A real Hidden card is opened by a fresh controller press through Entry,
    /// not by synthesizing a Page::Game push or a return receipt.
    #[inline(never)]
    fn hidden_detail_back_during_store_authority_change(app: &mut crate::app::SteamApp) {
        const TARGET: AppId = 17;
        let initial: Vec<_> = (1..=24).collect();
        for case in 0..9 {
            i18n::set_language(i18n::Lang::English);
            app.state.steam_id = 42;
            app.state.launch_epoch = 1;
            app.state.wallet = None;
            w53_seed_collection(app, &initial);
            app.state.link = if case == 1 { client::Link::Offline } else { client::Link::Online };
            app.state.country = if case == 0 { String::new() } else { "CN".into() };
            app.state.apps = Some(initial.iter().map(|&id| (id, owned(id, format!("Fixture {id:02}")))).collect());
            app.apps_rev += 1;
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open(Page::Search, 1.);
            bp.search_osk_open = false;
            bp.query = "Fixture".into();
            bp.query_changed = 1.;
            bp.submitted = bp.query.clone();
            let mut frames = Frames::new(100);
            frames.entry(app, &mut bp, false, SearchTab::Hidden, None);
            let old = frames.visit().key(Source::Hidden, TARGET);
            let old_anchor = FocusAnchor::Row(old);
            bp.focus.current = Some(focus_id(old_anchor));
            frames.entry(app, &mut bp, false, SearchTab::Hidden, None);
            frames.entry(app, &mut bp, false, SearchTab::Hidden, None);
            let old_stamp = frames.ctx.data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap()
                .grid_focus.expect("real Hidden card registered before A");
            assert_eq!(old_stamp.anchor, old_anchor);
            assert!(old_stamp.slot >= SEARCH_GRID_COLUMNS);
            let (old_rect, Place::Page) = bp.focus.focused().expect("old Hidden rectangle")
                else { panic!("the original target must be a page card"); };
            frames.entry(app, &mut bp, true, SearchTab::Hidden, None);
            assert_eq!(bp.page(), Page::Game(TARGET));

            match case {
                0 => {
                    // Re-rank while the same target remains hidden. Its new
                    // row is not the prior physical slot or rectangle.
                    w53_seed_collection(app, &(15..=24).collect::<Vec<_>>());
                    app.state.link = client::Link::Online;
                    app.state.country = "CN".into();
                }
                1 => app.state.link = client::Link::Online,
                2 => {
                    let remaining: Vec<_> = initial.iter().copied().filter(|&id| id != TARGET).collect();
                    w53_seed_collection(app, &remaining);
                }
                3 => w53_seed_collection(app, &[]),
                4 => app.state.country = "US".into(),
                5 => i18n::set_language(i18n::Lang::French),
                6 => app.state.steam_id = 99,
                7 => app.state.launch_epoch += 1,
                _ => {} // Ordinary direct Back remains unchanged.
            }
            bp.back(frames.now + 0.1);
            assert_eq!(bp.page(), Page::Search);
            frames.stale_release = true;
            frames.frame(app, &mut bp, true, |bp, ui, f| {
                let e = Entry::prepare(bp, ui, f);
                assert!(!e.accepts_inputs(), "the old A and touch release must not act");
                if case <= 3 || case == 8 {
                    assert!(e.return_from_result && !bp.search_osk_open);
                    assert_eq!(e.ext.tab, SearchTab::Hidden);
                } else {
                    assert!(bp.search_osk_open && e.ext.grid_focus.is_none(),
                        "Hidden detail Back after authority change, case {case}");
                    assert_eq!(e.ext.tab, SearchTab::All);
                    if case == 6 || case == 7 {
                        assert!(bp.query.is_empty() && bp.submitted.is_empty());
                        assert!(!e.return_from_result);
                        assert!(e.visit.focus_anchor().is_none());
                        assert_eq!(bp.focus.current, Some(top_search_id()));
                        assert!(!e.visit.current(old, &e.owner, bp.query.trim(), bp.query_changed.to_bits()));
                    }
                }
                if case <= 3 {
                    assert_ne!(e.visit.key(Source::Hidden, TARGET), old);
                    assert!(!e.visit.current(old, &e.owner, bp.query.trim(), bp.query_changed.to_bits()));
                }
                let top = f.view.top() - bp.scroller("page").pos;
                let browse = !bp.search_osk_open;
                e.draw(bp, ui, f, top, top + 10., browse, |_, _, _, _| {
                    assert!(case != 6 && case != 7, "retired Store submission must not poll");
                    None
                });
                if browse {
                    let tab = if case == 3 { SearchTab::All } else { SearchTab::Hidden };
                    bp.focus.end(&[tab_focus_id(tab)], top_search_id());
                }
            });
            assert_eq!(bp.page(), Page::Search);
            let ext = frames.ctx.data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap();
            if case <= 1 || case == 8 {
                let current = FocusAnchor::Row(frames.visit().key(Source::Hidden, TARGET));
                assert_eq!(frames.visit().focus_anchor(), Some(current));
                assert_eq!(bp.focus.current, Some(focus_id(current)));
                let now = ext.grid_focus.expect("current Hidden grid receipt");
                assert_eq!(now.anchor, current);
                if case == 0 {
                    assert!(now.slot / SEARCH_GRID_COLUMNS < old_stamp.slot / SEARCH_GRID_COLUMNS);
                    let (rect, Place::Page) = bp.focus.focused().expect("re-registered current rectangle")
                        else { panic!("the restored target must be a page card"); };
                    assert!(rect.is_positive());
                    assert_ne!(rect, old_rect);
                }
                frames.entry(app, &mut bp, false, SearchTab::Hidden, None);
                frames.entry(app, &mut bp, false, SearchTab::Hidden, None);
                assert_eq!(bp.page(), Page::Search);
                frames.entry(app, &mut bp, true, SearchTab::Hidden, None);
                assert_eq!(bp.page(), Page::Game(TARGET), "only a fresh A reopens the exact Hidden card");
            } else {
                assert!(frames.visit().focus_anchor().is_none() && ext.grid_focus.is_none());
                if case == 2 {
                    assert_eq!(bp.focus.current, Some(tab_focus_id(SearchTab::Hidden)));
                } else if case == 3 {
                    assert_eq!(ext.tab, SearchTab::All);
                    assert_eq!(bp.focus.current, Some(tab_focus_id(SearchTab::All)));
                }
            }
        }
        app.state.steam_id = 42;
        app.state.launch_epoch = 1;
    }

    #[test]
    fn m42b_search_keyboard_cancel_retires_preedit_and_restores_only_the_exact_row() {
        use egui::{Event, ImeEvent};
        isolated("m42b_search_keyboard_cancel_retires_preedit_and_restores_only_the_exact_row", |app| {
            i18n::set_language(i18n::Lang::SimplifiedChinese);
            w53_seed_collection(app, &[]);
            let query = "\u{661f}\u{6d77}".repeat(24);
            for (pct, replace) in [(100, false), (150, true)] {
                let id = 41;
                app.state.apps = Some([(id, owned(id, query.clone()))].into_iter().collect());
                app.apps_rev += 1;
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.open(Page::Search, 1.0);
                bp.search_osk_open = false;
                bp.query = query.clone();
                bp.query_changed = 1.0;

                let mut frames = Frames::new(pct);
                frames.width = 760.0;
                let tab = SearchTab::Library;
                frames.entry(app, &mut bp, false, tab, None);
                let selected = FocusAnchor::Row(frames.visit().key(Source::Library, id));
                bp.focus.current = Some(focus_id(selected));
                frames.entry(app, &mut bp, false, tab, None);
                assert_eq!(frames.visit().focus_anchor(), Some(selected));

                bp.search_osk_open = true;
                bp.focus.current = Some(top_search_id());
                let paint_ime = |frames: &mut Frames, app: &mut crate::app::SteamApp,
                                 bp: &mut BigPicture, event: Option<Event>| {
                    frames.frame(app, bp, false, |bp, ui, f| {
                        if let Some(event) = event.clone() {
                            ui.ctx().input_mut(|i| i.events.push(event));
                        }
                        let e = Entry::prepare(bp, ui, f);
                        let top = f.view.top() - bp.scroller("page").pos;
                        let browse = !bp.search_osk_open;
                        if browse {
                            bp.focus.item(ui, top_search_id(),
                                Rect::from_min_max(pos2(40.0, 8.0), pos2(240.0, 46.0)),
                                ui.clip_rect(), Place::Bar);
                        }
                        e.draw(bp, ui, f, top, top + 10.0, browse, |_, _, _, _| None);
                        if browse { bp.focus.end(&[tab_focus_id(tab)], top_search_id()); }
                    });
                };
                paint_ime(&mut frames, app, &mut bp, Some(Event::Ime(ImeEvent::Preedit {
                    text: "shi".into(), active_range_chars: None,
                })));
                assert!(frames.ctx.data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap().ime.preediting);
                if replace {
                    app.state.apps = Some([(99, owned(99, query.clone()))].into_iter().collect());
                    app.apps_rev += 1;
                }
                assert!(bp.close_osk());
                let caret = bp.osk.caret;
                paint_ime(&mut frames, app, &mut bp, Some(Event::Ime(ImeEvent::Commit("\u{65e7}".into()))));
                assert_eq!(bp.query, query);
                assert_eq!(bp.osk.caret, caret);
                for _ in 0..3 { paint_ime(&mut frames, app, &mut bp, None); }
                let expected = if replace { tab_focus_id(tab) } else { focus_id(selected) };
                assert_eq!(bp.focus.current, Some(expected));
                // The pending keyboard return is consumed once, not revived
                // by subsequent paints, identical labels or late results.
                assert!(!frames.ctx.data(|d| d.get_temp::<SearchTabExt>(ext_key()))
                    .unwrap().keyboard_return_pending);
                paint_ime(&mut frames, app, &mut bp, None);
                assert_eq!(bp.focus.current, Some(expected));
            }
            // Real empty-field X (nonempty X is Clear), then the first OSK
            // paint sees a new Link. Exercise the actual page + overlay B
            // chain, rather than preselecting search_osk_open or a new row.
            for pct in [100, 150] {
                for (reconnect, deleted) in [(false, false), (true, false), (true, true)] {
                    use crate::bigpicture::osk::{OskInput, OverlayAction, draw_overlay};
                    app.state.link = client::Link::Online;
                    app.state.country = "CN".into();
                    app.state.apps = Some([(41, owned(41, "Portal".into()))].into_iter().collect());
                    app.apps_rev += 1;
                    let mut bp = BigPicture::default();
                    bp.active = true;
                    bp.open(Page::Search, 1.0);
                    bp.search_osk_open = false;
                    bp.osk.nav_sounds = false;
                    let mut frames = Frames::new(pct);
                    frames.ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode));
                    crate::bigpicture::nav_sound::publish_ui_sounds_preference(&frames.ctx, false);
                    let frame = |frames: &mut Frames, bp: &mut BigPicture, app: &mut crate::app::SteamApp,
                                 x: bool, back: bool, stale_a: bool| {
                        let mut actions = Vec::new();
                        frames.frame(app, bp, stale_a, |bp, ui, f| {
                            f.x = x;
                            let top = f.view.top() - bp.scroller("page").pos;
                            super::super::search(bp, ui, f, top);
                            if bp.search_osk_open {
                                actions = draw_overlay(&mut bp.osk, ui, &f.t, f.s,
                                    ui.clip_rect(), f.now, "Done", OskInput { back, ..Default::default() });
                                if actions.contains(&OverlayAction::Hide) { bp.close_osk(); }
                            } else {
                                bp.focus.end(&[tab_focus_id(SearchTab::All)], top_search_id());
                            }
                        });
                        actions
                    };
                    frame(&mut frames, &mut bp, app, false, false, false);
                    let old = FocusAnchor::Row(frames.visit().key(Source::Library, 41));
                    bp.focus.current = Some(focus_id(old));
                    frame(&mut frames, &mut bp, app, false, false, false);
                    assert_eq!(frames.visit().focus_anchor(), Some(old));
                    frame(&mut frames, &mut bp, app, true, false, false);
                    assert!(bp.search_osk_open && bp.query.is_empty());
                    app.state.link = client::Link::Offline;
                    frame(&mut frames, &mut bp, app, false, false, false);
                    if reconnect { app.state.link = client::Link::Online; }
                    if deleted {
                        // Still genuine results with the same title: another
                        // Steam AppID and the seeded non-Steam "Portal" rows.
                        app.state.apps = Some([(99, owned(99, "Portal".into()))].into_iter().collect());
                        app.apps_rev += 1;
                    }
                    frame(&mut frames, &mut bp, app, false, false, false);
                    bp.osk.seed_bounded_pinyin_fixture("shi");
                    let first = frame(&mut frames, &mut bp, app, false, true, false);
                    assert!(first.is_empty() && bp.search_osk_open && !bp.osk.composing(),
                        "first B cancels the uncommitted candidate without closing Search");
                    frame(&mut frames, &mut bp, app, false, false, false);
                    assert_eq!(frame(&mut frames, &mut bp, app, false, true, false), [OverlayAction::Hide]);
                    assert!(!bp.search_osk_open);
                    frames.stale_release = true;
                    frame(&mut frames, &mut bp, app, false, false, true);
                    let current = FocusAnchor::Row(frames.visit().key(Source::Library, 41));
                    assert_ne!(old, current, "old input generation was retired");
                    let expected = if deleted { tab_focus_id(SearchTab::All) } else { focus_id(current) };
                    assert_eq!(bp.focus.current, Some(expected), "{pct}% after link change");
                    assert_eq!(bp.page(), Page::Search, "the close cannot activate any row");
                    assert!(bp.query.is_empty() && bp.submitted.is_empty());
                    assert_eq!(bp.osk.caret, 0);
                    frame(&mut frames, &mut bp, app, false, false, false);
                    assert_eq!(bp.focus.current, Some(expected));
                    assert!(!frames.ctx.data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap().keyboard_return_pending);
                }
            }
        });
    }

    #[test]
    fn m44m_link_return_never_reuses_store_edit_or_authority() {
        let owner = Owner {
            account: 42, language: "english", country: Some("US".into()),
            online: true, demo: false, store_allowed: true,
        };
        for change in 0..7 {
            let mut visit = Visit::default();
            visit.sync_session((1, 1));
            visit.sync(owner.clone(), "typed", 2, 1, false);
            let source = if change == 0 { Source::Store } else { Source::Library };
            let original = visit.key(source, 41);
            assert!(visit.current(original, &owner, "typed", 2));
            visit.remember_focus(FocusAnchor::Row(original));
            let mut ext = SearchTabExt::default();
            let observe = |ext: &mut SearchTabExt, v: &Visit, o: &Owner, query: &str, epoch, arrival, open| {
                ext.observe_keyboard_owner(open, true, v.same_editor_visit(o, arrival), v,
                    o, query, epoch, arrival)
            };
            assert_eq!(observe(&mut ext, &visit, &owner, "typed", 2, 1, true), None);
            let offline = Owner { online: false, ..owner.clone() };
            assert_eq!(observe(&mut ext, &visit, &offline, "typed", 2, 1, true), None);
            visit.sync(offline, "typed", 2, 1, false);
            let mut next = owner.clone();
            let (mut query, mut epoch, mut arrival) = ("typed", 2, 1);
            match change {
                0 => {}, // Late Store receipt after reconnect, even for the same app.
                1 => { query = "other"; epoch = 3; },
                2 => { epoch = 3; }, // Edited away and back to the same spelling.
                3 => { next.account += 1; },
                4 => { visit.sync_session((1, 2)); },
                5 => { arrival = 2; },
                _ => { next.store_allowed = false; },
            }
            let _ = observe(&mut ext, &visit, &next, query, epoch, arrival, true);
            visit.sync(next.clone(), query, epoch, arrival, false);
            assert!(!visit.current(original, &next, query, epoch), "retired key, case {change}");
            assert!(observe(&mut ext, &visit, &next, query, epoch, arrival, false).flatten().is_none(),
                "a stale result cannot be projected back, case {change}");
        }
    }

    fn item(id: AppId) -> store::Item {
        store::Item { app_id: id, name: format!("Synthetic {id}"), header: String::new(),
            large: None, price: Default::default(), windows: false }
    }

    #[test]
    fn w53_search_all_owned_promotion_retires_old_press_and_opens_only_library() {
        isolated("w53_search_all_owned_promotion_retires_old_press_and_opens_only_library", |app| {
            for (lang, pct, width, keep_header, cover) in [
                (i18n::Lang::English, 100, 1280.0, false, false),
                (i18n::Lang::SimplifiedChinese, 150, 660.0, false, false),
                (i18n::Lang::English, 100, 660.0, true, false),
                (i18n::Lang::SimplifiedChinese, 150, 660.0, false, true),
            ] {
                w53_seed_collection(app, &[]);
                app.state.link = client::Link::Online;
                app.state.country = "CN".into();
                app.state.apps = None;
                app.apps_rev += 1;
                i18n::set_language(lang);
                let target = 26;
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.open(Page::Search, 1.0);
                bp.search_osk_open = false;
                bp.query = "Fixture".into();
                bp.query_changed = 1.0;
                bp.submitted = bp.query.clone();
                let mut frames = Frames::new(pct);
                frames.width = width;
                let draw = |frames: &mut Frames, app: &mut crate::app::SteamApp,
                            bp: &mut BigPicture, press, browse| {
                    frames.frame(app, bp, press, |bp, ui, f| {
                        let e = Entry::prepare(bp, ui, f);
                        if browse {
                            let clip = ui.clip_rect();
                            bp.focus.item(ui, top_search_id(),
                                Rect::from_min_max(pos2(40.0, 8.0), pos2(240.0, 46.0)),
                                clip, Place::Bar);
                        }
                        let top = f.view.top() - bp.scroller("page").pos;
                        e.draw_visible(bp, ui, f, top, browse, |_, _, _, _| {
                            let mut result = item(target);
                            result.name = "Fixture".into();
                            Some(Ok(store::query::SearchPage {
                                items: vec![result], store_total: Some(1), ..Default::default()
                            }))
                        }, |_, _| Some(true));
                        if browse && bp.page() == Page::Search {
                            bp.focus.end(&[tab_focus_id(SearchTab::All)], top_search_id());
                        }
                    });
                };
                draw(&mut frames, app, &mut bp, false, true);
                let old = FocusAnchor::Row(frames.visit().key(Source::Store, target));
                bp.focus.current = Some(focus_id(old));
                draw(&mut frames, app, &mut bp, false, true);
                let paint = frames.ctx.data(|d| d.get_temp::<SearchCardPaint>(SearchCardActivation::cache())).unwrap();
                assert!(paint.cards.iter().any(|card| card.anchor == old.into() && card.focused_since.is_some()));
                if keep_header {
                    bp.focus.current = Some(top_search_id());
                } else {
                    // A registered selection during inertial movement cannot
                    // authorize A/click yet, but can still carry focus.
                    bp.scroller("page").target = 10.0;
                    draw(&mut frames, app, &mut bp, false, true);
                    let paint = frames.ctx.data(|d| d.get_temp::<SearchCardPaint>(SearchCardActivation::cache())).unwrap();
                    assert!(!paint.cards.iter().any(|card| card.anchor == old.into()));
                    let scroller = bp.scroller("page");
                    scroller.target = scroller.pos;
                }
                app.state.apps = Some([(target, owned(target, "Fixture".into()))].into_iter().collect());
                app.apps_rev += 1;
                frames.stale_release = true;
                draw(&mut frames, app, &mut bp, !keep_header, !cover);
                assert_eq!(bp.page(), Page::Search, "the old press/release cannot open either action");
                if cover {
                    assert_eq!(bp.focus.current, Some(focus_id(old)));
                    draw(&mut frames, app, &mut bp, true, true);
                    assert_eq!(bp.page(), Page::Search);
                    assert_eq!(bp.focus.current, Some(tab_focus_id(SearchTab::All)));
                    continue;
                }
                if keep_header {
                    assert_eq!(bp.focus.current, Some(top_search_id()));
                    continue;
                }
                let local = FocusAnchor::Row(frames.visit().key(Source::Library, target));
                assert_eq!(frames.visit().focus_anchor(), Some(local));
                assert_eq!(bp.focus.current, Some(focus_id(local)));
                draw(&mut frames, app, &mut bp, false, true);
                let paint = frames.ctx.data(|d| d.get_temp::<SearchCardPaint>(SearchCardActivation::cache())).unwrap();
                assert!(!paint.cards.iter().any(|card| card.anchor == old.into()));
                assert!(paint.cards.iter().any(|card| card.anchor == local.into() && card.focused_since.is_some()));
                draw(&mut frames, app, &mut bp, true, true);
                assert_eq!(bp.page(), Page::Game(target), "fresh A uses the current Library action");
            }
        });
    }

    #[test]
    fn w53_search_store_empty_visible_window_does_not_certify_zero() {
        isolated("w53_search_store_empty_visible_window_does_not_certify_zero", |app| {
            // The constructed client/transport remains isolated. This selects
            // the normal signed-in presentation against the synthetic input.
            app.demo = false;
            app.state.country = "CN".into();
            for (lang, pct) in [(i18n::Lang::English, 100), (i18n::Lang::SimplifiedChinese, 150),
                    (i18n::Lang::Russian, 100), (i18n::Lang::French, 150), (i18n::Lang::Spanish, 100)] {
                i18n::set_language(lang);
                let mut frames = Frames::new(pct);
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.open(Page::Search, 1.);
                bp.search_osk_open = false;
                let mut stale = None;
                let mut fresh_count = 0;
                // A -> B -> A, explicitly submitted short A, then clear.
                // 0=deny all; 1=unknown; 2=one allowed and one pending;
                // 3=transport pending; 4=current failure; 5=unsubmitted.
                let cases = [
                    ("a", Some(5u64), 0), ("fixture", Some(0), 0),
                    ("a", None, 0), ("a", Some(5), 1), ("a", Some(5), 2),
                    ("a", None, 3), ("a", None, 4), ("b", None, 5),
                    ("", None, 5), ("a", Some(0), 0),
                ];
                for (index, (query, total, mode)) in cases.into_iter().enumerate() {
                    if bp.query != query { bp.query_changed += 1.; }
                    bp.query = query.into();
                    bp.submitted = if mode == 5 { String::new() } else { query.into() };
                    let ids = if total == Some(0) { Vec::new() } else { (1..=5).map(item).collect() };
                    let page = store::query::SearchPage { items: ids, store_total: total, ..Default::default() };
                    let mut polls = 0;
                    let labels = frames.frame(app, &mut bp, false, |bp, ui, f| {
                        let mut e = Entry::prepare(bp, ui, f);
                        e.ext.tab = SearchTab::Store;
                        e.visit.scope = Scope::Store;
                        let top = f.view.top() - bp.scroller("page").pos;
                        let browse = !bp.search_osk_open;
                        e.draw_visible(bp, ui, f, top, browse, |_, _, actual, fresh| {
                            assert_eq!(actual, query);
                            fresh_count += usize::from(fresh);
                            polls += 1;
                            match mode {
                                3 => None, 4 => Some(Err("synthetic failure".into())),
                                _ => Some(Ok(page.clone())),
                            }
                        }, |_, id| match mode {
                            1 => None, 2 if id == 1 => Some(true), 2 if id == 2 => None,
                            _ => Some(false),
                        });
                    });
                    let has = |text: &str| labels.iter().any(|s| s == text);
                    assert_eq!(polls, usize::from(mode != 5), "one normal poll; never a retry for the label");
                    let visit = frames.visit();
                    assert_eq!(visit.pill_count(Scope::Store), total.map(|n| n as usize));
                    if let Some(key) = stale {
                        if index >= 1 { assert_ne!(key, visit.key(Source::Store, 1)); }
                    } else { stale = Some(visit.key(Source::Store, 1)); }
                    let zero = !query.is_empty() && mode == 0 && total == Some(0);
                    assert_eq!(has(&empty_store_results_label()), zero, "{lang:?} case {index}: {labels:?}");
                    if !query.is_empty() {
                        let displayed = total.map_or_else(|| "\u{2014}".to_owned(), |n| n.to_string());
                        assert!(has(&displayed), "the actual Store pill: {displayed}; {labels:?}");
                    }
                    match mode {
                        0 if !zero => assert!(has(t!("Some search results are unavailable"))),
                        1 | 3 => assert!(has(t!("Loading…"))),
                        4 => assert!(has(t!("The store didn't load"))),
                        5 if !query.is_empty() => assert!(has(&store_submit_notice(query))),
                        5 => assert!(has(store_empty_query_hint(true).unwrap())),
                        _ => (),
                    }
                    for id in 2..=5 { assert!(!has(&format!("Synthetic {id}"))); }
                    assert_eq!(bp.page(), Page::Search);
                    assert!(bp.scroller("page").pos >= 0.);
                    if index == 1 {
                        // Leave a proved zero in the old visit. On a real Back
                        // the next actual provider response, not the old A,
                        // must determine whether an empty notice is painted.
                        bp.open(Page::Game(77), frames.now + 0.1);
                        bp.back(frames.now + 0.2);
                    }
                }
                assert!(fresh_count >= 3, "the later explicit A needs a fresh slot");
            }
        });
    }

    fn w53_seed_collection(app: &mut crate::app::SteamApp, hidden: &[AppId]) {
        use extensions::Extension;
        app.demo = false;
        app.state.account = "m33i-fixture".into();
        app.state.link = client::Link::Offline;
        let saved = serde_json::json!({
            "collections_base":[42,{}], "collection_owner":42, "hidden":hidden,
            "custom":[{"owner_account_id":42, "name":"Portal","exe":"fixture-a"},
                      {"owner_account_id":42, "name":"Portal","exe":"fixture-b"}]
        }).to_string();
        with_library(app, &mut Vec::new(), |lib, cx| {
            lib.load(&saved);
            // ARM parks the saved profile on load; its synthetic login event
            // reinstates it just as the Windows provider binds its saved base.
            lib.on_event(&client::Event::LoggedIn { steam_id: 42, account:"m33i-fixture".into() }, cx);
            assert_eq!(lib.managed_hidden(42, 42).unwrap().len(), hidden.len());
        }).expect("isolated native Library adapter");
    }

    fn installed(id: AppId, name: &str) -> model::InstalledGame {
        model::InstalledGame { app_id:id, name:name.into(), install_dir:Default::default(),
            library:Default::default(), size_on_disk:0, last_updated:None, last_update_bytes:None,
            last_played:None, playtime_minutes:None, state:model::InstallState::Installed }
    }

    #[test]
    fn w53_library_search_local_and_hidden_rank_parity() {
        isolated("w53_library_search_local_and_hidden_rank_parity", |app| {
            app.state.apps = Some([(10,"Super Portal"),(20,"Portal Stories"),(21,"Portal")]
                .map(|(id,n)| (id, owned(id, n.into()))).into_iter().collect());
            app.local.games = vec![installed(10,"Super Portal"), installed(20,"Portal")];
            app.state.player_games.insert(42, Ok(vec![model::PlayerGame {app_id:20,
                name:"星海".into(), ..Default::default()}]));
            w53_seed_collection(app, &[20,21]);
            let shortcuts = with_library(app, &mut Vec::new(), |lib, cx| lib.shortcut_rows(cx)).unwrap();
            let keys: Vec<_> = shortcuts.iter().filter(|r|r.name=="Portal").map(|r|r.key).collect();
            assert_eq!(keys.len(), 2);
            assert_ne!(keys[0], keys[1]);
            let mut bp = BigPicture::default(); bp.active=true;
            bp.open(Page::Search,1.); bp.search_osk_open=false;
            bp.query="Portal".into(); bp.query_changed=1.;
            let mut frames = Frames::new(100);
            for (lang, pct) in [(i18n::Lang::English,100),(i18n::Lang::SimplifiedChinese,150)] {
                i18n::set_language(lang);
                crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(&frames.ctx, pct);
                for tab in [SearchTab::All,SearchTab::Library] {
                    frames.entry(app, &mut bp, false, tab, None);
                    let v = frames.visit();
                    let row = FocusAnchor::Row(v.key(Source::Library,10));
                    let a = FocusAnchor::Shortcut(v.shortcut_key(keys[0]).unwrap());
                    let b = FocusAnchor::Shortcut(v.shortcut_key(keys[1]).unwrap());
                    let mut slots = Vec::new();
                    for anchor in [a,b,row] {
                        bp.focus.current=Some(focus_id(anchor));
                        frames.entry(app, &mut bp, false, tab, None);
                        let stamp=frames.ctx.data(|d|d.get_temp::<SearchTabExt>(ext_key())).unwrap().grid_focus.unwrap();
                        assert_eq!(stamp.anchor,anchor);
                        slots.push(stamp.slot);
                    }
                    assert!(slots[0] < slots[2] && slots[1] < slots[2] && slots[0] != slots[1]);
                    let ext=frames.ctx.data(|d|d.get_temp::<SearchTabExt>(ext_key())).unwrap();
                    assert_eq!(ext.library_games_count,Some(3));
                    assert_eq!(frames.visit().pill_count(Scope::Store),None);
                }
                frames.entry(app,&mut bp,false,SearchTab::Hidden,None);
                assert_eq!(frames.visit().pill_count(Scope::Hidden),Some(2));
                for (id,index) in [(20,0),(21,1)] {
                    let a=FocusAnchor::Row(frames.visit().key(Source::Hidden,id));
                    bp.focus.current=Some(focus_id(a));
                    frames.entry(app,&mut bp,false,SearchTab::Hidden,None);
                    let stamp=frames.ctx.data(|d|d.get_temp::<SearchTabExt>(ext_key())).unwrap().grid_focus.unwrap();
                    assert_eq!((stamp.anchor,stamp.slot),(a,index));
                }
            }
            // Split-language aliases are usable only within the same hidden
            // identity. A non-matching ID and another account get no alias.
            bp.query="Portal 星海".into(); bp.query_changed+=1.;
            frames.entry(app,&mut bp,false,SearchTab::Hidden,None);
            assert_eq!(frames.visit().pill_count(Scope::Hidden),Some(1));
            bp.query="Portal".into(); bp.query_changed+=1.;
            frames.entry(app,&mut bp,false,SearchTab::Hidden,None);
            let hidden=FocusAnchor::Row(frames.visit().key(Source::Hidden,20));
            bp.focus.current=Some(focus_id(hidden));
            frames.entry(app,&mut bp,false,SearchTab::Hidden,None);
            w53_seed_collection(app, &[21]);
            frames.entry(app,&mut bp,false,SearchTab::Hidden,None);
            assert_eq!(frames.visit().pill_count(Scope::Hidden),Some(1));
            assert_eq!(bp.focus.current,Some(tab_focus_id(SearchTab::Hidden)));
            assert!(frames.visit().focus_anchor().is_none());
            let proof=LibraryVisibility::new(99,1,[20].into_iter().collect());
            assert!(hidden_library_rows(&app.state,&app.local,&proof,"Portal",true).is_none());
            app.state.apps=None; app.apps_rev+=1;
            frames.entry(app,&mut bp,false,SearchTab::Library,None);
            let v=frames.visit();
            assert!(v.pill_count(Scope::Store).is_none());
            assert_eq!(v.scope,Scope::Library);
        });
    }
}

#[cfg(test)]
mod re6_search_hidden_tests {
    use super::*;

    #[test]
    fn library_search_official_tokens_all_five_locales() {
        use i18n::Lang;
        let specs = [
            (SearchTab::All, "#SearchTab_All", ["All", "\u{5168}\u{90e8}", "\u{412}\u{441}\u{451}", "Tout", "Todos"]),
            (SearchTab::Library, "#SearchTab_Library", ["Library", "\u{5e93}", "\u{411}\u{438}\u{431}\u{43b}\u{438}\u{43e}\u{442}\u{435}\u{43a}\u{430}", "Biblioth\u{e8}que", "Biblioteca"]),
            (SearchTab::Friends, "#SearchTab_Friends", ["Friends", "\u{597d}\u{53cb}", "\u{414}\u{440}\u{443}\u{437}\u{44c}\u{44f}", "Contacts", "Amigos"]),
            (SearchTab::Store, "#SearchTab_Store", ["Store", "\u{5546}\u{5e97}", "\u{41c}\u{430}\u{433}\u{430}\u{437}\u{438}\u{43d}", "Magasin", "Tienda"]),
            (SearchTab::Tools, "#SearchTab_Tools", ["Tools", "\u{5de5}\u{5177}", "\u{418}\u{43d}\u{441}\u{442}\u{440}\u{443}\u{43c}\u{435}\u{43d}\u{442}\u{44b}", "Outils", "Herramientas"]),
            (SearchTab::Hidden, "#SearchTab_Hidden", ["Hidden", "\u{5df2}\u{9690}\u{85cf}", "\u{421}\u{43a}\u{440}\u{44b}\u{442}\u{43e}\u{435}", "Masqu\u{e9}s", "Ocultos"]),
        ];
        let langs = [Lang::English, Lang::SimplifiedChinese, Lang::Russian, Lang::French, Lang::Spanish];
        for (tab, token, expected) in specs {
            assert_eq!(tab.token(), token);
            for (lang, label) in langs.into_iter().zip(expected) {
                assert_eq!(tab.official_fallback(lang), label);
                assert_eq!(tab.label_for_lang(lang), label);
            }
        }
        let expected = ["In library", "\u{5728}\u{5e93}\u{4e2d}", "\u{412} \u{431}\u{438}\u{431}\u{43b}\u{438}\u{43e}\u{442}\u{435}\u{43a}\u{435}", "Dans votre biblioth\u{e8}que", "En la biblioteca"];
        for (lang, label) in langs.into_iter().zip(expected) {
            assert_eq!(IN_LIBRARY_TOKEN, "#GameCapsule_InLibrary");
            assert_eq!(in_library_fallback(lang), label);
            assert_eq!(in_library_badge(lang), label);
        }
    }

    #[test]
    fn library_search_hidden_only_nonblank_and_positive_current_hits() {
        assert_eq!(SearchTab::visible("", 0), &SearchTab::ALL);
        assert_eq!(SearchTab::visible("   ", 3), &SearchTab::ALL);
        assert_eq!(SearchTab::visible("Portal", 0), &SearchTab::ALL);
        let tabs = SearchTab::visible("Portal", 2);
        assert_eq!(tabs, &SearchTab::WITH_HIDDEN);
        assert_eq!(SearchTab::Tools.shoulder(false, true, tabs), Some(SearchTab::Hidden));
        assert_eq!(SearchTab::All.shoulder(true, false, tabs), Some(SearchTab::Hidden));
        assert_eq!(SearchTab::Hidden.shoulder(false, true, tabs), Some(SearchTab::All));
        assert_eq!(SearchTab::Hidden.shoulder(false, true, &SearchTab::ALL), None);
        assert_eq!(SearchTab::Hidden.shoulder(true, true, tabs), None);
        let bounds = Rect::from_min_size(pos2(38.0, 52.0), vec2(1277.5, 34.0));
        let six = re5_pill_layout(bounds, [90.0; 6], 1.0);
        assert_eq!(six.len(), 6);
        assert!(((six[0].left()+six[5].right())/2.0-bounds.center().x).abs()<0.001);
        assert_eq!(six[5].height(), 34.0);
    }

    #[test]
    fn library_search_hidden_matches_require_owner_and_current_membership() {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.apps = Some([(11, "Portal"), (22, "Portal 2"), (33, "Other"),
                           (44, "Portal soundtrack")].into_iter().map(|(app_id, name)| {
            let mut app = model::OwnedApp::default();
            app.app_id = app_id;
            app.name = name.to_owned();
            app.kind = if app_id == 44 {"dlc"} else {"game"}.to_owned();
            (app_id, app)
        }).collect());
        let local = local::LocalState::default();
        let proof = LibraryVisibility::new(7, 1, [22,33,44].into_iter().collect());
        let rows = hidden_library_rows(&state, &local, &proof, "portal", false).unwrap();
        assert_eq!(rows.iter().map(|(id,_,_)| *id).collect::<Vec<_>>(), [22]);
        assert!(hidden_library_rows(&state, &local, &proof, "", false).unwrap().is_empty());
        assert!(hidden_library_rows(&state, &local, &LibraryVisibility::new(7,1,Default::default()), "portal", false).unwrap().is_empty());
        assert!(hidden_library_rows(&state, &local, &LibraryVisibility::new(8,1,[22].into_iter().collect()), "portal", false).is_none());
    }
}

// Guidance only: no row, activation ID or store request for a blank query.
fn store_empty_query_hint(empty: bool) -> Option<&'static str> {
    empty.then(|| t!("Type a game's name"))
}

#[test]
fn m29c_store_query_guidance_is_read_only_and_only_for_blank_queries() {
    assert_eq!(store_empty_query_hint(true), Some(t!("Type a game's name")));
    assert_eq!(store_empty_query_hint(false), None);
}
