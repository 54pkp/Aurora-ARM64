//! First M5 Settings journey, derived from the 1fa0506f category and Themes model.
//! Project real host rows; never copy their actions or manufacture settings.

use i18n::t;
use ui::icons;

use super::super::{self as host, Row};
use super::ThemeIntent;
use crate::bigpicture::steam_ui::settings_paint;

#[path = "startup_movie_cards.rs"]
mod startup_movie_cards;
#[path = "recording_summary.rs"]
mod recording_summary;
#[path = "../settings/in_game.rs"]
mod in_game;

pub(super) const THEME_ENTRY: &str = "appearance-open-themes";
pub(super) const THEME_CRUMB: &str = "subpage-breadcrumb";
pub(super) const SKIN: &str = "appearance-interface-skin";
pub(super) const DEFAULT_THEME: &str = "theme-default";

// The cover owns playback and input. Settings retains only a one-shot
// authenticated semantic opener; no frame, download or selection receipt.
type StartupMovieVisit = (u64, u64, u64, u64);

#[derive(Clone, Copy)]
struct StartupMovieReturn {
    scope: StartupMovieVisit,
    opener: egui::Id,
    prior_focus: Option<egui::Id>,
    frame: u64,
}

fn startup_movie_return_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("startup-movie-settings-return", ctx.viewport_id()))
}

impl host::SettingsPageLayout {
    pub(in crate::bigpicture::settings) fn remember_startup_movie_return(
        ctx: &egui::Context, scope: StartupMovieVisit, opener: egui::Id,
        prior_focus: Option<egui::Id>,
    ) {
        let frame = ctx.cumulative_frame_nr();
        let key = startup_movie_return_key(ctx);
        ctx.data_mut(|d| d.insert_temp(key, StartupMovieReturn { scope, opener, prior_focus, frame }));
    }
}

fn take_startup_movie_return(ctx: &egui::Context) -> Option<StartupMovieReturn> {
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return None; }
    let key = startup_movie_return_key(ctx);
    let pending = ctx.data(|d| d.get_temp::<StartupMovieReturn>(key))?;
    if ctx.cumulative_frame_nr() <= pending.frame { return None; }
    ctx.data_mut(|d| d.remove::<StartupMovieReturn>(key));
    Some(pending)
}

/// Some(None) returns to the actual Customization rail. Never fall back to
/// the old row index (an adjacent movie can now occupy it).
fn startup_movie_return_target(pending: StartupMovieReturn, scope: Option<StartupMovieVisit>,
    focus: Option<egui::Id>, source: Option<egui::Id>, deliberate_direction: bool,
    rows: &[Row]) -> Option<Option<egui::Id>> {
    let owns = focus == Some(pending.opener) || source == Some(pending.opener)
        || (!deliberate_direction && focus == pending.prior_focus);
    if !owns { return None; }
    if scope != Some(pending.scope) { return Some(None); }
    let buttons = rows.iter().filter_map(|row| match row {
        Row::Button { key, .. } => Some(key.as_str()),
        _ => None,
    });
    let mut retry = None;
    let mut duplicate_retry = false;
    let mut exact = 0;
    for key in buttons {
        let id = egui::Id::unique(("bp-set-row", host::APPEARANCE, key));
        if id == pending.opener && startup_movie_cards::preview_key(key) { exact += 1; }
        if key.strip_prefix("startup-movie-").and_then(|rest| rest.split_once('-'))
            .is_some_and(|(stamp, suffix)| stamp.len() == 16
                && stamp.bytes().all(|b| b.is_ascii_hexdigit()) && suffix == "retry")
        {
            duplicate_retry |= retry.is_some();
            retry = Some(id);
        }
    }
    if exact == 1 {
        // A fresh intentional direction from the now-live opener is not
        // a cover gesture; preserve that new navigation.
        return (!deliberate_direction).then_some(Some(pending.opener));
    }
    Some(if duplicate_retry { None } else { retry })
}

// Only opaque, scope-bound row ids from OwnedRow::key. Cache and selection
// use the same resource/art witness; Preview has its own distinct identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MovieFocusRow {
    id: egui::Id,
    selection: egui::Id,
    cache: bool,
}
fn movie_focus_rows(rows: &[Row]) -> Vec<MovieFocusRow> {
    rows.iter().filter_map(|row| {
        let Row::Button { key, .. } = row else { return None; };
        let (stamp, suffix) = key.strip_prefix("startup-movie-")?.split_once('-')?;
        if stamp.len() != 16 || !stamp.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        let (verb, movie) = suffix.rsplit_once('-')?;
        let item: u64 = movie.parse().ok()?;
        if item == 0 || item.to_string() != movie { return None; }
        let cache = matches!(verb, "cache-download" | "cache-cancel" | "cache-retry");
        if !cache && verb != "select" { return None; }
        let selection = format!("startup-movie-{stamp}-select-{movie}");
        let id = |key: &str| egui::Id::unique(("bp-set-row", host::APPEARANCE, key));
        Some(MovieFocusRow { id: id(key), selection: id(&selection), cache })
    }).collect()
}

#[derive(Clone, Debug)]
struct MovieFocusVisit {
    scope: Option<StartupMovieVisit>,
    frame: u64,
    rows: Vec<MovieFocusRow>,
    blocked_frame: Option<u64>,
    held_pointer: bool,
}

// None = no cache-specific reconciliation. Some(None) = safe rail.
// Never resolve by catalog index, title, AppID or the Preview ticket.
fn movie_cache_target(old: &MovieFocusVisit, scope: Option<StartupMovieVisit>,
    frame: u64, rows: &[MovieFocusRow], source: Option<egui::Id>,
) -> Option<Option<egui::Id>> {
    let source = source?;
    let mut matches = old.rows.iter().filter(|row| row.cache && row.id == source);
    let witness = matches.next()?;
    if matches.next().is_some() || scope.is_none() || old.scope != scope
        || frame < old.frame || frame > old.frame.saturating_add(1) {
        return Some(None);
    }
    let family = |row: &&MovieFocusRow| row.selection == witness.selection;
    let previous_select = old.rows.iter().filter(family).filter(|row| !row.cache).count();
    let previous_cache = old.rows.iter().filter(family).filter(|row| row.cache).count();
    let select = rows.iter().filter(family).filter(|row| !row.cache).count();
    let mut cache = rows.iter().filter(family).filter(|row| row.cache);
    let next = cache.next().map(|row| row.id);
    if previous_select != 1 || previous_cache != 1 || select != 1 || cache.next().is_some() {
        return Some(None);
    }
    Some(Some(next.unwrap_or(witness.selection)))
}

fn movie_focus_visit(previous: Option<&MovieFocusVisit>, scope: Option<StartupMovieVisit>,
    frame: u64, rows: Vec<MovieFocusRow>, down: bool, released: bool,
) -> (MovieFocusVisit, bool, bool) {
    let changed = previous.is_some_and(|old| old.scope != scope || old.rows != rows
        || frame < old.frame || frame > old.frame.saturating_add(1));
    let mut held = previous.is_some_and(|old| old.held_pointer)
        || (changed && (down || released));
    let blocked = changed || previous.is_some_and(|old| old.blocked_frame == Some(frame))
        || (held && (down || released));
    if !down && !released { held = false; }
    (MovieFocusVisit { scope, frame, rows, blocked_frame: blocked.then_some(frame),
        held_pointer: held }, blocked, changed)
}

// Retarget before the current body sees old input. Resolve the resulting
// real row bounds only after that body has registered its geometry.
fn apply_movie_cache_focus(bp: &mut host::BigPicture, target: Option<egui::Id>) {
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    if let Some(id) = target {
        bp.focus.redirect_direction(id);
        bp.settings.last_focus = Some(id);
    } else { host::SettingsPageLayout::focus_current_section_rail(bp); }
}
fn finish_movie_cache_focus(bp: &mut host::BigPicture, target: Option<egui::Id>,
    rows: &[(egui::Id, f32, f32)]) -> Option<(egui::Id, f32, f32)> {
    if let Some(id) = target {
        let mut matching = rows.iter().enumerate().filter(|(_, (row, _, _))| *row == id);
        if let Some((idx, bounds)) = matching.next() && matching.next().is_none() {
            bp.settings.last_row_index = Some(idx);
            return Some(*bounds);
        }
    }
    host::SettingsPageLayout::focus_current_section_rail(bp);
    None
}

fn movie_card_qa_status(card: startup_movie_cards::MovieCard,
    source: crate::bigpicture::startup_movie::CardSourceStatus,
) -> crate::bigpicture::paint::MovieCardQaStatus {
    use startup_movie_cards::MovieCard as C;
    use crate::bigpicture::startup_movie::{CardSourceStatus as S, owned_cache::CacheStatus as Cache};
    use crate::bigpicture::paint::MovieCardQaStatus as Q;
    match (card, card.presentation_source(source)) {
        (C::Default, _) => Q::Default,
        (_, S::RecentFailure(_)) => Q::PlaybackFailed,
        (C::UnavailableCached(..), _) | (C::OwnedCached(_, Cache::CachedOnly, _), S::Missing) => Q::CachedOnly,
        (C::Unavailable(_), _) | (_, S::Missing) => Q::Unavailable,
        (C::OwnedCached(_, cache, _), S::Unknown) => match cache {
            Cache::CachedOnly => Q::CachedOnly,
            Cache::Downloaded => Q::Downloaded,
            Cache::Downloading => Q::Downloading,
            Cache::Failed => Q::Failed,
            Cache::NotDownloaded => Q::NotDownloaded,
        },
        (_, S::Unknown) => Q::Unknown,
    }
}

fn movie_card_reader_label(title: &str, note: &str) -> String {
    format!("{title}\n{note}")
}

fn movie_card_presentation(card: startup_movie_cards::MovieCard,
    source: crate::bigpicture::startup_movie::CardSourceStatus, title:&str)
    -> (String,String,crate::bigpicture::paint::MovieCardQaStatus) {
    let note=card.note(source);
    let reader=movie_card_reader_label(title,&note);
    let qa=movie_card_qa_status(card,source);
    (note,reader,qa)
}

// A current native Storage shortcut belongs to the actual, whole, focused
// game-copy row, not its AppID, a previous title, or a generic footer label.
#[derive(Clone, Debug, PartialEq)]
struct StorageFooterStamp {
    viewport: egui::ViewportId,
    frame: u64,
    pass: u64,
    visit: u64,
    opened: u64,
    owner: model::SteamId,
    login: u64,
    inventory: u64,
    row: egui::Id,
    copy: host::storage_details::StorageCopyRow,
    rect: egui::Rect,
    clip: egui::Rect,
    capabilities: (bool, bool),
}

fn storage_footer_keys(ctx: &egui::Context) -> (egui::Id, egui::Id, egui::Id) {
    let key = egui::Id::unique(("w32-settings-storage-footer", ctx.viewport_id()));
    (key, key.with("prior-frame"), key.with("accepted"))
}

fn begin_storage_footer_pass(ctx: &egui::Context) {
    let (key, prior, _) = storage_footer_keys(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        if let Some(stamp) = data.get_temp::<StorageFooterStamp>(key) {
            data.remove::<StorageFooterStamp>(key);
            if stamp.frame.checked_add(1) == Some(frame) {
                data.insert_temp(prior, stamp);
            } else if stamp.frame != frame {
                data.remove::<StorageFooterStamp>(prior);
            }
        }
    });
}

fn storage_row_whole(rect: egui::Rect, clip: egui::Rect) -> bool {
    rect.is_finite() && clip.is_finite() && rect.is_positive()
        && clip.is_positive() && clip.contains_rect(rect)
}

/// Retain the calibrated pill height unless the tallest fully measured label
/// would make the common target unreachable in the actual scroll reveal area.
fn storage_tab_reach_height(ideal:f32, normal_floor:f32, reveal_height:f32)->(f32,bool){
    let minimum=steam_skin_settings::MIN_TOUCH_TARGET_PX;
    if ideal.is_finite() && reveal_height.is_finite() && ideal<=reveal_height{
        return (ideal.max(minimum),false);
    }
    let budget=if reveal_height.is_finite(){reveal_height.max(minimum)}else{minimum};
    (normal_floor.min(budget).max(minimum),true)
}

/// Compact labels are only an affordance. Their ordinal matches the full
/// readout; the actual selection ID is always the existing VolumeKey.
fn storage_tab_compact_title(i:usize,tab:&host::storage_details::VolumeTab)->String{
    format!("#{} · {}",i+1,tab.title)
}
fn storage_tab_full_readout(i:usize,tab:&host::storage_details::VolumeTab)->String{
    format!("#{} · {}",i+1,tab.accessible_label())
}
fn storage_tab_one_line(p:&egui::Painter,text:&str,font:egui::FontId,width:f32)->std::sync::Arc<egui::Galley>{
    let mut job=egui::text::LayoutJob::simple(text.to_owned(),font,egui::Color32::PLACEHOLDER,width.max(1.0));
    job.wrap.break_anywhere=true;
    job.wrap.max_rows=1;
    job.wrap.overflow_character=Some('…');
    p.layout_job(job)
}

/// At exceptionally narrow widths don't let the ellipsis consume the
/// tab's stable disambiguating number. Keep the ordinary scaled font when
/// possible; if even the number cannot fit, fit that one anchor only.
fn storage_tab_compact_galley(p:&egui::Painter,i:usize,tab:&host::storage_details::VolumeTab,
    mut font:egui::FontId,width:f32,height:f32)->std::sync::Arc<egui::Galley>{
    let ordinal=format!("#{}",i+1);
    let digit=p.layout_no_wrap(ordinal.clone(),font.clone(),egui::Color32::PLACEHOLDER);
    let ellipsis=p.layout_no_wrap("…".to_owned(),font.clone(),egui::Color32::PLACEHOLDER);
    if digit.size().x+ellipsis.size().x>width || digit.size().y>height{
        let mut number=digit;
        // Re-measure the actual font after fitting because shaping may round
        // the width. Never abbreviate away the ordinal itself.
        for _ in 0..3{
            let fit=(width.max(1.0)/number.size().x.max(1.0))
                .min(height.max(1.0)/number.size().y.max(1.0)).min(1.0);
            if fit>=1.0{break;}
            font.size=(font.size*fit*0.98).max(1.0);
            number=p.layout_no_wrap(ordinal.clone(),font.clone(),egui::Color32::PLACEHOLDER);
        }
        return number;
    }
    storage_tab_one_line(p,&storage_tab_compact_title(i,tab),font,width)
}

/// Divide the separate complete text into logical scroll/focus anchors,
/// none of which is a selection action. A sub-44 viewport does not license
/// a sub-44 target, and scroll anchors never enlarge the tab buttons.
fn storage_tab_readout_spans(height:f32,reveal_height:f32)->(usize,f32){
    let minimum=steam_skin_settings::MIN_TOUCH_TARGET_PX;
    let limit=if reveal_height.is_finite(){reveal_height.max(minimum)}else{minimum};
    let height=if height.is_finite(){height.max(minimum)}else{minimum};
    let parts=((height/limit).ceil() as usize).max(1);
    (parts,(height/parts as f32).max(minimum))
}
fn storage_tab_neighbor(i:usize,len:usize,forward:bool)->Option<usize>{
    if i>=len{return None;}
    if forward{i.checked_add(1).filter(|&next|next<len)}else{i.checked_sub(1)}
}

// A revealed volume tab is not the selected volume. The marker is only
// a one-step navigation reservation for the exact already-presented roster.
// Its geometry is in unscrolled coordinates so an intentional scroll may
// uncover the target without giving a stale receipt a new destination.
#[derive(Clone)]
struct StorageTabStepScope {
    session: egui::Id,
    viewport: egui::ViewportId,
    selected: host::storage_details::VolumeKey,
    roster: Vec<host::storage_details::VolumeKey>,
    geometry: egui::Rect,
    clip: egui::Rect,
    per_row: usize,
    gap: f32,
    paint: egui::Id,
}
fn storage_tab_exact_volume(a: &host::storage_details::VolumeKey,
    b: &host::storage_details::VolumeKey) -> bool {
    a.root == b.root && a.mount.canonical == b.mount.canonical
        && a.mount.dev == b.mount.dev && a.mount.inode == b.mount.inode
        && a.mount.mount == b.mount.mount && a.receipt == b.receipt
}
impl StorageTabStepScope {
    fn matches(&self, next: &Self) -> bool {
        self.session == next.session && self.viewport == next.viewport
            && self.geometry == next.geometry && self.clip == next.clip
            && self.per_row == next.per_row && self.gap == next.gap && self.paint == next.paint
            && storage_tab_exact_volume(&self.selected, &next.selected)
            && self.roster.len() == next.roster.len()
            && self.roster.iter().zip(&next.roster).all(|(a,b)| storage_tab_exact_volume(a,b))
    }
    fn pointer_scope(&self, target: &host::storage_details::VolumeKey) -> egui::Id {
        // Existing W21 lease additionally requires the identical actual hit
        // rect, visibility, and continuous press/release. Include receipts,
        // not only mount-derived tab IDs, in the identity of this contact.
        let rect_bits = |r: egui::Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
        egui::Id::unique((self.session, self.viewport, self.paint,
            self.selected.tab_id(), self.selected.receipt, target.tab_id(), target.receipt,
            rect_bits(self.geometry), rect_bits(self.clip), self.per_row, self.gap.to_bits()))
    }
}
#[derive(Clone)]
struct StorageTabReveal {
    scope: StorageTabStepScope,
    target: host::storage_details::VolumeKey,
    forward: bool,
    frame: u64,
}
// egui takes the stored value via Default. An empty reservation is valid,
// but a fabricated default volume or mount receipt never is.
type StorageTabReservation = Option<StorageTabReveal>;
fn storage_tab_reveal_key() -> egui::Id { egui::Id::unique("w53-storage-tab-reveal-step") }
fn take_storage_tab_reveal(ctx: &egui::Context) -> StorageTabReservation {
    ctx.data_mut(|d| d.remove_temp::<StorageTabReservation>(storage_tab_reveal_key()).flatten())
}
impl StorageTabReveal {
    fn matching_target(&self, next: &StorageTabStepScope, frame: u64, origin: Option<egui::Id>) -> Option<usize> {
        if self.frame.checked_add(1) != Some(frame) || !self.scope.matches(next)
            || origin != Some(self.target.tab_id()) { return None; }
        let mut hits = next.roster.iter().enumerate()
            .filter(|(_, key)| storage_tab_exact_volume(&self.target, key));
        let (index, _) = hits.next()?;
        hits.next().is_none().then_some(index)
    }
}
fn storage_tab_step_destination(pending: Option<(usize,bool)>, direction: Option<bool>,
    horizontal: Option<usize>, shoulder: Option<usize>) -> Option<usize> {
    pending.filter(|(_, forward)| Some(*forward) == direction)
        .map(|(index, _)| index).or(horizontal).or(shoulder)
}

fn current_storage_stamp(ctx: &egui::Context, bp: &crate::bigpicture::BigPicture) -> Option<StorageFooterStamp> {
    let (key, _, _) = storage_footer_keys(ctx);
    let stamp = ctx.data(|data| data.get_temp::<StorageFooterStamp>(key))?;
    if stamp.viewport != ctx.viewport_id() || stamp.frame != ctx.cumulative_frame_nr()
        || stamp.pass != ctx.cumulative_pass_nr() || stamp.visit != bp.page_focus_epoch
        || stamp.opened != bp.page_since.to_bits() || Some(stamp.row) != bp.focus.current
        || !storage_row_whole(stamp.rect, stamp.clip.intersect(ctx.content_rect()))
        || ctx.will_discard() { return None; }
    Some(stamp)
}

fn same_storage_edge(old: &StorageFooterStamp, now: &StorageFooterStamp) -> bool {
    old.frame.checked_add(1) == Some(now.frame) && old.viewport == now.viewport
        && old.visit == now.visit && old.opened == now.opened && old.owner == now.owner
        && old.login == now.login && old.inventory == now.inventory && old.row == now.row
        && old.copy == now.copy && old.rect == now.rect && old.clip == now.clip
        && old.capabilities == now.capabilities
        && storage_row_whole(old.rect, old.clip) && storage_row_whole(now.rect, now.clip)
}

// A now-empty selected mount cannot give a tentative body direction or
// stale A to an unrelated surviving action. No tab is fabricated; the
// caller's existing focus_current_section_rail path is the actual target.
fn storage_root_retarget_after_change(last_selected_retired:bool,has_current_selection:bool,
    other:impl FnOnce()->Option<egui::Id>)->Option<egui::Id>{
    if last_selected_retired && !has_current_selection{None}else{other()}
}

fn storage_last_notice_galley(p:&egui::Painter,label:&str,value:&str,font:egui::FontId,width:f32)
    ->std::sync::Arc<egui::Galley>{
    // The same full measured text is used for height and paint; a long
    // former drive name must remain readable without changing a tab's hit.
    host::storage_details::storage_text_galley(p,&format!("{label}\n{value}"),font,width.max(1.0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StorageShortcut { Uninstall, Move }

fn storage_shortcut_edge(old: Option<&StorageFooterStamp>, now: &StorageFooterStamp,
    x: bool, y: bool, blocked: bool) -> Option<StorageShortcut>
{
    if blocked || !old.is_some_and(|old| same_storage_edge(old, now)) { return None; }
    match (x, y) {
        (true, false) if now.capabilities.0 => Some(StorageShortcut::Uninstall),
        (false, true) if now.capabilities.1 => Some(StorageShortcut::Move),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct StorageActionAccepted { frame: u64, viewport: egui::ViewportId, visit: u64, opened: u64, app: model::AppId }

#[cfg(test)]
#[test]
fn w52_storage_volume_tabs_compact_overflow_without_changing_identity_or_whole_target_admission(){
    use std::{path::PathBuf,time::Instant};
    use crate::bigpicture::system::hardware_info::StorageKind;
    use crate::bigpicture::focus::{Focus,Place};
    use host::storage_details::{MountInstance,VolumeKey,VolumeTab};
    let receipt=Instant::now();
    let long=format!("{} · External USB","VeryLong无断点卷名".repeat(48));
    let make=|i:u64,title:String,preferred:bool,read_only:bool|VolumeTab{
        key:VolumeKey{root:PathBuf::from(format!("/synthetic/library{i}")),
            mount:MountInstance{canonical:PathBuf::from(format!("/synthetic/library{i}")),dev:i,inode:i,
                mount:format!("fixture-{i}")},receipt},title,capacity:"50 GiB free / 100 GiB".into(),
        preferred,read_only,kind:if i==3{StorageKind::InternalStorage}else{StorageKind::ExternalUsb},
    };
    let tabs=[make(1,long.clone(),true,false),make(2,long.clone(),false,true),make(3,"Short · Internal Storage".into(),false,false)];
    let ids=tabs.each_ref().map(|tab|tab.key.tab_id());
    assert_ne!(ids[0],ids[1]);
    assert!(storage_tab_full_readout(0,&tabs[0]).contains(long.as_str()));
    assert!(storage_tab_full_readout(0,&tabs[0]).contains(t!("Default install drive")));
    assert!(!storage_tab_full_readout(0,&tabs[0]).contains(t!("Read-only")));
    assert!(storage_tab_full_readout(1,&tabs[1]).contains(long.as_str()));
    assert!(storage_tab_full_readout(1,&tabs[1]).contains(tabs[1].capacity.as_str()));
    assert!(storage_tab_full_readout(1,&tabs[1]).contains(t!("Read-only")));
    assert!(tabs[1].subtitle().contains(t!("Read-only")));
    assert!(!tabs[2].subtitle().contains(t!("Read-only")));
    assert!(storage_tab_full_readout(1,&tabs[1]).starts_with("#2 · "));
    assert_eq!(storage_tab_neighbor(0,ids.len(),false),None);
    assert_eq!(storage_tab_neighbor(0,ids.len(),true),Some(1));
    assert_eq!(storage_tab_neighbor(1,ids.len(),true),Some(2));
    assert_eq!(storage_tab_neighbor(2,ids.len(),true),None);
    assert_eq!(storage_tab_neighbor(2,ids.len(),false),Some(1));
    let ctx=egui::Context::default();
    let screen=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(850.,480.));
    let mut focus=Focus::default();
    let clip=egui::Rect::from_min_size(egui::pos2(20.,20.),egui::vec2(230.,260.));
    for scale in [1.0,1.25,1.42,1.5]{
        for text in [1.0,1.25,1.5]{
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let font=egui::FontId::proportional(16.0*scale*text);
                let width=180.;
                let budget=clip.height()-8.*scale;
                let normal=(50.0*scale).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                let full=host::storage_details::storage_text_galley(ui.painter(),&tabs[0].title,font.clone(),width);
                let cap=host::storage_details::storage_text_galley(ui.painter(),&tabs[0].capacity,font.clone(),width);
                let ideal=full.size().y+cap.size().y+10.*scale;
                assert!(ideal>budget);
                let (h,compact)=storage_tab_reach_height(ideal,normal,budget);
                assert!(compact && h>=44.0 && h<=budget);
                assert_eq!(storage_tab_reach_height(normal,normal,budget),(normal,false));
                let short=egui::Rect::from_min_size(clip.min,egui::vec2(200.,h));
                let prior=egui::Rect::from_min_size(clip.min,egui::vec2(200.,ideal));
                assert!(storage_row_whole(short,clip));
                assert!(!storage_row_whole(prior,clip));
                assert!(!storage_row_whole(short,egui::Rect::from_min_max(clip.min,
                    egui::pos2(clip.right(),short.bottom()-1.))));
                let (tiny,compact)=storage_tab_reach_height(ideal,normal,43.0);
                assert!(compact && tiny>=44.0);
                assert!(!storage_row_whole(egui::Rect::from_min_size(clip.min,egui::vec2(200.,tiny)),
                    egui::Rect::from_min_size(clip.min,egui::vec2(200.,43.))));
                let small=storage_tab_compact_galley(ui.painter(),1,&tabs[1],font.clone(),18.,h-4.);
                assert_eq!(small.rows.len(),1);
                assert!(small.size().x<=18.5);
                let full_readout=host::storage_details::storage_text_galley(ui.painter(),
                    &storage_tab_full_readout(0,&tabs[0]),font,width);
                let (count,span)=storage_tab_readout_spans(full_readout.size().y+16.,budget);
                assert!(count>1 && span>=44.0 && span<=budget);
                assert!(count as f32*span>=full_readout.size().y+16.-0.01);
                // Same logical tab IDs, distinct same-name tabs. A direction
                // and explicit focus redirect select the next actual target,
                // not a text readout or a different mount's label.
                focus.begin(ui,None,false);
                focus.current=Some(ids[1]);
                let next=storage_tab_neighbor(1,ids.len(),true).unwrap();
                focus.redirect_direction(ids[next]);
                let target=focus.item(ui,ids[next],short,clip,Place::Bar);
                assert!(target.focused);
                assert_eq!(focus.current,Some(ids[2]));
                assert_ne!(ids[2],ids[2].with(("storage-volume-readout",0usize)));
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }

    // The same distinct, long-name mount identities exercise the production
    // pending-step reducer and actual W21 control admission. No volume backend
    // operations, preferences, account or filesystem reads in the fixture.
    use host::dropdowns::{W21BodyInput, W21StorageTabStep as Step, W21BodyActivation};
    for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
        crate::builtin::with_language(lang, || {
            for scale in [1.0f32, 1.5] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let view = egui::Rect::from_min_size(egui::pos2(0.,0.),egui::vec2(440.,380.));
                let clip = egui::Rect::from_min_size(egui::pos2(20.,20.),egui::vec2(230.,180.));
                let h = (50.0 * scale).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                let fully_shown = egui::Rect::from_min_size(egui::pos2(clip.left(),clip.top()+10.),
                    egui::vec2(200.,h));
                let clipped = fully_shown.translate(egui::vec2(0.,clip.bottom()-fully_shown.bottom()+1.));
                let scope = StorageTabStepScope {
                    session: egui::Id::new(("synthetic-visit-owner",7u64,8u64,9u64)),
                    viewport: egui::ViewportId::ROOT, selected: tabs[0].key.clone(),
                    roster: tabs.iter().map(|tab| tab.key.clone()).collect(),
                    geometry: fully_shown, clip, per_row: 1, gap: 5.0*scale,
                    paint: egui::Id::new((scale.to_bits(), lang.steam_name())),
                };
                let mut focus = Focus::default();
                let mut pending: Option<StorageTabReveal> = None;
                let mut selected = None;
                for (phase, (shown, scrolling)) in [(clipped,false),(fully_shown,false),
                    (fully_shown,true),(fully_shown,false)].into_iter().enumerate() {
                    let mut evidence = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(view), focused: true, ..Default::default()
                    }, |ui| {
                        let frame = ui.ctx().cumulative_frame_nr();
                        let origin = if phase == 0 { ids[0] } else { ids[1] };
                        let candidate = pending.as_ref().and_then(|p|
                            p.matching_target(&scope, frame, Some(origin)).map(|idx| (idx,p.forward)));
                        let direction = (phase != 1).then_some(true);
                        let naive = direction.and_then(|_| storage_tab_neighbor(if phase==0 {0}else{1},3,true));
                        let step = storage_tab_step_destination(candidate, direction, naive, None);
                        focus.begin(ui, None, false);
                        focus.current = Some(ids[1]);
                        let body = W21BodyInput { native:true, active:true, scrolling,
                            direction: direction.map(|_| crate::bigpicture::focus::Dir::Right),
                            clip, reveal: std::cell::Cell::new(None) };
                        let hit = body.focus_item(&mut focus, ui, ids[1], shown, clip);
                        // Render the actual target; the step gate shares its
                        // precise painted geometry and focus response.
                        ui.painter().with_clip_rect(shown.intersect(clip)).rect_filled(
                            shown, 0.0, egui::Color32::from_gray(60));
                        let result = step.map(|index| {
                            let result = body.storage_tab_step(ui, ids[index], &hit, shown, clip);
                            if result == Step::Reveal {
                                pending = Some(StorageTabReveal { scope:scope.clone(),
                                    target:tabs[index].key.clone(), forward:true, frame });
                            } else if result == Step::Select {
                                selected = Some(index);
                                pending = None;
                            }
                            result
                        });
                        if result != Some(Step::Select) && result != Some(Step::Reveal)
                            && let Some(p) = pending.as_mut() { p.frame = frame; }
                        let neutral = if phase == 1 {
                            body.activate_scoped(ui, ids[1], &hit, shown, None, clip,
                                Some(scope.pointer_scope(&tabs[1].key)))
                        } else { W21BodyActivation::None };
                        evidence = Some((step,result,body.reveal.get(),neutral,selected));
                        focus.end(&[ids[1]], ids[1]);
                    });
                    crate::test_textures::finish_frame(&ctx,&mut out);
                    let (step,result,reveal,neutral,selected) = evidence.unwrap();
                    match phase {
                        0 => {
                            assert_eq!(step,Some(1));
                            assert_eq!(result,Some(Step::Reveal));
                            assert_eq!(reveal,Some((ids[1],clipped)));
                            assert_eq!(selected,None);
                        }
                        1 => {
                            assert_eq!(step,None);
                            assert_eq!(result,None);
                            assert_eq!(neutral,W21BodyActivation::None);
                            assert_eq!(selected,None);
                        }
                        2 => {
                            assert_eq!(step,Some(1));
                            assert_eq!(result,Some(Step::Blocked));
                            assert_eq!(selected,None);
                        }
                        _ => {
                            assert_eq!(step,Some(1),"second fresh right cannot skip B for C");
                            assert_eq!(result,Some(Step::Select));
                            assert_eq!(selected,Some(1));
                        }
                    }
                }
                assert!(pending.is_none());

                // Independent, genuinely focused A admits the same now-whole
                // painted B via the unchanged W21 confirmation path rather than
                // minting a directional step or selecting a neighbor.
                let mut admitted = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), focused: true, ..Default::default()
                }, |ui| {
                    focus.current = Some(ids[1]);
                    focus.begin(ui, None, true);
                    let body = W21BodyInput { native:true, active:true, scrolling:false,
                        direction:None, clip, reveal:std::cell::Cell::new(None) };
                    let hit = body.focus_item(&mut focus, ui, ids[1], fully_shown, clip);
                    admitted = Some(body.activate_scoped(ui, ids[1], &hit, fully_shown, None, clip,
                        Some(scope.pointer_scope(&tabs[1].key))));
                    focus.end(&[ids[1]], ids[1]);
                });
                crate::test_textures::finish_frame(&ctx,&mut out);
                assert_eq!(admitted,Some(W21BodyActivation::Confirm));

                // Stale receipt, mount, roster, viewport, visit and aperture
                // must not confer continuation even if the logical ID matches.
                let old = StorageTabReveal { scope:scope.clone(), target:tabs[1].key.clone(),
                    forward:true, frame:20 };
                ctx.data_mut(|d| d.insert_temp::<StorageTabReservation>(storage_tab_reveal_key(), Some(old)));
                let old = take_storage_tab_reveal(&ctx).expect("one pending reveal");
                assert!(take_storage_tab_reveal(&ctx).is_none(), "no second reveal from the same input");
                assert_eq!(old.matching_target(&scope,21,Some(ids[1])),Some(1));
                let mut wrong = scope.clone(); wrong.roster[1].receipt += std::time::Duration::from_millis(1);
                assert!(old.matching_target(&wrong,21,Some(ids[1])).is_none());
                let mut wrong = scope.clone(); wrong.roster[1].mount.inode += 1;
                assert!(old.matching_target(&wrong,21,Some(ids[1])).is_none());
                let mut wrong = scope.clone(); wrong.roster.swap(1,2);
                assert!(old.matching_target(&wrong,21,Some(ids[1])).is_none());
                let mut wrong = scope.clone(); wrong.selected = tabs[2].key.clone();
                assert!(old.matching_target(&wrong,21,Some(ids[1])).is_none());
                let mut wrong = scope.clone(); wrong.clip = wrong.clip.translate(egui::vec2(0.,1.));
                assert!(old.matching_target(&wrong,21,Some(ids[1])).is_none());
                let mut wrong = scope.clone(); wrong.viewport = egui::ViewportId::from_hash_of("new-viewport");
                assert!(old.matching_target(&wrong,21,Some(ids[1])).is_none());
                let mut wrong = scope.clone(); wrong.session = egui::Id::new("next-visit");
                assert!(old.matching_target(&wrong,21,Some(ids[1])).is_none());
                assert!(old.matching_target(&scope,22,Some(ids[1])).is_none());
                assert!(old.matching_target(&scope,21,Some(ids[0])).is_none());
                assert_eq!(storage_tab_step_destination(Some((1,true)),Some(false),Some(0),None),Some(0));
                assert_eq!(storage_tab_step_destination(Some((1,true)),Some(true),None,Some(1)),Some(1));
                assert_eq!(storage_tab_step_destination(None,Some(true),Some(1),None),Some(1));
                assert_eq!(storage_tab_step_destination(None,Some(false),None,None),None);
            }
        });
    }
}

#[test]
fn w53_storage_last_volume_lost_focus_retreats_to_rail_without_replaying_confirm(){
    use crate::bigpicture::focus::{Focus,Place};
    use egui::{Color32,Event,Id,Modifiers,PointerButton,RawInput,Rect,pos2,vec2};
    for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese]{
        crate::builtin::with_language(lang,||for scale in [1.0,1.42,1.5]{
            let ctx=egui::Context::default();ui::install_fonts(&ctx);
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let old=Id::new("synthetic exact lost volume tab");
            let rail=Id::new("synthetic live Storage category rail");
            let unrelated=Id::new("synthetic existing Refresh action");
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(420.0,360.0));
            let tab=Rect::from_min_size(pos2(158.0,20.0),vec2(230.0,52.0*scale));
            let rail_rect=Rect::from_min_size(pos2(4.0,20.0),vec2(140.0,52.0*scale));
            let notice=Rect::from_min_size(pos2(158.0,110.0),vec2(238.0,220.0));
            let text=t!("Storage volume");
            let value=format!("Synthetic exact long drive label {} · {}", "A".repeat(12),t!("Drive unavailable"));
            let mut now=1.0;
            let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),focused:true,time:Some(now),..Default::default()},|ui|{
                focus.begin(ui,None,false);
                focus.item(ui,rail,rail_rect,screen,Place::Bar);
                focus.item(ui,old,tab,screen,Place::Page);
                focus.end(&[rail,old],old);
                focus.current=Some(old);
            });
            textures.finish(&mut out);

            // Last physical selection disappears with no survivor. Existing
            // refresh could be rendered but must not inherit the old edge.
            let retarget=storage_root_retarget_after_change(true,false,||Some(unrelated));
            assert!(retarget.is_none());
            assert_eq!(storage_root_retarget_after_change(false,true,||Some(unrelated)),Some(unrelated));
            let pointer=tab.center();
            for pressed in [true,false]{
                now+=0.1;
                let mut retargeted=false;
                let mut pressed_rail=false;
                let mut readout=None;
                let mut out=ctx.run_ui(RawInput{screen_rect:Some(screen),focused:true,time:Some(now),
                    events:vec![Event::PointerMoved(pointer),Event::PointerButton{pos:pointer,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE}],..Default::default()},|ui|{
                    focus.begin(ui,None,pressed);
                    focus.take_press();
                    focus.retire_drawer_pointer_for_repaint();
                    focus.redirect_direction(rail);
                    let hit=focus.item(ui,rail,rail_rect,screen,Place::Bar);
                    pressed_rail=hit.activated;
                    let g=storage_last_notice_galley(ui.painter(),text,&value,
                        egui::FontId::proportional(14.0*scale),(notice.width()-12.0).max(1.0));
                    let r=Rect::from_min_size(notice.min,vec2(notice.width(),g.size().y+12.0));
                    ui.painter().with_clip_rect(r.intersect(screen)).galley(r.min+vec2(6.0,6.0),g,Color32::WHITE);
                    readout=Some(r);
                    // No StorageTabs item is registered when no survivor.
                    focus.end(&[rail],rail);
                    retargeted=focus.current==Some(rail);
                });
                textures.with_frame(&mut out,|_,output|{
                    assert!(retargeted && !pressed_rail);
                    let r=readout.unwrap();
                    assert!(output.shapes.iter().any(|shape| match &shape.shape{
                        egui::Shape::Text(t) if t.galley.job.text.contains(value.as_str()) && !t.galley.elided=>{
                            let bounds=t.galley.rect.translate(t.pos.to_vec2());
                            r.contains_rect(bounds) && shape.clip_rect.contains_rect(bounds)
                        }
                        _=>false,
                    }),"actual passive full readout, locale {lang:?}, scale {scale}");
                });
            }
        });
    }
}

#[test]
fn w32_storage_footer_edge_requires_previous_current_complete_same_copy_and_cancel_precedence() {
    use std::{path::PathBuf, time::{Instant, Duration}};
    let receipt = Instant::now();
    let root = PathBuf::from("/synthetic/Library");
    let volume = host::storage_details::VolumeKey { root: root.clone(), receipt,
        mount: host::storage_details::MountInstance { canonical:root.clone(), dev:1, inode:2, mount:"mount1".into() } };
    let copy = host::storage_details::StorageCopyRow {
        volume: host::storage_details::ReadOnlyLibrarySelection::from_volume(&volume),
        app_id: 42, install_dir: root.join("steamapps/common/Game"),
    };
    let clip = egui::Rect::from_min_size(egui::pos2(0.0,0.0),egui::vec2(200.0,500.0));
    let rect = egui::Rect::from_min_size(egui::pos2(10.0,50.0),egui::vec2(180.0,48.0));
    let old = StorageFooterStamp { viewport: egui::ViewportId::ROOT, frame: 100, pass: 110,
        visit:7,opened:9,owner:17,login:4,inventory:11,row:copy.row_id(),copy,rect,clip,capabilities:(true,true) };
    let now = StorageFooterStamp { frame:101,pass:111,..old.clone() };
    assert_eq!(storage_shortcut_edge(Some(&old),&now,true,false,false),Some(StorageShortcut::Uninstall));
    assert_eq!(storage_shortcut_edge(Some(&old),&now,false,true,false),Some(StorageShortcut::Move));
    assert_eq!(storage_shortcut_edge(Some(&old),&now,true,true,false),None);
    assert_eq!(storage_shortcut_edge(Some(&old),&now,true,false,true),None,"Back/mixed/scroll/other action wins");
    assert_eq!(storage_shortcut_edge(None,&now,true,false,false),None);
    for changed in [
        StorageFooterStamp { frame:100,..now.clone() }, StorageFooterStamp { frame:102,..now.clone() },
        StorageFooterStamp { owner:18,..now.clone() }, StorageFooterStamp { login:5,..now.clone() },
        StorageFooterStamp { visit:8,..now.clone() }, StorageFooterStamp { inventory:12,..now.clone() },
        StorageFooterStamp { row:egui::Id::unique("other"),..now.clone() },
        StorageFooterStamp { rect:rect.translate(egui::vec2(0.0,1.0)),..now.clone() },
        StorageFooterStamp { clip:clip.shrink(60.0),..now.clone() },
        StorageFooterStamp { capabilities:(false,true),..now.clone() },
    ] {
        assert_eq!(storage_shortcut_edge(Some(&old),&changed,true,false,false),None);
    }
    let mut changed = now.clone();
    changed.copy.volume = host::storage_details::ReadOnlyLibrarySelection::from_volume(
        &host::storage_details::VolumeKey { receipt:receipt+Duration::from_millis(1),..volume.clone() });
    assert_eq!(storage_shortcut_edge(Some(&old),&changed,true,false,false),None,"later refresh cannot spend old row ticket");
    changed.copy.volume = host::storage_details::ReadOnlyLibrarySelection::from_volume(
        &host::storage_details::VolumeKey { mount:host::storage_details::MountInstance { inode:3,..volume.mount.clone() },..volume });
    assert_eq!(storage_shortcut_edge(Some(&old),&changed,false,true,false),None,"replacement mount cannot borrow old Y");

    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    crate::test_textures::finish_frame(&ctx, &mut out);
    let frame = ctx.cumulative_frame_nr();
    let (key, prior, _) = storage_footer_keys(&ctx);
    let stamp_at = |id| ctx.data(|data| data.get_temp::<StorageFooterStamp>(id));
    begin_storage_footer_pass(&ctx);
    assert_eq!((stamp_at(key), stamp_at(prior)), (None, None));
    let previous = StorageFooterStamp { frame: frame.checked_sub(1).unwrap(), ..old.clone() };
    ctx.data_mut(|data| data.insert_temp(key, previous.clone()));
    begin_storage_footer_pass(&ctx);
    assert_eq!((stamp_at(key), stamp_at(prior)), (None, Some(previous.clone())));

    // An extra pass takes only the current stamp; it cannot replace the
    // prior frame's proof. An out-of-sequence stamp retires the prior proof.
    ctx.data_mut(|data| data.insert_temp(key, StorageFooterStamp { frame, ..old.clone() }));
    begin_storage_footer_pass(&ctx);
    assert_eq!((stamp_at(key), stamp_at(prior)), (None, Some(previous)));
    ctx.data_mut(|data| data.insert_temp(key, StorageFooterStamp { frame: u64::MAX, ..old }));
    begin_storage_footer_pass(&ctx);
    assert_eq!((stamp_at(key), stamp_at(prior)), (None, None));
}

// Report only the real Audio row painted in this exact viewport/pass and
// visit. A focused slider is not a Select action even when unavailable
// or clipped; its actual left/right step capability is a separate fact.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SettingsAudioFooterStamp {
    viewport: egui::ViewportId,
    frame: u64,
    pass: u64,
    visit: u64,
    opened: u64,
    row: egui::Id,
    track: egui::Rect,
    clip: egui::Rect,
    left: bool,
    right: bool,
}

fn settings_audio_footer_key(row: egui::Id) -> egui::Id {
    egui::Id::unique(("w30-settings-audio-footer", row))
}

fn clear_audio_footer(ctx: &egui::Context) {
    let keys = ["audio-master-volume", "audio-mic-gain"].map(|key|
        settings_audio_footer_key(egui::Id::unique(("bp-set-row", host::AUDIO, key))));
    ctx.data_mut(|data| {
        for key in keys { data.remove::<SettingsAudioFooterStamp>(key); }
    });
}

fn audio_footer_steps(allowed: bool, observed: Option<u8>, maximum: u8, at_start: bool,
    at_end: bool, track: egui::Rect, clip: egui::Rect) -> (bool, bool)
{
    let finite = [track.min.x, track.min.y, track.max.x, track.max.y,
        clip.min.x, clip.min.y, clip.max.x, clip.max.y].into_iter().all(f32::is_finite);
    let Some(pct) = observed else { return (false, false); };
    if !allowed || !finite || !track.is_positive() || !clip.is_positive()
        || !clip.contains_rect(track) { return (false, false); }
    (!at_start && pct > 0, !at_end && pct < maximum)
}

fn publish_audio_footer(ctx: &egui::Context, row: egui::Id, visit: u64, opened: u64,
    track: egui::Rect, clip: egui::Rect, (left, right): (bool, bool))
{
    // Never evaluate Context methods under its data_mut write lock.
    let stamp = SettingsAudioFooterStamp { viewport: ctx.viewport_id(), frame: ctx.cumulative_frame_nr(),
        pass: ctx.cumulative_pass_nr(), visit, opened, row, track, clip, left, right };
    let key = settings_audio_footer_key(row);
    ctx.data_mut(|data| data.insert_temp(key, stamp));
}

fn read_audio_footer(ctx: &egui::Context, row: egui::Id, visit: u64, opened: u64) -> Option<(bool, bool)> {
    let stamp = ctx.data(|data| data.get_temp::<SettingsAudioFooterStamp>(settings_audio_footer_key(row)))?;
    if stamp.viewport != ctx.viewport_id() || stamp.frame != ctx.cumulative_frame_nr()
        || stamp.pass != ctx.cumulative_pass_nr() || stamp.visit != visit || stamp.opened != opened
        || stamp.row != row || ctx.will_discard() { return None; }
    Some(if stamp.track.is_positive() && stamp.clip.intersect(ctx.content_rect()).contains_rect(stamp.track) {
        (stamp.left, stamp.right)
    } else { (false, false) })
}

// Only the known empty-valued reader section row, not a failed readback.
fn native_reader_group_heading(steam_skin: bool, steam_launcher: bool, section: usize,
    label: &str, value: &str) -> bool
{
    steam_skin && steam_launcher && section == host::ACCESSIBILITY && value.is_empty()
        && label == i18n::steam_loc_or("#Settings_ScreenReader_Section","Screen Reader")
}

#[test]
fn w52_native_reader_heading_is_paint_only_but_unavailable_readback_is_not() {
    let label = i18n::steam_loc_or("#Settings_ScreenReader_Section","Screen Reader");
    assert!(native_reader_group_heading(true,true,host::ACCESSIBILITY,&label,""));
    assert!(!native_reader_group_heading(true,true,host::ACCESSIBILITY,&label,
        t!("Screen reader settings unavailable.")));
    assert!(!native_reader_group_heading(true,true,host::ACCESSIBILITY,t!("Retry"),""));
    assert!(!native_reader_group_heading(true,true,host::DISPLAY,&label,""));
    assert!(!native_reader_group_heading(false,true,host::ACCESSIBILITY,&label,""));
    assert!(!native_reader_group_heading(true,false,host::ACCESSIBILITY,&label,""));
}

fn settings_final_scroll_paint_scope(display_pane: bool, root: bool, steam_launcher: bool,
    section: usize) -> bool
{
    display_pane || (root && steam_launcher
        && matches!(section, host::SYSTEM | host::POWER | host::NOTIFICATIONS | host::FRIENDS_CHAT
            | host::KEYBOARD | host::INTERNET | host::BLUETOOTH | host::STORAGE | host::ACCESSIBILITY))
}

// Reader controls are range/reveal-only, never an A/Select action.
// Keep their current-pass proof independent of the V/T and audio stamps.
const READER_FOOTER_ROWS:[&str;3]=["disp-reader-volume","disp-reader-rate","disp-reader-pitch"];
#[derive(Clone,Copy)]
struct SettingsReaderFooterStamp {
    pass:settings_paint::SettingsPaintPass,
    row:egui::Id,
    visit:u64,
    opened:u64,
    track:egui::Rect,
    clip:egui::Rect,
    directions:(bool,bool),
}
fn settings_reader_footer_key(ctx:&egui::Context)->egui::Id{
    egui::Id::unique(("w52-settings-reader-footer",ctx.viewport_id()))
}
fn clear_reader_footer(ctx:&egui::Context){
    let key=settings_reader_footer_key(ctx);
    ctx.data_mut(|d|d.remove::<SettingsReaderFooterStamp>(key));
}
fn reader_footer_row(section:usize,key:&str,kind:host::dropdowns::WideSliderKind)->bool{
    section==host::ACCESSIBILITY && kind==host::dropdowns::WideSliderKind::Reader
        && READER_FOOTER_ROWS.contains(&key)
}
fn reader_footer_focus(row:egui::Id)->bool{
    READER_FOOTER_ROWS.iter().any(|&key|egui::Id::unique(("bp-set-row",host::ACCESSIBILITY,key))==row)
}
fn reader_footer_directions(allowed:bool,slider:host::dropdowns::WideSlider,fraction:Option<f32>,
    (at_start,at_end):(bool,bool),track:egui::Rect,clip:egui::Rect)->(bool,bool){
    let Some(v)=fraction.filter(|v|(0.0..=1.0).contains(v))else{return (false,false)};
    if !allowed || !slider.enabled || slider.kind!=host::dropdowns::WideSliderKind::Reader
        || slider.steps!=101 || !storage_row_whole(track,clip){
        return (false,false);
    }
    // The current known value and the real row's step guards must both
    // support a direction; zero and maximum cannot promise a no-op step.
    (!at_start && v>0.0,!at_end && v<1.0)
}
fn publish_reader_footer(ctx:&egui::Context,row:egui::Id,visit:u64,opened:u64,
    track:egui::Rect,clip:egui::Rect,directions:(bool,bool)){
    if !reader_footer_focus(row){return;}
    let pass=settings_paint::SettingsPaintPass::current(ctx);
    let key=settings_reader_footer_key(ctx);
    ctx.data_mut(|d|d.insert_temp(key,SettingsReaderFooterStamp{pass,row,visit,opened,track,clip,directions}));
}
fn read_reader_footer(ctx:&egui::Context,row:egui::Id,visit:u64,opened:u64)->Option<(bool,bool)>{
    if !reader_footer_focus(row){return None;}
    if ctx.viewport_id()!=egui::ViewportId::ROOT || ctx.will_discard(){return Some((false,false));}
    let pass=settings_paint::SettingsPaintPass::current(ctx);
    // An exact Reader focus whose freshly painted proof has retired is not
    // permission to fall back to a generic Select (e.g. unknown readback).
    let key=settings_reader_footer_key(ctx);
    Some(ctx.data(|d|d.get_temp::<SettingsReaderFooterStamp>(key))
        .filter(|stamp|stamp.pass==pass && stamp.row==row && stamp.visit==visit && stamp.opened==opened
            && storage_row_whole(stamp.track,stamp.clip.intersect(ctx.content_rect())))
        .map_or((false,false),|stamp|stamp.directions))
}

#[cfg(test)]
#[test]
fn w52_reader_footer_requires_current_actual_rail_and_never_borrows_old_focus(){
    use egui::{Id,Rect,pos2,vec2};
    use host::dropdowns::{WideSlider,WideSliderKind};
    let reader=WideSlider{kind:WideSliderKind::Reader,steps:101,enabled:true};
    let disabled=WideSlider{enabled:false,..reader};
    let other=WideSlider{kind:WideSliderKind::TextScale,..reader};
    let wrong_steps=WideSlider{steps:2,..reader};
    for key in READER_FOOTER_ROWS{
        assert!(reader_footer_row(host::ACCESSIBILITY,key,WideSliderKind::Reader));
        assert!(!reader_footer_row(host::DISPLAY,key,WideSliderKind::Reader));
        assert!(!reader_footer_row(host::ACCESSIBILITY,key,WideSliderKind::TextScale));
    }
    assert!(!reader_footer_row(host::ACCESSIBILITY,"disp-reader-language",WideSliderKind::Reader));

    let ctx=egui::Context::default();
    let screen=Rect::from_min_size(pos2(0.,0.),vec2(850.,500.));
    let ids=READER_FOOTER_ROWS.map(|key|Id::unique(("bp-set-row",host::ACCESSIBILITY,key)));
    let ordinary=Id::unique(("bp-set-row",host::ACCESSIBILITY,"disp-reader-language"));
    for scale in [1.0,1.25,1.42,1.5]{
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let ctx=ui.ctx();
            let rect=Rect::from_min_size(pos2(20.,35.),vec2(690.,48.*scale));
            let track=host::dropdowns::settings_wide_slider_track(rect,WideSliderKind::Reader,scale).0;
            let clip=track.expand(2.);
            assert!(storage_row_whole(track,clip));
            let partial=clip.with_max_y(track.center().y);
            let steps=|allow,slider,fraction,ends,clip|
                reader_footer_directions(allow,slider,fraction,ends,track,clip);
            assert_eq!(steps(true,reader,Some(0.5),(false,false),clip),(true,true));
            assert_eq!(steps(true,reader,Some(0.),(true,false),clip),(false,true));
            assert_eq!(steps(true,reader,Some(1.),(false,true),clip),(true,false));
            assert_eq!(steps(true,reader,Some(0.),(false,false),clip),(false,true));
            assert_eq!(steps(true,reader,Some(1.),(false,false),clip),(true,false));
            assert_eq!(steps(true,reader,Some(0.4),(true,true),clip),(false,false));
            assert_eq!(steps(false,reader,Some(0.5),(false,false),clip),(false,false));
            assert_eq!(steps(true,disabled,Some(0.5),(false,false),clip),(false,false));
            assert_eq!(steps(true,other,Some(0.5),(false,false),clip),(false,false));
            assert_eq!(steps(true,wrong_steps,Some(0.5),(false,false),clip),(false,false));
            assert_eq!(steps(true,reader,None,(false,false),clip),(false,false));
            assert_eq!(steps(true,reader,Some(f32::NAN),(false,false),clip),(false,false));
            assert_eq!(steps(true,reader,Some(1.1),(false,false),clip),(false,false));
            assert_eq!(steps(true,reader,Some(0.5),(false,false),partial),(false,false));

            assert_eq!(read_reader_footer(ctx,ids[0],7,19),Some((false,false)));
            assert_eq!(read_reader_footer(ctx,ordinary,7,19),None);
            // Focus/visit/callback/next-frame retirement are separate. The
            // same-pass current rail, not a remembered ID, owns Adjust.
            publish_reader_footer(ctx,ids[0],7,19,track,clip,(true,true));
            assert_eq!(read_reader_footer(ctx,ids[0],7,19),Some((true,true)));
            assert_eq!(read_reader_footer(ctx,ids[1],7,19),Some((false,false)));
            assert_eq!(read_reader_footer(ctx,ids[0],8,19),Some((false,false)));
            assert_eq!(read_reader_footer(ctx,ids[0],7,20),Some((false,false)));
            publish_reader_footer(ctx,ids[1],7,19,track,clip,(true,false));
            assert_eq!(read_reader_footer(ctx,ids[0],7,19),Some((false,false)));
            assert_eq!(read_reader_footer(ctx,ids[1],7,19),Some((true,false)));
            publish_reader_footer(ctx,ids[2],7,19,track,partial,(true,true));
            assert_eq!(read_reader_footer(ctx,ids[2],7,19),Some((false,false)));
            clear_reader_footer(ctx);
            assert_eq!(read_reader_footer(ctx,ids[2],7,19),Some((false,false)));
            publish_reader_footer(ctx,ids[2],7,19,track,clip,(false,true));
            assert_eq!(read_reader_footer(ctx,ids[2],7,19),Some((false,true)));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut next=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert_eq!(read_reader_footer(ui.ctx(),ids[2],7,19),Some((false,false)));
            assert_eq!(read_reader_footer(ui.ctx(),ordinary,7,19),None);
        });
        crate::test_textures::finish_frame(&ctx, &mut next);
    }
}

// The actual Display/TextScale row owns this proof. A settings-wide scale
// readback or a saved focus id cannot authorize a direction by itself.
#[derive(Clone, Copy)]
struct SettingsScaleFooterStamp {
    pass: settings_paint::SettingsPaintPass,
    row: egui::Id,
    section: usize,
    visit: u64,
    opened: u64,
    directions: (bool, bool),
}

fn settings_scale_footer_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("w52-settings-scale-footer", ctx.viewport_id()))
}

fn clear_scale_footer(ctx: &egui::Context) {
    let key = settings_scale_footer_key(ctx);
    ctx.data_mut(|data| data.remove::<SettingsScaleFooterStamp>(key));
}

#[cfg(test)]
fn scale_fixture_probe() -> egui::Id {
    egui::Id::unique("m29zi-scale-fixture")
}


fn scale_footer_row(section: usize, key: &str, kind: host::dropdowns::WideSliderKind) -> bool {
    use host::dropdowns::WideSliderKind::{AccessibilityViewScale, TextScale, ViewScale};
    matches!((section, key, kind), (host::DISPLAY, "gen-scale", ViewScale)
        | (host::ACCESSIBILITY, "gen-scale", AccessibilityViewScale)
        | (host::DISPLAY | host::ACCESSIBILITY, "disp-acc-text-scale", TextScale))
}

fn scale_footer_directions(allowed: bool, fraction: Option<f32>, (at_start, at_end): (bool, bool),
    track: egui::Rect, clip: egui::Rect) -> (bool, bool)
{
    let finite = [track.min.x, track.min.y, track.max.x, track.max.y,
        clip.min.x, clip.min.y, clip.max.x, clip.max.y].into_iter().all(f32::is_finite);
    if !allowed || !fraction.is_some_and(|v| (0.0..=1.0).contains(&v)) || !finite
        || !track.is_positive() || !clip.is_positive() || !clip.contains_rect(track)
    {
        return (false, false);
    }
    (!at_start, !at_end)
}

fn publish_scale_footer(ctx: &egui::Context, row: egui::Id, section: usize, visit: u64, opened: u64,
    directions: (bool, bool))
{
    let pass = settings_paint::SettingsPaintPass::current(ctx);
    let key = settings_scale_footer_key(ctx);
    ctx.data_mut(|data| data.insert_temp(key, SettingsScaleFooterStamp {
        pass, row, section, visit, opened, directions,
    }));
}

fn read_scale_footer(ctx: &egui::Context, row: egui::Id, section: usize, visit: u64, opened: u64)
    -> Option<(bool, bool)>
{
    if ctx.viewport_id() != egui::ViewportId::ROOT || ctx.will_discard() { return None; }
    let key = settings_scale_footer_key(ctx);
    let pass = settings_paint::SettingsPaintPass::current(ctx);
    ctx.data(|data| data.get_temp::<SettingsScaleFooterStamp>(key))
        .filter(|s| s.pass == pass && s.row == row && s.section == section
            && s.visit == visit && s.opened == opened)
        .map(|s| s.directions)
}

#[cfg(test)]
#[test]
fn w52_settings_scale_footer_only_reports_exact_current_rendered_steps() {
    use egui::{Id, Rect, pos2, vec2};
    use host::dropdowns::WideSliderKind::{TextScale, ViewScale};
    assert!(scale_footer_row(host::DISPLAY, "gen-scale", ViewScale));
    assert!(scale_footer_row(host::ACCESSIBILITY, "disp-acc-text-scale", TextScale));
    assert!(scale_footer_row(host::ACCESSIBILITY, "gen-scale", host::dropdowns::WideSliderKind::AccessibilityViewScale));
    assert!(!scale_footer_row(host::ACCESSIBILITY, "gen-scale", ViewScale));
    assert!(!scale_footer_row(host::DISPLAY, "gen-scale", host::dropdowns::WideSliderKind::AccessibilityViewScale));
    assert!(!scale_footer_row(host::INTERFACE, "gen-scale", ViewScale));
    assert!(!scale_footer_row(host::DISPLAY, "disp-auto-ui-scale", ViewScale));
    for scale in [1.0, 1.15, 1.25, 1.42, 1.5] {
        let track = Rect::from_min_size(pos2(70.0, 80.0), vec2(140.0, 24.0) * scale);
        let clip = track.expand(2.0);
        let steps = |enabled, fraction, ends, clip|
            scale_footer_directions(enabled, fraction, ends, track, clip);
        assert_eq!(steps(true, Some(0.0), (true, false), clip), (false, true));
        assert_eq!(steps(true, Some(1.0), (false, true), clip), (true, false));
        assert_eq!(steps(true, Some(0.5), (false, false), clip), (true, true));
        assert_eq!(steps(false, Some(0.5), (false, false), clip), (false, false));
        assert_eq!(steps(true, Some(0.5), (false, false), clip.with_max_y(track.center().y)), (false, false));
    }
    let ctx = egui::Context::default();
    let row = Id::unique(("bp-set-row", host::DISPLAY, "gen-scale"));
    crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
        let ctx = ui.ctx();
        publish_scale_footer(ctx, row, host::DISPLAY, 5, 11, (true, false));
        assert_eq!(read_scale_footer(ctx, row, host::DISPLAY, 5, 11), Some((true, false)));
        assert_eq!(read_scale_footer(ctx, row, host::DISPLAY, 6, 11), None);
        assert_eq!(read_scale_footer(ctx, row, host::DISPLAY, 5, 12), None);
        assert_eq!(read_scale_footer(ctx, row, host::ACCESSIBILITY, 5, 11), None);
        assert_eq!(read_scale_footer(ctx, row.with("old"), host::DISPLAY, 5, 11), None);
    }));
    crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
        let ctx = ui.ctx();
        assert_eq!(read_scale_footer(ctx, row, host::DISPLAY, 5, 11), None);
        publish_scale_footer(ctx, row, host::DISPLAY, 5, 11, (false, false));
        clear_scale_footer(ctx);
        assert_eq!(read_scale_footer(ctx, row, host::DISPLAY, 5, 11), None);
    }));
}

#[cfg(test)]
#[test]
fn w30_settings_audio_adjust_requires_actual_complete_range_and_available_direction() {
    use egui::{pos2, vec2, Rect};
    for scale in [1.0, 1.3, 1.5] {
        let track = Rect::from_min_size(pos2(10., 20.), vec2(160., 32.) * scale);
        let full = track.expand(2.);
        let partial = Rect::from_min_max(track.min, pos2(track.right(), track.bottom()-1.));
        assert_eq!(audio_footer_steps(true, Some(25), 100, false, false, track, full), (true, true));
        assert_eq!(audio_footer_steps(true, Some(0), 100, true, false, track, full), (false, true));
        assert_eq!(audio_footer_steps(true, Some(100), 100, false, true, track, full), (true, false));
        assert_eq!(audio_footer_steps(true, Some(20), 0, false, true, track, full), (true, false));
        assert_eq!(audio_footer_steps(false, Some(25), 100, false, false, track, full), (false, false));
        assert_eq!(audio_footer_steps(true, None, 100, false, false, track, full), (false, false));
        assert_eq!(audio_footer_steps(true, Some(25), 100, false, false, track, partial), (false, false));
    }
}

#[cfg(test)]
#[test]
fn w30_settings_audio_footer_receipt_is_current_pass_visit_and_row_only() {
    use egui::{pos2, vec2, Id, Rect};
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0., 0.), vec2(400., 300.));
    let track = Rect::from_min_size(pos2(30., 40.), vec2(180., 30.));
    let row = Id::new("actual audio fixture");
    let other = Id::new("other row");
    let mut frame = 0;
    for _ in 0..2 {
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert_eq!(read_audio_footer(ui.ctx(), row, 9, 11), None, "old pass cannot grant new hint");
            publish_audio_footer(ui.ctx(), row, 9, 11, track, screen, (frame == 0, true));
            assert_eq!(read_audio_footer(ui.ctx(), row, 9, 11), Some((frame == 0, true)));
            assert_eq!(read_audio_footer(ui.ctx(), other, 9, 11), None);
            assert_eq!(read_audio_footer(ui.ctx(), row, 10, 11), None);
            assert_eq!(read_audio_footer(ui.ctx(), row, 9, 12), None);
            publish_audio_footer(ui.ctx(), row, 9, 11, track, Rect::NOTHING, (false, false));
            assert_eq!(read_audio_footer(ui.ctx(), row, 9, 11), Some((false, false)),
                "rendered unavailable range is not a Select button");
            frame += 1;
            let actual = Id::unique(("bp-set-row", host::AUDIO, "audio-master-volume"));
            publish_audio_footer(ui.ctx(), actual, 9, 11, track, screen, (true, true));
            clear_audio_footer(ui.ctx());
            assert_eq!(read_audio_footer(ui.ctx(), actual, 9, 11), None,
                "new layout clears earlier same-pass real row proof");
        }));
    }
}

// A direct Properties -> Manage visit may target a game that is not
// running. Never borrow a different game's session or authorize capture.
#[derive(Clone, Copy)]
struct RecordingSettingsLink {
    game: model::AppId,
    login: (u64, u64, u64),
    visit: u64,
    depth: usize,
}

impl RecordingSettingsLink {
    fn key(ctx: &egui::Context) -> egui::Id {
        egui::Id::new(("recording-properties-link", ctx.viewport_id()))
    }

    fn login(f: &host::Frame) -> Option<(u64, u64, u64)> {
        Some((crate::bigpicture::signed_recording_owner(f.app)?,
            f.app.state.launch_epoch, f.app.qam_identity_epochs().0))
    }

    fn current(self, stack: &[host::Page], visit: u64, login: Option<(u64, u64, u64)>) -> bool {
        self.game != 0 && login == Some(self.login) && self.visit == visit
            && stack.len() == self.depth && stack.ends_with(&[host::Page::GameManage(self.game), host::Page::Settings])
    }
}

fn recording_parameter_mode(global: RecordingMode,
    policy: Result<crate::bigpicture::GameRecordingPolicy, &'static str>) -> RecordingMode {
    if global == RecordingMode::Manual
        && host::property_input::recording_preference_readout(global, policy).effective == RecordingMode::Background
    {
        RecordingMode::Background
    } else { global }
}

fn recording_parameters_for_visit(bp: &host::BigPicture, f: &host::Frame,
    ctx: &egui::Context, global: RecordingMode) -> RecordingMode {
    if global != RecordingMode::Manual { return global; }
    let game = if matches!(bp.stack.as_slice(), [.., host::Page::GameManage(_), host::Page::Settings]) {
        let key = RecordingSettingsLink::key(ctx);
        ctx.data(|d| d.get_temp::<RecordingSettingsLink>(key))
            .filter(|link| link.current(&bp.stack, bp.page_focus_epoch, RecordingSettingsLink::login(f)))
            .map(|link| link.game)
    } else {
        crate::bigpicture::recording_identity(f.app)
            .filter(|&(owner, game, revision)| f.app.recording_ui.matches_session(owner,
                f.app.state.launch_epoch, Some((owner, game, revision))))
            .map(|(_, game, _)| game)
    };
    game.map_or(global, |id| recording_parameter_mode(global, crate::bigpicture::game_recording_policy(f.app, id)))
}

/// Native recording only filters rows; the shared production row owns its
/// translated note, value, limit and activation semantics.
fn steam_recording_parameter_visible(mode: crate::bigpicture::system::recording::RecordingMode, choice_key: Option<&str>) -> bool {
    use crate::bigpicture::system::recording::RecordingMode;
    mode != RecordingMode::Off
        && !(choice_key==Some("rec-buffer-min") && mode!=RecordingMode::Background)
}

// The three global cards are a preference, not a projection of the
// currently running game's scoped permission/override.
const GLOBAL_RECORDING_MODES: [crate::bigpicture::system::recording::RecordingMode; 3] = {
    use crate::bigpicture::system::recording::RecordingMode::*;
    [Off, Manual, Background]
};

fn global_recording_mode_index(mode: crate::bigpicture::system::recording::RecordingMode) -> usize {
    GLOBAL_RECORDING_MODES.iter().position(|&item| item == mode).expect("all recording modes")
}

fn commit_presented_recording_mode(
    change: host::ChoiceChange,
    shown: RecordingMode,
    current: RecordingMode,
    persist: impl FnOnce(RecordingMode) -> std::io::Result<RecordingMode>,
) -> std::io::Result<bool> {
    if shown != current {
        return Err(std::io::Error::other(t!("Recording state changed")));
    }
    persist_recording_mode_choice(change, current, persist)
}

/// A mode choice first commits the global preference. Selecting the same
/// value does not touch persistence, capture or the current review.
fn persist_recording_mode_choice(
    change: host::ChoiceChange,
    current: crate::bigpicture::system::recording::RecordingMode,
    persist: impl FnOnce(crate::bigpicture::system::recording::RecordingMode)
        -> std::io::Result<crate::bigpicture::system::recording::RecordingMode>,
) -> std::io::Result<bool> {
    let next = change.item(&GLOBAL_RECORDING_MODES, current);
    if next == current {
        return Ok(false);
    }
    if persist(next)? != next {
        return Err(std::io::Error::other(t!("Recording state changed")));
    }
    Ok(true)
}

fn finish_recording_mode_choice(
    result: std::io::Result<bool>,
    revoke: impl FnOnce(),
) -> Option<String> {
    match result {
        Ok(true) => {
            revoke();
            None
        }
        Ok(false) => None,
        Err(error) => Some(error.to_string()),
    }
}

fn steam_recording_session_row(row: &Row) -> bool {
    matches!(row, Row::Info { .. })
        || matches!(row, Row::Button { key, .. } if recording_button_for_key(key)
            .is_some_and(|button| !matches!(button, RecordingSettingsButton::Manage | RecordingSettingsButton::Help))
            || key.starts_with("rec-job-cancel-"))
}

fn partition_steam_recording_rows(
    parameter_mode: crate::bigpicture::system::recording::RecordingMode,
    rows: Vec<Row>,
) -> (Vec<Row>, Vec<Row>) {
    let mut parameters = Vec::new();
    let mut session_rows = Vec::new();
    for row in rows {
        // Current-game readbacks/actions are not global recording parameters.
        if steam_recording_session_row(&row) {
            session_rows.push(row);
            continue;
        }
        let choice_key = match &row {
            Row::Choice { key, .. } => Some(key.as_str()),
            _ => None,
        };
        if steam_recording_parameter_visible(parameter_mode, choice_key) {
            parameters.push(row);
        }
    }
    (parameters, session_rows)
}

fn recording_manual_ticket(control: &crate::bigpicture::RecordingControlSnapshot) -> Option<u64> {
    use crate::app::client_lifecycle::RecentRecordingState;
    use crate::bigpicture::system::recording::RecordingMode;
    if control.mode == RecordingMode::Manual && !control.reviewing && !control.awaiting_return
        && !control.review_elsewhere && !matches!(&control.recent, Some(RecentRecordingState::Saving))
        && !control.can_revoke {
        control.manual_ticket.filter(|ticket| *ticket != 0)
    } else { None }
}

use crate::app::client_lifecycle::{RecordingIdentity, RecentRecordingState, RecordingSurface};
use crate::bigpicture::{RecordingControlSnapshot, RecordingUiAction};
use crate::bigpicture::system::recording::{RecordingMode, RecordingScope, RecordingState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordingSettingsButton {
    Manage, Help, Review, Confirm, Cancel, SaveManual(u64),
    AskDiscard(u64), ConfirmDiscard(u64), CancelDiscard(u64), SaveRecent, Stop, RevokeSealed,
}

impl RecordingSettingsButton {
    fn base_key(self) -> String {
        match self {
            Self::Manage => "rec-manage".into(),
            Self::Help => "rec-help".into(),
            Self::Review => "rec-consent-review".into(),
            Self::Confirm => "rec-consent-approve".into(),
            Self::Cancel => "rec-consent-cancel".into(),
            Self::SaveManual(ticket) => format!("rec-manual-save-{ticket}"),
            Self::AskDiscard(ticket) => format!("rec-manual-discard-{ticket}"),
            Self::ConfirmDiscard(ticket) => format!("rec-manual-confirm-discard-{ticket}"),
            Self::CancelDiscard(ticket) => format!("rec-manual-cancel-discard-{ticket}"),
            Self::SaveRecent => "rec-sealed-save".into(),
            Self::Stop => "rec-revoke".into(),
            Self::RevokeSealed => "rec-revoke-sealed".into(),
        }
    }

    fn scoped_key(self, lease: u64) -> String { format!("{}@{lease}", self.base_key()) }

    fn action(self) -> Option<RecordingUiAction> {
        match self {
            Self::Review => Some(RecordingUiAction::Review),
            Self::Confirm => Some(RecordingUiAction::Confirm),
            Self::Cancel => Some(RecordingUiAction::Cancel),
            Self::SaveManual(ticket) => Some(RecordingUiAction::SaveManual(ticket)),
            Self::ConfirmDiscard(ticket) => Some(RecordingUiAction::DiscardManual(ticket)),
            Self::SaveRecent => Some(RecordingUiAction::SaveRecent),
            Self::Stop | Self::RevokeSealed => Some(RecordingUiAction::Revoke),
            Self::Manage | Self::Help | Self::AskDiscard(_) | Self::CancelDiscard(_) => None,
        }
    }

    fn cta(self) -> &'static str {
        match self {
            Self::Manage => t!("Manage"),
            Self::Help => t!("View FAQ"),
            Self::Review => t!("Continue"),
            Self::Confirm => t!("Confirm"),
            Self::Cancel | Self::CancelDiscard(_) => t!("Cancel"),
            Self::SaveManual(_) | Self::SaveRecent => t!("Save"),
            Self::AskDiscard(_) | Self::ConfirmDiscard(_) => t!("Discard|recording"),
            Self::Stop => t!("Stop"),
            Self::RevokeSealed => recording_missing_text(RecordingMissingText::Revoke),
        }
    }

    fn title(self, mode: RecordingMode) -> &'static str {
        match self {
            Self::Manage => t!("Manage recordings"),
            Self::Help => t!("View FAQ"),
            Self::Review => recording_missing_text(RecordingMissingText::Review),
            Self::Confirm => t!("Allow video recording for this game"),
            Self::Cancel | Self::CancelDiscard(_) => t!("Cancel"),
            Self::SaveManual(_) => recording_missing_text(RecordingMissingText::SaveManual),
            Self::AskDiscard(_) | Self::ConfirmDiscard(_) => recording_missing_text(RecordingMissingText::DiscardManual),
            Self::SaveRecent => t!("Save 30s clip"),
            Self::Stop if mode == RecordingMode::Manual => t!("Stop and save recording"),
            Self::Stop => t!("Stop recording"),
            Self::RevokeSealed => recording_missing_text(RecordingMissingText::RevokePermission),
        }
    }
}

fn recording_button_for_key(key: &str) -> Option<RecordingSettingsButton> {
    use RecordingSettingsButton as B;
    let key = key.strip_suffix(".disabled").unwrap_or(key);
    let (base, lease) = key.split_once('@').map_or((key, None), |(base, suffix)| (base, Some(suffix)));
    if lease.is_some_and(|s| s.parse::<u64>().ok().filter(|n| *n != 0).is_none()) { return None; }
    let number = |prefix| base.strip_prefix(prefix).and_then(|s| s.parse::<u64>().ok()).filter(|n| *n != 0);
    Some(match base {
        "rec-manage" => B::Manage, "rec-help" => B::Help,
        "rec-consent-review" => B::Review, "rec-consent-approve" => B::Confirm, "rec-consent-cancel" => B::Cancel,
        "rec-sealed-save" => B::SaveRecent, "rec-revoke" => B::Stop, "rec-revoke-sealed" => B::RevokeSealed,
        _ => {
            if let Some(n) = number("rec-manual-save-") { B::SaveManual(n) }
            else if let Some(n) = number("rec-manual-confirm-discard-") { B::ConfirmDiscard(n) }
            else if let Some(n) = number("rec-manual-cancel-discard-") { B::CancelDiscard(n) }
            else { B::AskDiscard(number("rec-manual-discard-")?) }
        }
    })
}

#[derive(Clone, Copy)]
enum RecordingMissingText { Review, SaveManual, DiscardManual, ConfirmDiscard, RevokePermission, Revoke, Changed }
fn recording_missing_text(text: RecordingMissingText) -> &'static str {
    // These precise distinctions are absent in the current catalogs. As in
    // QAM's manual recording review, provide the native Chinese UI wording
    // until B4 synchronizes localization; all other locales use i18n fallback.
    use RecordingMissingText::*;
    if i18n::language() == i18n::Lang::SimplifiedChinese {
        return match text {
            Review => "查看录制授权", SaveManual => "保存录制", DiscardManual => "丢弃录制",
            ConfirmDiscard => "确定丢弃本次录制吗？此操作无法撤销。",
            RevokePermission => "撤销录制授权", Revoke => "撤销", Changed => "录制状态已变化，请重新选择",
        };
    }
    match text {
        Review => t!("Review recording permission"), SaveManual => t!("Save recording"),
        DiscardManual => t!("Discard recording"), ConfirmDiscard => t!("Discard this recording? This cannot be undone."),
        RevokePermission => t!("Revoke recording permission"), Revoke => t!("Revoke"), Changed => t!("Recording state changed"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordingSettingsAuthority {
    login: u64,
    launch: Option<RecordingIdentity>,
    target: Option<RecordingScope>,
    sealed_scope: Option<RecordingScope>,
    sealed_ticket: Option<std::time::Instant>,
    manual_ticket: Option<u64>,
    active: Option<(Option<u32>, u64)>,
    mode: RecordingMode,
    reviewing: bool,
    awaiting_return: bool,
    review_elsewhere: bool,
    can_review: bool,
    can_save: bool,
    can_revoke: bool,
}

impl RecordingSettingsAuthority {
    fn from_control(login: u64, launch: Option<RecordingIdentity>, target: Option<RecordingScope>,
        sealed_scope: Option<RecordingScope>, sealed_ticket: Option<std::time::Instant>,
        control: &RecordingControlSnapshot) -> Self {
        let active = match &control.state {
            Some(RecordingState::Recording { started_unix_secs, app_id }) => Some((*app_id, *started_unix_secs)),
            _ => None,
        };
        Self { login, launch, target, sealed_scope, sealed_ticket, manual_ticket: recording_manual_ticket(control),
            active, mode: control.mode, reviewing: control.reviewing, awaiting_return: control.awaiting_return,
            review_elsewhere: control.review_elsewhere, can_review: control.can_review, can_save: control.can_save,
            can_revoke: control.can_revoke }
    }

    fn available(&self) -> bool { self.login != 0 && self.launch.is_some() && self.target.is_some() }

    fn same_consent_target(&self, previous: &Self) -> bool {
        self.available() && self.login == previous.login && self.launch == previous.launch
            && self.target == previous.target && self.mode == previous.mode
    }

    fn review_open(&self) -> bool { self.reviewing || self.awaiting_return || self.review_elsewhere }
}

#[derive(Clone, Debug)]
struct SettingsRecordingVisit {
    lease: u64,
    frame: u64,
    page_epoch: u64,
    authority: RecordingSettingsAuthority,
    // Local, visible ownership of a Review or destructive discard review.
    consent_started: Option<u64>,
    discard_review: Option<(u64, u64)>,
}

fn next_recording_lease() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl SettingsRecordingVisit {
    fn new(frame: u64, page_epoch: u64, authority: RecordingSettingsAuthority) -> Self {
        Self { lease: next_recording_lease(), frame, page_epoch, authority,
            consent_started: None, discard_review: None }
    }

    fn observe(&mut self, frame: u64, page_epoch: u64, authority: RecordingSettingsAuthority, on_rail: bool) {
        let continuous = self.page_epoch == page_epoch && frame.wrapping_sub(self.frame) <= 1;
        let changed = self.authority != authority;
        if !continuous || changed || (on_rail && (self.discard_review.is_some() || self.consent_started.is_some())) {
            let consent = if continuous && !on_rail && authority.reviewing
                && self.authority.same_consent_target(&authority)
                && self.authority.can_review && !self.authority.review_open() {
                self.consent_started
            } else { None };
            self.lease = next_recording_lease();
            self.authority = authority;
            self.consent_started = consent;
            self.discard_review = None;
        }
        self.frame = frame;
        self.page_epoch = page_epoch;
    }

    fn current(&self, lease: u64, frame: u64, page_epoch: u64, authority: &RecordingSettingsAuthority) -> bool {
        self.lease == lease && self.frame == frame && self.page_epoch == page_epoch && &self.authority == authority
    }

    fn permits(&self, button: RecordingSettingsButton, frame: u64) -> bool {
        use RecordingSettingsButton as B;
        let a = &self.authority;
        // Revocation and cancellation are fail-safe controls: requiring a fresh
        // acquisition target when the capture is stopping would remove Stop.
        (a.login != 0 && a.launch.is_some()) && match button {
            B::Review => a.available() && a.can_review && !a.review_open(),
            B::Confirm => a.available() && a.reviewing && self.consent_started.is_some_and(|opened| frame > opened),
            B::Cancel => a.review_open(),
            B::SaveManual(ticket) | B::AskDiscard(ticket) => a.sealed_scope.is_some()
                && a.manual_ticket == Some(ticket) && self.discard_review.is_none(),
            B::ConfirmDiscard(ticket) => a.sealed_scope.is_some() && a.manual_ticket == Some(ticket)
                && self.discard_review.is_some_and(|(expected, opened)| expected == ticket && frame > opened),
            B::CancelDiscard(ticket) => a.sealed_scope.is_some() && a.manual_ticket == Some(ticket)
                && self.discard_review.is_some_and(|(expected, _)| expected == ticket),
            B::SaveRecent => a.can_save && a.sealed_scope.is_some() && a.sealed_ticket.is_some(),
            // The backend's can_revoke is authoritative even during starting/
            // stopping transitions when the presentation state is not Recording.
            B::Stop => a.can_revoke && (a.active.is_some() || a.sealed_scope.is_none()),
            B::RevokeSealed => a.can_revoke && a.active.is_none() && a.sealed_scope.is_some(),
            B::Manage | B::Help => false,
        }
    }

    fn open_discard(&mut self, ticket: u64, frame: u64) {
        self.discard_review = Some((ticket, frame));
        self.lease = next_recording_lease(); // a fresh positive edge must use the new widgets
    }

    fn close_discard(&mut self) {
        self.discard_review = None;
        self.lease = next_recording_lease();
    }
}

fn recording_settings_visit_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("bp-recording-settings-visit", ctx.viewport_id()))
}

/// The leading groups follow official Odin 3 shots o-76/o-78..o-82.
/// A divider has neither a Settings page nor a focus target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RailEntry {
    Live(usize),
    Unavailable(&'static str),
    Divider,
}

use RailEntry::{Divider, Live, Unavailable};

const CAPTURED_PREFIX: &[RailEntry] = &[
    Live(host::SYSTEM),
    Live(host::INTERNET),
    Live(host::STORAGE),
    Live(host::BLUETOOTH),
    Divider,
    Live(host::DISPLAY),
    Live(host::POWER),
    Live(host::AUDIO),
    Live(host::CONTROLLER),
    Live(host::KEYBOARD),
    Live(host::APPEARANCE),
    Live(host::ACCESSIBILITY),
    Live(host::SECURITY),
    Divider,
];

// One Steam Game Mode rail for launcher and overlay. Remote Play is promoted
// to the existing readout only by the launcher's capability projection.
// The product hides Home by request; Library and Store are captured destinations.
// There is no supported Settings/Developer backend or capability to dispatch.
const CAPTURED_TAIL: &[RailEntry] = &[
    Live(host::NOTIFICATIONS),
    Live(host::FRIENDS_CHAT),
    Live(host::DOWNLOADS),
    Live(host::CLOUD_READOUT),
    Live(host::OVERLAY),
    #[cfg(target_os = "linux")]
    Live(host::COMPATIBILITY),
    #[cfg(not(target_os = "linux"))]
    Unavailable("Compatibility"),
    Live(host::FAMILY_READOUT),
    Unavailable("Remote Play"),
    Live(host::GAME_RECORDING),
    Divider,
    Live(host::LIBRARY),
    Live(host::STORE_SETTINGS),
];

impl RailEntry {
    pub(crate) fn section(self) -> Option<usize> {
        if let Self::Live(index) = self { Some(index) } else { None }
    }

    /// A read-only rail caption, never a focusable action or a fabricated backend.
    pub(crate) fn unavailable_label(self) -> Option<&'static str> {
        Some(match self {
            Self::Unavailable("Remote Play") => t!("Remote Play"),
            Self::Unavailable("Compatibility") => t!("Compatibility"),
            Self::Unavailable(name) => i18n::tr(name),
            _ => return None,
        })
    }

    #[cfg(test)]
    pub(crate) fn unavailable_name(self) -> Option<&'static str> {
        if let Self::Unavailable(name) = self { Some(name) } else { None }
    }
}

pub(crate) fn rail_entries() -> impl Iterator<Item = RailEntry> {
    CAPTURED_PREFIX.iter().chain(CAPTURED_TAIL).copied()
}

pub(crate) fn launcher_rail_entries() -> impl Iterator<Item = RailEntry> {
    rail_entries()
}

// Validate a deep link against the same live entries used for hit registration.
// Preserve stable host indices (including non-Steam categories) without exposing
// their row builders as a fallback route in Steam Game Mode.
fn steam_section(section: usize, launcher: bool) -> usize {
    if rail_entries().any(|entry| host::gap1a::reference_slot(entry, launcher).section() == Some(section)) {
        section
    } else {
        host::SYSTEM
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RailSlot {
    pub entry: RailEntry,
    pub top: f32,
    pub height: f32,
}

/// One geometry for drawing, hit registration, focus reveal and scrollbar
/// limits. A group gap consumes only its own height, not a full item slot.
pub(crate) fn layout_rail_rows(
    entries: impl IntoIterator<Item = RailEntry>,
    row_height: f32,
    row_gap: f32,
    divider_height: f32,
) -> (Vec<RailSlot>, f32) {
    layout_rail_rows_with_gaps(entries, row_height, row_gap, |_| divider_height)
}

fn launcher_group_gap(index: usize, rail_scale: f32) -> f32 {
    const GROUP_GAPS: [f32; 3] = [17.0, 16.5, 17.0];
    GROUP_GAPS.get(index).copied().unwrap_or(16.0) * rail_scale
}

/// Fit the measured first-screen prefix through Downloads when our chrome
/// leaves slightly less room. Keep the same hit/paint pitch, at least 40 CSS px
/// and the physical touch floor. Tail categories still scroll as before.
pub(crate) fn fit_launcher_rail_row_height(height: f32, scale: f32, ppp: f32, min_hit_px: f32) -> f32 {
    let mut rows = 0;
    let mut dividers = 0;
    let mut gap_height = 0.0;
    for entry in launcher_rail_entries() {
        if entry == Divider {
            gap_height += launcher_group_gap(dividers, scale);
            dividers += 1;
        } else {
            rows += 1;
        }
        if entry == Live(host::DOWNLOADS) { break; }
    }
    let fitted = (height - gap_height - 1.0 / ppp) / rows as f32;
    let floor = settings_paint::launcher_rail_row_height(scale * (40.0 / 42.0), ppp, min_hit_px);
    settings_paint::launcher_rail_row_height(scale, ppp, min_hit_px).min(fitted.max(floor))
}

/// Captured CSS advances after Bluetooth, Security and Game Recording
/// in qa-dsh45. Convert once with the existing rail scale, not CSS DPR.
pub(crate) fn layout_launcher_rail_rows(
    entries: impl IntoIterator<Item = RailEntry>,
    row_height: f32,
    rail_scale: f32,
) -> (Vec<RailSlot>, f32) {
    layout_rail_rows_with_gaps(entries, row_height, 0.0, |i| launcher_group_gap(i, rail_scale))
}

fn layout_rail_rows_with_gaps(
    entries: impl IntoIterator<Item = RailEntry>,
    row_height: f32,
    row_gap: f32,
    divider_height: impl Fn(usize) -> f32,
) -> (Vec<RailSlot>, f32) {
    let pitch = row_height + row_gap;
    let mut rows = 0;
    let mut dividers = 0;
    let mut divider_extent = 0.0;
    let mut slots = Vec::new();
    for entry in entries {
        let top = rows as f32 * pitch + divider_extent;
        let height = if entry == Divider {
            let gap = divider_height(dividers);
            dividers += 1;
            divider_extent += gap;
            gap
        } else {
            rows += 1;
            row_height
        };
        slots.push(RailSlot { entry, top, height });
    }
    (slots, rows as f32 * pitch + divider_extent)
}

fn chat_font_radio_neighbor(rows: &[egui::Id], current: egui::Id,
    direction: crate::bigpicture::focus::Dir) -> Option<egui::Id>
{
    use crate::bigpicture::focus::Dir;
    let ids=crate::app::ChatFontSize::ALL.map(|size|
        egui::Id::unique(("bp-set-row",host::FRIENDS_CHAT,size.key())));
    if !ids.iter().all(|id| rows.contains(id)) {return None;}
    let i=ids.iter().position(|id| *id==current)?;
    match direction {
        Dir::Left if i>0 => Some(ids[i-1]),
        Dir::Right => Some(ids[(i+1).min(ids.len()-1)]),
        _ => None,
    }
}

#[test]
fn w52_chat_font_radio_direction_uses_actual_three_focus_ids_not_selection() {
    use crate::bigpicture::focus::Dir;
    let ids=crate::app::ChatFontSize::ALL.map(|size|
        egui::Id::unique(("bp-set-row",host::FRIENDS_CHAT,size.key())));
    assert_eq!(chat_font_radio_neighbor(&ids,ids[0],Dir::Right),Some(ids[1]));
    assert_eq!(chat_font_radio_neighbor(&ids,ids[1],Dir::Right),Some(ids[2]));
    assert_eq!(chat_font_radio_neighbor(&ids,ids[2],Dir::Right),Some(ids[2]));
    assert_eq!(chat_font_radio_neighbor(&ids,ids[2],Dir::Left),Some(ids[1]));
    assert_eq!(chat_font_radio_neighbor(&ids,ids[1],Dir::Left),Some(ids[0]));
    assert_eq!(chat_font_radio_neighbor(&ids,ids[0],Dir::Left),None); // root Back/rail
    assert_eq!(chat_font_radio_neighbor(&ids[..2],ids[1],Dir::Right),None);
    assert_eq!(chat_font_radio_neighbor(&ids,egui::Id::new("foreign"),Dir::Right),None);
    assert_eq!(chat_font_radio_neighbor(&ids,ids[1],Dir::Down),None);
}

fn row_key(row: &Row) -> Option<&str> {
    match row {
        Row::Radio { key, .. } => Some(*key),
        Row::Toggle { key, .. } | Row::Choice { key, .. } | Row::Button { key, .. } => Some(key),
        Row::Info { .. } | Row::DownloadReadout { .. } | Row::StorageTabs { .. } | Row::StorageBar { .. } | Row::ColorPreview { .. } => None,
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Row::SystemGroupHeading { .. } => None,
    }
}

// An old geometric direction cannot choose a replacement app when the
// current queue projection reorders, filters, or removes its former row.
// Some(None) means return to the actual Downloads rail, never an index.
fn download_readout_correction(
    prior: &[egui::Id], current: &[egui::Id], selected: Option<egui::Id>,
) -> Option<Option<egui::Id>> {
    let selected = selected.filter(|id| prior.contains(id))?;
    (prior != current).then(|| current.contains(&selected).then_some(selected))
}

#[test]
fn w50_queue_focus_reorder_remove_and_owner_replacement_never_use_an_index() {
    let app = |owner, login_epoch, app| host::DownloadReadoutKey { owner, login_epoch, app }.focus_id();
    let a = app(5, 17, 41);
    let b = app(5, 17, 42);
    let replacement = app(6, 17, 41);
    let next_login = app(5, 18, 41);
    let prior = [a,b];
    assert_eq!(download_readout_correction(&prior, &[b,a], Some(a)), Some(Some(a)));
    assert_eq!(download_readout_correction(&prior, &[b], Some(a)), Some(None));
    assert_eq!(download_readout_correction(&prior, &[replacement,b], Some(a)), Some(None));
    assert_eq!(download_readout_correction(&prior, &[next_login], Some(a)), Some(None));
    assert_eq!(download_readout_correction(&prior, &[], Some(a)), Some(None));
    assert_eq!(download_readout_correction(&prior, &prior, Some(a)), None);
    // An existing settings control or an explicit rail return is untouched.
    assert_eq!(download_readout_correction(&prior, &[b], Some(egui::Id::new("rail"))), None);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LauncherDisplayGroup {
    External,
    BuiltInScaling,
    GameLimit,
    Interface,
    Night,
}

impl LauncherDisplayGroup {
    fn title(self) -> &'static str {
        match self {
            Self::External => t!("External display mode"),
            Self::BuiltInScaling => t!("Built-in display scaling"),
            Self::GameLimit => t!("Games"),
            Self::Interface => t!("Interface scale"),
            Self::Night => t!("Night mode"),
        }
    }
}

fn launcher_display_group(row: &Row, scope: host::display::LauncherOutputScope) -> Option<LauncherDisplayGroup> {
    use LauncherDisplayGroup::*;
    use host::display::LauncherOutputScope as Scope;
    // The native internal-mode provider emits these actual row types in
    // idle, read-only and preview states. They share the built-in group;
    // classification never changes the original controls or action closures.
    if scope == Scope::InternalOnly && match row {
        Row::Toggle { key, .. } => key == "disp-internal-auto-resolution",
        Row::Choice { key, .. } => matches!(key.as_str(),
            "disp-internal-auto-resolution" | "disp-internal-resolution"),
        Row::Button { key, .. } => matches!(key.as_str(),
            "disp-internal-resolution-cancel" | "disp-internal-resolution-confirm"),
        _ => false,
    } {
        return Some(BuiltInScaling);
    }
    match row_key(row)? {
        // External Automatic is a toggle only with confirmed evidence; the
        // same-key locked Unknown choice belongs at exactly the same place.
        "disp-auto-resolution" | "disp-resolution" | "disp-auto-image-scale" if scope == Scope::External => Some(External),
        // The real game cap and launcher-wide view/text settings form the
        // built-in scaling group only when the active DSI-only topology is
        // positively known. They do not become physical panel mode writes.
        "disp-max-game-resolution" | "disp-auto-ui-scale" | "disp-acc-text-scale" | "gen-scale"
            if scope == Scope::InternalOnly => Some(BuiltInScaling),
        "disp-max-game-resolution" => Some(GameLimit),
        "disp-auto-ui-scale" | "disp-acc-text-scale" | "gen-scale" => Some(Interface),
        "disp-night-use-schedule" | "disp-night-mode" => Some(Night),
        _ => None,
    }
}

// The dormant internal provider emits a keyless Info, optionally followed
// by its locked MODE choice. The launcher projection puts precisely that
// resolution block between the actual color entry and the game cap. Inline
// colors have already been removed by settings_rows_for_skin. Use those
// typed neighboring controls, not localized Info label/value equality.
fn launcher_display_dormant_info(rows: &[Row], scope: host::display::LauncherOutputScope) -> Option<usize> {
    if scope != host::display::LauncherOutputScope::InternalOnly { return None; }
    let mut entries = rows.iter().enumerate().filter_map(|(index, row)| {
        matches!(row, Row::Button { key, .. } if key == host::display::DISPLAY_COLOR_DISCLOSURE)
            .then_some(index)
    });
    let color = entries.next()?;
    if entries.next().is_some() { return None; }
    let info = color + 1;
    if !matches!(rows.get(info), Some(Row::Info { .. })) { return None; }
    let cap = info + 1 + usize::from(matches!(rows.get(info + 1),
        Some(Row::Choice { key, at_start: true, at_end: true, .. }) if key == "disp-internal-resolution"));
    let mut caps = rows.iter().enumerate().filter_map(|(index, row)| {
        matches!(row, Row::Choice { key, .. } if key == "disp-max-game-resolution").then_some(index)
    });
    (caps.next() == Some(cap) && caps.next().is_none()).then_some(info)
}

fn launcher_display_heading(
    row: &Row, scope: host::display::LauncherOutputScope,
    dormant_info: bool, last: &mut Option<LauncherDisplayGroup>,
) -> Option<LauncherDisplayGroup> {
    let group = if scope == host::display::LauncherOutputScope::InternalOnly
        && dormant_info && matches!(row, Row::Info { .. })
    {
        LauncherDisplayGroup::BuiltInScaling
    } else {
        launcher_display_group(row, scope)?
    };
    if *last == Some(group) { return None; }
    *last = Some(group);
    Some(group)
}

// Display owns the Auto switch. An Auto draft or restored Auto preference
// has no manual control, but its genuine Save/Cancel actions remain in order.
fn project_display_view_slider(rows: &mut Vec<Row>, current: Option<egui::Id>) -> Option<egui::Id> {
    let auto = rows.iter().any(|row| matches!(row, Row::Toggle { key, on: true, .. }
        if key == "disp-auto-ui-scale"));
    if !auto { return None; }
    rows.retain(|r| row_key(r) != Some("gen-scale"));
    let manual = egui::Id::unique(("bp-set-row", host::DISPLAY, "gen-scale"));
    (current == Some(manual)).then(|| egui::Id::unique(("bp-set-row", host::DISPLAY, "disp-auto-ui-scale")))
}

fn group_launcher_display_image_scale(rows: &mut [Row]) {
    // The existing image switch edits the docked output; keep it with the
    // output-mode pair instead of between the launcher auto and manual scales.
    // Move the actual Row with its original key, closure and disabled state.
    let Some(image) = rows.iter().position(|row| row_key(row) == Some("disp-auto-image-scale")) else {
        return;
    };
    if let Some(next_group) = rows[..image].iter().position(|row| {
        matches!(launcher_display_group(row, host::display::LauncherOutputScope::External),
            Some(LauncherDisplayGroup::GameLimit | LauncherDisplayGroup::Interface))
    }) {
        rows[next_group..=image].rotate_right(1);
    }
}

fn is_theme(row: &Row) -> bool {
    row_key(row).is_some_and(|key| key.starts_with("theme-"))
}

fn navigation_row(key: &str, icon: &'static str, label: String, act: host::Act) -> Row {
    Row::Button {
        key: key.into(),
        icon,
        label,
        danger: false,
        checked: false,
        act,
    }
}

pub(super) fn project(section: usize, themes_open: bool, mut rows: Vec<Row>) -> Vec<Row> {
    // Keep every other category's established rows, in order, with their closures.
    if section != host::APPEARANCE {
        return rows;
    }
    // Official SteamOS Settings -> Customization never renders an Interface Skin row.
    rows.retain(|row| row_key(row) != Some(SKIN));
    let Some(first) = rows.iter().position(is_theme) else {
        return rows;
    };
    if themes_open {
        rows.retain(is_theme);
        rows.insert(
            0,
            navigation_row(
                THEME_CRUMB,
                icons::PALETTE,
                format!("{}  /  {}", t!("Customization"), t!("Themes")),
                host::Act::Themes(ThemeIntent::Back),
            ),
        );
    } else {
        // At the first real theme row, replace the partition with one actual route.
        rows.retain(|row| !is_theme(row));
        rows.insert(
            first,
            navigation_row(
                THEME_ENTRY,
                icons::PALETTE,
                t!("Themes").into(),
                host::Act::Themes(ThemeIntent::Enter),
            ),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(key: &str) -> Row {
        navigation_row(key, "", key.into(), host::act(|_, _, _| {}))
    }

    fn keys(rows: &[Row]) -> Vec<&str> {
        rows.iter().filter_map(row_key).collect()
    }

    #[test]
    fn w53_movie_cache_retarget_requires_same_visit_resource_and_unique_actual_rows() {
        let key = |stamp: &str, verb: &str, item: u64| format!("startup-movie-{stamp}-{verb}-{item}");
        let a = "0123456789abcdef";
        let b = "1234567890abcdef";
        let id = |stamp, verb, item| egui::Id::unique(("bp-set-row", host::APPEARANCE,
            key(stamp, verb, item).as_str()));
        let rows = |entries: &[(&str, &str, u64)]| movie_focus_rows(&entries.iter()
            .map(|(stamp, verb, item)| button(&key(stamp, verb, *item))).collect::<Vec<_>>());
        let scope = Some((11, 2, 8, 13));
        let prior = rows(&[(b,"select",2),(b,"preview",2),(a,"select",1),(a,"preview",1),(a,"cache-download",1)]);
        let (old, _, _) = movie_focus_visit(None, scope, 7, prior, false, false);
        let target = |scope, frame, rows: &[MovieFocusRow]| movie_cache_target(&old, scope, frame, rows,
            Some(id(a,"cache-download",1)));
        let next = rows(&[(a,"select",1),(a,"preview",1),(a,"cache-cancel",1),(b,"select",2),(b,"preview",2)]);
        assert_eq!(target(scope, 8, &next), Some(Some(id(a,"cache-cancel",1))));
        let retry = rows(&[(a,"select",1),(a,"cache-retry",1),(b,"select",2)]);
        assert_eq!(target(scope,8,&retry), Some(Some(id(a,"cache-retry",1))));
        let complete = rows(&[(a,"select",1),(a,"preview",1),(b,"select",2),(b,"preview",2)]);
        assert_eq!(target(scope,8,&complete), Some(Some(id(a,"select",1))));
        assert_eq!(target(scope,8,&rows(&[(a,"unavailable",1),(b,"select",2)])), Some(None));
        assert_eq!(target(scope,8,&rows(&[(b,"select",1),(b,"cache-cancel",1)])), Some(None));
        assert_eq!(target(scope,8,&rows(&[(a,"select",1),(a,"cache-cancel",1),(a,"cache-retry",1)])), Some(None));
        assert_eq!(target(scope,8,&rows(&[(a,"select",1),(a,"select",1)])), Some(None));
        for wrong in [None, Some((12,2,8,13)), Some((11,3,8,13)), Some((11,2,9,13)), Some((11,2,8,14))] {
            assert_eq!(target(wrong,8,&next), Some(None));
        }
        assert_eq!(target(scope,9,&next), Some(None));
        assert_eq!(movie_cache_target(&old,scope,8,&next,Some(id(a,"preview",1))), None);
        let (changed, blocked, did_change) = movie_focus_visit(Some(&old), scope, 8, next.clone(), true, false);
        assert!(blocked && did_change);
        let (repeat, blocked, _) = movie_focus_visit(Some(&changed), scope, 8, next.clone(), true, false);
        assert!(blocked);
        let (release, blocked, _) = movie_focus_visit(Some(&repeat), scope, 9, next.clone(), false, true);
        assert!(blocked);
        let (_, blocked, _) = movie_focus_visit(Some(&release), scope, 10, next, false, false);
        assert!(!blocked);
    }

    #[test]
    fn w52_m24m_startup_movie_preview_return_never_rebinds_to_adjacent_or_other_owner() {
        let prefix = "startup-movie-0123456789abcdef-";
        let key = |verb: &str| format!("{prefix}{verb}");
        let id = |verb: &str| egui::Id::unique(("bp-set-row", host::APPEARANCE, key(verb).as_str()));
        let opener = id("preview-7");
        let other = id("preview-8");
        let retry = id("retry");
        let scope = (7, 2, 8, 13);
        let pending = StartupMovieReturn { scope, opener, prior_focus: Some(opener), frame: 1 };
        let projected = |verbs: &[&str]| verbs.iter().map(|verb| button(&key(verb))).collect::<Vec<_>>();
        let live = projected(&["select-8", "preview-8", "select-7", "preview-7"]);
        let returned = |scope, focus, source, direction, rows: &[Row]|
            startup_movie_return_target(pending, scope, focus, source, direction, rows);
        assert_eq!(returned(Some(scope), Some(opener), None, false, &live), Some(Some(opener)));
        assert_eq!(returned(Some(scope), Some(other), Some(opener), true, &live), None);
        let changed = projected(&["select-8", "preview-8", "unavailable-7", "retry"]);
        assert_eq!(returned(Some(scope), Some(opener), None, false, &changed), Some(Some(retry)));
        assert_eq!(returned(Some(scope), Some(other), Some(opener), true, &changed), Some(Some(retry)));
        assert_eq!(returned(Some(scope), Some(other), None, false, &changed), None);
        assert_eq!(returned(None, Some(opener), None, false, &changed), Some(None));
        assert_eq!(returned(Some((8,2,8,13)), Some(opener), None, false, &changed), Some(None));
        assert_eq!(returned(Some(scope), Some(opener), None, false,
            &projected(&["select-8", "preview-8", "unavailable-7"])), Some(None));
        let replaced = projected(&["preview-8", "retry", "retry"]);
        assert_eq!(returned(Some(scope), Some(opener), None, false, &replaced), Some(None));

        // Same-frame replay cannot consume the accepted request; the first
        // actual body paint receives it once, even after an arbitrary cover.
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            host::SettingsPageLayout::remember_startup_movie_return(&ctx, scope, opener, Some(opener));
            assert!(take_startup_movie_return(&ctx).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        for _ in 0..3 {
            let mut cover = ctx.run_ui(egui::RawInput::default(), |_| {});
            crate::test_textures::finish_frame(&ctx, &mut cover);
        }
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
            assert_eq!(take_startup_movie_return(&ctx).map(|ticket| ticket.opener), Some(opener));
            assert!(take_startup_movie_return(&ctx).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_m24m_startup_movie_long_preview_title_keeps_one_visible_action() {
        let key = "startup-movie-0123456789abcdef-preview-7";
        assert!(startup_movie_cards::preview_key(key));
        let full = "Preview startup movie - synthetic long multilingual title ".repeat(12);
        for scale in [1.0, 1.5] {
            for width in [420.0, 900.0] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0,900.0));
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let field = host::settings_action_field(egui::Rect::from_min_size(
                        egui::Pos2::ZERO, egui::vec2(width, host::settings_action_card_height(0.0, scale))), scale).unwrap();
                    let title = host::layout_wrapped(ui.painter(), &full,
                        egui::FontId::proportional(16.0*scale), egui::Color32::WHITE, field.title.width(), 2);
                    let row = egui::Rect::from_min_size(egui::pos2(20.0,20.0),
                        egui::vec2(width, host::settings_action_card_height(title.size().y, scale)));
                    let field = host::settings_action_field(row, scale).unwrap();
                    assert!(row.contains_rect(field.title) && row.contains_rect(field.button));
                    assert!(!field.title.intersect(field.button).is_positive());
                    assert!(field.button.is_positive() && title.rows.len() <= 2);
                    assert!(title.size().y <= field.title.height());
                    assert_eq!(title.job.text, full);
                    host::SettingsPageLayout::paint_settings_action_field(ui.painter(), field,
                        ui::icons::EYE, &title, egui::Color32::WHITE, "Preview", true, scale);
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                assert!(!output.shapes.is_empty());
            }
        }
    }

    #[test]
    fn w52_theme_points_single_card_real_right_button_and_long_scale_geometry() {
        use host::account::chat_filter::ManageCard;
        assert!(host::theme_points_card_copy(host::KEYBOARD,"startup-movie-points-shop").is_none());
        assert!(host::theme_points_card_copy(host::APPEARANCE,"osk-points-shop").is_none());
        assert!(host::theme_points_card_copy(host::KEYBOARD,"unrelated").is_none());
        for (section,key,label,has_note) in [
            (host::KEYBOARD,"osk-points-shop","Find more keyboard themes for the current interface",true),
            (host::APPEARANCE,"startup-movie-points-shop","Find more startup movies for the current interface",false),
        ] {
            let (note,caption)=host::theme_points_card_copy(section,key).unwrap();
            assert_eq!(!note.is_empty(),has_note);
            assert!(!caption.is_empty());
            for u in [1.0,1.25,1.42,1.5] {
                for width in [1429.9,370.0,180.0] {
                    let ctx=egui::Context::default();
                    let mut expected=None;
                    let mut output=ctx.run_ui(egui::RawInput::default(),|ui|{
                        let face=ManageCard::measure(ui.painter(),width,u,label,&note,&caption,
                            egui::FontId::proportional(16.0*u),egui::FontId::proportional(12.0*u));
                        let row=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(width,face.height));
                        let button=face.button(row);
                        assert!(row.contains_rect(button) && button.is_positive());
                        assert_eq!(face.paint(ui.painter(),row,true,u),button);
                        expected=Some(button);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut output);
                    let button=expected.unwrap();
                    let clip=|text:&str|output.shapes.iter().find_map(|shape|match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text==text => Some(shape.clip_rect),
                        _=>None,
                    }).expect("actual card text");
                    assert!(!clip(label).intersect(button).is_positive());
                    if has_note {assert!(!clip(&note).intersect(button).is_positive());}
                    assert!(button.contains_rect(clip(&caption)));
                    if width>=336.0*u {
                        assert!((button.width()-(160.0*u).min(width*0.42)).abs()<0.01);
                    }
                }
            }
        }
    }

    #[test]
    fn w51_auto_hides_only_the_manual_slider_and_retargets_its_retired_focus() {
        let manual = egui::Id::unique(("bp-set-row", host::DISPLAY, "gen-scale"));
        let auto = egui::Id::unique(("bp-set-row", host::DISPLAY, "disp-auto-ui-scale"));
        for enabled in [false, true] {
            let mut rows = vec![
                host::toggle_enabled("disp-auto-ui-scale", "", "", enabled, true, host::act(|_,_,_| {})),
                button("disp-acc-text-scale"), button("gen-scale"), button("disp-scale-save"), button("disp-scale-cancel"),
            ];
            assert_eq!(project_display_view_slider(&mut rows, Some(manual)), enabled.then_some(auto));
            assert_eq!(project_display_view_slider(&mut rows, Some(auto)), None);
            assert_eq!(keys(&rows).contains(&"gen-scale"), !enabled);
            rows.retain(|r| row_key(r) != Some("gen-scale"));
            assert_eq!(keys(&rows), ["disp-auto-ui-scale", "disp-acc-text-scale", "disp-scale-save", "disp-scale-cancel"]);
        }
    }

    #[test]
    fn m35g_external_unknown_choice_keeps_auto_focus_key_and_group() {
        use host::display::LauncherOutputScope as Scope;
        let row = host::choice("disp-auto-resolution", "Auto", "Fixture", t!("Unknown").into(),
            true, true, host::step_act(|_,_,_,_| {}));
        assert_eq!(row_key(&row), Some("disp-auto-resolution"));
        assert_eq!(launcher_display_group(&row, Scope::External), Some(LauncherDisplayGroup::External));
        assert_eq!(launcher_display_group(&row, Scope::InternalOnly), None);
        assert_eq!(launcher_display_group(&row, Scope::Unknown), None);
        assert!(matches!(row, Row::Choice { at_start: true, at_end: true, step, .. } if step.menu.is_none()));
    }

    #[test]
    fn w42_display_scopes_preserve_live_row_keys_and_disabled_states() {
        use LauncherDisplayGroup::*;
        for editable in [false, true] {
            let toggle = |key: &str| host::toggle_enabled(key, key, "", false, editable, host::act(|_, _, _| {}));
            let choice = |key: &str| host::choice(key, key, "", String::new(), !editable, !editable, host::step_act(|_, _, _, _| {}));
            let mut rows = vec![
                choice("disp-brightness"),
                toggle("disp-auto-resolution"),
                choice("disp-resolution"),
                choice("disp-max-game-resolution"),
                toggle("disp-auto-ui-scale"),
                toggle("disp-auto-image-scale"),
                choice("disp-acc-text-scale"),
                choice("gen-scale"),
                toggle("disp-night-use-schedule"),
            ];
            group_launcher_display_image_scale(&mut rows);
            assert_eq!(keys(&rows), [
                "disp-brightness", "disp-auto-resolution", "disp-resolution",
                "disp-auto-image-scale", "disp-max-game-resolution", "disp-auto-ui-scale",
                "disp-acc-text-scale", "gen-scale", "disp-night-use-schedule",
            ]);
            assert_eq!(rows.iter().map(|row| launcher_display_group(row, host::display::LauncherOutputScope::External)).collect::<Vec<_>>(), [
                None, Some(External), Some(External), Some(External), Some(GameLimit),
                Some(Interface), Some(Interface), Some(Interface), Some(Night),
            ]);
            for i in [1, 3] {
                assert!(matches!(&rows[i], Row::Toggle { enabled, .. } if *enabled == editable));
            }
            assert!(matches!(&rows[2], Row::Choice { at_start, at_end, .. }
                if *at_start == !editable && *at_end == !editable));
        }
    }

    #[test]
    fn w52_builtin_display_heading_starts_at_the_real_internal_mode_for_every_state() {
        use host::display::LauncherOutputScope as Scope;
        use LauncherDisplayGroup::*;
        let choice = |key: &str, locked: bool| host::choice(key, "opaque", "", String::new(),
            locked, locked, host::step_act(|_, _, _, _| {}));
        let toggle = |key: &str, on| host::toggle_enabled(key, "opaque", "", on, true,
            host::act(|_, _, _| {}));
        let info = || Row::Info { label: "arbitrary locale".into(), value: "opaque".into() };
        // Match internal_mode's actual dormant, partially observed, unset,
        // confirmed on/off and preview inventories. The labels are irrelevant.
        for (state, inner) in [
            (0, vec![info()]),
            (1, vec![info(), choice("disp-internal-resolution", true)]),
            (2, vec![choice("disp-internal-auto-resolution", false), choice("disp-internal-resolution", false)]),
            (3, vec![toggle("disp-internal-auto-resolution", true), choice("disp-internal-resolution", false)]),
            (4, vec![toggle("disp-internal-auto-resolution", false), choice("disp-internal-resolution", false)]),
            (5, vec![choice("disp-internal-resolution", true),
                button("disp-internal-resolution-cancel"), button("disp-internal-resolution-confirm")]),
        ] {
            let cap = inner.len() + 3;
            let mut rows = vec![info(), choice("disp-brightness", false),
                button(host::display::DISPLAY_COLOR_DISCLOSURE)];
            rows.extend(inner);
            rows.extend([choice("disp-max-game-resolution", false), toggle("disp-auto-ui-scale", true),
                choice("gen-scale", false), toggle("disp-night-use-schedule", false), info()]);
            let ids = keys(&rows);
            for scope in [Scope::InternalOnly, Scope::Unknown, Scope::External] {
                let dormant = launcher_display_dormant_info(&rows, scope);
                let mut last = None;
                let headings: Vec<_> = rows.iter().enumerate().filter_map(|(i, row)|
                    launcher_display_heading(row, scope, dormant == Some(i), &mut last)
                        .map(|group| (i, group))).collect();
                if scope == Scope::InternalOnly {
                    assert_eq!(dormant, (state <= 1).then_some(3));
                    assert_eq!(headings, [(3, BuiltInScaling), (cap + 3, Night)]);
                } else {
                    assert_eq!(dormant, None);
                    assert_eq!(headings, [(cap, GameLimit), (cap + 1, Interface), (cap + 3, Night)]);
                }
            }
            assert_eq!(keys(&rows), ids);
        }
        // A keyless readout elsewhere, duplicate/ambiguous anchors or an
        // unrelated row in the block are not evidence of the dormant provider.
        let mut rows = vec![button(host::display::DISPLAY_COLOR_DISCLOSURE),
            info(), button("unrelated"), choice("disp-max-game-resolution", false), info()];
        assert_eq!(launcher_display_dormant_info(&rows, Scope::InternalOnly), None);
        rows.remove(2);
        assert_eq!(launcher_display_dormant_info(&rows, Scope::InternalOnly), Some(1));
        rows.push(choice("disp-max-game-resolution", false));
        assert_eq!(launcher_display_dormant_info(&rows, Scope::InternalOnly), None);
    }

    #[test]
    fn w42_display_group_bands_follow_the_active_scale_without_focus_rows() {
        use LauncherDisplayGroup::*;
        let mut rows = vec![
            button("disp-max-game-resolution"), button("disp-auto-ui-scale"),
            button("disp-acc-text-scale"), button("gen-scale"), button("disp-night-use-schedule"),
        ];
        group_launcher_display_image_scale(&mut rows);
        assert_eq!(keys(&rows).len(), 5);
        // Without a mode group, the cap still starts its own group.
        assert_eq!(launcher_display_group(&rows[0], host::display::LauncherOutputScope::Unknown), Some(GameLimit));
        assert_eq!(launcher_display_group(&rows[1], host::display::LauncherOutputScope::Unknown), Some(Interface));
        assert!(!rows.iter().any(|row| launcher_display_group(row, host::display::LauncherOutputScope::Unknown) == Some(External)));
        // The same real rows occupy one contiguous built-in heading for
        // a positively observed internal-only display, with Night separate.
        assert_eq!(rows.iter().map(|row| launcher_display_group(row, host::display::LauncherOutputScope::InternalOnly)).collect::<Vec<_>>(),
            [Some(BuiltInScaling), Some(BuiltInScaling), Some(BuiltInScaling), Some(BuiltInScaling), Some(Night)]);
        for s in [1.0, 1.42, 1.5] {
            let x = 438.0;
            let width = 1100.0;
            let top = 150.0;
            let first = settings_paint::section_subheader_rect(egui::pos2(x, top), width, s, true);
            let next_y = first.bottom() + (64.0 + settings_paint::CARD_GAP) * s;
            let next = settings_paint::section_subheader_rect(egui::pos2(x, next_y), width, s, false);
            assert_eq!(first.left(), next.left());
            assert_eq!(first.right(), next.right());
            assert!((first.height() - 36.0 * s).abs() < 0.001);
            assert!((next.top() - next_y - 18.0 * s).abs() < 0.001);
            assert!(first.bottom() < next.top());
        }
    }

    #[test]
    fn w18_recording_parameters_preserve_storage_in_manual_and_background() {
        use crate::bigpicture::system::recording::RecordingMode::*;
        for key in [Some("rec-max-storage"),Some("rec-buffer-min"),None] {
            assert!(!steam_recording_parameter_visible(Off,key));
            assert!(steam_recording_parameter_visible(Background,key));
        }
        assert!(steam_recording_parameter_visible(Manual,Some("rec-max-storage")));
        assert!(!steam_recording_parameter_visible(Manual,Some("rec-buffer-min")));
        assert!(steam_recording_parameter_visible(Manual,None));
    }

    #[test]
    fn w52_stale_mode_card_neither_commits_nor_revokes_the_live_review() {
        use crate::bigpicture::system::recording::RecordingMode::*;
        for (shown, current) in [(Manual, Off), (Background, Manual), (Off, Background)] {
            let result = commit_presented_recording_mode(host::ChoiceChange::Pick(2), shown, current,
                |_| panic!("stale mode card must not write"));
            assert!(finish_recording_mode_choice(result, || panic!("preserve review")).is_some());
        }
    }

    #[test]
    fn w40_recording_mode_write_failure_and_unchanged_do_not_revoke() {
        use crate::bigpicture::system::recording::RecordingMode::*;
        use std::cell::Cell;

        let saved = Cell::new(Background);
        let ticket = Cell::new(Some(47));
        for pick in [host::ChoiceChange::Pick(0), host::ChoiceChange::Pick(1)] {
            let result = persist_recording_mode_choice(pick, saved.get(), |next| {
                assert_ne!(next, saved.get());
                Err(std::io::Error::other("synthetic write failed"))
            });
            let feedback = finish_recording_mode_choice(result, || ticket.set(None));
            assert_eq!(feedback.as_deref(), Some("synthetic write failed"));
            assert_eq!(saved.get(), Background);
            assert_eq!(ticket.get(), Some(47));
        }
        let result = persist_recording_mode_choice(host::ChoiceChange::Pick(2), saved.get(), |_| {
            panic!("the current choice must not write")
        });
        assert_eq!(finish_recording_mode_choice(result, || ticket.set(None)), None);
        assert_eq!(ticket.get(), Some(47));
    }

    #[test]
    fn w40_recording_mode_success_revokes_once_after_readback() {
        use crate::bigpicture::system::recording::RecordingMode::*;
        use std::cell::Cell;

        let saved = Cell::new(Background);
        let revokes = Cell::new(0);
        // A writer reporting a stale value does not authorize cleanup.
        let stale = persist_recording_mode_choice(host::ChoiceChange::Pick(1), saved.get(), |_| Ok(saved.get()));
        assert!(finish_recording_mode_choice(stale, || revokes.set(1)).is_some());
        assert_eq!(revokes.get(), 0);

        for index in [0, 0] {
            let result = persist_recording_mode_choice(host::ChoiceChange::Pick(index), saved.get(), |next| {
                assert_eq!(next, Off);
                assert_eq!(revokes.get(), 0);
                saved.set(next);
                Ok(saved.get())
            });
            assert_eq!(finish_recording_mode_choice(result, || {
                assert_eq!(saved.get(), Off);
                revokes.set(revokes.get() + 1);
            }), None);
        }
        assert_eq!((saved.get(), revokes.get()), (Off, 1));
    }

    #[test]
    fn w24_recording_global_selection_ignores_game_override_and_keeps_session_rows() {
        use crate::bigpicture::system::recording::RecordingMode::*;
        for global in GLOBAL_RECORDING_MODES {
            for effective in GLOBAL_RECORDING_MODES {
                let selected = global_recording_mode_index(global);
                assert_eq!(GLOBAL_RECORDING_MODES[selected], global);
                if effective != global {
                    assert_ne!(GLOBAL_RECORDING_MODES[selected], effective);
                    assert_ne!(global_recording_mode_index(effective), selected);
                }
            }
        }
        let game = Row::Info { label: "Game".into(), value: "合成测试游戏 Synthetic lengthy game title".into() };
        assert!(steam_recording_session_row(&game));
        for key in ["rec-consent-approve", "rec-manual-save-42", "rec-manual-discard-42", "rec-sealed-save", "rec-revoke"] {
            assert!(steam_recording_session_row(&button(key)), "{key}");
        }
        assert!(!steam_recording_session_row(&button("rec-help")));
        assert!(!steam_recording_parameter_visible(Off, Some("rec-quality")));
    }

    fn recording_authority_fixture() -> RecordingSettingsAuthority {
        let scope = RecordingScope { account: 7, app_id: 42, session: 9, output: "fixture-output".into() };
        RecordingSettingsAuthority {
            login: 11, launch: Some((7,42,9)), target: Some(scope.clone()), sealed_scope: Some(scope),
            sealed_ticket: None, manual_ticket: Some(123), active: None, mode: RecordingMode::Manual,
            reviewing: false, awaiting_return: false, review_elsewhere: false,
            can_review: false, can_save: false, can_revoke: false,
        }
    }

    #[test]
    fn w27_recording_cta_keys_match_typed_actions_never_default_start() {
        use RecordingSettingsButton as B;
        for (button, action) in [
            (B::Review, Some(RecordingUiAction::Review)), (B::Confirm, Some(RecordingUiAction::Confirm)),
            (B::Cancel, Some(RecordingUiAction::Cancel)), (B::SaveManual(17), Some(RecordingUiAction::SaveManual(17))),
            (B::AskDiscard(17), None), (B::ConfirmDiscard(17), Some(RecordingUiAction::DiscardManual(17))),
            (B::CancelDiscard(17), None), (B::SaveRecent, Some(RecordingUiAction::SaveRecent)),
            (B::Stop, Some(RecordingUiAction::Revoke)), (B::RevokeSealed, Some(RecordingUiAction::Revoke)),
            (B::Manage, None), (B::Help, None),
        ] {
            assert_eq!(recording_button_for_key(&button.scoped_key(5)), Some(button));
            assert_eq!(button.action(), action);
            assert_ne!(button.cta(), t!("Start"), "{button:?}");
            if !matches!(button, B::Manage | B::Help) {
                assert!(steam_recording_session_row(&button_fixture(&button.scoped_key(5))));
            }
        }
        assert_eq!(B::Confirm.cta(), t!("Confirm"));
        assert_eq!(B::Cancel.cta(), t!("Cancel"));
        assert_eq!(B::SaveRecent.cta(), t!("Save"));
        assert_eq!(B::Stop.title(RecordingMode::Manual), t!("Stop and save recording"));
        assert!(recording_button_for_key("rec-manual-save-0@7").is_none());
        assert!(recording_button_for_key("rec-sealed-save@0").is_none());
        assert!(recording_button_for_key("rec-unspecified").is_none());
    }

    fn button_fixture(key: &str) -> Row { button(key) }

    #[test]
    fn w27_recording_visit_fences_manual_and_sealed_tickets_approval_and_b_return() {
        use RecordingSettingsButton as B;
        let authority = recording_authority_fixture();
        let mut visit = SettingsRecordingVisit::new(10, 90, authority.clone());
        let first = visit.lease;
        assert!(visit.permits(B::SaveManual(123), 10));
        assert!(!visit.permits(B::SaveManual(124), 10));
        assert!(visit.permits(B::AskDiscard(123), 10));
        assert!(!visit.permits(B::ConfirmDiscard(123), 10));
        visit.open_discard(123, 10);
        let review = visit.lease;
        assert_ne!(review, first);
        assert!(!visit.current(first, 10, 90, &authority));
        assert!(!visit.permits(B::ConfirmDiscard(123), 10), "opening press cannot discard");
        visit.observe(11, 90, authority.clone(), false);
        assert!(visit.current(review, 11, 90, &authority));
        assert!(visit.permits(B::ConfirmDiscard(123), 11));
        assert!(visit.permits(B::CancelDiscard(123), 11));
        // B to category rail removes local destructive review even when the
        // same recording is still present; returning needs a new positive edge.
        visit.observe(12, 90, authority.clone(), true);
        assert!(visit.discard_review.is_none());
        assert!(!visit.current(review, 12, 90, &authority));
        assert!(!visit.permits(B::ConfirmDiscard(123), 12));
        assert!(visit.permits(B::AskDiscard(123), 12));
        visit.open_discard(123, 12);
        let stale = visit.lease;
        let mut replacement = authority.clone(); replacement.manual_ticket = Some(124);
        visit.observe(13, 90, replacement.clone(), false);
        assert!(!visit.current(stale, 13, 90, &replacement));
        assert!(!visit.permits(B::ConfirmDiscard(123), 13));
        assert!(visit.permits(B::SaveManual(124), 13));
        let prior = visit.lease;
        visit.observe(15, 91, replacement.clone(), false);
        assert_ne!(visit.lease, prior, "new page/paint visit");
        let mut changed_account = replacement.clone(); changed_account.login += 1;
        assert!(!visit.current(visit.lease, 15, 91, &changed_account));

        let mut background = authority.clone();
        background.mode = RecordingMode::Background; background.manual_ticket = None;
        background.can_save = true; background.can_revoke = true;
        background.sealed_ticket = Some(std::time::Instant::now());
        visit.observe(16, 91, background.clone(), false);
        let seal = visit.lease;
        assert!(visit.permits(B::SaveRecent, 16));
        assert!(visit.permits(B::RevokeSealed, 16), "revoke remains immediate");
        background.sealed_ticket = background.sealed_ticket.map(|t| t + std::time::Duration::from_secs(2));
        visit.observe(17, 91, background.clone(), false);
        assert!(!visit.current(seal, 17, 91, &background));
        assert!(visit.permits(B::RevokeSealed, 17));

        let mut review_authority = authority;
        review_authority.manual_ticket = None; review_authority.sealed_scope = None;
        review_authority.can_review = true;
        visit.observe(18, 91, review_authority.clone(), false);
        assert!(visit.permits(B::Review, 18));
        visit.consent_started = Some(18); // synthetic successful Review, never actual capture
        review_authority.can_review = false; review_authority.reviewing = true;
        visit.observe(18, 91, review_authority.clone(), false);
        assert!(!visit.permits(B::Confirm, 18));
        visit.observe(19, 91, review_authority.clone(), false);
        assert!(visit.permits(B::Confirm, 19));
        visit.observe(20, 91, review_authority.clone(), true);
        assert!(!visit.permits(B::Confirm, 20));
        assert!(visit.permits(B::Cancel, 20), "cancel remains immediate");
        let mut stop = review_authority;
        stop.reviewing = false; stop.can_revoke = true; stop.target = None;
        visit.observe(21, 91, stop, false);
        assert!(visit.permits(B::Stop, 21), "backend permits stop even before Recording state projects");
    }

    #[test]
    fn w49_display_scale_follow_reveals_the_same_target_as_a() {
        for section in [host::DISPLAY, host::ACCESSIBILITY] {
            assert!(SettingsPageLayout::uses_scale_reveal(section, "disp-auto-ui-scale"));
            assert!(SettingsPageLayout::uses_scale_reveal(section, "gen-scale"));
            assert!(SettingsPageLayout::uses_scale_reveal(section, "disp-acc-text-scale"));
        }
        assert!(!SettingsPageLayout::uses_scale_reveal(host::INTERFACE, "gen-scale"));
        assert!(!SettingsPageLayout::uses_scale_reveal(host::INTERFACE, "disp-acc-text-scale"));
        use crate::bigpicture::focus::{Hit, Scroller};
        use host::dropdowns::{W21BodyActivation as A, W21BodyInput};
        let rect = |x, y, w, h| Rect::from_min_size(pos2(x, y), vec2(w, h));
        let id = Id::unique(("bp-set-row", host::DISPLAY, "disp-auto-ui-scale"));
        let fresh_a = Hit { focused: true, activated: true, glow: 1.0, response: None };
        for s in [1.0, 1.25, 1.50, 1.42] {
            for height in [60.0, 190.0] {
                let area = rect(0.0, 30.0 * s, 300.0 * s, height * s);
                let clip = rect(0.0, 36.0 * s, 300.0 * s, (height - 10.0) * s);
                let row = rect(10.0 * s, 280.0 * s, 280.0 * s, 146.0 * s);
                let track = rect(232.0 * s, 352.0 * s, 48.0 * s, 22.0 * s);
                let input = |scrolling, direction| W21BodyInput {
                    native: true, active: true, scrolling, direction, clip,
                    reveal: std::cell::Cell::new(None),
                };
                let target = input(false, None).display_reveal_target(row, Some(track)).unwrap();
                assert_eq!(target, if height == 60.0 { track } else { row });
                assert!(!input(false, None).visible(row, Some(track)));

                let (start, end) = SettingsPageLayout::display_scale_reveal_span(target, area, clip, 0.0).unwrap();
                let mut scroll = Scroller::default();
                scroll.reveal(start, end, area.height(), 20.0 * s);
                scroll.clamp(600.0 * s, area.height());
                let delta = vec2(0.0, -scroll.target);
                let shown_row = row.translate(delta);
                let shown_track = track.translate(delta);
                assert!(input(false, None).visible(shown_row, Some(shown_track)));

                let ctx = egui::Context::default();
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let scrolling = input(true, None);
                    assert!(scrolling.activate(ui, id, &fresh_a, shown_row, Some(shown_track)) == A::None);
                    assert!(input(false, None).activate(ui, id, &fresh_a, shown_row, Some(shown_track)) == A::None);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    assert!(input(false, Some(Dir::Down))
                        .activate(ui, id, &fresh_a, shown_row, Some(shown_track)) == A::None);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let ready = input(false, None);
                    assert!(ready.activate(ui, id, &fresh_a, shown_row, Some(shown_track)) == A::Confirm);
                    assert!(ready.activate(ui, id, &fresh_a, shown_row, Some(shown_track)) == A::None);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);

                let too_short = rect(0.0, 36.0 * s, 300.0 * s, 12.0 * s);
                assert!(SettingsPageLayout::display_scale_reveal_span(track, area, too_short, 0.0).is_none());
            }
        }
    }

    #[test]
    fn w52_keyboard_focus_settles_complete_field_after_fast_navigation_and_return() {
        host::dropdowns::keyboard_rails::assert_settled_field(|painted, next, moving| {
            super::settings_final_scroll_paint_scope(false, true, true, host::KEYBOARD)
                && host::SettingsPageLayout::display_needs_final_scroll_paint(painted, next, moving)
        });
        assert!(!super::settings_final_scroll_paint_scope(false, false, true, host::KEYBOARD));
        assert!(!super::settings_final_scroll_paint_scope(false, true, false, host::KEYBOARD));
    }

    #[test]
    fn w49_display_repaints_after_snap_but_not_when_already_settled() {
        let repaint = SettingsPageLayout::display_needs_final_scroll_paint;
        assert!(repaint(0.0, 145.0, false)); // reduced motion
        assert!(repaint(144.75, 145.0, false)); // eased terminal snap
        assert!(!repaint(120.0, 130.0, true)); // Scroller already requested it
        assert!(!repaint(145.0, 145.0, false)); // no idle repaint loop
        for section in [host::NOTIFICATIONS,host::FRIENDS_CHAT] {
            let wake = |root,launcher,painted,next,animating| {
                super::settings_final_scroll_paint_scope(false,root,launcher,section)
                    && repaint(painted,next,animating)
            };
            assert!(wake(true,true,0.0,145.0,false));
            assert!(wake(true,true,145.0,0.0,false)); // first/last entry reversal
            assert!(!wake(true,true,145.0,145.0,false));
            assert!(!wake(true,true,0.0,145.0,true));
            assert!(!wake(false,true,0.0,145.0,false));
            assert!(!wake(true,false,0.0,145.0,false));
        }
        assert!(super::settings_final_scroll_paint_scope(true,false,false,host::DISPLAY));
        assert!(!super::settings_final_scroll_paint_scope(false,true,true,host::LIBRARY));
    }


    #[test]
    fn m26s_network_bluetooth_and_storage_paint_final_scroll_without_idle_loop() {
        use crate::bigpicture::focus::Scroller;
        let repaint = SettingsPageLayout::display_needs_final_scroll_paint;
        for section in [host::INTERNET, host::BLUETOOTH, host::STORAGE] {
            let scope = |root, launcher| super::settings_final_scroll_paint_scope(false, root, launcher, section);
            assert!(scope(true, true));
            assert!(!scope(false, true) && !scope(true, false));
            for scale in [1.0, 1.15, 1.25, 1.42, 1.5] {
                let mut scroll = Scroller::default();
                let visible = 190.0 * scale;
                let last = (380.0 * scale, 440.0 * scale);
                scroll.reveal(last.0, last.1, visible, 20.0 * scale);
                scroll.clamp(465.0 * scale, visible);
                let painted = scroll.pos;
                scroll.pos = scroll.target; // same assignment as reduced-motion Settings
                assert!(repaint(painted, scroll.pos, false));
                assert!(!repaint(painted, scroll.pos, true));
                assert!(!repaint(scroll.pos, scroll.pos, false));
                assert!(last.0 >= scroll.pos && last.1 <= scroll.pos + visible + 0.01);
                scroll.reveal(0.0, 50.0 * scale, visible, 20.0 * scale);
                assert_eq!(scroll.target, 0.0);
                assert!(repaint(scroll.pos, scroll.target, false));
            }
        }
    }

    #[test]
    fn w27_recording_w21_real_confirm_requires_visible_target_and_new_edge() {
        use host::dropdowns::{W21BodyActivation as A, W21BodyInput};
        use egui::{pos2, vec2, Rect, Id};
        let ctx = egui::Context::default();
        let rect = |x,y,w,h| Rect::from_min_size(pos2(x,y),vec2(w,h));
        let id = Id::unique(RecordingSettingsButton::ConfirmDiscard(123).scoped_key(3));
        let clip = rect(0.,0.,240.,100.);
        let hidden = rect(0.,-10.,240.,40.);
        let core = rect(160.,5.,70.,20.);
        let visible = rect(0.,10.,240.,40.);
        let hit = host::Hit { focused:true, activated:true, glow:1., response:None };
        let input = |scrolling| W21BodyInput {
            native:true, active:true, scrolling, direction:None, clip, reveal:std::cell::Cell::new(None)
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let body = input(false);
            assert!(body.activate(ui,id,&hit,hidden,Some(core)) == A::None);
            assert_eq!(body.reveal.get(),Some((id,hidden)));
            assert!(body.activate(ui,id,&hit,visible,Some(core)) == A::None);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(input(true).activate(ui,id,&hit,visible,Some(core)) == A::None);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let body = input(false);
            let tall = rect(0.,-100.,240.,220.);
            assert!(body.activate(ui,id,&hit,tall,Some(core)) == A::Confirm);
            assert!(body.activate(ui,id,&hit,tall,Some(core)) == A::None);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w27_recording_w21_pointer_lease_rejects_drag_and_replaced_ticket() {
        use host::dropdowns::W21BodyInput;
        use egui::{pos2, vec2, Rect, Id, Event, PointerButton, Modifiers, Sense};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.,0.),vec2(320.,200.));
        let row = Rect::from_min_size(pos2(30.,30.),vec2(240.,50.));
        let at = row.center();
        let outside = pos2(15.,145.);
        let old = Id::unique(RecordingSettingsButton::SaveManual(123).scoped_key(10));
        let new = Id::unique(RecordingSettingsButton::SaveManual(124).scoped_key(11));
        let click = |pos, pressed| Event::PointerButton {pos, button:PointerButton::Primary, pressed, modifiers:Modifiers::NONE};
        let paint = |id, events, report_clicked| {
            let mut accepted = false;
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen), events, ..Default::default()}, |ui| {
                let response = ui.interact(row,id,Sense::click());
                let input = W21BodyInput { native:true, active:true, scrolling:false, direction:None,
                    clip:screen, reveal:std::cell::Cell::new(None) };
                accepted = input.pointer(ui,id,row,Some(&response),report_clicked);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            accepted
        };
        assert!(!paint(old,vec![Event::PointerMoved(at)],false));
        assert!(!paint(old,vec![click(at,true)],false));
        assert!(!paint(old,vec![Event::PointerMoved(outside)],false));
        assert!(!paint(old,vec![Event::PointerMoved(at),click(at,false)],true), "dragged release cannot save");
        assert!(!paint(old,vec![click(at,true)],false));
        assert!(!paint(new,vec![click(at,false)],true), "old gesture cannot activate a new recording ticket");
    }

    #[test]
    fn w52_recording_manage_clips_real_w21_body_gate_preserves_pad_and_touch_leases() {
        use host::dropdowns::{W21BodyActivation as A,W21BodyInput};
        use egui::{pos2,vec2,Rect,Id,Event,PointerButton,Modifiers,Sense};
        let ctx=egui::Context::default();
        let rect=|x,y,w,h|Rect::from_min_size(pos2(x,y),vec2(w,h));
        let clip=rect(0.,0.,320.,200.);
        let row=rect(30.,30.,240.,50.);
        let core=rect(180.,40.,70.,30.);
        let old_key=RecordingSettingsButton::Manage.scoped_key(10);
        let new_key=RecordingSettingsButton::Manage.scoped_key(11);
        let old=Id::unique(("bp-set-row",host::GAME_RECORDING,old_key.as_str()));
        let new=Id::unique(("bp-set-row",host::GAME_RECORDING,new_key.as_str()));
        assert_ne!(old,new);
        assert_eq!(recording_button_for_key(&old_key),Some(RecordingSettingsButton::Manage));
        assert_eq!(recording_button_for_key(&new_key),Some(RecordingSettingsButton::Manage));
        let hit=host::Hit{focused:true,activated:true,glow:1.,response:None};
        let body=|scrolling|W21BodyInput{native:true,active:true,scrolling,direction:None,
            clip,reveal:std::cell::Cell::new(None)};
        let hidden=rect(30.,-10.,240.,40.);
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            let input=body(false);
            assert!(input.activate(ui,old,&hit,hidden,Some(core))==A::None);
            assert!(input.activate(ui,old,&hit,row,Some(core))==A::None);
        }); crate::test_textures::finish_frame(&ctx, &mut out);
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            let input=body(false);
            assert!(input.activate(ui,old,&hit,row,Some(core))==A::Confirm);
            assert!(input.activate(ui,old,&hit,row,Some(core))==A::None);
        }); crate::test_textures::finish_frame(&ctx, &mut out);
        let ctx=egui::Context::default(); let at=core.center();
        let click=|pressed|Event::PointerButton{pos:at,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let paint=|id,events,clicked|{
            let mut accepted=false;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),events,..Default::default()},|ui|{
                let response=ui.interact(core,id,Sense::click());
                accepted=body(false).pointer(ui,id,core,Some(&response),clicked);
            }); crate::test_textures::finish_frame(&ctx, &mut out); accepted
        };
        assert!(!paint(old,vec![Event::PointerMoved(at)],false));
        assert!(!paint(old,vec![click(true)],false));
        assert!(!paint(new,vec![click(false)],true),"old contact cannot activate returned row's new lease");
    }

    #[test]
    fn w52_recording_summary_actual_manage_target_reveals_then_accepts_only_button() {
        use host::dropdowns::{W21BodyActivation as A,W21BodyInput};
        use egui::{pos2,vec2,Rect,Id,Event,PointerButton,Modifiers,Sense};
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(pos2(0.,0.),vec2(1000.,700.));
        let usage=recording_summary::Usage::from_snapshot(None);
        let mut geometry=None;
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let layout=recording_summary::Layout::measure(ui.painter(),pos2(20.,20.),680.,1.5,&usage,
                "Manage recordings",None,egui::FontId::proportional(24.),egui::FontId::proportional(21.));
            geometry=Some((layout.card,layout.button));
            layout.paint_background(ui.painter());layout.paint(ui.painter(),false,false);
        }));
        let (card,button)=geometry.unwrap();
        let id=Id::unique(("bp-set-row",host::GAME_RECORDING,RecordingSettingsButton::Manage.scoped_key(33).as_str()));
        let other=Id::unique(("bp-set-row",host::GAME_RECORDING,RecordingSettingsButton::Manage.scoped_key(34).as_str()));
        let hit=host::Hit{focused:true,activated:true,glow:1.,response:None};
        let body=|clip|W21BodyInput{native:true,active:true,scrolling:false,direction:None,clip,
            reveal:std::cell::Cell::new(None)};
        let hidden=Rect::from_min_max(screen.min,pos2(screen.right(),button.top()));
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(),|ui|{
            let input=body(hidden);
            assert!(input.activate(ui,id,&hit,button,Some(button))==A::None);
            assert_eq!(input.reveal.get(),Some((id,button)));
            assert!(body(screen).activate(ui,id,&hit,button,Some(button))==A::None);
        }));
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(body(screen).activate(ui,id,&hit,button,Some(button))==A::Confirm);
            assert!(body(screen).activate(ui,id,&hit,button,Some(button))==A::None);
        }));

        let click=|pos,pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        let paint=|id,events:Vec<Event>|{
            let mut accepted=false;
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput{screen_rect:Some(screen),events,..Default::default()},|ui|{
                let response=ui.interact(button,id,Sense::click());
                accepted=body(screen).pointer(ui,id,button,Some(&response),response.clicked_by(PointerButton::Primary));
            }));
            accepted
        };
        let info=pos2(card.left()+20.,card.top()+20.);
        assert!(card.contains(info)&&!button.contains(info));
        assert!(!paint(id,vec![Event::PointerMoved(info)]));
        assert!(!paint(id,vec![click(info,true)]));
        assert!(!paint(id,vec![click(info,false)]));
        let point=button.center();
        assert!(!paint(id,vec![Event::PointerMoved(point),click(point,true)]));
        assert!(!paint(other,vec![click(point,false)]),"retired old lease must not dispatch");
        assert!(!paint(other,vec![]));
        assert!(!paint(other,vec![click(point,true)]));
        assert!(paint(other,vec![click(point,false)]),"fresh exact button is usable");
    }

    #[test]
    fn w52_recording_manage_back_restores_the_actual_properties_button() {
        use crate::bigpicture::{BigPicture, Page, steam_ui::game_menus::GamePropertiesTab};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(42), 1.0);
        bp.manage.app_id = Some(42);
        bp.manage.property_tab = GamePropertiesTab::GameRecording;
        let opener = egui::Id::unique(("bp-game-recording-settings", 42u32));
        bp.focus.current = Some(opener);
        let owner = Some((1, 2, 3));
        bp.open_recording_link(&ctx, 42, owner, 2.0);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.settings.section, host::GAME_RECORDING);
        let key = RecordingSettingsLink::key(&ctx);
        let link = ctx.data(|data| data.get_temp::<RecordingSettingsLink>(key)).unwrap();
        assert!(link.current(&bp.stack, bp.page_focus_epoch, owner));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::GameManage(42));
        assert_eq!(bp.manage.property_tab, GamePropertiesTab::GameRecording);
        assert_eq!(bp.focus.current, Some(opener));
        bp.open_settings_at(host::GAME_RECORDING, 4.0);
        assert!(!link.current(&bp.stack, bp.page_focus_epoch, owner));
    }

    #[test]
    fn w52_recording_manage_reveals_shared_retention_only_for_the_current_background_override() {
        use crate::bigpicture::{GameRecordingPolicy::*, Page, system::recording::RecordingMode::*};
        let link = RecordingSettingsLink { game: 42, login: (1, 2, 3), visit: 4, depth: 2 };
        let pages = [Page::GameManage(42), Page::Settings];
        let owner = Some(link.login);
        assert!(link.current(&pages, 4, owner));
        assert!(!link.current(&pages, 5, owner));
        assert!(!link.current(&pages, 4, Some((1, 2, 9))));
        assert!(!link.current(&pages, 4, None));
        assert!(!link.current(&[Page::GameManage(43), Page::Settings], 4, owner));
        assert!(!link.current(&pages[..1], 4, owner));
        assert!(!link.current(&[Page::Game(42), Page::GameManage(42), Page::Settings], 4, owner));
        for global in [Off, Manual, Background] {
            for policy in [Ok(Inherit), Ok(Disabled), Ok(RequestManual), Ok(RequestBackground), Err("unavailable")] {
                let mode = recording_parameter_mode(global, policy);
                let keep = global == Background || (global == Manual && policy == Ok(RequestBackground));
                assert_eq!(steam_recording_parameter_visible(mode, Some("rec-buffer-min")), keep);
                for key in ["rec-max-height", "rec-quality", "rec-max-storage"] {
                    assert_eq!(steam_recording_parameter_visible(mode, Some(key)), global != Off);
                }
            }
        }
    }

    #[test]
    fn w33_m613_global_recording_parameter_filter_keeps_scoped_rows() {
        use crate::bigpicture::system::recording::RecordingMode::*;
        let parameter = |key| {
            host::dropdowns::choice(
                key, key, "", String::new(), false, false, host::dropdowns::step_act(|_, _, _, _| {}),
            )
        };
        let scoped_keys = ["rec-consent-approve", "rec-manual-save-42", "rec-manual-discard-42",
            "rec-sealed-save", "rec-revoke"];
        for (mode, expected_parameters) in [
            (Off, &[][..]),
            (Manual, &["rec-quality", "rec-max-storage"][..]),
            (Background, &["rec-buffer-min", "rec-quality", "rec-max-storage"][..]),
        ] {
            let mut rows = vec![
                parameter("rec-buffer-min"),
                Row::Info { label: "Game".into(), value: "Synthetic game".into() },
                parameter("rec-quality"),
                button(scoped_keys[0]),
                parameter("rec-max-storage"),
            ];
            rows.extend(scoped_keys[1..].iter().copied().map(button));
            let (visible, scoped) = partition_steam_recording_rows(mode, rows);
            assert_eq!(keys(&visible).as_slice(), expected_parameters);
            assert!(matches!(scoped.first(), Some(Row::Info { value, .. }) if value == "Synthetic game"));
            assert_eq!(scoped.len(), 1 + scoped_keys.len());
            assert_eq!(keys(&scoped).as_slice(), &scoped_keys[..]);
        }
    }

    #[test]
    fn w24_recording_manual_ticket_distinguishes_closed_tail_from_live_and_stale() {
        use crate::app::client_lifecycle::RecentRecordingState;
        use crate::bigpicture::{RecordingControlSnapshot, system::recording::RecordingMode::*};
        let mut control = RecordingControlSnapshot {
            mode: Manual, state: None, reviewing: false, awaiting_return: false,
            review_elsewhere: false, can_review: false, can_save: false, sealed_ticket: None,
            manual_ticket: Some(42), savable_ms: None, recent: None, can_revoke: false,
            elapsed: 0, app_id: Some(123),
        };
        assert_eq!(recording_manual_ticket(&control), Some(42));
        control.can_revoke = true;
        assert_eq!(recording_manual_ticket(&control), None);
        control.can_revoke = false;
        control.recent = Some(RecentRecordingState::Saving);
        assert_eq!(recording_manual_ticket(&control), None);
        control.recent = None;
        control.reviewing = true;
        assert_eq!(recording_manual_ticket(&control), None);
        control.reviewing = false;
        control.mode = Background;
        assert_eq!(recording_manual_ticket(&control), None);
        control.mode = Off;
        assert_eq!(recording_manual_ticket(&control), None);
        control.mode = Manual;
        control.manual_ticket = None;
        assert_eq!(recording_manual_ticket(&control), None);
    }

    #[test]
    fn ui_w06_steam_routes_follow_captured_groups_without_pc_destinations() {
        let expected = [
            Live(host::SYSTEM), Live(host::INTERNET), Live(host::STORAGE), Live(host::BLUETOOTH),
            Divider, Live(host::DISPLAY), Live(host::POWER), Live(host::AUDIO),
            Live(host::CONTROLLER), Live(host::KEYBOARD), Live(host::APPEARANCE),
            Live(host::ACCESSIBILITY), Live(host::SECURITY), Divider,
            Live(host::NOTIFICATIONS), Live(host::FRIENDS_CHAT), Live(host::DOWNLOADS),
            Live(host::CLOUD_READOUT), Live(host::OVERLAY),
            #[cfg(target_os = "linux")]
            Live(host::COMPATIBILITY),
            #[cfg(not(target_os = "linux"))]
            Unavailable("Compatibility"),
            Live(host::FAMILY_READOUT), Unavailable("Remote Play"),
            Live(host::GAME_RECORDING), Divider, Live(host::LIBRARY), Live(host::STORE_SETTINGS),
        ];
        assert_eq!(rail_entries().collect::<Vec<_>>(), expected);
        assert_eq!(launcher_rail_entries().collect::<Vec<_>>(), expected);
        assert_eq!(expected.iter().filter(|e| **e != Divider).count(), 23);
        for launcher in [false, true] {
            for stale in [host::GENERAL, host::SETTINGS_HOME, host::ACCOUNT, host::INTERFACE, host::VOICE_READOUT, usize::MAX] {
                assert_eq!(steam_section(stale, launcher), host::SYSTEM);
            }
            for id in [host::SECURITY, host::LIBRARY, host::STORE_SETTINGS] {
                assert_eq!(steam_section(id, launcher), id);
            }
            assert_eq!(steam_section(host::REMOTE_READOUT, launcher),
                if launcher { host::REMOTE_READOUT } else { host::SYSTEM });
        }
    }

    #[test]
    fn w11_compact_captured_group_spacing_and_scroll_do_not_create_focus_targets() {
        // Official o-76/o-78: first row begins at y=76, Display at y~427
        // after four 80px rows and a 31px gap. Row selection never targets a divider.
        let (slots, extent) = layout_rail_rows(rail_entries(), 80.0, 0.0, 30.4);
        assert_eq!((slots[0].top, slots[0].height), (0.0, 80.0));
        assert_eq!((slots[4].top, slots[4].height), (320.0, 30.4));
        assert!((76.0 + slots[5].top - 427.0).abs() < 1.0);
        assert_eq!(slots[3].entry.section(), Some(host::BLUETOOTH));
        assert_eq!(slots[4].entry.section(), None);
        assert_eq!(slots[4].entry.unavailable_name(), None);
        assert_eq!(slots[5].entry.section(), Some(host::DISPLAY));
        assert!((76.0 + slots[11].top - 907.0).abs() < 1.0);
        assert!(slots[13].entry == Divider && slots[14].entry == Live(host::NOTIFICATIONS));
        let last = slots.last().unwrap();
        assert_eq!(extent, last.top + last.height);

        // Legacy entries do not carry gap slots; keep their exact pitch.
        let (legacy, extent) = layout_rail_rows([Live(0), Live(1), Live(2)], 64.0, 6.0, 0.0);
        assert_eq!(legacy.iter().map(|slot| slot.top).collect::<Vec<_>>(), [0.0, 70.0, 140.0]);
        assert_eq!(extent, 210.0);
    }

    #[test]
    fn ui_w06_rail_geometry_keeps_group_gaps_and_reveals_scrolled_selection() {
        let entries: Vec<_> = launcher_rail_entries().collect();
        for scale in [1.0, 1.25, 1.5] {
            // Normalized CSS geometry; the production input floor remains
            // enforced independently by scaled_rail_row_height.
            let (slots, extent) = layout_launcher_rail_rows(entries.clone(), 42.0 * scale, scale);
            let top = |section| slots.iter().find(|s| s.entry.section() == Some(section)).unwrap().top;
            for (id, css_top) in [(host::DISPLAY, 185.0), (host::NOTIFICATIONS, 537.5),
                (host::GAME_RECORDING, 873.5), (host::LIBRARY, 932.5)] {
                assert!((top(id) - css_top * scale).abs() < 0.001);
            }
            assert_eq!(slots.iter().filter(|s| s.entry == Divider).count(), 3);
            assert!(slots.iter().filter(|s| s.entry == Divider).all(|s| s.entry.section().is_none()));
            assert!(slots.windows(2).all(|pair| pair[0].top + pair[0].height <= pair[1].top + 0.001));
            let last = slots.last().unwrap();
            assert!((extent - last.top - last.height).abs() < 0.001);
        }
    }

    #[test]
    fn only_theme_keys_move_and_interface_skin_row_is_omitted_from_customization() {
        let rows = || {
            vec![
                button("unrelated-one"),
                button(DEFAULT_THEME),
                button(SKIN),
                button("theme-opt-local-choice"),
                button("theme-reload"),
                button("unrelated-two"),
            ]
        };
        assert_eq!(
            keys(&project(host::APPEARANCE, false, rows())),
            ["unrelated-one", THEME_ENTRY, "unrelated-two"],
        );
        assert!(
            !keys(&project(host::APPEARANCE, false, rows())).contains(&SKIN),
            "Settings -> Customization must not render appearance-interface-skin"
        );
        assert_eq!(
            keys(&project(host::APPEARANCE, true, rows())),
            [
                THEME_CRUMB,
                DEFAULT_THEME,
                "theme-opt-local-choice",
                "theme-reload"
            ],
        );
        assert!(keys(&project(host::APPEARANCE, false, vec![button(SKIN)])).is_empty());
        // Even a same-named key on another category cannot enter this subpage.
        assert_eq!(
            keys(&project(host::STORAGE, true, vec![button(DEFAULT_THEME)])),
            [DEFAULT_THEME]
        );
    }
}

// Shared field and rail geometry; the settings host retains focus ownership and action dispatch.
use egui::{Align2, Color32, Id, Painter, Rect, pos2, vec2};
use ui::widgets as w;
use host::{Dir, SettingsActionField, SettingsColumnMove, SettingsPageLayout, paint, primitives, steam_skin_settings, steam_settings_reference_scale};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use host::SteamSystemStatus;

// Controller focus belongs to a semantic connection-qualified row, not its
// current index. Keep this separate from other categories' ordinal fallback.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ControllerFocusRows {
    shape: Vec<Option<Id>>,
    safe: Vec<Id>,
    generation: Vec<(Id, Option<u32>)>,
}
impl ControllerFocusRows {
    fn contains(&self,id: Id) -> bool { self.shape.contains(&Some(id)) }
    fn from_rows(rows: &[Row]) -> Self {
        let shape=rows.iter().map(|row| match row {
            Row::Button {key,..} | Row::Toggle {key,..} | Row::Choice {key,..} =>
                Some(host::controller_calibration_row_id(key)),
            _ => None,
        }).collect::<Vec<_>>();
        // Only real non-device navigation/return controls, never the next
        // controller at the same position, test action, or slot-order write.
        let safe=[
            "ctrl-w13-device-back", host::CONTROLLER_CALIBRATION_BACK,
            "ctrl-gap18-back", host::HUB_BACK, host::gap18_inventory::ADD,
            "ctrl-refresh", host::gap18_inventory::ADVANCED,
        ].into_iter().map(host::controller_calibration_row_id)
            .filter(|id| shape.contains(&Some(*id))).collect();
        Self{shape,safe,generation:Vec::new()}
    }
}

#[derive(Clone, Debug)]
struct ControllerFocusVisit {
    frame: u64,
    scope: (u64,u64,u64,Option<Id>),
    rows: ControllerFocusRows,
    blocked_frame: Option<u64>,
    held_pointer: bool,
    retired: Vec<Id>,
}

fn controller_focus_visit(previous: Option<ControllerFocusVisit>, frame: u64,
    scope: (u64,u64,u64,Option<Id>), rows: ControllerFocusRows,
    pointer_down: bool, pointer_released: bool) -> (ControllerFocusVisit, bool, Vec<Id>) {
    let adjacent=previous.as_ref().filter(|p| p.scope==scope && frame>=p.frame
        && frame<=p.frame.saturating_add(1));
    let changed=adjacent.is_none_or(|p| p.rows!=rows);
    // A new independently known provider generation under the same UI key
    // retires the previous target. No claim for indistinguishable unknowns.
    let mut retired=previous.as_ref().filter(|p| p.scope.0==scope.0 && p.scope.1==scope.1
        && p.scope.2==scope.2).map_or_else(Vec::new,|p| {
        p.rows.generation.iter().filter_map(|(id,old)| {
            rows.generation.iter().find(|(next,_)| next==id)
                .filter(|(_,generation)| generation!=old).map(|_| *id)
        }).collect()
    });
    if let Some(prior)=previous.as_ref().filter(|p|p.frame==frame && p.scope==scope) {
        for id in &prior.retired {
            if !retired.contains(id) { retired.push(*id); }
        }
    }
    let mut held_pointer=previous.as_ref().is_some_and(|p| p.held_pointer)
        || (changed && (pointer_down || pointer_released));
    let blocked=changed || previous.as_ref().is_some_and(|p| p.blocked_frame==Some(frame))
        || (held_pointer && (pointer_down || pointer_released));
    if !pointer_down && !pointer_released { held_pointer=false; }
    (ControllerFocusVisit{frame,scope,rows,blocked_frame:blocked.then_some(frame),held_pointer,
        retired:retired.clone()},blocked,retired)
}

fn controller_semantic_focus(current: Option<Id>, rendered: &[Id], safe: &[Id], retired: &[Id]) -> Option<Id> {
    current.filter(|id| rendered.contains(id) && !retired.contains(id))
        .or_else(|| safe.iter().copied().find(|id| rendered.contains(id) && !retired.contains(id)))
}

#[cfg(test)]
mod w42_controller_focus_tests {
    use super::*;
    use crate::bigpicture::settings as settings;

    fn projection(keys: &[&str], generation: Vec<(Id,Option<u32>)>) -> ControllerFocusRows {
        let rows=keys.iter().map(|key|settings::action_row(key,"","Synthetic",
            settings::act(|_,_,_| {}))).collect::<Vec<_>>();
        let mut projected=ControllerFocusRows::from_rows(&rows);
        projected.generation=generation;
        projected
    }

    #[test]
    fn w42_controller_focus_returns_exact_twin_or_real_navigation_not_index() {
        let a=settings::controller_calibration_row_id("ctrl-w13-device-Wired:synthetic-a");
        let b=settings::controller_calibration_row_id("ctrl-w13-device-Wireless:synthetic-b");
        let replacement=settings::controller_calibration_row_id("ctrl-w13-device-Wired:synthetic-b");
        let add=settings::controller_calibration_row_id(settings::gap18_inventory::ADD);
        let back=settings::controller_calibration_row_id("ctrl-w13-device-back");
        let refresh=settings::controller_calibration_row_id("ctrl-refresh");
        assert_eq!(controller_semantic_focus(Some(b),&[b,a,add],&[add],&[]),Some(b));
        assert_eq!(controller_semantic_focus(Some(b),&[a,replacement,add],&[add],&[]),Some(add));
        assert_eq!(controller_semantic_focus(Some(b),&[a,b,add],&[add],&[b]),Some(add));
        assert_eq!(controller_semantic_focus(Some(b),&[back,refresh],&[back,refresh],&[]),Some(back));
        assert_eq!(controller_semantic_focus(Some(b),&[a],&[],&[]),None);
        assert_eq!(controller_semantic_focus(Some(b),&[],&[add],&[]),None);
        let projected=projection(&["ctrl-w13-device-Wired:synthetic-a",settings::gap18_inventory::ADD],vec![]);
        assert_eq!(projected.safe,vec![add]);
    }

    #[test]
    fn w42_controller_focus_roster_change_drains_expired_edges_and_same_frame_passes() {
        let a="ctrl-w13-device-Wired:synthetic-a";
        let b="ctrl-w13-device-Wired:synthetic-b";
        let add=settings::gap18_inventory::ADD;
        let bid=settings::controller_calibration_row_id(b);
        let scope=(7,8,9,None);
        let roster=|| projection(&[a,b,add],vec![(bid,Some(11))]);
        let (first,blocked,_)=controller_focus_visit(None,10,scope,roster(),false,false);
        assert!(blocked);
        let (stable,blocked,_)=controller_focus_visit(Some(first),11,scope,roster(),false,false);
        assert!(!blocked);
        let replacement=|| projection(&[a,b,add],vec![(bid,Some(12))]);
        let (changed,blocked,retired)=controller_focus_visit(Some(stable),12,scope,replacement(),true,false);
        assert!(blocked && retired.contains(&bid));
        let (same,blocked,retired)=controller_focus_visit(Some(changed),12,scope,replacement(),true,false);
        assert!(blocked && retired.contains(&bid));
        let (held,blocked,_)=controller_focus_visit(Some(same),13,scope,replacement(),true,false);
        assert!(blocked);
        let (released,blocked,_)=controller_focus_visit(Some(held),14,scope,replacement(),false,true);
        assert!(blocked,"pre-replacement click release is never adopted by new row");
        let (neutral,blocked,_)=controller_focus_visit(Some(released),15,scope,replacement(),false,false);
        assert!(!blocked);
        // Empty roster and a later reappearance still require new input.
        let empty=projection(&[],vec![]);
        let (lost,blocked,_)=controller_focus_visit(Some(neutral),16,scope,empty,false,false);
        assert!(blocked);
        let (returned,blocked,_)=controller_focus_visit(Some(lost),18,scope,replacement(),false,false);
        assert!(blocked,"B return/gap cannot reuse earlier input");
        let (_,blocked,_)=controller_focus_visit(Some(returned),19,scope,replacement(),false,false);
        assert!(!blocked);
    }

    #[test]
    fn w42_controller_focus_child_target_switch_with_identical_rows_is_new_visit() {
        let row=|| projection(&["ctrl-w13-device-back","ctrl-refresh"],vec![]);
        let first=(1,2,3,Some(Id::new("old-device")));
        let second=(1,2,3,Some(Id::new("new-device")));
        let (visit,_,_)=controller_focus_visit(None,1,first,row(),false,false);
        let (stable,blocked,_)=controller_focus_visit(Some(visit),2,first,row(),false,false);
        assert!(!blocked);
        let (_,blocked,_)=controller_focus_visit(Some(stable),3,second,row(),false,false);
        assert!(blocked);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsActionLead<'a> {
    Text(&'a str),
    InventoryGamepad,
}

impl<'a> SettingsActionLead<'a> {
    fn for_row(controller_inventory: bool, key: &str, text: &'a str) -> Self {
        if !controller_inventory {
            return Self::Text(text);
        }
        // The detail producer qualifies devices with a connection kind and
        // endpoint identity. Back/calibration also share the prefix.
        let device = key
            .strip_prefix("ctrl-w13-device-")
            .and_then(|suffix| suffix.split_once(':'))
            .is_some_and(|(connection, identity)| !connection.is_empty() && !identity.is_empty());
        if device {
            Self::InventoryGamepad
        } else {
            Self::Text(text)
        }
    }
}

fn inventory_gamepad_slot(center: egui::Pos2, scale: f32) -> Rect {
    let s = primitives::sanitize_scale(scale);
    // 24 CSS px box in the existing leading gutter; 8 px remain before text.
    Rect::from_center_size(center + vec2(2.0 * s, 0.0), vec2(24.0 * s, 24.0 * s))
}

fn paint_inventory_gamepad(p: &Painter, center: egui::Pos2, s: f32, ink: Color32) {
    let slot = inventory_gamepad_slot(center, s);
    p.with_clip_rect(slot.intersect(p.clip_rect())).add(inventory_gamepad_mesh(slot, ink));
}

fn paint_compact_inventory_gamepad(
    p: &Painter, center: egui::Pos2, legacy_icon: &str, legacy_size: f32, s: f32, ink: Color32,
) -> Rect {
    // The compact renderer passes the old icon box to body dispatch. Keep
    // that hit geometry; the 24px vector is decorative, not a second target.
    let legacy = p.layout_no_wrap(legacy_icon.to_owned(), w::font(legacy_size), ink);
    let primary = Align2::CENTER_CENTER.anchor_size(center, legacy.size());
    paint_inventory_gamepad(p, center, s, ink);
    primary
}

fn inventory_gamepad_mesh(slot: Rect, ink: Color32) -> egui::Mesh {
    static TEMPLATE: std::sync::LazyLock<egui::Mesh> =
        std::sync::LazyLock::new(inventory_gamepad_template);
    let mut mesh = (*TEMPLATE).clone();
    for vertex in &mut mesh.vertices {
        vertex.pos = slot.min + vec2(vertex.pos.x, vertex.pos.y) * (slot.width() / 24.0);
        vertex.color = ink;
    }
    mesh
}

fn inventory_gamepad_template() -> egui::Mesh {
    // Procedural whole-pad silhouette in a square view box. Use actual holes
    // rather than painting the current background over the controls.
    const BODY: &[[f32; 2]] = &[
        [7.4, 4.2], [16.6, 4.2], [18.6, 4.8], [20.2, 6.1], [21.7, 8.6],
        [22.7, 12.0], [23.5, 16.2], [23.4, 18.7], [22.7, 19.7],
        [21.3, 19.9], [19.7, 18.7], [17.4, 16.0], [6.6, 16.0],
        [4.3, 18.7], [2.7, 19.9], [1.3, 19.7], [0.6, 18.7],
        [0.5, 16.2], [1.3, 12.0], [2.3, 8.6], [3.8, 6.1], [5.4, 4.8],
    ];
    const DPAD: &[[f32; 2]] = &[
        [5.0, 7.3], [6.4, 7.3], [6.4, 8.5], [7.6, 8.5], [7.6, 9.9],
        [6.4, 9.9], [6.4, 11.1], [5.0, 11.1], [5.0, 9.9], [3.8, 9.9],
        [3.8, 8.5], [5.0, 8.5],
    ];
    let hole = |x: f32, y: f32, r: f32| {
        const OCTAGON: [[f32; 2]; 8] = [
            [1.0, 0.0], [0.707, 0.707], [0.0, 1.0], [-0.707, 0.707],
            [-1.0, 0.0], [-0.707, -0.707], [0.0, -1.0], [0.707, -0.707],
        ];
        OCTAGON.map(|[dx, dy]| [x + dx * r, y + dy * r])
    };
    let left_stick = hole(8.8, 13.0, 1.55);
    let right_stick = hole(15.2, 13.0, 1.55);
    let face_up = hole(18.2, 7.15, 0.88);
    let face_right = hole(19.95, 8.9, 0.88);
    let face_down = hole(18.2, 10.65, 0.88);
    let face_left = hole(16.45, 8.9, 0.88);
    let contours: [&[[f32; 2]]; 8] = [
        BODY, DPAD, &left_stick, &right_stick, &face_up, &face_right, &face_down, &face_left,
    ];

    // Parity fill, like the local Home badge. Tessellate the template once
    // so per-frame painting only maps the mesh into the row's scaled gutter.
    let mut levels: Vec<f32> = contours.iter().flat_map(|path| path.iter().map(|v| v[1])).collect();
    levels.sort_by(f32::total_cmp);
    levels.dedup();
    let mut mesh = egui::Mesh::default();
    let mut spans = Vec::new();
    for band in levels.windows(2) {
        let (lo, hi) = (band[0], band[1]);
        let middle = (lo + hi) * 0.5;
        spans.clear();
        for path in contours {
            for (&a, &b) in path.iter().zip(path.iter().cycle().skip(1)) {
                if middle <= a[1].min(b[1]) || middle >= a[1].max(b[1]) {
                    continue;
                }
                let at = |y| a[0] + (b[0] - a[0]) * ((y - a[1]) / (b[1] - a[1]));
                spans.push([at(lo), at(hi)]);
            }
        }
        spans.sort_by(|a, b| (a[0] + a[1]).total_cmp(&(b[0] + b[1])));
        for pair in spans.chunks_exact(2) {
            let (left, right) = (pair[0], pair[1]);
            let base = mesh.vertices.len() as u32;
            for (x, y) in [(left[0], lo), (right[0], lo), (right[1], hi), (left[1], hi)] {
                mesh.colored_vertex(pos2(x, y), Color32::WHITE);
            }
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
    }
    mesh
}

// Full wrapping is for version/build strings, not update or diagnostic
// entries that may share the Device group.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn system_device_version_label(label: &str, lang: i18n::Lang) -> bool {
    host::system_version_labels(lang).contains(&label)
}

// A visible read-only row may offer a public build label to the existing
// retained-frame arbiter. The arbiter still owns page/visit admission and
// actual announcement; this does not grant System a page scope.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn offer_system_device_version(
    ctx: &egui::Context, id: Id, device_version: bool, active_focus: bool,
    rect: Rect, clip: Rect, label: &str, value: &str,
) {
    if device_version && active_focus && rect.is_positive() && clip.contains_rect(rect)
        && !ctx.will_discard() && !value.trim().is_empty()
    {
        let spoken = format!("{label} · {value}");
        crate::bigpicture::focus::offer_reader_label(ctx, id, true, &spoken);
    }
}

// These two fixed text lanes are not flexible egui labels. Measure the
// logical face and actual glyph mesh together, retaining a one-point internal
// margin for final position rounding. No enlargement of the row or icon clip
// and no font reduction. A truly impossible single glyph remains clipped.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn hard_row_text_bounds(g: &egui::Galley) -> Rect {
    let logical = g.rect | Rect::from_min_size(egui::Pos2::ZERO, g.size());
    if g.mesh_bounds.is_finite() && g.mesh_bounds.is_positive() {
        logical | g.mesh_bounds
    } else {
        logical
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn hard_row_text_budget(lane: f32) -> f32 {
    (lane - 2.0).max(1.0)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn hard_row_text_layout(p: &Painter, mut job: egui::text::LayoutJob, lane: f32)
    -> std::sync::Arc<egui::Galley>
{
    let budget = hard_row_text_budget(lane);
    let initial = p.layout_job(job.clone());
    if !initial.elided && hard_row_text_bounds(&initial).width() <= budget {
        return initial; // preserve the existing natural/short layout
    }
    // Avoid egui's optional wrap-width tolerance and break a too-wide tail
    // word at a glyph boundary. Re-measure the actual mesh before settling;
    // a glyph's ink and the logical row width are not interchangeable.
    job.round_output_to_gui = false;
    job.wrap.break_anywhere = true;
    job.wrap.max_width = budget;
    job.wrap.max_rows = usize::MAX;
    let mut measured = p.layout_job(job.clone());
    for _ in 0..3 {
        let overflow = hard_row_text_bounds(&measured).width() - budget;
        if overflow <= 0.0 || job.wrap.max_width <= 1.0 {
            break;
        }
        job.wrap.max_width = (job.wrap.max_width - overflow - 1.0).max(1.0);
        measured = p.layout_job(job.clone());
    }
    measured
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn hard_row_text_origin(g: &egui::Galley, lane: Rect, align_right: bool) -> egui::Pos2 {
    let bounds = hard_row_text_bounds(g);
    let margin = (lane.width() - bounds.width()).max(0.0).min(2.0) * 0.5;
    let left = if align_right {
        (lane.right() - margin - bounds.width()).max(lane.left() + margin)
    } else {
        lane.left() + margin
    };
    pos2(left - bounds.left(), lane.center().y - bounds.height() * 0.5 - bounds.top())
}

impl SettingsPageLayout {


    /// AuroraDefault keeps its usual rail, 30px gutter and capped content width when
    /// there is room. In a narrow resize, padding and gutter yield to the actual pane.
    pub(in crate::bigpicture::settings) fn default_settings_columns(view: Rect, pad: f32, scale: f32) -> (Rect, Rect) {
        let s = primitives::sanitize_scale(scale);
        let pad = pad.max(0.0).min(view.width().max(0.0) * 0.12);
        let left = view.left() + pad;
        let inner = (view.width() - 2.0 * pad).max(0.0);
        let nav = host::nav_column_width(inner, s);
        let remaining = (inner - nav).max(0.0);
        let gap = (30.0 * s).min(remaining * 0.25);
        let x = left + nav + gap;
        let width = (remaining - gap).min(1120.0 * s);
        (
            Rect::from_min_max(pos2(left, view.top()), pos2(left + nav, view.bottom())),
            Rect::from_min_max(pos2(x, view.top()), pos2(x + width, view.bottom())),
        )
    }











    pub(in crate::bigpicture::settings) fn steam_settings_card_gap(s: f32) -> f32 {
        steam_skin_settings::SETTINGS_CARD_GAP * steam_settings_reference_scale(s)
    }

    /// Preserve gamepad focus inside the right-hand settings pane across value,
    /// scale, theme, and hint updates, falling back to the nearest surviving row
    /// if a conditional or theme-option row disappears.
    pub(in crate::bigpicture::settings) fn resolve_row_focus(
        current: Option<Id>,
        rendered: &[Id],
        fallback_index: Option<usize>,
    ) -> Option<Id> {
        if let Some(id) = current && rendered.contains(&id) {
            return Some(id);
        }
        if rendered.is_empty() {
            return None;
        }
        let idx = fallback_index.unwrap_or(0).min(rendered.len() - 1);
        Some(rendered[idx])
    }

    pub(in crate::bigpicture::settings) fn layout_wrapped(
        painter: &egui::Painter,
        text: &str,
        font: egui::FontId,
        color: Color32,
        max_width: f32,
        max_rows: usize,
    ) -> std::sync::Arc<egui::Galley> {
        let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, max_width.max(1.0));
        job.wrap.max_rows = max_rows;
        job.wrap.overflow_character = Some('…');
        painter.layout_job(job)
    }

    /// A Steam launcher surface may use these metrics on any device or aspect ratio.
    /// Keep accessible and in-game layouts separate. No device, DPI, or reference-size gate.
    pub(in crate::bigpicture::settings) fn launcher_settings_unit(screen: Rect, view: Rect, scale: f32) -> Option<f32> {
        if !screen.is_finite() || !screen.is_positive() || !view.is_finite()
            || !view.is_positive() || !scale.is_finite() || scale <= 0.0 { return None; }
        let available = view.intersect(screen);
        if !available.is_positive() { return None; }
        let unit = (available.width() / 1920.0).min(screen.height() / 1080.0).min(scale);
        (unit.is_finite() && unit > 0.0).then_some(unit)
    }

    pub(in crate::bigpicture::settings) fn settings_column_move(
        dir: Option<Dir>, source: Option<Id>, source_is_nav: bool, rows: &[Id],
        step_left: bool, root: bool,
    ) -> SettingsColumnMove {
        if !root { return SettingsColumnMove::Stay; }
        match (dir, source) {
            (Some(Dir::Left), Some(id)) if !step_left
                && (rows.contains(&id) || (!source_is_nav && !crate::bigpicture::is_bar_id(id))) =>
                    SettingsColumnMove::ReturnToRail,
            (Some(Dir::Right), Some(_)) if source_is_nav => SettingsColumnMove::EnterRows,
            _ => SettingsColumnMove::Stay,
        }
    }

    /// Keep an assigned row visible through resizes and asynchronous row changes.
    /// A wheel, stick or pointer can deliberately scroll away from that row.
    pub(in crate::bigpicture::settings) fn follow_row(
        paused: &mut Option<Id>,
        row: Option<(Id, f32, f32)>,
        manual: bool,
        navigating: bool,
    ) -> Option<(f32, f32)> {
        let Some((id, top, bottom)) = row else {
            *paused = None;
            return None;
        };
        if navigating || *paused != Some(id) {
            *paused = None;
        }
        // A directional reveal must not be silenced by same-frame wheel inertia.
        // With no navigation, manual scrolling still suspends this row's follow.
        if manual && !navigating {
            *paused = Some(id);
        }
        paused.is_none().then_some((top, bottom))
    }

    fn uses_scale_reveal(section: usize, key: &str) -> bool {
        matches!(section, host::DISPLAY | host::ACCESSIBILITY)
            && matches!(key, "disp-auto-ui-scale" | "gen-scale" | "disp-acc-text-scale")
    }

    /// Use the displayed scale control's actual W21 target. The scroll
    /// coordinates are relative to the pane, but activation uses its clipped
    /// aperture; reserve the same clipped top and bottom in the reveal span.
    fn display_scale_reveal_span(target: Rect, area: Rect, clip: Rect, pos: f32) -> Option<(f32, f32)> {
        if !target.is_finite() || !target.is_positive() || !clip.is_finite() || !clip.is_positive()
            || !area.is_finite() || !area.contains_rect(clip) || !pos.is_finite()
            || target.left() < clip.left() || target.right() > clip.right()
            || target.height() > clip.height()
        {
            return None;
        }
        let start = target.top() - clip.top() + pos;
        let end = target.bottom() - clip.bottom() + pos + area.height();
        Some((start, end))
    }

    /// Settings row geometry has already been painted using the old position.
    /// Scroller::step wakes while moving, but not for a snap or a last step.
    fn display_needs_final_scroll_paint(painted: f32, next: f32, animating: bool) -> bool {
        !animating && next.is_finite() && painted != next
    }

    /// When focus returns to the first actionable row, extend the reveal span to
    /// `0.0` so leading non-focusable `Row::Info` cards above it are never clipped
    /// at the top edge—provided `0.0..=bottom` fits within the viewport.
    pub(in crate::bigpicture::settings) fn adjust_first_row_reveal(
        reveal: Option<(f32, f32)>,
        focused: Option<Id>,
        first_row: Option<(Id, f32, f32)>,
        view: f32,
    ) -> Option<(f32, f32)> {
        let (a, b) = reveal?;
        if let Some((first_id, _, _)) = first_row
            && focused == Some(first_id)
            && a > 0.0
            && b.is_finite()
            && view.is_finite()
            && b <= view
        {
            return Some((0.0, b));
        }
        Some((a, b))
    }

    /// Compute adaptive height for a wrapped SteamOS `Row::Info` card (stacked
    /// label + multi-line value) while preserving the minimum row/touch height.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::settings) fn steam_system_group_rect(origin: egui::Pos2, width: f32, scale: f32) -> Rect {
        let s = primitives::sanitize_scale(scale);
        // Captured SettingsDialogSubHeader: a 36px line box begins 24px
        // beyond the previous field. The row pass already consumed 6px.
        Rect::from_min_size(origin + vec2(0.0, 18.0 * s), vec2(width, 36.0 * s))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::settings) fn layout_steam_system_status(
        p: &Painter, label: &str, value: &str, width: f32, scale: f32,
    ) -> SteamSystemStatus {
        Self::layout_steam_system_status_with_focus(p, label, value, width, scale, false)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::settings) fn layout_steam_system_status_with_focus(
        p: &Painter, label: &str, value: &str, width: f32, scale: f32, focused: bool,
    ) -> SteamSystemStatus {
        Self::layout_steam_system_status_fields(p, label, value, width, scale, focused, None)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn layout_steam_system_status_fields(
        p: &Painter, label: &str, value: &str, width: f32, scale: f32, focused: bool,
        expanded_text_scale: Option<f32>,
    ) -> SteamSystemStatus {
        Self::layout_steam_system_status_lanes(p, label, value, width, scale, focused, expanded_text_scale, false)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn layout_steam_system_device_status_fields(
        p: &Painter, label: &str, value: &str, width: f32, scale: f32, focused: bool,
        expanded_text_scale: Option<f32>,
    ) -> SteamSystemStatus {
        Self::layout_steam_system_status_lanes(p, label, value, width, scale, focused, expanded_text_scale, true)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn layout_steam_system_status_lanes(
        p: &Painter, label: &str, value: &str, width: f32, scale: f32, focused: bool,
        expanded_text_scale: Option<f32>, hard_lane: bool,
    ) -> SteamSystemStatus {
        let s = primitives::sanitize_scale(scale);
        let text = expanded_text_scale.unwrap_or(1.0);
        let pad = steam_skin_settings::settings_field_inset(width, s);
        let inner = (width - 2.0 * pad).max(1.0);
        let stacked = !value.is_empty() && inner < 320.0 * s * text;
        let gap = if stacked { 4.0 * s } else { 16.0 * s };
        let (label_width, value_width) = if value.is_empty() {
            (inner, 0.0)
        } else if stacked {
            (inner, inner)
        } else {
            let value_width = inner * 0.58;
            ((inner - value_width - gap).max(1.0), value_width)
        };
        let (label_col, value_col) = if focused {
            (crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS, steam_skin_settings::COLOR_SETTING_LABEL)
        } else {
            (steam_skin_settings::COLOR_SETTING_LABEL, steam_skin_settings::COLOR_SETTING_SECONDARY)
        };
        let font = settings_paint::with_text_scale(w::font(16.0 * s), text);
        let layout = |caption: &str, col, max_width, max_rows, break_anywhere| {
            let mut job = egui::text::LayoutJob::simple(caption.into(), font.clone(), col, max_width);
            // Expanded readbacks own their complete measured height, including
            // words longer than a column (for example a Kernel build suffix).
            job.wrap.max_rows = if expanded_text_scale.is_some() { usize::MAX } else { max_rows };
            job.wrap.break_anywhere = break_anywhere || expanded_text_scale.is_some();
            job.wrap.overflow_character = Some('…');
            if hard_lane { hard_row_text_layout(p, job, max_width) } else { p.layout_job(job) }
        };
        let label = layout(label, label_col, label_width, 2, true);
        let value = (!value.is_empty()).then(|| {
            layout(value, value_col, value_width, if stacked { 4 } else { 3 }, false)
        });
        let height_of = |g: &egui::Galley| if hard_lane { hard_row_text_bounds(g).height() } else { g.size().y };
        let label_h = height_of(&label);
        let value_h = value.as_ref().map_or(0.0, |g| height_of(g));
        let content_h = if stacked { label_h + gap + value_h } else { label_h.max(value_h) };
        let height = (content_h + 22.0 * s).max(47.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
        SteamSystemStatus { label, value, pad, label_width, value_width, stacked, gap, height }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::settings) fn paint_steam_system_status(p: &Painter, row: Rect, status: SteamSystemStatus) {
        Self::paint_steam_system_status_lanes(p, row, status, false);
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn paint_steam_system_device_status(p: &Painter, row: Rect, status: SteamSystemStatus) {
        Self::paint_steam_system_status_lanes(p, row, status, true);
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn paint_steam_system_status_lanes(p: &Painter, row: Rect, status: SteamSystemStatus, hard_lane: bool) {
        let height_of = |g: &egui::Galley| if hard_lane { hard_row_text_bounds(g).height() } else { g.size().y };
        let label_h = height_of(&status.label);
        let left = row.left() + status.pad;
        let right = row.right() - status.pad;
        let value_h = status.value.as_ref().map_or(0.0, |g| height_of(g));
        let label_top = if status.stacked {
            row.center().y - (label_h + status.gap + value_h) * 0.5
        } else {
            row.center().y - label_h * 0.5
        };
        let label_right = if status.stacked { right } else { (left + status.label_width).min(right) };
        let label_clip = Rect::from_min_max(pos2(left, row.top()), pos2(label_right, row.bottom()));
        let label_at = if hard_lane {
            hard_row_text_origin(&status.label,
                Rect::from_min_max(pos2(left, label_top), pos2(label_right, label_top + label_h)), false)
        } else { pos2(left, label_top) };
        let label_clip = if hard_lane { label_clip.intersect(p.clip_rect()) } else { label_clip };
        p.with_clip_rect(label_clip).galley(
            label_at, status.label, steam_skin_settings::COLOR_SETTING_LABEL,
        );
        if let Some(value) = status.value {
            let value_top = if status.stacked { label_top + label_h + status.gap } else { row.center().y - value_h * 0.5 };
            let value_left = if status.stacked { left } else { right - status.value_width };
            let text_x = if status.stacked { left } else { (right - value.size().x).max(value_left) };
            let value_clip = Rect::from_min_max(pos2(value_left, row.top()), pos2(right, row.bottom()));
            let value_at = if hard_lane {
                hard_row_text_origin(&value,
                    Rect::from_min_max(pos2(value_left, value_top), pos2(right, value_top + value_h)), !status.stacked)
            } else { pos2(text_x, value_top) };
            let value_clip = if hard_lane { value_clip.intersect(p.clip_rect()) } else { value_clip };
            p.with_clip_rect(value_clip).galley(
                value_at, value, steam_skin_settings::COLOR_SETTING_SECONDARY,
            );
        }
    }

    pub(in crate::bigpicture::settings) fn steam_wrapped_info_row_height(label_h: f32, value_h: f32, s: f32) -> f32 {
        let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
        let min_h = (steam_skin_settings::STANDARD_ROW_HEIGHT * s)
            .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
        let label_h = if label_h.is_finite() { label_h.max(0.0) } else { 0.0 };
        let value_h = if value_h.is_finite() { value_h.max(0.0) } else { 0.0 };
        (label_h + 6.0 * s + value_h + 24.0 * s).max(min_h)
    }



    /// Official Store Field: described title/note on the left, one standard
    /// 160x40 CSS Manage face on the right. Narrow layouts keep the original
    /// wrapped generic row instead of overlapping or losing a control.
    fn store_manage_geometry(row: Rect, scale: f32) -> Option<(Rect, Rect)> {
        let u=primitives::sanitize_scale(scale);
        if !row.is_positive() || !row.is_finite() || row.width()<240.0*u {return None;}
        let pad=steam_skin_settings::settings_field_inset(row.width(),u);
        let button=settings_paint::action_button(row,pad,(160.0*u).min(row.width()*0.40),
            (40.0*u).min(row.height()));
        let text=Rect::from_min_max(pos2(row.left()+pad,row.top()),pos2(button.left()-12.0*u,row.bottom()));
        (text.is_positive() && row.contains_rect(text) && row.contains_rect(button)
            && !text.intersects(button)).then_some((text,button))
    }

    pub(in crate::bigpicture::settings) fn settings_action_field(row: Rect, scale: f32) -> Option<SettingsActionField> {
        let s = primitives::sanitize_scale(scale);
        // Keep the existing single-column layout on narrow screens rather than
        // leave room for neither a localized title nor a usable action label.
        if !row.is_positive() || row.width() < 240.0 * s {
            return None;
        }
        let pad = steam_skin_settings::settings_field_inset(row.width(), s);
        let button_w = (160.0 * s).min(row.width() * 0.40);
        let button_h = (40.0 * s).min(row.height());
        let button = settings_paint::action_button(row, pad, button_w, button_h);
        let title = Rect::from_min_max(
            pos2(row.left() + pad + 32.0 * s, row.top()),
            pos2(button.left() - 12.0 * s, row.bottom()),
        );
        title.is_positive().then_some(SettingsActionField {
            title,
            button,
            icon: pos2(row.left() + pad + 10.0 * s, row.center().y),
        })
    }

    pub(in crate::bigpicture::settings) fn paint_settings_action_field(
        p: &Painter, field: SettingsActionField, leading_icon: &str, title: &std::sync::Arc<egui::Galley>,
        title_color: Color32, button: &str, focused: bool, s: f32,
    ) {
        Self::paint_settings_action_field_with_lead(
            p, field, SettingsActionLead::Text(leading_icon), title, title_color, button, focused, s,
        );
    }

    fn paint_settings_action_field_with_lead(
        p: &Painter, field: SettingsActionField, lead: SettingsActionLead<'_>,
        title: &std::sync::Arc<egui::Galley>, title_color: Color32, button: &str, focused: bool, s: f32,
    ) {
        Self::paint_settings_action_title(p, field, lead, title, title_color, s);
        let ink = settings_paint::paint_action_button_face(p, field.button, focused, s);
        let p = p.with_clip_rect(field.button.intersect(p.clip_rect()));
        paint::line(&p, field.button.center(), Align2::CENTER_CENTER, button, w::font(16.0 * s),
            ink, (field.button.width() - 16.0 * s).max(0.0));
    }

    /// Only the Add Controller field is iconless and can need two lines in
    /// its localized short button. One field and one painted action target.
    fn paint_add_controller_field(
        p:&Painter,field:SettingsActionField,title:&std::sync::Arc<egui::Galley>,
        title_color:Color32,button:&str,focused:bool,s:f32,
    ) {
        Self::paint_settings_action_title(p,field,SettingsActionLead::Text(""),title,title_color,s);
        let ink=settings_paint::paint_action_button_face(p,field.button,focused,s);
        let p=p.with_clip_rect(field.button.intersect(p.clip_rect()));
        let galley=Self::layout_wrapped(&p,button,w::font(16.0*s),ink,(field.button.width()-16.0*s).max(1.0),2);
        let pos=pos2(field.button.center().x-galley.size().x*0.5,field.button.center().y-galley.size().y*0.5);
        p.galley(pos,galley,ink);
    }

    fn paint_settings_action_title(
        p: &Painter, field: SettingsActionField, lead: SettingsActionLead<'_>, title: &std::sync::Arc<egui::Galley>,
        title_color: Color32, s: f32,
    ) {
        if !title.job.text.is_empty() {
            match lead {
                SettingsActionLead::Text(icon) => {
                    p.text(field.icon, Align2::CENTER_CENTER, icon, w::font(20.0 * s), title_color);
                }
                SettingsActionLead::InventoryGamepad => {
                    paint_inventory_gamepad(p, field.icon, s, title_color);
                }
            }
            p.with_clip_rect(field.title.intersect(p.clip_rect())).galley(
                pos2(field.title.left(), field.title.center().y - title.size().y * 0.5),
                title.clone(), title_color,
            );
        }
    }





}

#[cfg(test)]
mod w52_pad_device_glyph_tests {
    use super::*;

    const DEVICE: &str = "ctrl-w13-device-Wired:5:evdev:0001:0002:synthetic-pad";
    const PAIRING: &str = host::gap18_inventory::ADD;

    #[test]
    fn w52_pad_device_glyph_only_replaces_real_inventory_device_icons() {
        assert_eq!(SettingsActionLead::for_row(true, DEVICE, "G"), SettingsActionLead::InventoryGamepad);
        assert_eq!(SettingsActionLead::for_row(true, "ctrl-w13-device-Wireless:synthetic", "G"), SettingsActionLead::InventoryGamepad);
        assert_eq!(SettingsActionLead::for_row(false, DEVICE, "G"), SettingsActionLead::Text("G"));
        for other in [PAIRING, "ctrl-refresh", "ctrl-w13-calibration", "ctrl-w13-device-back",
            "ctrl-w13-device-calibration", "ctrl-w13-device-Wired:", "net-wifi-scan"] {
            assert_eq!(SettingsActionLead::for_row(true, other, "G"), SettingsActionLead::Text("G"), "{other}");
        }
    }

    #[test]
    fn w52_pad_device_glyph_is_filled_with_transparent_cross_sticks_and_face_buttons() {
        let mesh = inventory_gamepad_template();
        let cross = |a: egui::Pos2, b: egui::Pos2, c: egui::Pos2| {
            (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
        };
        let covers = |p| mesh.indices.chunks_exact(3).any(|idx| {
            let [a, b, c] = [idx[0], idx[1], idx[2]].map(|i| mesh.vertices[i as usize].pos);
            let d = [cross(a, b, p), cross(b, c, p), cross(c, a, p)];
            cross(a, b, c).abs() > 1e-5 &&
                (d.iter().all(|x| *x >= -1e-5) || d.iter().all(|x| *x <= 1e-5))
        });
        for [x, y] in [[12.0, 6.5], [5.0, 13.4], [18.9, 13.2], [7.0, 7.9], [18.2, 8.9]] {
            assert!(covers(pos2(x, y)), "solid face at {x},{y}");
        }
        for [x, y] in [
            [5.7, 9.2], [5.7, 7.9], [4.4, 9.2], [7.0, 9.2], [5.7, 10.5],
            [8.8, 13.0], [15.2, 13.0], [18.2, 7.15], [19.95, 8.9], [18.2, 10.65],
            [16.45, 8.9], [12.0, 18.5],
        ] {
            assert!(!covers(pos2(x, y)), "transparent at {x},{y}");
        }
    }

    #[test]
    fn w52_pad_add_field_paints_distinct_title_and_short_cta_without_device_glyph() {
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(2400.0,1200.0));
        let title=host::gap18_inventory::add_title();
        let button=host::gap18_inventory::add_button_label();
        assert!(!title.is_empty()&&!button.is_empty());
        for scale in [1.0,1.25,1.42,1.5,1.42*1.5] {
            for focused in [false,true] {
                let row=Rect::from_min_size(pos2(80.0,100.0),vec2(420.0*scale,96.0*scale));
                let baseline=host::gap18_inventory_field(row,scale,None).unwrap();
                let field=host::gap3::gap18_add_inventory_field(row,scale,None,0.0).unwrap();
                assert_eq!(field.button,baseline.button);
                assert!(row.contains_rect(field.title)&&row.contains_rect(field.button));
                assert!(field.title.left()<baseline.title.left());
                assert!(field.title.right()<field.button.left());
                let mut frame=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    let p=ui.painter().with_clip_rect(row);
                    let label=SettingsPageLayout::layout_wrapped(&p,&title,w::font(19.0*scale),Color32::WHITE,
                        field.title.width(),4);
                    SettingsPageLayout::paint_add_controller_field(&p,field,&label,Color32::WHITE,&button,focused,scale);
                    let long="Ajouter un nouveau contrôleur avec un nom très long";
                    let long_button="Ajouter un contrôleur";
                    let probe=row.translate(vec2(0.0,200.0*scale));
                    let provisional=host::gap3::gap18_add_inventory_field(probe,scale,None,0.0).unwrap();
                    let caption=SettingsPageLayout::layout_wrapped(ui.painter(),long_button,w::font(16.0*scale),
                        Color32::WHITE,provisional.button.width()-16.0*scale,2);
                    let long_title=SettingsPageLayout::layout_wrapped(ui.painter(),long,w::font(21.0*scale),
                        Color32::WHITE,provisional.title.width(),4);
                    let required=caption.size().y+6.0*scale;
                    let growth=if required>provisional.button.height(){required}else{0.0};
                    let h=host::settings_action_card_height(long_title.size().y.max(growth),scale);
                    let long_row=Rect::from_min_size(probe.min,vec2(probe.width(),h));
                    let expanded=host::gap3::gap18_add_inventory_field(long_row,scale,None,required).unwrap();
                    assert!(expanded.title.right()<expanded.button.left()&&long_row.contains_rect(expanded.button));
                    assert_eq!(expanded.button.left(),provisional.button.left());
                    assert_eq!(expanded.button.right(),provisional.button.right());
                    assert!(expanded.button.height()+0.01>=caption.size().y);
                    assert!(expanded.title.height()+0.01>=long_title.size().y);
                    SettingsPageLayout::paint_add_controller_field(ui.painter(),expanded,&long_title,Color32::WHITE,
                        long_button,focused,scale);
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                let clips=frame.shapes.iter().filter_map(|entry|if let egui::Shape::Text(t)=&entry.shape {
                    Some((t.galley.job.text.as_str(),entry.clip_rect))
                }else{None}).collect::<Vec<_>>();
                assert!(clips.iter().any(|(text,clip)|*text==title.as_str()&&*clip==field.title));
                assert!(clips.iter().any(|(text,clip)|*text==button.as_str()&&*clip==field.button));
                assert!(frame.shapes.iter().any(|entry|matches!(&entry.shape,egui::Shape::Rect(r) if r.rect==field.button)));
            }
        }
    }

    #[test]
    fn w52_pad_device_glyph_preserves_title_and_details_at_each_scale_and_focus() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(2400.0, 1200.0));
        for s in [1.0, 1.25, 1.5, 1.42, 1.42 * 1.5] {
            for focused in [false, true] {
                // Include the compact valid card and a partially scrolled glyph.
                let row = Rect::from_min_size(pos2(100.0, 100.0), vec2(242.0 * s, 64.0 * s));
                let field = SettingsPageLayout::settings_action_field(row, s).unwrap();
                let slot = inventory_gamepad_slot(field.icon, s);
                let clip = if focused { row } else {
                    Rect::from_min_max(pos2(row.left(), row.center().y - 2.0 * s), row.max)
                };
                assert!(row.contains_rect(slot));
                assert!((field.title.left() - slot.right() - 8.0 * s).abs() < 0.01);
                assert!(slot.right() < field.button.left());
                let generic = SettingsPageLayout::settings_action_field(row.translate(vec2(0.0, 150.0)), s).unwrap();
                let compact = Rect::from_min_size(row.min + vec2(0.0, 300.0), vec2(239.0 * s, row.height()));
                assert!(SettingsPageLayout::settings_action_field(compact, s).is_none());
                let compact_pad = steam_skin_settings::settings_field_inset(compact.width(), s);
                let compact_icon = pos2(compact.left() + compact_pad + 10.0 * s, compact.center().y);
                let compact_slot = inventory_gamepad_slot(compact_icon, s);
                assert!(compact.contains_rect(compact_slot));
                let ink = if focused { Color32::WHITE } else { Color32::from_rgb(220, 222, 223) };
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let title = ui.painter().layout_no_wrap("Synthetic device".into(), w::font(16.0 * s), ink);
                    SettingsPageLayout::paint_settings_action_field_with_lead(
                        &ui.painter().with_clip_rect(clip), field, SettingsActionLead::for_row(true, DEVICE, "G"),
                        &title, ink, "Details", focused, s,
                    );
                    SettingsPageLayout::paint_settings_action_field(
                        ui.painter(), generic, "G", &title, ink, "Add", false, s,
                    );
                    let p = ui.painter().with_clip_rect(compact);
                    let legacy_primary = p.text(compact_icon, Align2::CENTER_CENTER, "G", w::font(20.0 * s), ink);
                    assert_eq!(paint_compact_inventory_gamepad(&p, compact_icon, "G", 20.0 * s, s, ink), legacy_primary);
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                let meshes: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Mesh(mesh) => Some((shape.clip_rect, mesh)),
                    _ => None,
                }).collect();
                assert_eq!(meshes.len(), 2);
                assert_eq!(meshes[1].0, compact_slot);
                let (glyph_clip, mesh) = meshes[0];
                assert_eq!(glyph_clip, slot.intersect(clip));
                assert!(mesh.vertices.iter().all(|v| slot.contains(v.pos) && v.color == ink));
                assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.rect == field.button && shape.clip_rect == field.button.intersect(clip))));
                for text in ["Synthetic device", "Details", "G", "Add"] {
                    assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                        if t.galley.job.text == text)), "{text} @ {s}, focused={focused}");
                }
            }
        }
    }
}

#[cfg(test)]
mod wave6_column_tests {
    use super::host::{sections, nav_id, REMOTE_READOUT, Dir, Id, SettingsColumnMove, SettingsPageLayout};

    #[cfg(target_os = "linux")]
    #[test]
    fn w53_compatibility_two_cards_keep_the_actual_rail_and_row_ids() {
        use super::host::COMPATIBILITY;
        let rail = nav_id(COMPATIBILITY);
        let tool = Id::unique(("bp-set-row", COMPATIBILITY, "compat-tool"));
        let show_all = Id::unique(("bp-set-row", COMPATIBILITY, "compat-show-all"));
        let rows = [tool, show_all];
        assert_eq!(SettingsPageLayout::settings_column_move(Some(Dir::Right), Some(rail), true,
            &rows, false, true), SettingsColumnMove::EnterRows);
        for row in rows {
            assert_eq!(SettingsPageLayout::settings_column_move(Some(Dir::Left), Some(row), false,
                &rows, false, true), SettingsColumnMove::ReturnToRail);
            assert_eq!(SettingsPageLayout::settings_column_move(Some(Dir::Left), Some(row), false,
                &rows, false, false), SettingsColumnMove::Stay); // the open picker owns the edge
            assert_eq!(SettingsPageLayout::resolve_row_focus(Some(row), &rows, Some(0)), Some(row));
        }
        // When the real compatibility provider is absent the selector is
        // passive. Losing it must not transfer a stale action to a different tab.
        assert_eq!(SettingsPageLayout::resolve_row_focus(Some(tool), &[show_all], Some(0)), Some(show_all));
        assert_eq!(SettingsPageLayout::resolve_row_focus(Some(tool), &[], Some(0)), None);
    }

    #[test]
    fn settings_every_root_category_uses_real_source_and_respects_steppers_and_overlays() {
        // Include the appended read-only Remote Play category, not only the
        // 14 categories in the device acceptance matrix.
        assert!(sections().len() >= 14);
        for section in 0..=REMOTE_READOUT {
            let rail = nav_id(section);
            let row = Id::unique(("bp-set-row", section, "fixture-control"));
            let top = crate::bigpicture::top_search_id();
            let rows = [row];
            for (dir, source, step, open, expected) in [
                (Dir::Left, row, false, false, SettingsColumnMove::ReturnToRail),
                (Dir::Right, rail, false, false, SettingsColumnMove::EnterRows),
                (Dir::Left, row, true, false, SettingsColumnMove::Stay),
                (Dir::Right, row, true, false, SettingsColumnMove::Stay),
                (Dir::Left, top, false, false, SettingsColumnMove::Stay),
                (Dir::Down, rail, false, false, SettingsColumnMove::Stay),
                (Dir::Up, row, false, false, SettingsColumnMove::Stay),
                (Dir::Left, row, false, true, SettingsColumnMove::Stay),
                (Dir::Right, rail, false, true, SettingsColumnMove::Stay),
            ] {
                assert_eq!(SettingsPageLayout::settings_column_move(Some(dir), Some(source), source == rail, &rows,
                    step, !open), expected, "section {section}, {dir:?}");
            }
        }
    }
}

#[cfg(test)]
#[test]
fn settings_page_boundary_keeps_both_skins_geometry_and_touch_floor() {
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let (rail, body) = host::default_settings_columns(view, 24.0, 1.0);
    assert!(rail.is_positive() && body.is_positive() && rail.right() <= body.left());
    assert_eq!(host::steam_rail_width(view.width(), 1.0), 256.0);
    assert!(host::steam_field_height(14.0, 0.0, false, 0.5) >= steam_skin_settings::MIN_TOUCH_TARGET_PX);
    assert!(host::compute_row_height(36.0, 60.0, true, 1.0) > host::compute_row_height(36.0, 0.0, false, 1.0));
    let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(170.0, 70.0));
    assert!(host::settings_action_field(narrow, 1.0).is_none());
    let wide = Rect::from_min_size(narrow.min, vec2(720.0, 70.0));
    let field = host::settings_action_field(wide, 1.0).unwrap();
    assert!(field.title.right() < field.button.left() && wide.contains_rect(field.button));
}

#[test]
fn w50_store_manage_geometry_keeps_descriptions_separate_and_right_core_visible() {
    for u in [1.0,1.5] {
        let row=Rect::from_min_size(pos2(38.0,12.0),vec2(1007.0,64.0)*u);
        let (text,button)=SettingsPageLayout::store_manage_geometry(row,u).unwrap();
        assert!((button.width()-160.0*u).abs()<0.01);
        assert!((button.height()-40.0*u).abs()<0.01);
        assert!((button.center().y-row.center().y).abs()<0.01);
        assert!(row.contains_rect(text)&&row.contains_rect(button));
        assert!(text.right()+11.9*u<=button.left());
        let tall=Rect::from_min_size(row.min,vec2(row.width(),160.0*u));
        let (tall_text,tall_button)=SettingsPageLayout::store_manage_geometry(tall,u).unwrap();
        assert!(row.width()==tall.width() && tall_text.width()==text.width());
        assert!(tall_text.height()>text.height());
        assert!((tall_button.height()-40.0*u).abs()<0.01);
        let narrow=Rect::from_min_size(row.min,vec2(220.0*u,64.0*u));
        assert!(SettingsPageLayout::store_manage_geometry(narrow,u).is_none());
    }
    let (title,note)=host::account::store_manage_card_content("store-management-0000000000000001-discovery").unwrap();
    assert!(!title.is_empty()&&!note.is_empty()&&title!=note);
    assert!(host::account::store_manage_card_content("store-management-invalid-discovery").is_none());
    assert!(host::account::store_manage_card_content("store-preference-1-0-back").is_none());
}

#[test]
fn settings_row_navigation_takes_precedence_over_same_frame_wheel() {
    use crate::bigpicture::focus::Scroller;

    let old_row = Id::new("settings-old-row");
    let new_row = Id::new("settings-new-row");
    let row = Some((new_row, 326.0, 390.0));
    let mut paused = Some(old_row);
    let mut sc = Scroller::default();
    // Settings applies the wheel before revealing the current row.
    sc.target = 180.0;
    sc.target -= 60.0;
    let (top, bottom) = SettingsPageLayout::follow_row(&mut paused, row, true, true)
        .expect("a D-pad move must reveal the new row despite same-frame wheel input");
    sc.reveal(top, bottom, 180.0, 20.0);
    sc.clamp(480.0, 180.0);
    assert_eq!(sc.target, 230.0);
    assert_eq!(paused, None);

    // Wheel-only scroll can still move away, with no snap back on the idle frame.
    assert_eq!(SettingsPageLayout::follow_row(&mut paused, row, true, false), None);
    assert_eq!(SettingsPageLayout::follow_row(&mut paused, row, false, false), None);
    assert_eq!(paused, Some(new_row));
    assert_eq!(SettingsPageLayout::follow_row(&mut paused, row, false, true), Some((326.0, 390.0)));
    assert_eq!(paused, None);
}

// Draw the projected right-hand list in its actual order. This module is a
// descendant of the settings host so private row/effect types stay private.
mod row_renderer {
    // Steam rows use their measured text height; never silently elide the final CJK line.
    fn settings_text_rows(steam_skin: bool, default_limit: usize) -> usize {
        if steam_skin { usize::MAX } else { default_limit }
    }

    #[test]
    fn w34_steam_wrap_keeps_all_lines_without_changing_default_row_limits() {
        assert_eq!(settings_text_rows(true, 2), usize::MAX);
        assert_eq!(settings_text_rows(false, 2), 2);
        assert_eq!(settings_text_rows(false, 3), 3);
    }
    use super::host::notification_provider;
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    use super::{hard_row_text_bounds, hard_row_text_layout, hard_row_text_origin,
        offer_system_device_version, system_device_version_label};
    use super::{host::*, settings_paint::{self, RowColumn}};
    use super::{nickname_example_geometry, storage_row_whole, storage_tab_compact_galley, storage_tab_full_readout,
        storage_tab_neighbor, storage_tab_one_line, storage_tab_reach_height, storage_tab_readout_spans};
    use crate::bigpicture::steam_skin::SpPalette;

    // Native appearance is the same saved preference consumed by the shell;
    // not a focused-only color, a Decky override, or an enablement predicate.
    fn locked_auto_resolution_reason(native: bool, section: usize, key: &str, enabled: bool) -> bool {
        native && section == DISPLAY && key == "disp-internal-auto-resolution" && !enabled
    }

    // The native appearance readback projects only these two unavailable
    // switches as disabled. Emphasize the reason, never the title or thumb.
    fn unavailable_appearance_reason(native: bool, section: usize, key: &str, enabled: bool) -> bool {
        native && section == ACCESSIBILITY && !enabled
            && matches!(key, "disp-acc-high-contrast" | "disp-acc-reduced-motion")
    }

    fn ordinary_toggle_ink(enabled: bool, focused: bool, high_contrast: bool,
        readable_locked_reason: bool) -> (Color32, Color32) {
        if !enabled {
            // The locked title and switch remain muted. Only the explanatory
            // reason on the actual internal Auto Resolution row is emphasized.
            let reason = if readable_locked_reason {
                if high_contrast { SpPalette::HIGH_EMPHASIS }
                else if focused { SpPalette::GREYNEUTRAL_12 }
                else { SpPalette::GREYNEUTRAL_11 }
            } else { SpPalette::GREYNEUTRAL_10 };
            (SpPalette::GREYNEUTRAL_10, reason)
        } else {
            (
                if focused || high_contrast { SpPalette::HIGH_EMPHASIS }
                else { steam_skin_settings::COLOR_SETTING_LABEL },
                if high_contrast { SpPalette::HIGH_EMPHASIS }
                else { steam_skin_settings::COLOR_SETTING_SECONDARY },
            )
        }
    }

    // One native readout painter shared by the real settings row and synthetic
    // rendering regression. A pending/unverified value has a rail but no thumb;
    // only a verified boolean reaches either original switch painter. No stale
    // animation phase from the previous owner can masquerade as a saved value.
    fn paint_screenshot_toggle_readout(p: &egui::Painter, track: Rect,
        face: super::in_game::ScreenshotReadout, enabled: bool, focused: bool, scale: f32)
    {
        use super::in_game::ScreenshotReadout;
        match face {
            ScreenshotReadout::Known(on) if enabled =>
                primitives::sp_toggle(p, track, on, focused, if on { 1.0 } else { 0.0 }, scale),
            ScreenshotReadout::Known(on) =>
                steam_skin_settings::paint_locked_settings_toggle(p, track, on),
            _ => settings_paint::paint_switch_track(p, track, SpPalette::GREYNEUTRAL_10),
        }
    }

    // Only a verified provider projection for the exact Feed cell carries
    // this reason. Pending/unreadable rows use a different note; never
    // infer a link from a disabled checkbox or a missing value.
    fn linked_feed_matrix_reason(cells: &[Option<notifications::NotificationMatrixCell>; 3]) -> Option<&str> {
        let feed = cells[2].as_ref()?;
        let (category, column) = notification_provider::matrix_position(&feed.key)?;
        (column == 2 && !feed.enabled
            && cells.iter().enumerate().all(|(col, cell)| cell.as_ref().is_some_and(|cell|
                notification_provider::matrix_position(&cell.key) == Some((category, col))))
            && feed.note == t!("The Steam feed is required while pop-ups or mobile app notifications are on."))
            .then_some(feed.note.as_str())
    }

    // Passive text below the unchanged control row. The band is deliberately
    // not a new row ID or touch target and never expands any checkbox rect.
    fn linked_feed_reason_height(note: Option<&egui::Galley>, scale: f32) -> f32 {
        note.map_or(0.0, |g| g.size().y + 9.0 * scale)
    }

    fn paint_linked_feed_reason(p: &egui::Painter, row: Rect, card: Rect, label: Rect,
        clip: Rect, note: std::sync::Arc<egui::Galley>, ink: Color32, scale: f32) {
        let band = Rect::from_min_max(pos2(label.left(), row.bottom()),
            pos2(label.right(), card.bottom()));
        let clip = p.clip_rect().intersect(band).intersect(clip);
        if clip.is_positive() {
            p.with_clip_rect(clip).galley(pos2(band.left(), band.top() + 3.0 * scale), note, ink);
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum AudioBodyGroup { Output, Voice, General, Advanced }

    impl AudioBodyGroup {
        fn before(key: Option<&str>) -> Self {
            // These are the actual stable primary keys emitted by audio_rows.
            // The optional backend-dependent tail (including codec Info rows)
            // follows the reset control; never infer a group from row count.
            match key {
                Some("audio-master-volume" | "audio-output-device") => Self::Output,
                Some("audio-mic-gain" | "audio-input-source") => Self::Voice,
                Some("audio-ui-sounds" | "audio-reset-settings") => Self::General,
                _ => Self::Advanced,
            }
        }

        fn title(self) -> &'static str {
            match self {
                Self::Output => system::audio_output_heading(),
                Self::Voice => t!("Voice"),
                Self::General => t!("General"),
                Self::Advanced => t!("Advanced Settings"),
            }
        }

        fn enter(previous: &mut Option<Self>, key: Option<&str>) -> Option<(Self, bool)> {
            let group = Self::before(key);
            if *previous == Some(group) { return None; }
            let first = previous.is_none();
            *previous = Some(group);
            Some((group, first))
        }
    }

    // Preserve the reference band at T=100. Long/localized headings use the
    // exact measured galley for both extent and paint, not a one-line clamp.
    fn accessible_body_heading_layout(
        painter: &Painter, mut band: Rect, scale: f32, text: f32, title: &str,
    ) -> (Rect, std::sync::Arc<egui::Galley>) {
        let scale = primitives::sanitize_scale(scale);
        let font = settings_paint::with_text_scale(w::font_medium(16.0 * scale), text);
        let mut job = egui::text::LayoutJob::simple(
            title.to_owned(), font, SpPalette::FIELD_LABEL, band.width().max(1.0),
        );
        job.wrap.max_rows = usize::MAX;
        job.wrap.break_anywhere = true;
        let galley = painter.layout_job(job);
        band.max.y = band.bottom().max(band.top() + galley.size().y + 8.0 * scale);
        (band, galley)
    }

    fn paint_accessible_body_heading(
        painter: &Painter, band: Rect, scale: f32, text: f32, title: &str,
    ) -> Rect {
        let (band, galley) = accessible_body_heading_layout(painter, band, scale, text, title);
        let top = band.center().y - 0.5 * (galley.size().y + primitives::sanitize_scale(scale));
        painter.with_clip_rect(band.intersect(painter.clip_rect()))
            .galley(pos2(band.left(), top), galley, SpPalette::FIELD_LABEL);
        band
    }

    // The provider supplies this Info row from the actual current_layout:
    // automatic None has the explicit note, a saved selection has no note.
    // The group itself is paint-only and must never synthesize a radio/Act.
    fn keyboard_layout_group_heading(label: &str, value: &str) -> bool {
        let title = i18n::steam_loc_or("#Settings_Keyboard_ActiveKeyboards", t!("Active Keyboards"));
        label == &*title && (value.is_empty() || value == t!("Automatic (language and input field)"))
    }

    struct KeyboardLayoutHeading {
        band: Rect,
        title: (egui::Pos2, std::sync::Arc<egui::Galley>),
        note: Option<(egui::Pos2, std::sync::Arc<egui::Galley>)>,
    }
    impl KeyboardLayoutHeading {
        fn measure(p: &Painter, band: Rect, scale: f32, text: f32, label: &str, value: &str) -> Self {
            let s = primitives::sanitize_scale(scale);
            let (mut band, title) = accessible_body_heading_layout(p, band, s, text, label);
            let at = pos2(band.left(), band.center().y - 0.5 * (title.size().y + s));
            let note = (!value.is_empty()).then(|| {
                let font = settings_paint::with_text_scale(w::font(12.0 * s), text);
                let ink = steam_skin_settings::COLOR_SETTING_SECONDARY;
                let inline = p.layout_no_wrap(value.to_owned(), font.clone(), ink);
                // Advance width can end just before the last rasterized glyph,
                // especially at fractional display densities. Keep the ink
                // inside the original clip, including half a pixel of snapping.
                let snap = 0.5 / p.pixels_per_point();
                let right = inline.size().x.max(inline.mesh_bounds.right());
                let inline_left = band.right() - right - snap;
                if inline_left + inline.mesh_bounds.left().min(0.0)
                    >= at.x + title.size().x.max(title.mesh_bounds.right()) + 12.0 * s
                    && inline.size().y + 8.0 * s <= band.height()
                {
                    let top = band.center().y - 0.5 * (inline.size().y + s);
                    return (pos2(inline_left, top), inline);
                }
                // Narrow / large-text fallback gets its own measure and
                // never spends width from either the Edit control or a layout row.
                let mut job = egui::text::LayoutJob::simple(value.to_owned(),
                    font, ink, (band.width() - 2.0 * snap).max(1.0));
                job.wrap.max_rows = usize::MAX;
                job.wrap.break_anywhere = true;
                let galley = p.layout_job(job);
                let start = at + vec2(0.0, title.size().y + 4.0 * s);
                band.max.y = band.bottom().max(start.y + galley.size().y + 8.0 * s);
                (start, galley)
            });
            Self { band, title: (at, title), note }
        }
        fn paint(self, p: &Painter) -> Rect {
            let p = p.with_clip_rect(self.band.intersect(p.clip_rect()));
            p.galley(self.title.0, self.title.1, SpPalette::FIELD_LABEL);
            if let Some((at, galley)) = self.note {
                p.galley(at, galley, steam_skin_settings::COLOR_SETTING_SECONDARY);
            }
            self.band
        }
    }

    #[test]
    fn automatic_layout_note_keeps_actual_ink_inside_fractional_clip() {
        for density in [1.0, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                let title = t!("Active Keyboards", @lang lang);
                let note = t!("Automatic (language and input field)", @lang lang);
                for (width, text) in [(904.5, 1.0), (318.0, 1.5)] {
                    let mut input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO,
                            vec2(1920.0 / density, 1080.0 / density))),
                        ..Default::default()
                    };
                    input.viewports.entry(egui::ViewportId::ROOT).or_default()
                        .native_pixels_per_point = Some(density);
                    let mut out = ctx.run_ui(input, |ui| {
                        let band = settings_paint::section_subheader_rect(
                            pos2(365.21, 317.23), width, 1.0, false);
                        KeyboardLayoutHeading::measure(ui.painter(), band, 1.0, text, title, note)
                            .paint(ui.painter());
                    });
                    textures.finish(&mut out);
                    let (ink, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.text() == note && !t.galley.elided =>
                            Some((t.visual_bounding_rect(), shape.clip_rect)),
                        _ => None,
                    }).expect("the complete automatic note must be painted");
                    assert!(ink.is_positive() && clip.contains_rect(ink),
                        "density={density} width={width} note={note} ink={ink:?} clip={clip:?}");
                }
            }
        }
    }

    #[test]
    fn w52_keyboard_layout_automatic_is_a_measured_noninteractive_group_note() {
        let title = i18n::steam_loc_or("#Settings_Keyboard_ActiveKeyboards", t!("Active Keyboards"));
        let automatic = t!("Automatic (language and input field)");
        assert!(keyboard_layout_group_heading(&title, automatic));
        assert!(keyboard_layout_group_heading(&title, ""));
        assert!(!keyboard_layout_group_heading(&title, t!("Current Layout")));
        assert!(!keyboard_layout_group_heading(t!("Trackpad Input"), automatic));
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        // Classification above exercises the current locale. Geometry below
        // uses the stable stock copy, shaped in the real installed UI fonts.
        let title = "Active Keyboards";
        let automatic = "Automatic (language and input field)";
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            for s in [1.0, 1.25, 1.42, 1.5] {
                for pct in [100, 125, 150] {
                    let text = settings_paint::text_scale_factor(pct);
                    let title_line = painter.layout_no_wrap(
                        title.to_owned(),
                        settings_paint::with_text_scale(w::font_medium(16.0 * s), text),
                        SpPalette::FIELD_LABEL,
                    );
                    let note_line = painter.layout_no_wrap(
                        automatic.to_owned(),
                        settings_paint::with_text_scale(w::font(12.0 * s), text),
                        steam_skin_settings::COLOR_SETTING_SECONDARY,
                    );
                    let inline_width = title_line.size().x + 12.0 * s + note_line.size().x;
                    let below_fit = inline_width.floor() - 2.0;
                    let above_fit = inline_width.ceil() + 2.0;
                    // A nominal 720-point column can be too small when both
                    // scales are raised. Keep it, and test a genuinely wide
                    // column plus both sides of the shaped width boundary.
                    for width in [210.0, 720.0, 960.0, below_fit, above_fit] {
                        let band = settings_paint::section_subheader_rect(pos2(8.0, 8.0), width, s, false);
                        let explicit = KeyboardLayoutHeading::measure(painter, band, s, text, title, "");
                        assert!(explicit.note.is_none());
                        let shown = KeyboardLayoutHeading::measure(painter, band, s, text, title, automatic);
                        let (at, g) = shown.note.as_ref().unwrap();
                        assert!(!g.elided && !shown.title.1.elided);
                        assert_eq!(g.text(), automatic);
                        assert_eq!(shown.title.1.text(), title);
                        let inline = at.x > shown.title.0.x;
                        let height_fits = note_line.size().y + 8.0 * s <= explicit.band.height();
                        assert_eq!(inline, width >= inline_width && height_fits,
                            "scale={s}, text={pct}%, width={width}, required={inline_width}, height_fits={height_fits}");
                        if inline {
                            assert!(at.x >= shown.title.0.x + shown.title.1.size().x + 12.0 * s);
                            assert_eq!(g.rows.len(), 1);
                            assert_eq!(shown.band, explicit.band);
                        } else {
                            assert!(at.y >= shown.title.0.y + shown.title.1.size().y);
                        }
                        if width == 960.0 || (width == 720.0 && pct == 100) {
                            assert!(inline, "wide body keeps the stock one-line band");
                        }
                        if width == 210.0 || width == below_fit {
                            assert!(!inline, "insufficient measured width stacks the full note");
                        }
                        assert!(at.y >= shown.band.top());
                        assert!(at.y + g.size().y <= shown.band.bottom());
                        assert!(g.size().x <= shown.band.width() + 0.5);
                        assert!(shown.band.bottom() >= explicit.band.bottom());
                        shown.paint(painter);
                    }
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
    }

    #[test]
    fn m34u_shot_readback_native_track_text_and_clipped_reveal_frames() {
        use super::in_game::ScreenshotReadout::*;
        use crate::app::ScreenshotUiView;
        use super::host::dropdowns::{W21BodyActivation as A, W21BodyInput};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 1800.0));
        let off = ScreenshotUiView::default();
        let on = ScreenshotUiView { enabled: true, ..off };
        // Same Context and cache: On -> Unknown -> pending -> failure -> recovered.
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for (width, scale, text) in [(620.0, 1.42, 1.0), (310.0, 1.0, 1.0), (310.0, 1.5, 1.5)] {
                for (owner, view, editable, expected) in [
                    (true, off, true, Known(false)), (true, on, true, Known(true)),
                    (true, on, false, Known(true)), (false, on, false, Unknown),
                    (true, ScreenshotUiView { pending: Some(true), ..off }, true, PendingOpen),
                    (true, ScreenshotUiView { pending: Some(false), ..off }, false, PendingCancel),
                    (true, ScreenshotUiView { failed: true, ..off }, true, Failed),
                    (true, off, true, Known(false)),
                ] {
                    let face = super::in_game::ScreenshotReadout::project(owner, view);
                    let note = face.caption(editable, lang);
                    let mut evidence = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let p = ui.painter();
                        let label = i18n::tr_for_language(lang, "Include Steam UI elements in screenshots");
                        let (ink, dim) = ordinary_toggle_ink(editable, false, false, !editable);
                        let probe = Rect::from_min_size(pos2(40.0, 80.0), vec2(width, 44.0 * scale));
                        let room = steam_skin_settings::settings_toggle_geometry(probe, scale, !note.is_empty()).label.width();
                        let title = layout_wrapped(p, label, w::font(16.0 * scale * text), ink, room, usize::MAX);
                        let description = (!note.is_empty()).then(|| layout_wrapped(
                            p, &note, w::font(12.0 * scale * text), dim, room, usize::MAX));
                        let h = (title.size().y + description.as_ref().map_or(0.0, |g| 6.0 * scale + g.size().y)
                            + 24.0 * scale).max(46.0 * scale);
                        let row = Rect::from_min_size(probe.min, vec2(width, h));
                        let geom = steam_skin_settings::settings_toggle_geometry(row, scale, !note.is_empty());
                        let fits = !title.elided && description.as_ref().is_none_or(|g| !g.elided);
                        steam_skin_settings::paint_settings_toggle_text(p, geom.label, title, description, (ink, dim), scale);
                        paint_screenshot_toggle_readout(p, geom.track, face, editable, false, scale);
                        // Current W21 real body gate: an A on a clipped target reveals,
                        // never dispatches. Fresh action after the normal reveal is
                        // still fenced by the original Visit/Presented reducer.
                        let hidden = row.translate(vec2(0.0, -row.height()));
                        let clip = Rect::from_min_max(pos2(row.left(), row.top() - 4.0),
                            pos2(row.right(), row.bottom() + 4.0));
                        let input = W21BodyInput { native: true, active: true, scrolling: false,
                            direction: None, clip, reveal: std::cell::Cell::new(None) };
                        let hit = Hit { focused: true, activated: true, glow: 1.0, response: None };
                        let id = Id::unique(("bp-set-row", OVERLAY, "ov-screenshot-include-ui"));
                        let activation = input.activate(ui, id, &hit, hidden,
                            Some(geom.track.translate(vec2(0.0, -row.height()))));
                        evidence = Some((row, geom.label, geom.track, fits, activation == A::None,
                            input.reveal.get().is_some()));
                    });
                    textures.with_frame(&mut out, |_, out| {
                        let (row, label, track, fits, no_action, reveal) = evidence.unwrap();
                        assert_eq!(face, expected);
                        assert!(row.contains_rect(track) && row.contains_rect(label) && label.right() <= track.left());
                        assert!(fits && no_action && reveal);
                        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                            if r.rect.min.distance(track.min) < 0.02 && r.rect.max.distance(track.max) < 0.02)), "switch rail must remain: {face:?}");
                        let thumbs: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                            egui::Shape::Circle(c) if track.contains(c.center) => Some(c.center),
                            _ => None,
                        }).collect();
                        if let Known(on) = expected {
                            assert!(!thumbs.is_empty(), "verified thumb missing");
                            assert!(thumbs.iter().all(|c| (c.x > track.center().x) == on));
                        } else { assert!(thumbs.is_empty(), "unverified value drew a thumb"); }
                        if !note.is_empty() {
                            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                                if t.galley.job.text == note && s.clip_rect.intersects(label))));
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn w53_m34u_linked_feed_reason_is_wrapped_passive_and_contact_safe() {
        use notifications::NotificationLayoutRow as NoticeLayout;
        use client::NotificationDelivery as Delivery;
        use egui::{Event, Modifiers, PointerButton, Sense};
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.25, 1.42] {
                    for text in [1.0, 1.5] {
                        let ctx=egui::Context::default();
                        ui::install_fonts(&ctx);
                        let mut textures=crate::test_textures::FrameTextures::default();
                        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,900.0));
                        let whole=Rect::from_min_max(pos2(20.0,10.0),pos2(1240.0,880.0));
                        let category=notification_provider::matrix_position("notif-account-2-1").unwrap().0;
                        let id=Id::unique(("m34u-feed-contact",category));
                        let scope=(7,9,4,egui::ViewportId::ROOT);
                        let label="Gifts received / long localized category label ".repeat(2);
                        let mut now=0.0;
                        let mut point=pos2(0.0,0.0);
                        let mut frame=|mask:Option<u32>,pending:bool,event:Option<bool>,active:bool,crop:bool,shift:f32| {
                            now+=1.0/60.0;
                            let events=event.map(|pressed|vec![Event::PointerMoved(point),Event::PointerButton {
                                pos:point,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE,
                            }]).unwrap_or_default();
                            let source=[Delivery::Popup,Delivery::Mobile,Delivery::Feed];
                            let mut rows=vec![NoticeLayout::Ordinary(Row::Info {
                                label:notification_provider::matrix_labels(category).unwrap().1.into(),value:String::new(),
                            })];
                            for (col,channel) in source.into_iter().enumerate() {
                                let on=mask.is_some_and(|mask|channel.enabled(mask));
                                let linked=mask.is_some_and(|mask|channel.linked_feed(mask));
                                let note=if pending {t!("Waiting for Steam to confirm this change.")}
                                    else if mask.is_none(){t!("Unavailable")}
                                    else if linked {t!("The Steam feed is required while pop-ups or mobile app notifications are on.")}
                                    else {""};
                                rows.push(NoticeLayout::Ordinary(toggle_enabled(
                                    notification_provider::matrix_key(category,col).unwrap(),"Synthetic channel",note,on,
                                    mask.is_some()&&!pending&&!linked,act(|_,_,_| panic!("no real write in fixture")))));
                            }
                            let projection=notifications::account_notification_layout(rows,true);
                            let cells=projection.into_iter().find_map(|row|match row {
                                NoticeLayout::Account{cells,..}=>Some(cells.map(Some)),_=>None,
                            }).expect("exact current triple survives production projection");
                            let expected=mask.is_some_and(|m|Delivery::Feed.linked_feed(m))&&!pending;
                            let mut accepted=false;
                            let mut note_span=None;
                            let mut check_area=None;
                            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),focused:true,
                                time:Some(now),events,..Default::default()}, |ui| {
                                let p=ui.painter();
                                let probe=Rect::from_min_size(pos2(40.0,80.0+shift),vec2(550.0,44.0));
                                let initial=settings_paint::account_email_matrix_geometry(probe,scale).unwrap();
                                let title=layout_wrapped(p,&label,w::font(16.0*scale*text),
                                    Color32::WHITE,initial.label.width(),usize::MAX);
                                assert!(!title.elided && title.rows.len()>1);
                                let row=Rect::from_min_size(probe.min,vec2(probe.width(),
                                    (title.size().y+18.0*scale).max((46.0*scale).max(44.0))));
                                let geometry=settings_paint::account_email_matrix_geometry(row,scale).unwrap();
                                let reason=linked_feed_matrix_reason(&cells);
                                assert_eq!(reason.is_some(),expected);
                                let note=reason.map(|reason|layout_wrapped(p,reason,w::font(12.0*scale*text),
                                    SpPalette::HIGH_EMPHASIS,geometry.label.width(),usize::MAX));
                                let card=Rect::from_min_size(row.min,vec2(row.width(),row.height()
                                    + linked_feed_reason_height(note.as_deref(),scale)));
                                let clip=if crop {
                                    whole.intersect(Rect::from_min_max(pos2(row.left(),row.bottom()+6.0*scale),
                                        pos2(row.right(),card.bottom())))
                                } else {whole};
                                steam_skin_settings::paint_settings_field_card(p,card,false,scale);
                                p.with_clip_rect(geometry.label.intersect(clip)).galley(geometry.label.min,
                                    title,Color32::WHITE);
                                if let Some(note)=note {
                                    assert!(!note.elided);
                                    note_span=Some(Rect::from_min_max(pos2(geometry.label.left(),row.bottom()),
                                        pos2(geometry.label.right(),card.bottom())).intersect(clip));
                                    paint_linked_feed_reason(p,row,card,geometry.label,clip,note,SpPalette::HIGH_EMPHASIS,scale);
                                } else { assert_eq!(card,row); }
                                let feed=geometry.cells[3];
                                let cell=cells[2].as_ref().unwrap();
                                let control=settings_paint::paint_account_notification_checkbox(p,feed,cell.on,cell.enabled,scale);
                                check_area=Some(feed);
                                assert!(feed.contains_rect(control));
                                assert!(note_span.is_none_or(|band|!band.intersect(feed).is_positive()));
                                if event.is_none() && shift==0.0 {point=feed.center();}
                                let body=dropdowns::W21BodyInput {native:true,active,scrolling:false,
                                    direction:None,clip,reveal:std::cell::Cell::new(None)};
                                if cell.enabled && active && clip.contains_rect(feed) {
                                    let response=ui.interact(feed,id,Sense::click());
                                    let hit=Hit{focused:true,activated:response.clicked(),response:Some(response),glow:0.0};
                                    let contact=notifications::account_matrix_contact(Some(scope),cell.on);
                                    accepted=body.activate_scoped(ui,id,&hit,feed,Some(control),clip,contact)
                                        ==dropdowns::W21BodyActivation::Pointer;
                                } else {
                                    let inactive=dropdowns::W21BodyInput {native:true,active:false,scrolling:false,
                                        direction:None,clip,reveal:std::cell::Cell::new(None)};
                                    let empty=Hit{focused:false,activated:false,response:None,glow:0.0};
                                    inactive.activate_scoped(ui,id,&empty,feed,Some(control),clip,None);
                                }
                            });
                            textures.finish(&mut out);
                            let reason=t!("The Steam feed is required while pop-ups or mobile app notifications are on.");
                            let actual=out.shapes.iter().find(|shape|matches!(&shape.shape,
                                egui::Shape::Text(t) if t.galley.text()==reason && shape.clip_rect.is_positive()));
                            assert_eq!(actual.is_some(),expected&&note_span.is_some_and(|r|r.is_positive()));
                            if let Some(shape)=actual {
                                let span=note_span.unwrap();
                                assert!(span.contains_rect(shape.clip_rect));
                                assert!(!shape.clip_rect.intersect(check_area.unwrap()).is_positive());
                            }
                            accepted
                        };
                        assert!(!frame(Some(0x01),false,None,true,false,0.0));
                        assert!(!frame(Some(0x01),false,Some(true),true,false,0.0));
                        assert!(!frame(Some(0x09),false,None,true,false,0.0));
                        assert!(!frame(Some(0x09),false,Some(false),true,false,0.0));
                        assert!(!frame(Some(0x03),false,None,true,true,0.0));
                        assert!(!frame(None,false,None,true,false,0.0));
                        assert!(!frame(Some(0x09),true,None,true,false,0.0));
                        assert!(!frame(Some(0x01),false,None,true,false,0.0));
                        assert!(!frame(Some(0x01),false,Some(true),true,false,0.0));
                        assert!(!frame(Some(0x01),false,Some(false),true,false,150.0));
                        assert!(!frame(Some(0x01),false,None,true,false,0.0));
                        assert!(!frame(Some(0x01),false,Some(true),true,false,0.0));
                        assert!(!frame(Some(0x01),false,None,false,true,0.0));
                        assert!(!frame(Some(0x01),false,Some(false),true,false,0.0));
                        assert!(!frame(Some(0x01),false,None,true,false,0.0));
                        assert!(!frame(Some(0x01),false,Some(true),true,false,0.0));
                        assert!(frame(Some(0x01),false,Some(false),true,false,0.0));
                    }
                }
            });
        }
    }

    #[test]
    fn w52_body_toggle_contrast_preserves_disabled_and_focus_across_theme_switches() {
        let normal = (steam_skin_settings::COLOR_SETTING_LABEL, steam_skin_settings::COLOR_SETTING_SECONDARY);
        let bright = (SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS);
        let disabled = (SpPalette::GREYNEUTRAL_10, SpPalette::GREYNEUTRAL_10);
        for high in [false, true, false, true, false] {
            assert_eq!(ordinary_toggle_ink(true, false, high, false), if high { bright } else { normal });
            assert_eq!(ordinary_toggle_ink(true, true, high, false),
                (SpPalette::HIGH_EMPHASIS, if high { bright.1 } else { normal.1 }));
            for focused in [false, true] {
                assert_eq!(ordinary_toggle_ink(false, focused, high, false), disabled);
            }
        }
    }

    #[test]
    fn w52_locked_auto_resolution_reason_preserves_lock_and_focus_contrast() {
        use crate::bigpicture::steam_skin::wcag_contrast_ratio;
        let key = "disp-internal-auto-resolution";
        assert!(locked_auto_resolution_reason(true, DISPLAY, key, false));
        assert!(!locked_auto_resolution_reason(true, DISPLAY, key, true));
        assert!(!locked_auto_resolution_reason(false, DISPLAY, key, false));
        assert!(!locked_auto_resolution_reason(true, KEYBOARD, key, false));
        assert!(!locked_auto_resolution_reason(true, DISPLAY, "disp-auto-ui-scale", false));
        let backgrounds = [SpPalette::GREYNEUTRAL_6, SpPalette::SETTINGS_FOCUS_END];
        let old_idle = wcag_contrast_ratio(SpPalette::GREYNEUTRAL_10, backgrounds[0]);
        let old_focus = wcag_contrast_ratio(SpPalette::GREYNEUTRAL_10, backgrounds[1]);
        // UIW73 measured the same old gray against these two exact surfaces.
        assert!((old_idle - 3.01).abs() < 0.02);
        assert!((old_focus - 2.26).abs() < 0.02);
        let mut normal = [0.0; 2];
        for (i, focused) in [false, true].into_iter().enumerate() {
            for high in [false, true] {
                let (label, note) = ordinary_toggle_ink(false, focused, high, true);
                assert_eq!(label, SpPalette::GREYNEUTRAL_10);
                let ratio = wcag_contrast_ratio(note, backgrounds[i]);
                assert!(ratio >= if high { 7.0 } else { 4.5 });
                if high { assert_eq!(note, SpPalette::HIGH_EMPHASIS); }
                else { normal[i] = ratio; }
            }
        }
        assert!(normal[1] >= normal[0], "normal focus must not reduce reason contrast");
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.25, 1.42, 1.5] {
                for pct in [100, 125, 150] {
                    let text = settings_paint::text_scale_factor(pct);
                    let probe = Rect::from_min_size(pos2(0.0,0.0),vec2(250.0*s,44.0*s));
                    let room = steam_skin_settings::settings_toggle_geometry(probe,s,true).label.width();
                    let measure = |focused,high| {
                        let (label,reason) = ordinary_toggle_ink(false,focused,high,true);
                        let title = layout_wrapped(ui.painter(),t!("Automatically Set Resolution"),
                            settings_paint::with_text_scale(w::font(16.0*s),text),label,room,usize::MAX);
                        let note = layout_wrapped(ui.painter(),t!("No managed display control"),
                            settings_paint::with_text_scale(w::font(12.0*s),text),reason,room,usize::MAX);
                        assert!(!title.elided && !note.elided);
                        let h = (title.size().y+6.0*s+note.size().y+24.0*s).max(44.0*s);
                        let row = Rect::from_min_size(probe.min,vec2(probe.width(),h));
                        let geom = steam_skin_settings::settings_toggle_geometry(row,s,true);
                        steam_skin_settings::paint_settings_toggle_text(ui.painter(),geom.label,title.clone(),
                            Some(note.clone()),(label,reason),s);
                        steam_skin_settings::paint_locked_settings_toggle(ui.painter(),geom.track,false);
                        assert!(!geom.label.intersects(geom.track));
                        (title.size(),note.size(),geom.track,geom.label)
                    };
                    let idle = measure(false,false);
                    assert_eq!(measure(true,false),idle);
                    assert_eq!(measure(true,true),idle);
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
    }

    #[test]
    fn w52_body_toggle_long_text_keeps_measured_geometry_on_contrast_change() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let label = "Enable this accessibility preference ".repeat(4);
            let note = "The setting preserves its existing availability and action. ".repeat(4);
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for pct in [100, 110, 120, 130, 140, 150] {
                    let text = settings_paint::text_scale_factor(pct);
                    let geom = steam_skin_settings::settings_toggle_geometry(
                        Rect::from_min_size(pos2(0.0, 0.0), vec2(310.0 * scale, 44.0)), scale, true,
                    );
                    let width = geom.label.width().max(1.0);
                    let measure = |high| {
                        let (label_ink, note_ink) = ordinary_toggle_ink(true, false, high, false);
                        let label = layout_wrapped(ui.painter(), &label,
                            settings_paint::with_text_scale(w::font(16.0 * scale), text),
                            label_ink, width, settings_text_rows(true, 2));
                        let note = layout_wrapped(ui.painter(), &note,
                            settings_paint::with_text_scale(w::font(12.0 * scale), text),
                            note_ink, width, settings_text_rows(true, 3));
                        assert!(!label.elided && !note.elided);
                        assert!(label.rows.len() > 1 && note.rows.len() > 1);
                        (label.size(), note.size())
                    };
                    let normal = measure(false);
                    assert_eq!(measure(true), normal);
                    assert_eq!(measure(false), normal);
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w52_audio_body_groups_follow_real_rows_not_scale_or_optional_tail_count() {
        use AudioBodyGroup::*;
        let keys = [Some("audio-master-volume"), Some("audio-output-device"),
            Some("audio-mic-gain"), Some("audio-input-source"), Some("audio-ui-sounds"),
            Some("audio-reset-settings"), Some("audio-mic-mute"), None,
            Some("audio-stream-synthetic"), Some("audio-safe-ceiling")];
        let groups = |keys: &[Option<&str>]| {
            let mut previous = None;
            keys.iter().enumerate().filter_map(|(i, key)| {
                AudioBodyGroup::enter(&mut previous, *key).map(|(group, first)| (i, group, first))
            }).collect::<Vec<_>>()
        };
        assert_eq!(groups(&keys), [(0, Output, true), (2, Voice, false), (4, General, false), (6, Advanced, false)]);
        // Missing backend-extension rows or a filtered primary row do not
        // synthesize a heading, move another control, or leave a blank band.
        assert_eq!(groups(&keys[..6]), [(0, Output, true), (2, Voice, false), (4, General, false)]);
        assert_eq!(groups(&[Some("audio-input-source"), Some("audio-reset-settings"), None]),
            [(0, Voice, true), (1, General, false), (2, Advanced, false)]);
        assert!(groups(&[]).is_empty());
    }

    #[test]
    fn w52_accessible_body_heading_measures_scaled_galley_and_preserves_row_extent() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let long = "System settings and accessibility controls ".repeat(6);
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for pct in [100, 110, 120, 130, 140, 150] {
                    let text = settings_paint::text_scale_factor(pct);
                    for first in [true, false] {
                        let origin = pos2(10.0, 50.0);
                        let band = settings_paint::section_subheader_rect(origin, 180.0, scale, first);
                        let (expanded, galley) = accessible_body_heading_layout(ui.painter(), band, scale, text, &long);
                        assert!(!galley.elided && galley.rows.len() > 1);
                        assert_eq!(galley.job.sections[0].format.font_id.size,
                            settings_paint::with_text_scale(w::font_medium(16.0 * scale), text).size);
                        assert_eq!(expanded.top(), band.top());
                        assert!(expanded.height() >= band.height());
                        assert!(expanded.height() + 0.01 >= galley.size().y + 8.0 * scale);
                        let drawn = paint_accessible_body_heading(ui.painter(), band, scale, text, &long);
                        assert_eq!(drawn, expanded);
                    }
                }
                let base = settings_paint::section_subheader_rect(pos2(10.0, 50.0), 1000.0, scale, false);
                let (short, _) = accessible_body_heading_layout(ui.painter(), base, scale, 1.0, "Updates");
                assert_eq!(short, base, "retain the default reference band");
                // System passes its existing calibrated rectangle, including
                // the same previous-card gap, into this exact helper.
                let system = SettingsPageLayout::steam_system_group_rect(pos2(10.0, 50.0), 180.0, scale);
                let (normal, _) = accessible_body_heading_layout(ui.painter(), system, scale, 1.0, &long);
                let (large, _) = accessible_body_heading_layout(ui.painter(), system, scale, 1.5, &long);
                assert!(large.height() > normal.height());
                assert_eq!(normal.top(), large.top());
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    // Keep the normal 36 CSS px band, allowing wrapped accessibility text
    // to extend it. Its bottom is the origin of the actual focusable row.
    fn power_heading_band(
        painter: &egui::Painter, origin: egui::Pos2, width: f32, scale: f32,
        text_scale: f32, first: bool, title: &str,
    ) -> Rect {
        let mut band = settings_paint::section_subheader_rect(origin, width, scale, first);
        let font = settings_paint::with_text_scale(w::font_medium(16.0 * scale), text_scale);
        let ink = SpPalette::FIELD_LABEL;
        let galley = layout_wrapped(painter, title, font, ink, width, usize::MAX);
        band.max.y = band.bottom().max(band.top() + galley.size().y + 8.0 * scale);
        let top = band.center().y - 0.5 * (galley.size().y + scale);
        painter.with_clip_rect(band.intersect(painter.clip_rect()))
            .galley(pos2(band.left(), top), galley, ink);
        band
    }

    fn power_group_focus_span(
        row: (Id, f32, f32), heading: (Id, f32), view: f32,
    ) -> (Id, f32, f32) {
        let (id, top, bottom) = row;
        let (owner, heading_top) = heading;
        if owner == id && heading_top >= 0.0 && heading_top < top && top < bottom
            && bottom.is_finite() && view.is_finite() && bottom - heading_top <= view
        {
            (id, heading_top, bottom)
        } else {
            // Keep the real control reachable when the whole group does not fit.
            row
        }
    }

    // The noninteractive reader chord belongs to the measured toggle card
    // for scroll following, never to its hit target. If the combined card
    // cannot fit, retain the actual toggle range rather than hiding it.
    fn reader_hint_focus_span(row: (Id, f32, f32), full_bottom: f32, view: f32) -> (Id, f32, f32) {
        let (id, top, bottom) = row;
        if top.is_finite() && bottom.is_finite() && full_bottom.is_finite()
            && view.is_finite() && top < bottom && bottom <= full_bottom
            && full_bottom-top <= view {
            (id, top, full_bottom)
        } else {
            row
        }
    }

    #[test]
    fn m28g_reader_chord_reveal_includes_measured_hint_only_when_it_fits() {
        let id=Id::unique(("bp-set-row", ACCESSIBILITY, "disp-reader-enabled"));
        for zoom in [1.0,1.25,1.5] {
            let row=(id,20.0,20.0+76.0*zoom);
            let full=row.2+45.0*zoom;
            assert_eq!(reader_hint_focus_span(row,full,full-row.1+1.0),(id,row.1,full));
            assert_eq!(reader_hint_focus_span(row,full,row.2-row.1),row);
            assert_eq!(reader_hint_focus_span(row,row.2-1.0,300.0),row);
            assert_eq!(reader_hint_focus_span(row,f32::NAN,300.0),row);
        }
    }

    #[test]
    fn w52_power_group_bands_scroll_with_the_first_control_at_all_text_scales() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let unit = 1.42;
            let long = "Idle timer settings ".repeat(5);
            for text in [1.0, 1.25, 1.5] {
                let band = |y, first, width, title: &str| power_heading_band(
                    ui.painter(), pos2(438.0, y), width, unit, text, first, title,
                );
                let first = band(144.84, true, 1430.0, "Battery");
                assert!((first.top() - 144.84).abs() < 0.01);
                if text == 1.0 {
                    assert!((first.bottom() - 195.96).abs() < 0.01);
                }
                let idle = band(370.0, false, 220.0, &long);
                let scrolled = band(253.0, false, 220.0, &long);
                assert!((idle.top() - 370.0 - 18.0 * unit).abs() < 0.01);
                assert!(idle.height() > 36.0 * unit);
                assert!((idle.bottom() - scrolled.bottom() - 117.0).abs() < 0.01);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w52_power_focus_reveals_its_heading_only_when_the_pair_fits() {
        use crate::bigpicture::focus::Scroller;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let unit = 1.42;
        let owner = Id::unique(("bp-set-row", POWER, "power-battery-dim"));
        let other = Id::unique(("bp-set-row", POWER, "power-ac-dim"));
        for text in [1.0, 1.25, 1.5] {
            let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                let title = "When on battery and idle ".repeat(3);
                let band = power_heading_band(
                    ui.painter(), pos2(20.0, 320.0), 210.0, unit, text, false, &title,
                );
                let heading = (owner, band.top());
                let row = (owner, band.bottom(), band.bottom() + 64.0 * unit);
                let margin = 20.0 * unit;
                let view = row.2 - heading.1 + 2.0 * margin;
                let mut sc = Scroller::default();
                let clipped_heading = band.top() + 12.0 * unit;
                sc.target = clipped_heading;
                sc.reveal(row.1, row.2, view, margin);
                assert_eq!(sc.target, clipped_heading); // the card alone was already visible

                let joined = power_group_focus_span(row, heading, view);
                assert_eq!(joined, (owner, band.top(), row.2));
                let mut paused = None;
                let (start, end) =
                    SettingsPageLayout::follow_row(&mut paused, Some(joined), false, true).unwrap();
                sc.reveal(start, end, view, margin);
                assert!(sc.target <= band.top());
                assert!(row.2 <= sc.target + view + 0.01);
                assert_eq!(
                    SettingsPageLayout::follow_row(&mut paused, Some(joined), true, false),
                    None,
                ); // deliberate wheel scrolling still wins
                assert_eq!(power_group_focus_span(row, heading, 72.0 * unit), row);
                assert_eq!(power_group_focus_span(row, (other, band.top()), view), row);
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
        }
    }

    // Isolate Bluetooth text geometry from the common row renderer. The
    // action/status and measured battery cannot be swallowed by a long
    // device name; the same semantic button still owns every action.
    struct BtTextLayout {
        name_elided: bool,
        identity_part: Option<usize>,
        parts: Vec<(std::sync::Arc<egui::Galley>, egui::Vec2, Color32)>,
        height: f32,
    }

    impl BtTextLayout {
        /// A separately measured marker is not sufficient: its exact final
        /// caption geometry must also fit the *actual* painter/text clip.
        /// No marker is required for an otherwise complete unique name.
        fn paint(self, p: &egui::Painter, base: egui::Pos2, room: f32) -> bool {
            let text_clip = Rect::from_min_size(base, vec2(room, self.height));
            let text_p = p.with_clip_rect(text_clip);
            let identity_painted = self.identity_part.is_none_or(|index| {
                self.parts.get(index).is_some_and(|(galley, offset, _)| {
                    let pos = base + *offset - galley.rect.min.to_vec2();
                    let bounds = galley.rect.translate(pos.to_vec2());
                    !galley.elided && bounds.is_positive()
                        && bounds.min.x.is_finite() && bounds.min.y.is_finite()
                        && bounds.max.x.is_finite() && bounds.max.y.is_finite()
                        && text_p.is_visible() && text_p.clip_rect().contains_rect(bounds)
                })
            });
            for (galley, offset, color) in self.parts {
                let pos = base + offset - galley.rect.min.to_vec2();
                text_p.galley(pos, galley, color);
            }
            identity_painted
        }
    }

    fn bluetooth_button_text(p: &egui::Painter, room: f32, font: egui::FontId,
        scale: f32, name: &str, action: &str, battery: Option<u8>, ink: Color32,
        low_ink: Color32) -> BtTextLayout
    {
        let room = room.max(1.0);
        let gap = (8.0 * scale).min(room * 0.08).max(1.0);
        let layout = |text: &str, width: f32, max_rows: usize, color| {
            let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), color, width.max(1.0));
            job.wrap.break_anywhere = true;
            job.wrap.max_rows = max_rows;
            job.wrap.overflow_character = Some('…');
            p.layout_job(job)
        };
        let battery_ink = if battery.is_some_and(|pct| pct <= 15) { low_ink } else { ink };
        let battery = battery.filter(|pct| *pct <= 100).and_then(|pct| {
            let text = format!("{pct}%");
            let mut value_font = font.clone();
            let full = p.layout_no_wrap(text.clone(), value_font.clone(), battery_ink);
            if full.size().x > room {
                value_font.size = (value_font.size * room / full.size().x).max(5.0).min(font.size);
            }
            let g = p.layout_no_wrap(text, value_font, battery_ink);
            (g.size().x <= room).then_some(g)
        });
        let battery_w = battery.as_ref().map_or(0.0, |g| g.size().x + gap);
        let action_full = p.layout_no_wrap(action.to_owned(), font.clone(), ink);
        let status_w = action_full.size().x + battery_w;
        let side = !action.is_empty() && status_w + gap + (font.size * 7.0).min(room * 0.45) <= room;
        let mut parts = Vec::new();
        let mut add = |g: std::sync::Arc<egui::Galley>, x, y, color| {
            if !g.text().is_empty() { parts.push((g, egui::vec2(x, y), color)); }
        };
        let height;
        let name_elided;
        if side {
            let name_width = (room - status_w - gap).max(1.0);
            let name_g = layout(name, name_width, 3, ink);
            name_elided = name_g.elided;
            let battery_h = battery.as_ref().map_or(0.0, |g| g.size().y);
            height = name_g.size().y.max(action_full.size().y).max(battery_h);
            add(name_g.clone(), 0.0, (height - name_g.size().y) * 0.5, ink);
            add(action_full.clone(), room - status_w, (height - action_full.size().y) * 0.5, ink);
            if let Some(g) = battery {
                add(g.clone(), room - g.size().x, (height - g.size().y) * 0.5, battery_ink);
            }
        } else {
            let name_g = layout(name, room, 3, ink);
            name_elided = name_g.elided;
            let name_h = name_g.size().y;
            add(name_g, 0.0, 0.0, ink);
            let y = name_h + if action.is_empty() && battery.is_none() { 0.0 } else { gap };
            let beside = battery.is_some() && room - battery_w >= font.size * 3.0;
            let action_g = layout(action, if beside { room - battery_w } else { room }, usize::MAX, ink);
            let action_h = if action.is_empty() { 0.0 } else { action_g.size().y };
            let battery_h = battery.as_ref().map_or(0.0, |g| g.size().y);
            if beside {
                let line = action_h.max(battery_h);
                add(action_g, 0.0, y + (line - action_h) * 0.5, ink);
                if let Some(g) = battery {
                    add(g.clone(), room - g.size().x, y + (line - battery_h) * 0.5, battery_ink);
                }
                height = y + line;
            } else {
                add(action_g, 0.0, y, ink);
                let value_y = y + action_h + if battery.is_some() && action_h > 0.0 { gap } else { 0.0 };
                if let Some(g) = battery {
                    add(g.clone(), room - g.size().x, value_y, battery_ink);
                }
                height = value_y + battery_h;
            }
        }
        BtTextLayout { parts, height, name_elided, identity_part: None }
    }

    // Keep the anonymous identity in its own untruncatable cell. Wide
    // windows reserve a separate column; narrow ones stack it first. If
    // the marker itself cannot be fully painted, never accept that row.
    fn bluetooth_button_identity_text(p: &egui::Painter, room: f32, font: egui::FontId,
        scale: f32, identity: Option<&str>, name: &str, action: &str, battery: Option<u8>,
        ink: Color32, low_ink: Color32) -> (BtTextLayout, bool) {
        let Some(identity) = identity else {
            return (bluetooth_button_text(p, room, font, scale, name, action, battery, ink, low_ink), true);
        };
        let marker = p.layout_no_wrap(identity.to_owned(), font.clone(), ink);
        if !room.is_finite() || marker.size().x > room || !marker.size().x.is_finite() {
            return (bluetooth_button_text(p, room, font, scale, t!("Bluetooth unavailable"), action, battery, ink, low_ink), false);
        }
        let gap = (8.0 * scale).min(room * 0.08).max(1.0);
        let column = marker.size().x + gap;
        let side = room - column >= font.size * 5.0;
        let mut layout = bluetooth_button_text(p, if side { room-column } else { room }, font,
            scale, name, action, battery, ink, low_ink);
        let marker_y;
        if side {
            let height = layout.height.max(marker.size().y);
            let inner_y = (height - layout.height) * 0.5;
            for (_, offset, _) in &mut layout.parts { *offset += vec2(column, inner_y); }
            marker_y = (height - marker.size().y) * 0.5;
            layout.height = height;
        } else {
            let top = marker.size().y + gap;
            for (_, offset, _) in &mut layout.parts { offset.y += top; }
            layout.height += top;
            marker_y = 0.0;
        }
        layout.identity_part = Some(layout.parts.len());
        layout.parts.push((marker, vec2(0.0, marker_y), ink));
        (layout, true)
    }

    // Measure the real title *before* reserving a badge cell. Neither name length,
    // a matching prefix nor the badge's own width may force an otherwise fitting
    // unique name to acquire a marker. An elided row without a ticket-bound
    // usable ordinal cannot activate.
    fn bluetooth_native_button_text(p: &egui::Painter, room: f32, font: egui::FontId,
        scale: f32, fields: Option<&system::BtButtonPresentation>, ink: Color32,
        low_ink: Color32) -> (BtTextLayout, bool) {
        if let Some(f) = fields {
            if !f.mark_full_name {
                let plain = bluetooth_button_text(p, room, font.clone(), scale, &f.name,
                    &f.action, f.battery, ink, low_ink);
                if !plain.name_elided { return (plain, true); }
            }
            if let Some(marker) = f.identity.as_deref() {
                return bluetooth_button_identity_text(p, room, font, scale, Some(marker),
                    &f.name, &f.action, f.battery, ink, low_ink);
            }
        }
        (bluetooth_button_text(p, room, font, scale, t!("Bluetooth unavailable"), "",
            None, ink, low_ink), false)
    }

    #[test]
    fn w52_bluetooth_identity_marker_is_a_separate_unelided_cell() {
        let ctx = egui::Context::default();
        let low = Color32::from_rgb(232, 96, 70);
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for width in [340.0 / scale, 680.0] {
                let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let font = egui::FontId::proportional(20.0 * scale);
                    let name = "合成设备 BluetoothControllerVeryLongSingleWord Фиктивное устройство ".repeat(5);
                    let action = "Connected · Disconnect";
                    let (result, visible) = bluetooth_button_identity_text(ui.painter(), width, font.clone(),
                        scale, Some("#123"), &name, action, Some(5), Color32::WHITE, low);
                    assert!(visible);
                    let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, result.height));
                    let mut seen = Vec::new();
                    for (g, offset, _) in &result.parts {
                        let rect = Rect::from_min_size(egui::Pos2::ZERO + *offset, g.size());
                        assert!(bounds.expand(0.5).contains_rect(rect));
                        assert!(!seen.iter().any(|old: &Rect| {
                            let overlap = old.intersect(rect);
                            overlap.width() > 0.5 && overlap.height() > 0.5
                        }));
                        seen.push(rect);
                    }
                    assert!(result.parts.iter().any(|(g, _, _)| g.text() == "#123" && !g.elided));
                    assert!(result.parts.iter().any(|(g, _, _)| g.text() == action && !g.elided));
                    assert!(result.parts.iter().any(|(g, _, color)| g.text() == "5%" && !g.elided && *color == low));
                    assert!(!bluetooth_button_identity_text(ui.painter(), 1.0, font, scale, Some("#123"),
                        &name, action, Some(5), Color32::WHITE, low).1);
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
            }
        }
    }

    #[test]
    fn w53_bluetooth_native_row_uses_actual_elision_and_rejects_missing_or_clipped_markers() {
        fn collect_markers(shape: &egui::Shape, clip: Rect, labels: &mut Vec<(String, bool)>) {
            match shape {
                egui::Shape::Text(text) if text.galley.text().starts_with('#') => {
                    let bounds = text.galley.rect.translate(text.pos.to_vec2());
                    labels.push((text.galley.text().to_owned(),
                        !text.galley.elided && clip.expand(0.01).contains_rect(bounds)));
                }
                egui::Shape::Vec(parts) => {
                    for part in parts { collect_markers(part, clip, labels); }
                }
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for scale in [1.0, 1.42, 1.5] {
            for prefix in ["W", "蓝牙"] {
                let mut fields = system::BtButtonPresentation {
                    name: String::new(), action: "Paired · Connect".into(),
                    battery: Some(50), identity: None, mark_full_name: false,
                };
                for (suffix, marker) in [("A", "#1"), ("B", "#2")] {
                    for (name, room, badge, force, want_visible, want_badge, want_elided) in [
                        (format!("{}{suffix}", prefix.repeat(100)), 225., Some(marker), false, true, true, true),
                        ("Pad".to_owned(), 600., Some(marker), false, true, false, false),
                        ("Pad".to_owned(), 600., Some(marker), true, true, true, false),
                        (format!("{}{suffix}", prefix.repeat(100)), 225., None, false, false, false, false),
                        (format!("{}{suffix}", prefix.repeat(100)), 1., Some(marker), false, false, false, false),
                    ] {
                        fields.name = name;
                        fields.identity = badge.map(str::to_owned);
                        fields.mark_full_name = force;
                        let mut measured = None;
                        let mut out = ctx.run_ui(Default::default(), |ui| {
                            let (layout, actionable) = bluetooth_native_button_text(ui.painter(), room,
                                egui::FontId::proportional(20.0 * scale), scale, Some(&fields),
                                Color32::WHITE, Color32::RED);
                            let name_elided = layout.name_elided;
                            let painted = layout.paint(ui.painter(), pos2(20.0, 20.0), room);
                            measured = Some((name_elided, actionable && painted));
                        });
                        textures.finish(&mut out);
                        let (name_elided, actionable) = measured.unwrap();
                        assert_eq!(actionable, want_visible);
                        let mut labels = Vec::new();
                        for shape in &out.shapes {
                            collect_markers(&shape.shape, shape.clip_rect, &mut labels);
                        }
                        if want_badge {
                            assert_eq!(labels, vec![(marker.to_owned(), true)]);
                        } else {
                            assert!(labels.is_empty());
                        }
                        if actionable { assert_eq!(name_elided, want_elided); }
                    }
                }
            }
        }
    }

    #[test]
    fn w53_bluetooth_required_marker_clip_retires_held_contact_on_the_actual_paint() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 340.0));
        let row = Rect::from_min_size(pos2(20.0, 20.0), vec2(260.0, 260.0));
        let base = row.min + vec2(12.0, 12.0);
        let room = 225.0;
        let old = Id::new("synthetic-bt-current-object-ticket-1");
        let replacement = Id::new("synthetic-bt-replacement-ticket-2");
        let event = |pressed| Event::PointerButton {
            pos: row.center(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut step = |events, id, marker: Option<&str>, clip_marker: bool| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                let fields = system::BtButtonPresentation {
                    name: format!("{}A", "W".repeat(100)),
                    action: "Paired · Connect".into(),
                    battery: Some(50), identity: marker.map(str::to_owned),
                    mark_full_name: false,
                };
                // Deliberately keep the contact row aperture fixed. A partial
                // final text painter clip alone must make this row inert.
                let clip = if clip_marker {
                    Rect::from_min_max(pos2(base.x + 4.0, screen.top()), screen.max)
                } else {
                    screen
                };
                let p = ui.painter().with_clip_rect(clip);
                let (layout, measured) = bluetooth_native_button_text(
                    &p, room, egui::FontId::proportional(30.0), 1.5, Some(&fields),
                    Color32::WHITE, Color32::RED,
                );
                let painted = layout.paint(&p, base, room);
                let eligible = measured && painted;
                let released = bluetooth_overview::current_row_release(ui, id, row, screen, eligible);
                result = Some((eligible, released));
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        assert_eq!(step(vec![], old, Some("#1"), false), (true, false));
        assert_eq!(step(vec![event(true)], old, Some("#1"), false), (true, false));
        assert_eq!(step(vec![], old, Some("#1"), true), (false, false));
        assert_eq!(step(vec![event(false)], old, Some("#1"), false), (true, false));

        assert_eq!(step(vec![event(true)], old, Some("#1"), false), (true, false));
        assert_eq!(step(vec![], old, None, false), (false, false));
        assert_eq!(step(vec![event(false)], old, Some("#1"), false), (true, false));

        assert_eq!(step(vec![event(true)], old, Some("#1"), false), (true, false));
        assert_eq!(step(vec![event(false)], replacement, Some("#2"), false), (true, false));
        assert_eq!(step(vec![], replacement, Some("#2"), false), (true, false));
        assert_eq!(step(vec![event(true)], replacement, Some("#2"), false), (true, false));
        assert_eq!(step(vec![event(false)], replacement, Some("#2"), false), (true, true));
    }

    #[test]
    fn w48_bluetooth_long_name_keeps_action_and_low_battery_in_own_cells() {
        let ctx = egui::Context::default();
        let low = Color32::from_rgb(232, 96, 70);
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for width in [340.0 / scale, 680.0] {
                let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let name = "合成设备 BluetoothControllerVeryLongSingleWord Фиктивное устройство ".repeat(5);
                    let action = "Connected · Disconnect";
                    let result = bluetooth_button_text(ui.painter(), width, egui::FontId::proportional(20.0 * scale),
                        scale, &name, action, Some(5), Color32::WHITE, low);
                    let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, result.height));
                    let mut seen = Vec::new();
                    for (g, offset, _) in &result.parts {
                        let rect = Rect::from_min_size(egui::Pos2::ZERO + *offset, g.size());
                        assert!(bounds.expand(0.5).contains_rect(rect));
                        assert!(!seen.iter().any(|old: &Rect| {
                            let overlap = old.intersect(rect);
                            overlap.width() > 0.5 && overlap.height() > 0.5
                        }));
                        seen.push(rect);
                    }
                    assert!(result.parts.iter().any(|(g, _, _)| g.text() == action && !g.elided));
                    assert!(result.parts.iter().any(|(g, _, color)| g.text() == "5%" && !g.elided && *color == low));
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
            }
        }
    }


    fn native_wrapped_info(
        q: &egui::Painter, label: &str, value: &str,
        label_font: egui::FontId, val_font: egui::FontId, inner_w: f32,
    ) -> (std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>) {
        (
            layout_wrapped(q, label, label_font, steam_skin_settings::COLOR_INFO_LABEL, inner_w, usize::MAX),
            layout_wrapped(q, value, val_font, steam_skin_settings::COLOR_INFO_VALUE, inner_w, usize::MAX),
        )
    }

    // A tall-card slot belongs to the actual visible field, regardless of
    // whether its presentation is a status, a button or a checking face.
    fn take_tall_system_card(remaining: &mut u8) -> bool {
        let tall = *remaining > 0;
        *remaining = remaining.saturating_sub(1);
        tall
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn system_tall_card_budget(gap2_system: bool, group: SystemGroup) -> u8 {
        if !gap2_system { return 0; }
        match group {
            SystemGroup::Updates => 1,
            SystemGroup::ClientPackage | SystemGroup::BetaParticipation => 2,
            SystemGroup::Clock | SystemGroup::Maintenance | SystemGroup::Device => 0,
        }
    }

    // The native Display disclosure is one secondary button on an otherwise
    // empty card, including when reference calibration is absent. Always keep
    // the same row registration; the face only measures and paints the caption.
    struct DisplayColorFace {
        caption: std::sync::Arc<egui::Galley>,
        pad: f32,
        text_pad: f32,
        button_size: egui::Vec2,
        height: f32,
        scale: f32,
        reference_line: bool,
    }

    impl DisplayColorFace {
        fn measure(p: &Painter, label: &str, width: f32, scale: f32, text: f32) -> Self {
            let s = primitives::sanitize_scale(scale);
            let pad = steam_skin_settings::settings_field_inset(width, s);
            let bw = (160.0 * s).min((width - 2.0 * pad).max(0.0));
            let text_pad = (8.0 * s).min(bw * 0.125);
            let font = settings_paint::with_text_scale(w::font(16.0 * s), text);
            let inner_width = (bw - 2.0 * text_pad).max(1.0);
            let mut job = egui::text::LayoutJob::simple(label.to_owned(), font,
                Color32::PLACEHOLDER, inner_width);
            // This face has a fixed measured inner width, unlike a flexible
            // egui label. Prefer natural line breaks, but a word-boundary
            // break can leave an oversized remainder in the final row.
            // Measure without the auto-layout half-point rounding tolerance.
            job.round_output_to_gui = false;
            let mut caption = p.layout_job(job.clone());
            if caption.size().x > inner_width {
                job.wrap.break_anywhere = true;
                caption = p.layout_job(job);
            }
            let reference_line = text == 1.0 && caption.rows.len() == 1 && !caption.elided;
            let bh = (40.0 * s).max(caption.size().y + 12.0 * s);
            let height = (bh + 24.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
            Self { caption, pad, text_pad, button_size: vec2(bw, bh), height, scale: s, reference_line }
        }

        fn button(&self, row: Rect) -> Rect {
            settings_paint::action_button(row, self.pad, self.button_size.x, self.button_size.y)
        }

        fn paint(&self, p: &Painter, row: Rect, focused: bool) -> Rect {
            let button = self.button(row);
            let clip = button.intersect(row).intersect(p.clip_rect());
            if clip.is_positive() {
                let s = self.scale;
                let p = p.with_clip_rect(row.intersect(p.clip_rect()));
                let ink = settings_paint::paint_action_button_face(&p, button, focused, s);
                let inner = button.shrink2(vec2(self.text_pad, 0.0));
                let mut origin = inner.center() - self.caption.size() * 0.5 - self.caption.rect.min.to_vec2();
                if self.reference_line {
                    // Preserve the standard secondary face's single-line
                    // baseline without a second, potentially eliding layout.
                    if let Some(line) = self.caption.rows.first()
                        && let Some(glyph) = line.row.glyphs.first()
                    {
                        origin.y = button.top() + (10.0 + settings_paint::SECONDARY_BASELINE) * s
                            - (line.pos.y + glyph.pos.y);
                    }
                }
                p.with_clip_rect(inner.intersect(clip)).galley(origin, self.caption.clone(), ink);
            }
            button
        }
    }

    fn native_display_color_face(steam_skin: bool, steam_launcher: bool, section: usize, key: &str) -> bool {
        steam_skin && steam_launcher && section == DISPLAY && key == DISPLAY_COLOR_DISCLOSURE
    }

    #[cfg(test)]
    #[test]
    fn w52_display_color_single_card_keeps_one_full_caption_at_all_scales() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 1000.0));
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for view in (85..=150).step_by(5).map(|pct| pct as f32 / 100.0)
                .chain(std::iter::once(1.42))
            {
                for text in [1.0, 1.15, 1.25, 1.5] {
                    for width in [220.0, 430.0, 1007.0] {
                        for label in ["Adjust Display Colors", "调整显示器颜色", "Настройка цветов экрана",
                            "Régler les couleurs d'affichage", "Ajustar los colores de la pantalla"]
                        {
                            let face = DisplayColorFace::measure(ui.painter(), label, width, view, text);
                            let row = Rect::from_min_size(pos2(20.0, 40.0), vec2(width, face.height));
                            let button = face.button(row);
                            assert!(row.expand(0.01).contains_rect(button) && button.is_positive());
                            assert!(row.height() >= steam_skin_settings::MIN_TOUCH_TARGET_PX);
                            assert_eq!(face.caption.text(), label);
                            assert!(!face.caption.elided && face.caption.size().y <= button.height());
                            assert!(face.caption.size().x <= button.width() - 2.0 * face.text_pad + 1.0);
                            assert!(face.caption.size().x <= button.width() - 2.0 * face.text_pad + 0.01,
                                "full measured caption must fit the painted inner width: {label:?}, view={view}, text={text}, width={width}");
                        }
                    }
                }
            }
            assert!(native_display_color_face(true, true, DISPLAY, DISPLAY_COLOR_DISCLOSURE));
            assert!(!native_display_color_face(false, true, DISPLAY, DISPLAY_COLOR_DISCLOSURE));
            assert!(!native_display_color_face(true, false, DISPLAY, DISPLAY_COLOR_DISCLOSURE));
            assert!(!native_display_color_face(true, true, SYSTEM, DISPLAY_COLOR_DISCLOSURE));
            assert!(!native_display_color_face(true, true, DISPLAY, "disp-color-reset"));
            let face = DisplayColorFace::measure(ui.painter(), "Ajustar los colores de la pantalla", 220.0, 1.5, 1.5);
            let row = Rect::from_min_size(pos2(20.0, 40.0), vec2(220.0, face.height));
            assert!(face.caption.rows.len() > 1 && face.height > 64.0 * 1.5);
            face.paint(ui.painter(), row, true);
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
        let labels: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        }).collect();
        assert_eq!(labels, ["Ajustar los colores de la pantalla"]);
    }

    #[cfg(test)]
    #[test]
    fn w52_display_color_caption_paints_the_measured_galley_for_both_faces() {
        for (label, width, scale, text) in [
            ("Adjust", 460.0, 1.0, 1.0),
            ("Adjust Überfarbkalibrierungsanzeige", 220.0, 1.5, 1.5),
            ("调整显示器颜色调整显示器颜色", 220.0, 1.42, 1.5),
        ] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 1200.0));
            let mut measured = None;
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let face = DisplayColorFace::measure(ui.painter(), label, width, scale, text);
                let row = Rect::from_min_size(pos2(20.0, 40.0), vec2(width, face.height));
                assert_eq!(face.reference_line, label == "Adjust");
                assert_eq!(face.caption.text(), label);
                assert!(!face.caption.elided);
                let button = face.button(row);
                assert!(face.caption.size().x <= button.width() - 2.0 * face.text_pad + 0.01);
                assert!(face.caption.size().y <= button.height());
                measured = Some(face.caption.clone());
                face.paint(ui.painter(), row, true);
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            let expected = measured.unwrap();
            let drawn: Vec<_> = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(&text.galley),
                _ => None,
            }).collect();
            assert_eq!(drawn.len(), 1, "exactly one caption shape");
            assert_eq!(drawn[0].text(), label);
            assert!(!drawn[0].elided);
            assert_eq!(drawn[0].size(), expected.size(), "paint must not re-layout the measured caption");
            assert_eq!(drawn[0].rows.len(), expected.rows.len());
        }
    }

    #[cfg(test)]
    #[test]
    fn m33g_movie_inline_preview_controller_touch_and_clipped_reveal_stay_separate() {
        use dropdowns::{W21BodyActivation as A, W21BodyInput};
        use egui::{Event, Modifiers, PointerButton};
        for scale in [1.0f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
            let select = Id::unique(("bp-set-row", APPEARANCE, "startup-movie-0123456789abcdef-select-7"));
            let preview = Id::unique(("bp-set-row", APPEARANCE, "startup-movie-1234567890abcdef-preview-7"));
            let next = Id::unique(("bp-set-row", APPEARANCE, "startup-movie-0123456789abcdef-select-8"));
            let mut geometry = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let layout = super::startup_movie_cards::Layout::new(ui.painter(), 600.0, scale,
                    "Synthetic movie", t!("Download status not confirmed").to_owned(),
                    w::font(16.0*scale), w::font(12.0*scale));
                if let Some(inline) = layout.inline_preview(ui.painter(), 600.0, w::font(16.0*scale)) {
                    let row = Rect::from_min_size(pos2(80.0, 80.0), vec2(600.0, inline.height));
                    geometry = Some((inline.primary(row), inline.button(row),
                        Rect::from_min_size(pos2(row.left(),row.bottom()+6.0),vec2(row.width(),92.0*scale))));
                }
            });
            textures.finish(&mut out);
            let (primary, button, adjacent) = geometry.expect("paired geometry at supported scales");
            let mut focus = Focus::default();
            focus.current = Some(select);
            let mut now = 1.0;
            let mut frame = |dir, pressed, events: Vec<Event>, clip| {
                now += 0.05;
                let mut acts = [A::None; 3];
                let mut reveal = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                    time: Some(now), ..Default::default() }, |ui| {
                    focus.begin(ui, dir, pressed);
                    let input = W21BodyInput { native:true, active:true, scrolling:false, direction:dir,
                        clip, reveal:std::cell::Cell::new(None) };
                    for (i,(id, rect, core)) in [(select, primary, None),(preview, button, Some(button)),
                        (next, adjacent, None)].into_iter().enumerate() {
                        let hit = input.focus_item(&mut focus, ui, id, rect, clip);
                        acts[i] = input.activate(ui,id,&hit,rect,core);
                    }
                    focus.end(&[select], next);
                    reveal = input.reveal.get();
                });
                textures.finish(&mut out);
                (focus.current, acts, reveal)
            };
            let _ = frame(None, false, Vec::new(), screen);
            let _ = frame(None, false, Vec::new(), screen);
            assert_eq!(frame(Some(Dir::Down), false, Vec::new(), screen).0, Some(preview));
            assert!(frame(None, true, Vec::new(), screen).1 == [A::None,A::Confirm,A::None]);
            assert_eq!(frame(Some(Dir::Down), false, Vec::new(), screen).0, Some(next));
            assert_eq!(frame(Some(Dir::Up), false, Vec::new(), screen).0, Some(preview));
            let cropped = Rect::from_min_max(screen.min, pos2(screen.right(),button.bottom()-1.0));
            let clipped = frame(None,true,Vec::new(),cropped);
            assert!(clipped.1 == [A::None;3]);
            assert_eq!(clipped.2,Some((preview,button)));
            assert!(frame(None,false,Vec::new(),screen).1 == [A::None;3]);

            let click = |pos,pressed| Event::PointerButton { pos, button:PointerButton::Primary,
                pressed, modifiers:Modifiers::NONE };
            for (rect, expected) in [(primary,[A::Pointer,A::None,A::None]),
                (button,[A::None,A::Pointer,A::None])] {
                let at = rect.center();
                assert!(frame(None,false,vec![Event::PointerMoved(at)],screen).1 == [A::None;3]);
                assert!(frame(None,false,vec![click(at,true)],screen).1 == [A::None;3]);
                assert!(frame(None,false,vec![click(at,false)],screen).1 == expected);
            }
            // A press on select and release over Preview cannot call either action.
            let start=primary.center(); let end=button.center();
            let _=frame(None,false,vec![Event::PointerMoved(start)],screen);
            let _=frame(None,false,vec![click(start,true)],screen);
            assert!(frame(None,false,vec![Event::PointerMoved(end),click(end,false)],screen).1 == [A::None;3]);
        }
    }

    #[cfg(test)]
    #[test]
    fn w52_display_color_single_card_uses_original_full_row_focus_and_touch() {
        use dropdowns::{W21BodyActivation as A, W21BodyInput};
        use egui::{Event, Modifiers, PointerButton, Sense};
        for scale in [0.85, 1.0, 1.15, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 650.0));
            let id = Id::unique(("bp-set-row", DISPLAY, DISPLAY_COLOR_DISCLOSURE));
            let mut geometry = None;
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let face = DisplayColorFace::measure(ui.painter(), "Adjust Display Colors", 460.0, scale, 1.5);
                let row = Rect::from_min_size(pos2(80.0, 110.0), vec2(460.0, face.height));
                geometry = Some((row, face.button(row)));
            }));
            let (row, button) = geometry.unwrap();
            let focus = Hit { focused: true, activated: true, glow: 1.0, response: None };
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let cropped = Rect::from_min_max(pos2(screen.left(), row.top() + 1.0), screen.max);
                let input = W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                    clip: cropped, reveal: std::cell::Cell::new(None) };
                assert!(input.activate(ui, id, &focus, row, Some(button)) == A::None);
                assert_eq!(input.reveal.get(), Some((id, row)));
            }));
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let input = W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                    clip: screen, reveal: std::cell::Cell::new(None) };
                assert!(input.activate(ui, id, &focus, row, Some(button)) == A::Confirm);
                assert!(input.activate(ui, id, &focus, row, Some(button)) == A::None);
            }));
            let frame = |at, event| {
                let mut accepted = false;
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events: vec![event], ..Default::default() }, |ui| {
                    let response = ui.interact(row, id, Sense::click());
                    let input = W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                        clip: screen, reveal: std::cell::Cell::new(None) };
                    assert!(input.visible(row, Some(button)) && row.contains(at));
                    accepted = input.pointer(ui, id, row, Some(&response), response.clicked());
                }));
                accepted
            };
            for at in [pos2(row.left() + 4.0, row.center().y), button.center()] {
                assert!(!frame(at, Event::PointerMoved(at)));
                let click = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary,
                    pressed, modifiers: Modifiers::NONE };
                assert!(!frame(at, click(true)));
                assert!(frame(at, click(false)));
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn w52_compact_os_update_readback_uses_own_real_wrapped_height() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [0.85, 1.0, 1.15, 1.42, 1.5] {
                let gap = settings_paint::CARD_GAP * s;
                for width in [240.0 * s, 450.0 * s, 1007.0 * s] {
                    let column = RowColumn { x: 16.0, width };
                    let p = ui.painter();
                    let value = "OS build readback\nSecond line\nThird line\nFourth line\nLast line";
                    let normal = SettingsPageLayout::layout_steam_system_status_fields(
                        p, "Software update status", value, width, s, false, Some(1.0));
                    let large = SettingsPageLayout::layout_steam_system_status_fields(
                        p, "Software update status", value, width, s, true, Some(1.5));
                    let g = large.value.as_ref().unwrap();
                    assert_eq!(g.text(), value);
                    assert!(!g.elided && g.rows.len() >= 5 && large.height > normal.height);
                    let label_h = large.label.size().y;
                    let filled = if large.stacked { label_h + large.gap + g.size().y } else { label_h.max(g.size().y) };
                    assert!(large.height >= filled + 22.0 * s - 0.01);
                    let mut budget = system_tall_card_budget(true, SystemGroup::Updates);
                    let face = OsUpdateFace::measure_in_group(p, "Check for updates", width, s,
                        w::font(24.0 * s), &mut budget);
                    assert_eq!(budget, 0);
                    let mut y = 20.0;
                    let primary = column.next(&mut y, face.height, gap);
                    let compact = column.next(&mut y, large.height, gap);
                    let next = column.next(&mut y, 47.0 * s, gap);
                    assert!(primary.bottom() < compact.top() && compact.bottom() < next.top());
                    SettingsPageLayout::paint_steam_system_status(p, compact, large);
                }
            }
        }));
    }

    // SYSTEM primary OS update face, not a new action or provider.
    struct OsUpdateFace {
        left: std::sync::Arc<egui::Galley>, right: std::sync::Arc<egui::Galley>,
        pad: f32, gap: f32, bw: f32, bh: f32, height: f32, stacked: bool,
    }
    impl OsUpdateFace {
        fn measure_in_group(q: &Painter, caption: &str, width: f32, s: f32,
            font: egui::FontId, remaining: &mut u8) -> Self
        {
            // The native face already enforces 64 CSS px (or its adaptive
            // measured content height). Spend this slot, do not raise the
            // following compact status card in its place.
            let _ = take_tall_system_card(remaining);
            Self::measure(q, caption, width, s, font)
        }

        fn measure(q: &Painter, caption: &str, width: f32, s: f32, font: egui::FontId) -> Self {
            let s=primitives::sanitize_scale(s);
            let pad=steam_skin_settings::settings_field_inset(width,s);
            let inner=(width-2.0*pad).max(1.0);
            let gap=12.0*s;
            let bw=(250.0*s).min(inner);
            let stacked=inner<390.0*s;
            let left=layout_wrapped(q,t!("Software Updates"),font.clone(),steam_skin_settings::COLOR_SETTING_LABEL,
                if stacked { inner } else { (inner-bw-gap).max(1.0) },usize::MAX);
            let right=layout_wrapped(q,caption,font,Color32::PLACEHOLDER,(bw-16.0*s).max(1.0),usize::MAX);
            let bh=(right.size().y+12.0*s).max(40.0*s);
            let body=if stacked { left.size().y+gap+bh } else { left.size().y.max(bh) };
            Self {left,right,pad,gap,bw,bh,height:(body+20.0*s).max(64.0*s).max(paint::MIN_HIT_TARGET_PX),stacked}
        }
        fn regions(&self,row:Rect)->(Rect,Rect) {
            let body=if self.stacked {self.left.size().y+self.gap+self.bh}else{self.left.size().y.max(self.bh)};
            let top=row.center().y-body*0.5;
            let right=row.right()-self.pad;
            let btn=Rect::from_min_size(pos2(right-self.bw,if self.stacked {top+self.left.size().y+self.gap}else{row.center().y-self.bh*0.5}),vec2(self.bw,self.bh));
            let y=if self.stacked {top}else{row.center().y-self.left.size().y*0.5};
            let label=Rect::from_min_max(pos2(row.left()+self.pad,y),pos2(if self.stacked {right}else{btn.left()-self.gap},y+self.left.size().y));
            (label,btn)
        }
        fn paint(&self,q:&Painter,row:Rect,focus:bool,enabled:bool,s:f32)->Rect {
            let (label,btn)=self.regions(row);
            let p=q.with_clip_rect(row.intersect(q.clip_rect()));
            p.with_clip_rect(label.intersect(p.clip_rect())).galley(label.min,self.left.clone(),steam_skin_settings::COLOR_SETTING_LABEL);
            let ink=if enabled {settings_paint::paint_action_button_face(&p,btn,focus,s)}else{
                p.rect_filled(btn,paint::radius(2.0*s),Color32::from_rgb(30,33,38)); SpPalette::GREYNEUTRAL_11
            };
            p.with_clip_rect(btn.intersect(p.clip_rect())).galley(btn.center()-self.right.size()*0.5,self.right.clone(),ink);
            btn
        }
    }
    #[test]
    fn w50_os_update_primary_face_keeps_actual_full_right_face() {
        let ctx=egui::Context::default(); ui::install_fonts(&ctx);
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            for s in [1.0,1.25,1.5] { for width in [320.0,1000.0] {
                let face=OsUpdateFace::measure(ui.painter(),"Check for updates",width,s,egui::FontId::proportional(16.0*s));
                let row=Rect::from_min_size(pos2(0.0,0.0),vec2(width,face.height));
                let (a,b)=face.regions(row);
                assert!(row.contains_rect(a)&&row.contains_rect(b)&&!a.intersects(b));
                assert!(!face.left.elided&&!face.right.elided);
                if width==1000.0 { assert!((b.width()-250.0*s).abs()<0.01); }
            }}
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_system_update_face_spends_only_its_own_tall_card() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(2000.0, 1600.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for s in [1.0_f32, 1.25, 1.42, 1.5] {
                let width = 1000.0 * s;
                let gap = settings_paint::CARD_GAP * s;
                let column = RowColumn { x: 40.0, width };
                for caption in [t!("Check for updates"), t!("Checking"), "Apply"] {
                    let mut budget = system_tall_card_budget(true, SystemGroup::Updates);
                    let face = OsUpdateFace::measure_in_group(ui.painter(), caption, width, s,
                        w::font(16.0 * s), &mut budget);
                    assert_eq!(budget, 0, "the first actual primary face spends the Updates slot");
                    assert!((face.height - 64.0 * s).abs() < 0.01);
                    let status = SettingsPageLayout::layout_steam_system_status(
                        ui.painter(), "Software update status", "Unavailable", width, s);
                    let status_height = if take_tall_system_card(&mut budget) {
                        gap2_system_card_height(status.height, s, false)
                    } else { status.height };
                    assert!((status_height - 47.0 * s).abs() < 0.01);
                    assert_eq!(budget, 0);
                    let mut y = 90.0;
                    let primary = column.next(&mut y, face.height, gap);
                    let btn = face.paint(ui.painter(), primary, false, caption != t!("Checking"), s);
                    let compact = column.next(&mut y, status_height, gap);
                    SettingsPageLayout::paint_steam_system_status(ui.painter(), compact, status);
                    assert!(primary.contains_rect(btn) && !btn.intersects(compact));
                    assert!((compact.top() - primary.bottom() - gap).abs() < 0.01);
                    assert!((y - compact.bottom() - gap).abs() < 0.01);
                }
                for group in [SystemGroup::ClientPackage, SystemGroup::BetaParticipation] {
                    let mut budget = system_tall_card_budget(true, group);
                    for expected in [true, true, false] {
                        let measured = 47.0 * s;
                        assert_eq!(take_tall_system_card(&mut budget), expected);
                        if expected { assert_eq!(gap2_system_card_height(measured, s, false), 64.0 * s); }
                    }
                }
                for group in [SystemGroup::Clock, SystemGroup::Maintenance, SystemGroup::Device] {
                    assert_eq!(system_tall_card_budget(true, group), 0);
                }
                assert_eq!(system_tall_card_budget(false, SystemGroup::Updates), 0);

                // The first primary face can wrap well beyond its minimum,
                // without transferring the tall slot to the following row.
                let mut budget = system_tall_card_budget(true, SystemGroup::Updates);
                let narrow = OsUpdateFace::measure_in_group(ui.painter(),
                    "A deliberately long translated update action caption which must wrap",
                    320.0 * s, s, w::font(24.0 * s), &mut budget);
                assert!(narrow.height > 64.0 * s && !narrow.left.elided && !narrow.right.elided);
                assert_eq!(budget, 0);
                let long = SettingsPageLayout::layout_steam_system_status(ui.painter(),
                    "Software update status", "first line\nsecond line\nthird line", 320.0 * s, s);
                let height = if take_tall_system_card(&mut budget) {
                    gap2_system_card_height(long.height, s, false)
                } else { long.height };
                assert_eq!(height, long.height);
                assert!(height >= 47.0 * s);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_system_update_compact_neighbor_does_not_change_primary_focus_or_touch() {
        use dropdowns::{W21BodyActivation as A, W21BodyInput};
        use egui::{Event, Modifiers, PointerButton, Sense};
        for s in [1.0_f32, 1.25, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 700.0));
            let id = Id::unique(("bp-set-row", SYSTEM, "sys-os-update-read-retry"));
            let mut geometry = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut budget = system_tall_card_budget(true, SystemGroup::Updates);
                let column = RowColumn { x: 40.0, width: 700.0 * s };
                let face = OsUpdateFace::measure_in_group(ui.painter(), t!("Check for updates"),
                    column.width, s, w::font(16.0 * s), &mut budget);
                let mut y = 90.0;
                let row = column.next(&mut y, face.height, settings_paint::CARD_GAP * s);
                let btn = face.paint(ui.painter(), row, true, true, s);
                let status = SettingsPageLayout::layout_steam_system_status(
                    ui.painter(), "Software update status", "Unavailable", column.width, s);
                let height = if take_tall_system_card(&mut budget) {
                    gap2_system_card_height(status.height, s, false)
                } else { status.height };
                let compact = column.next(&mut y, height, settings_paint::CARD_GAP * s);
                SettingsPageLayout::paint_steam_system_status(ui.painter(), compact, status);
                geometry = Some((row, btn, compact));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let (row, button, compact) = geometry.unwrap();
            let focus = Hit { focused: true, activated: true, glow: 1.0, response: None };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let cropped = Rect::from_min_max(pos2(screen.left(), row.top() + 1.0), screen.max);
                let input = W21BodyInput { native:true, active:true, scrolling:false, direction:None,
                    clip:cropped, reveal:std::cell::Cell::new(None) };
                assert!(input.activate(ui, id, &focus, row, Some(button)) == A::None);
                assert_eq!(input.reveal.get(), Some((id, row)));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let input = W21BodyInput { native:true, active:true, scrolling:false, direction:None,
                    clip:screen, reveal:std::cell::Cell::new(None) };
                assert!(input.activate(ui, id, &focus, row, Some(button)) == A::Confirm);
                assert!(input.activate(ui, id, &focus, row, Some(button)) == A::None);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let click = |pos, pressed| Event::PointerButton {
                pos, button:PointerButton::Primary, pressed, modifiers:Modifiers::NONE
            };
            let paint = |events: Vec<Event>| {
                let mut accepted = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), events, ..Default::default() }, |ui| {
                    let response = ui.interact(row, id, Sense::click());
                    let input = W21BodyInput { native:true, active:true, scrolling:false, direction:None,
                        clip:screen, reveal:std::cell::Cell::new(None) };
                    accepted = input.pointer(ui, id, row, Some(&response), response.clicked());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                accepted
            };
            // Neither a touch on the separate compact readout nor a held
            // gesture transferred from that readout can spend the update row.
            let other = compact.center();
            let at = button.center();
            assert!(!paint(vec![Event::PointerMoved(other)]));
            assert!(!paint(vec![click(other, true)]));
            assert!(!paint(vec![Event::PointerMoved(at), click(at, false)]));
            assert!(!paint(vec![Event::PointerMoved(at)]));
            assert!(!paint(vec![click(at, true)]));
            assert!(paint(vec![click(at, false)]));
            assert!(!paint(vec![]));
        }
    }

    // The page renderer lives under bigpicture::settings, not steam_ui.
    // Exercise its exact shared helper interface without exposing it outside
    // BigPicture or replacing the controlled paint-pass readback.
    #[test]
    fn w19_settings_page_can_publish_and_revoke_exact_shared_scale_readback() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let font = settings_paint::with_text_scale(
                egui::FontId::proportional(16.0), settings_paint::text_scale_factor(125));
            assert_eq!(font.size, 20.0);
            settings_paint::publish_settings_scale_readback(ctx, Some((125, 1.0, 1.42, true)));
            assert_eq!(settings_paint::settings_scale_readback(ctx), Some((125, 1.0, 1.42, true)));
            settings_paint::publish_settings_scale_readback(ctx, None);
            assert_eq!(settings_paint::settings_scale_readback(ctx), None);
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w19_settings_large_wrapped_information_keeps_every_line_in_scroll_extent() {
        let ctx = egui::Context::default();
        let long = "first\nsecond\nthird\nfourth\nfifth\nlast visible line";
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = |pct| settings_paint::with_text_scale(
                egui::FontId::proportional(16.0), settings_paint::text_scale_factor(pct));
            let (label, large) = native_wrapped_info(ui.painter(), "Previewing text size", long, font(150), font(150), 180.0);
            let (_, normal) = native_wrapped_info(ui.painter(), "Previewing text size", long, font(100), font(100), 180.0);
            let height = SettingsPageLayout::steam_wrapped_info_row_height(label.size().y, large.size().y, 1.0);
            assert!(large.rows.len() >= 6 && large.size().y > normal.size().y);
            assert!(height > label.size().y + large.size().y);
        }));
    }


    // Check the actual emitted text mesh, not just a clipped logical label.
    #[cfg(test)]
    fn assert_hard_row_text_mesh(ctx: &egui::Context, out: &egui::FullOutput, shape: &egui::epaint::ClippedShape) {
        let egui::Shape::Text(t) = &shape.shape else { panic!("expected actual text shape"); };
        let bounds = hard_row_text_bounds(&t.galley).translate(t.pos.to_vec2());
        assert!(shape.clip_rect.contains_rect(bounds),
            "logical+mesh bounds {bounds:?} outside actual text clip {:?}", shape.clip_rect);
        let meshes = ctx.tessellate(vec![shape.clone()], out.pixels_per_point);
        let mut vertices = 0;
        for primitive in meshes {
            if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
                for vertex in &mesh.vertices {
                    vertices += 1;
                    assert!(shape.clip_rect.contains(vertex.pos),
                        "text mesh vertex {:?} outside hard lane {:?}", vertex.pos, shape.clip_rect);
                }
            }
        }
        assert!(vertices > 0, "real nonempty text produces glyph mesh");
    }

    #[test]
    fn w53_system_device_versions_keep_measured_paint_and_following_row() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            assert!(system_device_version_label(t!("OS Version", @lang lang), lang));
            assert!(system_device_version_label(t!("Kernel", @lang lang), lang));
            assert!(!system_device_version_label("Device serial", lang));
        }
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for (width, scale, text) in [(620.0, 1.0, 1.0), (285.0, 1.42, 1.0), (285.0, 1.5, 1.5)] {
            let labels = [("Kernel", "linux-arm64-"), ("操作系统版本", "设备更新版本")];
            // Lay out the full fixture before choosing its aperture. At 150%
            // the two long synthetic readbacks need a scroll extent that is
            // not a fixed 1120-pixel second origin or a fixed 2400-pixel screen.
            // Measure the very same production layout, then paint both
            // naturally consecutive rows with the original strict clip test.
            let mut measured_height = 18.0;
            let mut measure = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 2400.0))),
                ..Default::default()
            }, |ui| {
                measured_height = 18.0;
                for (label, suffix) in labels {
                    let value = format!("6.12.0-{}-FINAL-SUFFIX", suffix.repeat(20));
                    let layout = SettingsPageLayout::layout_steam_system_device_status_fields(
                        ui.painter(), label, &value, width, scale, true, Some(text));
                    let following = SettingsPageLayout::layout_steam_system_device_status_fields(
                        ui.painter(), "Aurora version", "0.1.0", width, scale, false, Some(text));
                    measured_height += layout.height + following.height + 12.0 * scale;
                }
            });
            textures.finish(&mut measure);
            let viewport_height = (measured_height + 18.0).ceil();
            assert!(viewport_height.is_finite() && viewport_height > 0.0);
            let mut evidence = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, viewport_height))),
                ..Default::default()
            }, |ui| {
                evidence.clear();
                let p = ui.painter();
                let short = SettingsPageLayout::layout_steam_system_device_status_fields(
                    p, "Kernel", "6.12.1", 620.0, 1.0, false, Some(1.0));
                let old_short = SettingsPageLayout::layout_steam_system_status_fields(
                    p, "Kernel", "6.12.1", 620.0, 1.0, false, None);
                let mut y = 18.0;
                for (label, suffix) in labels {
                    let value = format!("6.12.0-{}-FINAL-SUFFIX", suffix.repeat(20));
                    let layout = SettingsPageLayout::layout_steam_system_device_status_fields(
                        p, label, &value, width, scale, true, Some(text));
                    let row = Rect::from_min_size(pos2(20.0, y), vec2(width, layout.height));
                    let next = SettingsPageLayout::layout_steam_system_device_status_fields(
                        p, "Aurora version", "0.1.0", width, scale, false, Some(text));
                    let next_row = Rect::from_min_size(pos2(row.left(), row.bottom() + 6.0 * scale),
                        vec2(width, next.height));
                    evidence.push((value, row, next_row, layout.stacked, layout.label.size().y,
                        layout.value.as_ref().map(|g| (g.elided, g.rows.len(), g.size().y)),
                        short.stacked, short.height, old_short.height));
                    SettingsPageLayout::paint_steam_system_device_status(p, row, layout);
                    SettingsPageLayout::paint_steam_system_device_status(p, next_row, next);
                    y = next_row.bottom() + 6.0 * scale;
                }
            });
            textures.with_frame(&mut out, |_, out| {
                assert_eq!(evidence.len(), 2);
                assert!(evidence[0].2.bottom() < evidence[1].1.top());
                assert!(evidence[1].2.bottom() < viewport_height);
                for (value, row, next_row, stacked, label_h, meta, short_stacked, short_h, old_h) in &evidence {
                    let (elided, lines, height) = meta.expect("actual value galley");
                    assert!(!elided && lines > 3, "{value}");
                    let content = if *stacked { label_h + 4.0 * scale + height } else { label_h.max(height) };
                    assert!(row.height() >= content + 21.9 * scale);
                    assert!(!*short_stacked);
                    assert_eq!(short_h, old_h);
                    let shape = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text == *value => Some((shape.clip_rect, t)),
                        _ => None,
                    }).expect("complete device value painted");
                    assert!((shape.1.pos.y + height) < next_row.top());
                    assert!(shape.0.contains_rect(Rect::from_min_size(shape.1.pos, shape.1.galley.size())));
                    let emitted = out.shapes.iter().find(|s| matches!(&s.shape,
                        egui::Shape::Text(t) if t.galley.job.text == *value)).unwrap();
                    assert_hard_row_text_mesh(&ctx, out, emitted);
                    assert!(row.contains_rect(emitted.clip_rect));
                    assert!(row.height() >= steam_skin_settings::MIN_TOUCH_TARGET_PX);
                    // Both the real following label and its value must paint
                    // completely in the following row, beyond this value's bounds.
                    for caption in ["Aurora version", "0.1.0"] {
                        let following = out.shapes.iter().find(|s| next_row.contains_rect(s.clip_rect)
                            && matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == caption))
                            .expect("complete next-row face");
                        assert_hard_row_text_mesh(&ctx, out, following);
                    }
                }
            });
        }
    }

    #[test]
    fn w53_system_device_reader_offers_only_current_public_visible_focus() {
        use crate::bigpicture::focus::reader::{self, Effect, Layer, Scope};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let row = Rect::from_min_size(pos2(10.0, 20.0), vec2(280.0, 58.0));
        let clipped = Rect::from_min_max(row.min + vec2(0.0, 1.0), row.max);
        let zh = i18n::Lang::SimplifiedChinese;
        let zh_kernel = t!("Kernel", @lang zh);
        for (i, (label, value, active, clip, overlay, expected)) in [
            ("Kernel", "6.12.1", true, row, false, true),
            ("Kernel", "6.12.1", true, clipped, false, false),
            ("Kernel", "6.12.1", false, row, false, false),
            ("Device serial", "private-fixture", true, row, false, false),
            ("Kernel", "6.12.1", true, row, true, false),
            ("Kernel", "6.12.2", true, row, false, true),
            ("Kernel", "", true, row, false, false),
            (zh_kernel, "6.12.3", true, row, false, true),
        ].into_iter().enumerate() {
            let mut effect = Effect::None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                let page = Scope { owner: 1, login: 1, visit: i.saturating_sub(2) as u64 + 1, layer: Layer::Page };
                reader::begin(ctx, true);
                let lang = if value == "6.12.3" { zh } else { i18n::Lang::English };
                let id = Id::unique(("bp-status", SYSTEM, label));
                let scope = system_version_focus(Some(id), lang).then_some(page);
                reader::begin_layer(ctx, scope);
                offer_system_device_version(ctx, id, system_device_version_label(label, lang),
                    active, row, clip, label, value);
                if overlay {
                    reader::begin_layer(ctx, Some(Scope { layer: Layer::Qam, ..page }));
                }
                let visible = (active && clip.contains_rect(row)).then_some(id);
                let entered = reader::select_public(ctx, scope, Some(id), visible);
                let final_draw = reader::end(ctx, true);
                effect = if final_draw == Effect::None { entered } else { final_draw };
            });
            textures.finish(&mut out);
            if expected {
                assert_eq!(effect, Effect::Speak(format!("{label} · {value}")));
            } else {
                assert!(!matches!(effect, Effect::Speak(_) | Effect::RecoverClipped(_)));
            }
        }
    }

    #[test]
    fn w52_store_typed_existing_native_info_wraps_all_four_scales_without_losing_text() {
        let ctx=egui::Context::default();
        ui::install_fonts(&ctx);
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(),|ui| {
            for pct in [100,120,140,150] {
                let scale=settings_paint::text_scale_factor(pct);
                let font=|size| settings_paint::with_text_scale(egui::FontId::proportional(size),scale);
                let width=232.0;
                let pad=steam_skin_settings::settings_field_inset(width,1.0);
                let inner=(width-2.0*pad).max(1.0);
                for (label,value) in [
                    ("Steam account","Synthetic long description: check the currently signed-in Steam account before changing preferences."),
                    ("商店账号偏好","合成测试：修改前请检查浏览器中的当前账号，读回未核实不能假报成功。"),
                    ("Настройки магазина","Синтетический длинный текст: проверьте текущую учетную запись перед изменением параметров магазина."),
                    ("Préférences du magasin","Texte synthétique : vérifiez le compte actuellement connecté avant toute modification des préférences."),
                    ("Preferencias de la tienda","Texto sintético: comprueba la cuenta conectada antes de realizar cambios en las preferencias."),
                ] {
                    let (label_g,val_g)=native_wrapped_info(ui.painter(),label,value,font(16.0),font(15.0),inner);
                    assert_eq!(label_g.job.text,label);assert_eq!(val_g.job.text,value);
                    assert!(!label_g.elided && !val_g.elided);
                    let height=SettingsPageLayout::steam_wrapped_info_row_height(label_g.size().y,val_g.size().y,1.0);
                    let row=Rect::from_min_size(pos2(16.0,16.0),vec2(width,height));
                    let stack=label_g.size().y+6.0+val_g.size().y;
                    assert!(height>=stack+24.0);
                    let top=row.center().y-stack*0.5;
                    assert!(row.contains_rect(Rect::from_min_size(pos2(row.left()+pad,top),label_g.size())));
                    assert!(row.contains_rect(Rect::from_min_size(pos2(row.left()+pad,top+label_g.size().y+6.0),val_g.size())));
                    steam_skin_settings::paint_wrapped_settings_info(ui.painter(),row,pad,label_g,val_g,1.0);
                }
            }
        }));
    }

    #[test]
    fn w52_account_exit_review_wrap_produces_scrollable_consequences_at_large_scale() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let long = "Synthetic long account warning. Review your signed-in account, active download, and running game before you choose Sign out.";
            for (width, pct) in [(320.0, 100), (260.0, 125), (220.0, 150)] {
                let scale = settings_paint::text_scale_factor(pct);
                let inset = steam_skin_settings::settings_field_inset(width, 1.0);
                let font = settings_paint::with_text_scale(egui::FontId::proportional(16.0), scale);
                let (label, body) = native_wrapped_info(ui.painter(), "Sign out of account",
                    long, font.clone(), font, (width - inset * 2.0).max(1.0));
                assert_eq!(body.job.text, long);
                assert!(!label.elided && !body.elided && body.rows.len() > 1);
                let height = SettingsPageLayout::steam_wrapped_info_row_height(label.size().y, body.size().y, 1.0);
                let row = Rect::from_min_size(pos2(8.0, 8.0), vec2(width, height));
                let stack = label.size().y + 6.0 + body.size().y;
                assert!(height >= stack + 24.0);
                steam_skin_settings::paint_wrapped_settings_info(ui.painter(), row, inset, label, body, 1.0);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
    }

    fn notification_matrix_track(cell: Rect, scale: f32) -> Rect {
        let track = primitives::toggle_track_rect(cell,scale);
        track.translate(vec2(cell.center().x-track.center().x,0.0))
    }

    #[test]
    fn w52_native_notification_matrix_ink_uses_the_same_tail_centers_as_hit_lanes() {
        for scale in [1.0,1.25,1.42,1.5,1.725,2.07] {
            let row=Rect::from_min_size(pos2(53.25*scale,7.0),vec2(1007.0*scale,46.0*scale));
            let geom=settings_paint::notification_matrix_geometry(row,scale).unwrap();
            for cell in geom.cells {
                let track=notification_matrix_track(cell,scale);
                assert!(cell.contains_rect(track));
                assert!((track.center().x-cell.center().x).abs()<0.01);
                assert!((track.width()-38.0*scale).abs()<0.01);
                assert!((track.height()-22.0*scale).abs()<0.01);
            }
        }
    }

    #[test]
    fn w46_notification_matrix_wrapped_text_at_150_percent_does_not_cover_either_hit() {
        let ctx=egui::Context::default();
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui| {
            let width=320.0;
            let scale=1.5;
            let probe=settings_paint::notification_matrix_geometry(
                Rect::from_min_size(egui::Pos2::ZERO,vec2(width,1.0)),scale).unwrap();
            let label="Long synthetic notification about a friend's game session and a multiline localized event description";
            let note="The master sound setting must permit this independent event.";
            let font=|size| settings_paint::with_text_scale(egui::FontId::proportional(size),1.5);
            let ink=steam_skin_settings::COLOR_SETTING_LABEL;
            let title=layout_wrapped(ui.painter(),label,font(16.0),ink,probe.label.width(),usize::MAX);
            let reason=layout_wrapped(ui.painter(),note,font(12.0),ink,probe.label.width(),usize::MAX);
            assert!(title.rows.len()>1 && reason.rows.len()>1);
            let h=(title.size().y+reason.size().y+24.0*scale).max(44.0*scale);
            let rect=Rect::from_min_size(egui::Pos2::ZERO,vec2(width,h));
            let g=settings_paint::notification_matrix_geometry(rect,scale).unwrap();
            assert!(g.label.height()>=title.size().y+reason.size().y+6.0*scale);
            assert!(g.label.right()<g.cells[0].left() && g.cells[0].right()<g.cells[1].left());
            let left=g.cells[0].center(); let right=g.cells[1].center();
            assert!(g.cells[0].contains(left)&&!g.cells[1].contains(left));
            assert!(g.cells[1].contains(right)&&!g.cells[0].contains(right));
            steam_skin_settings::paint_settings_toggle_text(ui.painter(),g.label,title,Some(reason),(ink,ink),scale);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AudioContact {
        Mouse,
        Touch(egui::TouchDeviceId, egui::TouchId),
    }

    #[derive(Clone)]
    struct AudioPointerLease<T> {
        id: Id,
        state: T,
        hitbox: Rect,
        contact: AudioContact,
        last_frame: u64,
    }

    struct AudioPointerTrace {
        contact: AudioContact,
        began: bool,
        end: Option<egui::Pos2>,
    }

    fn audio_pointer_trace(
        events: &[egui::Event], prior: Option<AudioContact>, hitbox: Rect,
    ) -> Option<AudioPointerTrace> {
        use egui::{Event, PointerButton, TouchPhase};
        let native = matches!(prior, Some(AudioContact::Touch(..)))
            || events.iter().any(|e| matches!(e, Event::Touch { .. }));
        if native && prior == Some(AudioContact::Mouse) {
            return None;
        }
        let mut contact = prior;
        let mut began = false;
        let mut end = None;
        let mut primary_down = false;
        let mut primary_up = false;
        for event in events {
            match *event {
                Event::WindowFocused(false) => return None,
                Event::PointerGone if contact.is_some() && end.is_none() && !primary_up => return None,
                Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } => {
                    if !hitbox.contains(pos) {
                        return None;
                    }
                    if pressed {
                        if prior.is_some() || primary_down || primary_up {
                            return None;
                        }
                        primary_down = true;
                        if !native {
                            contact = Some(AudioContact::Mouse);
                            began = true;
                        }
                    } else {
                        if primary_up {
                            return None;
                        }
                        primary_up = true;
                        if !native {
                            if contact != Some(AudioContact::Mouse) {
                                return None;
                            }
                            end = Some(pos);
                        }
                    }
                }
                // Native Touch provides the authoritative order and identity.
                // Its accompanying PointerMoved samples are projections, not
                // evidence that a different contact owns this drag.
                Event::Touch { device_id, id, phase, pos, .. } => {
                    if !hitbox.contains(pos) || end.is_some() {
                        return None;
                    }
                    let observed = AudioContact::Touch(device_id, id);
                    match phase {
                        TouchPhase::Start if contact.is_none() => {
                            contact = Some(observed);
                            began = true;
                        }
                        TouchPhase::Move if contact == Some(observed) => {}
                        TouchPhase::End if contact == Some(observed) => end = Some(pos),
                        _ => return None,
                    }
                }
                Event::PointerMoved(pos) if !native && contact.is_some()
                    && end.is_none() && !hitbox.contains(pos) => return None,
                _ => {}
            }
        }
        // Do not accept a native end as a projected release of another contact,
        // or a projected release with no end from the leased finger.
        if native && (began != primary_down || end.is_some() != primary_up) {
            return None;
        }
        Some(AudioPointerTrace { contact: contact?, began, end })
    }

    #[allow(clippy::too_many_arguments)]
    fn audio_pointer_release<T: Clone + PartialEq>(
        slot: &mut Option<AudioPointerLease<T>>, id: Id, state: &T, hitbox: Rect,
        frame: u64, visible: bool, in_track: bool, pressed: bool, down: bool, released: bool,
        events: &[egui::Event],
    ) -> Option<egui::Pos2> {
        let prior = slot.as_ref().filter(|lease| lease.id == id && lease.state == *state
            && lease.hitbox == hitbox && frame.wrapping_sub(lease.last_frame) <= 1
            && !(pressed && lease.last_frame == frame)).map(|lease| lease.contact);
        let trace = audio_pointer_trace(events, prior, hitbox);
        if pressed && visible && in_track && let Some(trace) = trace.as_ref().filter(|p| p.began) {
            *slot = Some(AudioPointerLease {
                id, state: state.clone(), hitbox, contact: trace.contact, last_frame: frame,
            });
        }
        let lease = slot.as_mut().filter(|lease| lease.id == id)?;
        let valid = visible && in_track && trace.as_ref().is_some_and(|p| p.contact == lease.contact)
            && lease.state == *state && lease.hitbox == hitbox
            && frame.wrapping_sub(lease.last_frame) <= 1;
        if !valid || released || !down {
            *slot = None;
            return if valid && released { trace.and_then(|p| p.end) } else { None };
        }
        lease.last_frame = frame;
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn audio_rail_pointer_pick(
        ui: &Ui, id: Id, visit: (u64, u64), audio: &system::AudioSliderView,
        touch: Rect, span: Rect, allowed: bool, accessible: String,
    ) -> (Option<ChoiceChange>, bool, bool) {
        let ctx = ui.ctx();
        let viewport = ctx.viewport_id();
        let drag_id = Id::new(("w13-settings-audio-pointer", viewport));
        let lease_id = id.with(visit);
        let frame = ctx.cumulative_frame_nr();
        let response = touch.is_positive().then(|| ui.interact(
            touch, id.with("w13-audio-track"), egui::Sense::click_and_drag(),
        ));
        let pointed = response.as_ref().is_some_and(|response| response.contains_pointer());
        type Lease = AudioPointerLease<(system::AudioSliderView, Rect)>;
        let mut slot = ctx.data(|data| data.get_temp::<Lease>(drag_id));
        let (position, down, released) = ui.input(|input| {
            let pointer = &input.pointer;
            let pressed = pointer.primary_pressed();
            let down = pointer.primary_down();
            let released = pointer.primary_released();
            let in_track = pointer.interact_pos().is_some_and(|pos| touch.contains(pos))
                && (!pressed || pointed);
            let position = audio_pointer_release(&mut slot, lease_id, &(audio.clone(), span),
                touch, frame, allowed, in_track, pressed, down, released, &input.events);
            (position, down, released)
        });
        ctx.data_mut(|data| {
            if let Some(slot) = slot { data.insert_temp(drag_id, slot); }
            else { data.remove::<Lease>(drag_id); }
        });
        if let Some(response) = response {
            response.on_hover_text(accessible);
        }
        let change = if let (Some(pos), Some(pct)) = (position, audio.percent)
            && allowed && span.width() > 0.0
        {
            let desired = (((pos.x-span.left())/span.width()).clamp(0., 1.)
                * f32::from(audio.maximum)).round() as u8;
            (desired != pct).then_some(ChoiceChange::Pick(usize::from(desired)))
        } else { None };
        (change, down, released)
    }

    #[cfg(test)]
    fn audio_test_mouse_edge(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w13_audio_touch_only_commits_the_same_observed_track_on_visible_release() {
        let id = Id::new("audio-test");
        let r = Rect::from_min_size(pos2(10., 20.), vec2(130., 35.));
        let mut slot = None;
        let handle = |slot: &mut Option<AudioPointerLease<u32>>, state, frame, visible, inside, down, release| {
            let pressed = down && frame == 1;
            let p = if inside { r.center() } else { pos2(r.right() + 1.0, r.center().y) };
            let event = if pressed || release { audio_test_mouse_edge(p, pressed) }
                else { egui::Event::PointerMoved(p) };
            audio_pointer_release(slot, id, &state, r, frame, visible, inside, pressed, down,
                release, &[event]).is_some()
        };
        assert!(!handle(&mut slot, 81, 1, true, false, true, false));
        assert!(!handle(&mut slot, 81, 2, true, true, false, true)); // initial press outside
        assert!(!handle(&mut slot, 81, 1, true, true, true, false));
        assert!(!handle(&mut slot, 81, 2, true, false, true, false)); // drag out cancels
        assert!(!handle(&mut slot, 81, 3, true, true, false, true));
        assert!(!handle(&mut slot, 81, 1, true, true, true, false));
        assert!(!handle(&mut slot, 82, 2, true, true, false, true)); // hotplug/restart
        assert!(!handle(&mut slot, 81, 1, true, true, true, false));
        assert!(!handle(&mut slot, 81, 3, true, true, false, true)); // leave/reenter the page
        assert!(!handle(&mut slot, 81, 1, true, true, true, false));
        assert!(!handle(&mut slot, 81, 2, false, true, false, true)); // clipped or covered
        assert!(!handle(&mut slot, 81, 1, true, true, true, false));
        assert!(handle(&mut slot, 81, 2, true, true, false, true));
        assert!(!handle(&mut slot, 81, 3, true, true, false, true)); // exact once
    }

    // The audio Field uses a 48 CSS px rail card. Keep the inset rail
    // and the optional wrapped unavailable reason in separate vertical bands.
    fn audio_slider_layout(origin: egui::Pos2, width: f32, u: f32, reason_h: f32) -> (Rect, Rect, egui::Pos2, Rect) {
        let rail_h = (48.0 * u).max(paint::MIN_HIT_TARGET_PX);
        let left = (44.0 * u).min(width * 0.40);
        let right = (12.0 * u).min(width * 0.18);
        let reason_top = origin.y + rail_h;
        let extra = if reason_h > 0.0 { reason_h + 8.0 * u } else { 0.0 };
        let card = Rect::from_min_size(origin, vec2(width, rail_h + extra));
        let track = Rect::from_min_max(origin + vec2(left, 0.0),
            pos2(card.right() - right, reason_top));
        let icon = origin + vec2(left * 0.5, rail_h * 0.5);
        let reason = Rect::from_min_size(pos2(origin.x + right, reason_top),
            vec2((width - 2.0 * right).max(1.0), reason_h));
        (card, track, icon, reason)
    }

    #[test]
    fn w50_audio_card_measures_reason_below_the_same_inset_hit_track() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for u in [1.0, 1.25, 1.5] {
                let origin = pos2(20.0, 30.0);
                let width = 240.0;
                let (plain, track, icon, room) = audio_slider_layout(origin, width, u, 0.0);
                assert_eq!(plain.height(), (48.0 * u).max(paint::MIN_HIT_TARGET_PX));
                assert!(track.right() < plain.right() && icon.x < track.left());
                let reason = layout_wrapped(ui.painter(),
                    "A localized long unavailable reason must remain readable without covering the rail or touching another setting.",
                    egui::FontId::proportional(12.0 * u), Color32::WHITE, room.width(), usize::MAX);
                assert!(reason.rows.len() > 1);
                let (card, same_track, same_icon, reason_rect) =
                    audio_slider_layout(origin, width, u, reason.size().y);
                assert_eq!(same_track, track);
                assert_eq!(same_icon, icon);
                assert!(card.contains_rect(reason_rect) && reason_rect.top() >= track.bottom());
                assert!(card.height() > plain.height());
                assert!(!track.contains(reason_rect.center()));
                let clip = card;
                assert_eq!(super::audio_footer_steps(true, Some(50), 100, false, false, track, clip), (true, true));
                assert_eq!(super::audio_footer_steps(false, Some(50), 100, false, false, track, clip), (false, false));
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    /// Preserve the ordinary rail face for known-live audio. Mute is observed
    /// separately from permission, level, and the reason for a read-only rail.
    struct AudioRailReadout { detail: String, accessible: String }

    impl AudioRailReadout {
        fn new(audio: &system::AudioSliderView, label: &str, note: &str, lang: i18n::Lang) -> Self {
            let state = match audio.mute {
                Some(true) => i18n::tr_for_language(lang, "Muted"),
                None => i18n::tr_for_language(lang, "Mute status unavailable"),
                Some(false) => match lang {
                    i18n::Lang::English => "Not muted", i18n::Lang::French => "Son non coupé",
                    i18n::Lang::Spanish => "Sin silenciar", i18n::Lang::Russian => "Звук не отключён",
                    i18n::Lang::SimplifiedChinese => "未静音",
                },
            };
            let reason = (!audio.enabled && !note.is_empty() && note != state).then_some(note);
            let detail = [(!matches!(audio.mute, Some(false))).then_some(state), reason]
                .into_iter().flatten().collect::<Vec<_>>().join("\n");
            let level = audio.percent.map(|v| format!("{v}%"))
                .unwrap_or_else(|| i18n::tr_for_language(lang, "Audio level unavailable").to_owned());
            let mut accessible = format!("{label}: {level} · {state}");
            if let Some(reason) = reason { accessible.push_str(" · "); accessible.push_str(reason); }
            Self { detail, accessible }
        }

        fn measure(&self, p: &Painter, font: egui::FontId, ink: Color32, width: f32)
            -> Option<std::sync::Arc<egui::Galley>>
        {
            (!self.detail.is_empty()).then(|| layout_wrapped(p, &self.detail, font, ink, width, usize::MAX))
        }
    }

    fn paint_audio_rail_state(p: &Painter, icon: egui::Pos2, u: f32, ink: Color32,
        is_mic: bool, mute: Option<bool>, detail: Option<std::sync::Arc<egui::Galley>>, detail_rect: Rect)
    {
        if is_mic { paint_audio_mic(p, icon, u, ink); } else { paint_audio_speaker(p, icon, u, ink); }
        if mute == Some(true) {
            let slash = [icon + vec2(-8.0*u, 8.0*u), icon + vec2(8.0*u, -8.0*u)];
            p.line_segment(slash, egui::Stroke::new(4.5*u, Color32::from_rgb(35, 38, 46)));
            p.line_segment(slash, egui::Stroke::new(2.0*u, ink));
        }
        if let Some(detail) = detail {
            p.with_clip_rect(p.clip_rect().intersect(detail_rect)).galley(detail_rect.min, detail, ink);
        }
    }

    #[test]
    fn settings_audio_native_rail_displays_observed_mute_without_pointer_hover() {
        use i18n::Lang::{English, French, Russian, SimplifiedChinese, Spanish};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for lang in [English, SimplifiedChinese, French, Russian, Spanish] {
            for scale in [1.0, 1.5] {
                for mic in [false, true] {
                    for (mute, ready) in [(Some(true), true), (Some(false), true), (None, true), (Some(true), false)] {
                        let key = if mic { "audio-mic-gain" } else { "audio-master-volume" };
                        let _row = system::rail_fixture(&ctx, mic, Some(60), mute, ready);
                        let audio = system::audio_slider_view(&ctx, key).unwrap();
                        let reason = if !ready { i18n::tr_for_language(lang, "Checking audio devices…") } else { "" };
                        let title = if mic { "Mic" } else { "Output" };
                        let copy = AudioRailReadout::new(&audio, title, reason, lang);
                        let muted = i18n::tr_for_language(lang, "Muted");
                        let unknown = i18n::tr_for_language(lang, "Mute status unavailable");
                        assert_eq!(audio.mute, mute);
                        assert!(copy.accessible.contains("60%") && copy.accessible.contains(title));
                        assert_eq!(copy.detail.starts_with(muted), mute == Some(true));
                        assert_eq!(copy.detail.starts_with(unknown), mute.is_none());
                        if !ready { assert!(copy.detail.contains(reason) && copy.accessible.contains(reason)); }
                        for clipped in [false, true] {
                            let screen = Rect::from_min_size(pos2(0.0,0.0), vec2(420.0,480.0));
                            let mut clip = screen;
                            if clipped { clip.max.x = 138.0; }
                            let mut geometry = None;
                            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                                let p = ui.painter().with_clip_rect(clip);
                                let origin = pos2(20.0, 20.0);
                                let (_, _, _, room) = audio_slider_layout(origin, 155.0, scale, 0.0);
                                let detail = copy.measure(&p, w::font(14.0*scale), Color32::WHITE, room.width());
                                let (card, track, icon, rect) = audio_slider_layout(origin, 155.0, scale,
                                    detail.as_ref().map_or(0.0, |g| g.size().y));
                                assert!(rect.top() >= track.bottom() && card.contains_rect(rect));
                                assert!(detail.as_ref().is_none_or(|g| !g.elided));
                                paint_audio_rail_state(&p, icon, scale, Color32::WHITE, mic, audio.mute, detail, rect);
                                geometry = Some((icon, rect));
                            });
                            textures.finish(&mut out);
                            let (icon, rect) = geometry.unwrap();
                            let slash = [icon + vec2(-8.0*scale, 8.0*scale), icon + vec2(8.0*scale,-8.0*scale)];
                            assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape,
                                egui::Shape::LineSegment { points, .. } if *points == slash)), mute == Some(true));
                            let visible = out.shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Text(t) if t.galley.text() == copy.detail =>
                                    Some((shape.clip_rect, t.pos)),
                                _ => None,
                            });
                            if copy.detail.is_empty() { assert!(visible.is_none()); }
                            else {
                                let (draw_clip, pos) = visible.expect("localized readout was actually painted without hover");
                                assert_eq!(pos, rect.min);
                                assert!(clip.contains_rect(draw_clip) && rect.contains_rect(draw_clip));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn settings_audio_native_rail_mute_refresh_does_not_optimistically_unmute() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = "audio-master-volume";
        let id = Id::unique(("bp-set-row", AUDIO, key));
        let rect = Rect::from_min_size(pos2(2.0,2.0), vec2(210.0,44.0));
        let mut slot = None;
        let witness = |mute| {
            let _ = system::rail_fixture(&ctx, false, Some(60), mute, true);
            system::audio_slider_view(&ctx, key).unwrap()
        };
        let before = witness(Some(false));
        let muted = witness(Some(true));
        assert_eq!(before.target, muted.target);
        assert_eq!(before.percent, muted.percent);
        assert!(muted.enabled);
        assert!(audio_pointer_release(&mut slot, id, &before, rect, 1, true, true, true, true,
            false, &[audio_test_mouse_edge(rect.center(), true)]).is_none());
        assert!(audio_pointer_release(&mut slot, id, &muted, rect, 2, true, true, false, true,
            false, &[]).is_none());
        assert!(audio_pointer_release(&mut slot, id, &before, rect, 3, true, true, false, false,
            true, &[audio_test_mouse_edge(rect.center(), false)]).is_none());
        let _ = witness(Some(true));
        for key_edge in [false, true] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let body = dropdowns::W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                    clip: rect, reveal: std::cell::Cell::new(None) };
                let hit = Hit { focused: true, activated: false, glow: 1.0, response: None };
                assert_eq!(body.step(ui, id, &hit, rect, Some(rect), key_edge.then_some(1)), key_edge.then_some(1));
            });
            textures.finish(&mut out);
            assert_eq!(system::audio_slider_view(&ctx, key).unwrap(), muted, "focus/step is not a readback");
        }
        // A subsequent same-target gain observation must not infer an unmute.
        let _ = system::rail_fixture(&ctx, false, Some(65), Some(true), true);
        let refreshed = system::audio_slider_view(&ctx, key).unwrap();
        assert_eq!((refreshed.percent, refreshed.mute), (Some(65), Some(true)));
        let unknown = witness(None);
        assert!(!unknown.enabled && unknown.mute.is_none());
    }

    #[test]
    fn w53_m35g_native_audio_retires_coalesced_lane_exit_until_fresh_press() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        const CHILD: &str = "AURORA_W53_M35G_AUDIO_RAIL_FIXTURE";
        const DONE: &str = "w53-m35g-audio-rail-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread.name().unwrap(), "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("RUST_MIN_STACK", "8388608").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("isolated profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        app.prefs.bigpicture_instant_menus = true;
        let mut now = 1.0;
        for (scale, dpr, lang) in [(1.0, 1.25, i18n::Lang::English),
            (1.5, 1.42, i18n::Lang::SimplifiedChinese)]
        {
            i18n::set_language(lang);
            ctx.set_pixels_per_point(dpr);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(388.0, 220.0));
            let area = Rect::from_min_max(pos2(70.0, 18.0), pos2(376.0, 206.0));
            for mic in [false, true] {
                for native_touch in [false, true] {
                    let key = if mic { "audio-mic-gain" } else { "audio-master-volume" };
                    let row = Id::unique(("bp-set-row", AUDIO, key));
                    let mut bp = BigPicture::default();
                    bp.open_settings_at(AUDIO, now);
                    apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                    bp.sync_skin_with_ctx(&ctx);
                    let mut frame = |events, covered: bool, available: bool, revisit: bool, mute: bool| {
                        now += 1.0 / 60.0;
                        if revisit {
                            bp.open_settings_at(DISPLAY, now - 0.001);
                            bp.open_settings_at(AUDIO, now);
                        }
                        let mut result = (None, None, false, false);
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                            focused: true, time: Some(now), events, ..Default::default() }, |ui| {
                            let mut actions = Vec::new();
                            let mut f = Frame { app: &mut app, actions: &mut actions,
                                t: ui::Theme::default(), s: scale, view: screen, pad: 24.0,
                                now, x: false, y: false, lt: false, rt: false, lb: false, rb: false,
                                start: false, stick_scroll: 0.0 };
                            bp.focus.begin(ui, None, false);
                            let fixture = system::rail_fixture(ui.ctx(), mic,
                                available.then_some(60), Some(mute), available);
                            let render = SettingsRowPass {
                                area, rows_top: area.top(), x: area.left(), width: area.width(),
                                header_scrolls: false, reduced_motion: true, steam_skin: true,
                                steam_launcher: true, launcher_page_scale: Some(scale), reference: None,
                                gap_style: None, gap_group: None, gap2: false, gap2_system: false,
                                gap7_screen: false, gap8_downloads: false, gap1b_cards: false,
                                gap19_security: false, download_unit: None, controller_inventory: false,
                                visible_controller_cards: 0, gap18_inventory: false, gap18_advanced: false,
                                security_grouped: false, security_more_open: false, security_more_id: Id::NULL,
                                skin_overlay: covered, dir: None,
                            };
                            let body = dropdowns::W21BodyInput { native: true, active: !covered,
                                scrolling: false, direction: None, clip: area.intersect(ui.clip_rect()),
                                reveal: std::cell::Cell::new(None) };
                            let painted = render.render(&mut bp, ui, &mut f, vec![fixture], &body);
                            let stamp = ui.ctx().data(|data| data.get_temp::<super::SettingsAudioFooterStamp>(
                                super::settings_audio_footer_key(row)));
                            let (pick, other_step) = match painted.picked_step {
                                Some((_, ChoiceChange::Pick(value))) => (Some(value), false),
                                None => (None, false),
                                _ => (None, true),
                            };
                            // Observe the real submitted choice, never dispatch any audio write.
                            result = (pick, stamp, painted.picked.is_some() || other_step, !f.actions.is_empty());
                            let rail = nav_id(AUDIO);
                            bp.focus.end(&[rail], rail);
                        });
                        textures.finish(&mut out);
                        assert!(!result.2 && !result.3);
                        result
                    };
                    let touch = |id, phase, pos| Event::Touch {
                        device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
                    };
                    let press = |pos| {
                        let mut events = vec![Event::PointerMoved(pos), audio_test_mouse_edge(pos, true)];
                        if native_touch { events.push(touch(1, TouchPhase::Start, pos)); }
                        events
                    };
                    let finish = |pos| {
                        let mut events = vec![audio_test_mouse_edge(pos, false)];
                        if native_touch {
                            events.extend([touch(1, TouchPhase::End, pos), Event::PointerGone]);
                        }
                        events
                    };
                    let move_to = |pos| if native_touch {
                        vec![Event::PointerMoved(pos), touch(1, TouchPhase::Move, pos)]
                    } else { vec![Event::PointerMoved(pos)] };
                    frame(Vec::new(), false, true, false, false);
                    let stamp = frame(Vec::new(), false, true, false, false).1.expect("actual Audio rail");
                    assert!(stamp.clip.contains_rect(stamp.track));
                    let u = steam_settings_control_scale(scale, true);
                    let span = primitives::compute_sp_slider_geometry(stamp.track, 0.6, u).track;
                    assert!(stamp.track.contains_rect(span) && stamp.track.width() > span.width());
                    let inside = span.center();
                    let outside = pos2(stamp.track.right() + 3.0, inside.y);
                    let low = pos2(span.left(), inside.y);
                    let high = pos2(span.right(), inside.y);
                    for reason in 0..7 {
                        assert_eq!(frame(press(inside), false, true, false, false).0, None);
                        match reason {
                            0 => {
                                // Only the touch batch deliberately omits the outside
                                // projected mouse point; the native contact must win.
                                let events = if native_touch {
                                    vec![touch(1, TouchPhase::Move, outside), Event::PointerMoved(inside),
                                        touch(1, TouchPhase::Move, inside)]
                                } else {
                                    vec![Event::PointerMoved(outside), Event::PointerMoved(inside)]
                                };
                                assert_eq!(frame(events, false, true, false, false).0, None);
                            }
                            1 => {
                                assert_eq!(frame(move_to(outside), false, true, false, false).0, None);
                                assert_eq!(frame(move_to(inside), false, true, false, false).0, None);
                            }
                            2 => { frame(Vec::new(), true, true, false, false); }
                            3 => { frame(Vec::new(), false, false, false, false); }
                            4 => { frame(Vec::new(), false, true, true, false); }
                            5 => { frame(Vec::new(), false, true, false, true); }
                            _ => {
                                let events = if native_touch {
                                    vec![touch(2, TouchPhase::Move, inside)]
                                } else { vec![Event::PointerGone] };
                                frame(events, false, true, false, false);
                            }
                        }
                        assert_eq!(frame(finish(high), false, true, false, false).0, None,
                            "retired gesture {reason}, mic={mic}, touch={native_touch}, scale={scale}");
                    }
                    for (end, expected) in [(low, 0), (high, 100)] {
                        assert_eq!(frame(press(inside), false, true, false, false).0, None);
                        assert_eq!(frame(move_to(end), false, true, false, false).0, None);
                        assert_eq!(frame(finish(end), false, true, false, false).0, Some(expected));
                        assert_eq!(frame(Vec::new(), false, true, false, false).0, None);
                    }
                }
            }
        }
        println!("{DONE}");
    }


    fn paint_audio_mic(p: &egui::Painter, c: egui::Pos2, u: f32, ink: Color32) {
        let stroke = egui::Stroke::new(1.5 * u, ink);
        p.rect_filled(Rect::from_center_size(c - vec2(0., 3.*u), vec2(6.*u, 12.*u)), paint::radius(3.*u), ink);
        p.add(egui::Shape::line(vec![c + vec2(-6.*u, -2.*u), c + vec2(-6.*u, 2.*u), c + vec2(-3.5*u, 6.*u),
            c + vec2(3.5*u, 6.*u), c + vec2(6.*u, 2.*u), c + vec2(6.*u, -2.*u)], stroke));
        p.line_segment([c + vec2(0., 6.*u), c + vec2(0., 10.*u)], stroke);
    }

    fn paint_audio_speaker(p: &egui::Painter, c: egui::Pos2, u: f32, ink: Color32) {
        p.add(egui::Shape::convex_polygon(vec![
            c + vec2(-8.*u,-3.5*u), c + vec2(-4.*u,-3.5*u), c + vec2(1.*u,-8.*u),
            c + vec2(1.*u,8.*u), c + vec2(-4.*u,3.5*u), c + vec2(-8.*u,3.5*u),
        ], ink, egui::Stroke::NONE));
        let stroke = egui::Stroke::new(1.5*u, ink);
        p.add(egui::Shape::line(vec![c + vec2(4.*u,-4.*u), c + vec2(6.*u,0.), c + vec2(4.*u,4.*u)], stroke));
        p.add(egui::Shape::line(vec![c + vec2(7.*u,-7.*u), c + vec2(10.*u,0.), c + vec2(7.*u,7.*u)], stroke));
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    use crate::bigpicture::system::net_diag::{WifiNetwork, WifiSecurity};

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    const INTERNET_AP_PREFIX: &str = "net-wifi-ap-";

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct InternetPeer {
        security: WifiSecurity,
        strength: settings_paint::PeerSignal,
        connected: bool,
        band_label: Option<&'static str>,
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn valid_internet_bssid(bssid: &str) -> bool {
        crate::bigpicture::system::bluez_manager::is_valid_mac(bssid)
            && bssid != "00:00:00:00:00:00"
            && u8::from_str_radix(&bssid[..2], 16).is_ok_and(|first| first & 1 == 0)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn internet_peer(
        key: &str,
        scan: &[WifiNetwork],
        scan_current: bool,
        association_current: bool,
        checked: bool,
        band_current: bool,
    ) -> Option<InternetPeer> {
        if !scan_current {
            return None;
        }
        let (index, bssid) = key.strip_prefix(INTERNET_AP_PREFIX)?.split_once('-')?;
        let index = index.parse::<usize>().ok()?;
        if !valid_internet_bssid(bssid) {
            return None;
        }
        let net = scan.get(index).filter(|net| net.bssid == bssid)?;
        // Same name is not identity, and an ambiguous or reordered key may not
        // borrow another row's badges (or acquire an actionable row).
        if scan.iter().enumerate().any(|(i, other)| {
            i != index && other.bssid.eq_ignore_ascii_case(bssid)
        }) {
            return None;
        }
        let connected = association_current && checked && net.in_use
            && !scan.iter().enumerate().any(|(i, other)| i != index && other.in_use);
        // Only another distinct, unambiguous, valid AP with exactly the same
        // raw SSID makes this presentation ambiguous. Read this row's own
        // current band, never a sibling's or an earlier scan's value.
        let duplicate_name = band_current && association_current && !net.ssid.is_empty() && scan.iter().enumerate().any(|(i, other)| {
            i != index && other.ssid == net.ssid && valid_internet_bssid(&other.bssid)
                && !other.bssid.eq_ignore_ascii_case(bssid)
                && !scan.iter().enumerate().any(|(j, candidate)|
                    j != i && candidate.bssid.eq_ignore_ascii_case(&other.bssid))
        });
        let band = net.band.clone().label();
        Some(InternetPeer {
            security: net.security,
            strength: settings_paint::PeerSignal::from_scan_percent(net.signal),
            connected,
            band_label: (duplicate_name && !band.is_empty()).then_some(band),
        })
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn internet_peer_scale(width: f32, preferred: f32) -> f32 {
        // Compress only the icon rail under narrow panes. Keep accessible text
        // at the existing text scale and let the measured row grow as it wraps.
        preferred.min(width.max(0.0) / 144.0)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn internet_peer_label<'a>(label: &'a str, peer: Option<InternetPeer>) -> std::borrow::Cow<'a,str> {
        match peer.and_then(|p|p.band_label) {
            Some(band) => std::borrow::Cow::Owned(format!("{label}\n{band}")),
            None => std::borrow::Cow::Borrowed(label),
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn internet_peer_text_room(width:f32,u:f32,peer:Option<InternetPeer>)->(f32,f32,f32) {
        let inset=12.0*u;
        let reserve=peer.map_or(0.0,|p|if p.security==WifiSecurity::Open{24.0*u}else{56.0*u});
        let check_slot=if peer.is_some_and(|p|p.connected){24.0*u}else{0.0};
        (inset,check_slot,(width-3.0*inset-reserve-check_slot).max(1.0))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn internet_peer_text(
        p:&egui::Painter, label:&str, peer:Option<InternetPeer>, font:egui::FontId, ink:Color32, room:f32,
    )->std::sync::Arc<egui::Galley>{
        // A separate measured line keeps the original SSID intact and lets
        // normal row sizing grow, even in the accessible/narrow layout.
        let mut job = egui::text::LayoutJob::simple(internet_peer_label(label,peer).into_owned(),
            font, ink, room.max(1.0));
        job.wrap.max_rows = usize::MAX;
        hard_row_text_layout(p, job, room)
    }

    #[cfg(test)]
    mod internet_peer_tests {
        use super::*;

        fn ap(bssid: &str, security: WifiSecurity, signal: Option<u8>, in_use: bool) -> WifiNetwork {
            WifiNetwork {
                ssid: "Synthetic identical name".into(),
                bssid: bssid.into(),
                signal,
                band: Default::default(),
                security,
                in_use,
                saved: false,
                saved_uuid: None,
            }
        }

        #[test]
        fn w47_internet_peer_keeps_identity_and_independent_readbacks() {
            use settings_paint::PeerSignal;
            let secure = ap("02:00:00:00:00:01", WifiSecurity::Wpa3, Some(0), true);
            let open = ap("02:00:00:00:00:02", WifiSecurity::Open, None, false);
            let mut scan = vec![secure.clone(), open.clone()];
            let a = "net-wifi-ap-0-02:00:00:00:00:01";
            let b = "net-wifi-ap-1-02:00:00:00:00:02";
            assert_eq!(internet_peer(a, &scan, true, true, true, true), Some(InternetPeer {
                security: WifiSecurity::Wpa3, strength: PeerSignal::Zero, connected: true, band_label: None,
            }));
            assert_eq!(internet_peer(b, &scan, true, true, false, true), Some(InternetPeer {
                security: WifiSecurity::Open, strength: PeerSignal::Unknown, connected: false, band_label: None,
            }));
            assert!(!internet_peer(a, &scan, true, false, true, false).unwrap().connected);
            assert_eq!(internet_peer(a, &scan, false, true, true, false), None);
            scan.swap(0, 1);
            assert_eq!(internet_peer(a, &scan, true, true, true, true), None);
            scan.swap(0, 1);
            scan[1].in_use = true;
            assert!(!internet_peer(a, &scan, true, true, true, true).unwrap().connected);
            scan[1] = secure;
            assert_eq!(internet_peer(a, &scan, true, true, true, true), None);
        }

        #[test]
        fn m35c_internet_duplicate_ssid_band_is_owned_by_exact_current_row() {
            use crate::bigpicture::system::net_diag::WifiBand;
            let mut a=ap("02:00:00:00:00:01",WifiSecurity::Wpa2,Some(42),false);
            a.band=WifiBand::Ghz24;
            let mut b=ap("02:00:00:00:00:02",WifiSecurity::Wpa2,Some(66),true);
            b.band=WifiBand::Ghz5;
            let mut scan=vec![a.clone(),b.clone()];
            let key_a="net-wifi-ap-0-02:00:00:00:00:01";
            let key_b="net-wifi-ap-1-02:00:00:00:00:02";
            let left=internet_peer(key_a,&scan,true,true,false,true).unwrap();
            let right=internet_peer(key_b,&scan,true,true,true,true).unwrap();
            assert_eq!(left.strength,right.strength);
            assert_eq!(left.security,right.security);
            assert!(!left.connected && right.connected);
            assert_eq!(left.band_label,Some("2.4 GHz"));
            assert_eq!(right.band_label,Some("5 GHz"));
            assert_eq!(internet_peer_label(&a.ssid,Some(left)),format!("{}\n2.4 GHz",a.ssid));
            assert_eq!(internet_peer_label(&b.ssid,Some(right)),format!("{}\n5 GHz",b.ssid));

            // Move indices: stale key cannot borrow another row's band;
            // freshly issued exact key keeps the original AP identity.
            scan.swap(0,1);
            assert!(internet_peer(key_a,&scan,true,true,false,true).is_none());
            assert!(internet_peer(key_b,&scan,true,true,true,true).is_none());
            let moved_a="net-wifi-ap-1-02:00:00:00:00:01";
            let moved_b="net-wifi-ap-0-02:00:00:00:00:02";
            assert_eq!(internet_peer(moved_a,&scan,true,true,false,true).unwrap().band_label,Some("2.4 GHz"));
            assert_eq!(internet_peer(moved_b,&scan,true,true,true,true).unwrap().band_label,Some("5 GHz"));
            scan[1].band=WifiBand::Ghz6;
            assert_eq!(internet_peer(moved_a,&scan,true,true,false,true).unwrap().band_label,Some("6 GHz"));
            scan[1].band=WifiBand::Unknown;
            assert_eq!(internet_peer(moved_a,&scan,true,true,false,true).unwrap().band_label,None);
            assert_eq!(internet_peer(moved_b,&scan,true,true,true,true).unwrap().band_label,Some("5 GHz"));
            assert_eq!(internet_peer(moved_b,&scan,true,true,true,false).unwrap().band_label,None);
            assert_eq!(internet_peer(moved_b,&scan,true,false,true,true).unwrap().band_label,None);
            assert!(internet_peer(moved_b,&scan,false,true,true,true).is_none());

            // Same BSSID duplicate is ambiguous. No sibling can donate a
            // frequency, and a distinct sole AP has no extra annotation.
            scan[1]=b.clone();
            assert!(internet_peer(moved_b,&scan,true,true,true,true).is_none());
            scan[1]=a.clone();
            scan.push(a.clone());
            assert!(internet_peer(moved_a,&scan,true,true,false,true).is_none());
            assert_eq!(internet_peer(moved_b,&scan,true,true,true,true).unwrap().band_label,None);
            let sole=[b.clone()];
            let only=internet_peer(moved_b,&sole,true,true,true,true).unwrap();
            assert_eq!(only.band_label,None);
            assert_eq!(internet_peer_label(&b.ssid,Some(only)),b.ssid.as_str());
            let mut different=a.clone();different.ssid.push(' ');
            assert_eq!(internet_peer(moved_b,&[b.clone(),different],true,true,true,true).unwrap().band_label,None);
            let mut invalid=a;invalid.bssid="01:00:00:00:00:01".into();
            assert_eq!(internet_peer(moved_b,&[b,invalid],true,true,true,true).unwrap().band_label,None);
        }

        #[test]
        fn m35c_internet_band_uses_measured_text_lane_at_accessible_scale() {
            use crate::bigpicture::system::net_diag::WifiBand;
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,1080.0));
            for name in ["Synthetic very long wireless network name for narrow rail","Synthetic tailWordWithoutAnyOrdinaryBreaksAcrossTheHardLane","\u{5408}\u{6210}\u{957f}\u{65e0}\u{7ebf}\u{7f51}\u{7edc}\u{540d}\u{79f0}\u{4ec5}\u{7528}\u{4e8e}\u{6d4b}\u{8bd5}"] {
                let mut a=ap("02:00:00:00:00:01",WifiSecurity::Wpa2,Some(42),true);
                a.ssid=name.into();a.band=WifiBand::Ghz24;
                let mut b=ap("02:00:00:00:00:02",WifiSecurity::Wpa2,Some(66),false);
                b.ssid=name.into();b.band=WifiBand::Ghz5;
                let peer=internet_peer("net-wifi-ap-0-02:00:00:00:00:01",&[a,b],true,true,true,true).unwrap();
                for scale in [1.0_f32,1.42,1.5] {
                    for text_factor in [1.0_f32,1.5] {
                        for width in [240.0_f32,420.0] {
                            let u=internet_peer_scale(width,scale);
                            let (inset,check,room)=internet_peer_text_room(width,u,Some(peer));
                            let mut observed=None;
                            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                                let p=ui.painter();
                                let font=w::font(16.0*scale*text_factor);
                                let g=internet_peer_text(p,name,Some(peer),font.clone(),Color32::WHITE,room);
                                let plain=internet_peer_text(p,name,None,font,Color32::WHITE,room);
                                let height=(hard_row_text_bounds(&g).height()+18.0*scale).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                                let row=Rect::from_min_size(pos2(4.0,4.0),vec2(width,height));
                                let text_left=row.left()+inset+check;
                                let clip=Rect::from_min_size(pos2(text_left,row.top()),vec2(room,row.height()));
                                let origin=hard_row_text_origin(&g,clip,false);
                                p.with_clip_rect(clip.intersect(p.clip_rect())).galley(origin,g.clone(),Color32::WHITE);
                                observed=Some((g.job.text.clone(),g.elided,g.size(),plain.size(),clip,row,
                                    g.rect.translate(origin.to_vec2())));
                            });
                            textures.with_frame(&mut out, |_, out| {
                                let (text,elided,measured,plain,clip,row,bounds)=observed.unwrap();
                                assert_eq!(text,format!("{name}\n2.4 GHz"));
                                assert!(!elided && measured.y>plain.y);
                                assert!(row.contains_rect(clip) && clip.expand(0.1).contains_rect(bounds));
                                assert!(clip.contains_rect(bounds), "hard logical bounds: {name} scale={scale} text={text_factor} width={width}");
                                // Right edge of text stays clear of the reserved
                                // lock/signal rail; the left check is untouched.
                                assert!(clip.right() <= row.right()-56.0*u);
                                assert!(clip.left() >= row.left()+24.0*u);
                                assert!(row.height() >= steam_skin_settings::MIN_TOUCH_TARGET_PX);
                                let emitted = out.shapes.iter().find(|s| matches!(&s.shape,
                                    egui::Shape::Text(t) if t.galley.job.text == text)).expect("actual complete network caption");
                                assert_eq!(emitted.clip_rect, clip);
                                assert_hard_row_text_mesh(&ctx, out, emitted);
                            });
                        }
                    }
                }
            }
        }

        #[test]
        fn m40i_network_name_keeps_horizontal_ink_inside_a_scrolled_text_lane() {
            use crate::bigpicture::system::net_diag::WifiBand;
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut a = ap("02:00:00:00:00:01", WifiSecurity::Wpa2, Some(42), true);
            a.ssid = "Synthetic tailWordWithoutAnyOrdinaryBreaksAcrossTheHardLane".into();
            a.band = WifiBand::Ghz24;
            let mut b = ap("02:00:00:00:00:02", WifiSecurity::Wpa2, Some(66), false);
            b.ssid = a.ssid.clone();
            b.band = WifiBand::Ghz5;
            let name = a.ssid.clone();
            let peer = internet_peer("net-wifi-ap-0-02:00:00:00:00:01", &[a,b],
                true, true, true, true).unwrap();
            let width = 240.0;
            let scale = 1.5;
            let u = internet_peer_scale(width, scale);
            let (inset, check, room) = internet_peer_text_room(width, u, Some(peer));
            // A long name at large text scale can exceed the viewport. Full ink
            // belongs to the row, while its on-screen clip must follow the parent.
            let viewport = Rect::from_min_size(pos2(4.375, 4.625), vec2(width, 160.0));
            for dpr in [0.875_f32, 1.0, 1.42, 1.5, 2.0] {
                for progress in [0.0, 0.5, 1.0] {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0))),
                        ..Default::default()
                    };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
                    let mut observed = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let p = ui.painter().with_clip_rect(viewport);
                        let galley = internet_peer_text(&p, &name, Some(peer),
                            w::font(16.0 * scale * 1.5), Color32::WHITE, room);
                        let height = hard_row_text_bounds(&galley).height() + 18.0 * scale;
                        assert!(height > viewport.height() && !galley.elided);
                        let top = viewport.top() - progress * (height - viewport.height());
                        let lane = Rect::from_min_size(pos2(viewport.left() + inset + check, top),
                            vec2(room, height));
                        let origin = hard_row_text_origin(&galley, lane, false);
                        p.with_clip_rect(lane.intersect(p.clip_rect())).galley(origin, galley, Color32::WHITE);
                        observed = Some(lane);
                    });
                    textures.with_frame(&mut out, |_, out| {
                        let lane = observed.unwrap();
                        assert_eq!(out.pixels_per_point, dpr);
                        let caption = format!("{name}\n2.4 GHz");
                        let shape = out.shapes.iter().find(|s| matches!(&s.shape,
                            egui::Shape::Text(t) if t.galley.job.text == caption)).expect("painted band");
                        assert_eq!(shape.clip_rect, lane.intersect(viewport));
                        assert!(shape.clip_rect.height() >= viewport.height() - 0.001);
                        assert!(shape.clip_rect.left() >= viewport.left() + check);
                        assert!(shape.clip_rect.right() <= viewport.right() - 56.0 * u);
                        let egui::Shape::Text(t) = &shape.shape else { unreachable!() };
                        assert!(lane.contains_rect(hard_row_text_bounds(&t.galley).translate(t.pos.to_vec2())));
                        let mut visible = false;
                        for primitive in ctx.tessellate(vec![shape.clone()], dpr) {
                            assert_eq!(primitive.clip_rect, shape.clip_rect);
                            if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
                                for vertex in &mesh.vertices {
                                    assert!(vertex.pos.x >= lane.left() && vertex.pos.x <= lane.right());
                                    visible |= shape.clip_rect.contains(vertex.pos);
                                }
                            }
                        }
                        assert!(visible, "the viewport must contain caption ink");
                    });
                }
            }
        }

        #[test]
        fn w47_internet_peer_distinguishes_unknown_security_and_fits_a_narrow_rail() {
            let scan = [ap("02:00:00:00:00:01", WifiSecurity::Unknown, Some(101), false)];
            assert_eq!(
                internet_peer("net-wifi-ap-0-02:00:00:00:00:01", &scan, true, false, false, false),
                Some(InternetPeer { security: WifiSecurity::Unknown,
                    strength: settings_paint::PeerSignal::Unknown, connected: false, band_label: None }),
            );
            assert_eq!(internet_peer_scale(1400.0, 1.42), 1.42);
            let width = 118.0;
            let u = internet_peer_scale(width, 2.0);
            // Left check + both right-hand slots still leave a text lane.
            assert!(width - (3.0 * 12.0 + 24.0 + 56.0) * u > 0.0);
        }
    }

    fn calibrated_native_field_height(label_h: f32, note_h: f32, has_note: bool,
        control_scale: f32, gap2: bool) -> f32 {
        let compact_css = if gap2 { 46.5 } else { 46.0 };
        let min_h = (if has_note { 64.0 } else { compact_css } * control_scale)
            .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
        let content_h = if has_note {
            label_h + 3.0 * control_scale + note_h + 18.0 * control_scale
        } else {
            label_h + 18.0 * control_scale
        };
        content_h.max(min_h)
    }

    // The existing private Quick Chat field stays untouched. Only a real
    // download-cap value that cannot fit that exact single-line inner lane
    // gets a separate measured value field, with the same field-only hit.
    fn download_cap_compact_fits(p:&egui::Painter,row:Rect,scale:f32,value:&str,font:egui::FontId)->bool{
        let Some(geometry)=quick_chat_host::field_geometry(row,scale) else{return false;};
        let inner=geometry.field.shrink2(vec2(12.0*scale,4.0*scale));
        let exact=p.layout_no_wrap(value.to_owned(),font,SpPalette::HIGH_EMPHASIS);
        inner.is_positive() && exact.size().x<=inner.width() && exact.size().y<=inner.height()
    }

    struct DownloadCapExactField {
        label:std::sync::Arc<egui::Galley>,value:std::sync::Arc<egui::Galley>,
        inset:f32,pad:f32,vertical:f32,gap:f32,field_height:f32,height:f32,
    }
    impl DownloadCapExactField {
        fn measure(p:&egui::Painter,width:f32,scale:f32,label:&str,value:&str,font:egui::FontId)->Self{
            let u=primitives::sanitize_scale(scale);
            let inset=(12.0*u).min(width.max(0.0)*0.08);
            let field_width=(width-2.0*inset).max(1.0);
            let pad=(12.0*u).min(field_width*0.1);
            let ink=SpPalette::HIGH_EMPHASIS;
            let wrap=|text:&str,room:f32| {
                let mut job=egui::text::LayoutJob::simple(text.to_owned(),font.clone(),ink,room.max(1.0));
                job.wrap.break_anywhere=true;
                job.wrap.max_rows=usize::MAX;
                p.layout_job(job)
            };
            let label=wrap(label,field_width);
            let value=wrap(value,field_width-2.0*pad);
            let vertical=4.0*u;
            let gap=8.0*u;
            let field_height=(40.0*u).max(value.size().y+2.0*vertical).max(paint::MIN_HIT_TARGET_PX);
            let height=2.0*inset+label.size().y+gap+field_height;
            Self{label,value,inset,pad,vertical,gap,field_height,height}
        }
        fn field(&self,row:Rect)->Rect {
            Rect::from_min_size(pos2(row.left()+self.inset,row.top()+self.inset+self.label.size().y+self.gap),
                vec2((row.width()-2.0*self.inset).max(1.0),self.field_height))
        }
        fn paint(&self,p:&egui::Painter,row:Rect,clip:Rect,focused:bool,scale:f32)->Rect {
            let field=self.field(row);
            let ink=SpPalette::HIGH_EMPHASIS;
            let p=p.with_clip_rect(row.intersect(clip));
            p.galley(pos2(row.left()+self.inset,row.top()+self.inset),self.label.clone(),ink);
            let p=p.with_clip_rect(field.intersect(p.clip_rect()));
            p.rect_filled(field,paint::radius(2.0*scale),
                if focused {Color32::from_rgb(64,68,76)}else{Color32::from_rgb(14,20,27)});
            let inner=field.shrink2(vec2(self.pad,self.vertical));
            if inner.is_positive() {
                p.with_clip_rect(inner.intersect(p.clip_rect())).galley(
                    pos2(inner.left(),inner.center().y-self.value.size().y*0.5),self.value.clone(),ink);
            }
            field
        }
    }

    fn wide_email_reason<'a>(visible_scope:bool,enabled:bool,value:Option<bool>,
        passive:Option<&'a str>,note:&'a str)->Option<&'a str>{
        if !visible_scope{return None;}
        passive.or_else(||((!enabled||value.is_none())&&!note.is_empty()).then_some(note))
    }

    // An indeterminate value has no action and must not look like a
    // confirmed unchecked preference. Retain the ordinary checkbox paint
    // for Some(true/false), and a distinct neutral dash only for None.
    fn paint_wide_optional_email(p:&egui::Painter,rect:Rect,clip:Rect,value:Option<bool>,enabled:bool,scale:f32){
        let p=p.with_clip_rect(rect.intersect(clip));
        settings_paint::paint_account_notification_checkbox(&p,rect,value.unwrap_or(false),
            enabled&&value.is_some(),scale);
        if value.is_none() && rect.is_positive() {
            let half=(5.0*scale).min(rect.width()*0.18).min(rect.height()*0.18);
            let center=rect.center();
            p.line_segment([center-vec2(half,0.0),center+vec2(half,0.0)],
                egui::Stroke::new((2.0*scale).max(1.0),SpPalette::GREYNEUTRAL_10));
        }
    }

    #[cfg(test)]
    #[test]
    fn m35g_download_cap_exact_unit_readout_uses_measured_field_without_clipping(){
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1600.0,900.0));
        let mut narrow_fallback=false;
        let mut wide_compact=false;
        for label in ["Speed limit","\u{901f}\u{5ea6}\u{9650}\u{5236}"] {
            for value in ["819191.808 Kbps","102398.976 KB/s"] {
                for scale in [1.0_f32,1.42,1.5] {
                    for text in [1.0_f32,1.5] {
                        for width in [320.0_f32,1000.0] {
                            let mut measured=None;
                            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                                let p=ui.painter();
                                let font=w::font(16.0*scale*text);
                                let compact_h=quick_chat_host::row_height(scale,font.size);
                                let base=Rect::from_min_size(pos2(20.0,20.0),vec2(width,compact_h));
                                let fits=download_cap_compact_fits(p,base,scale,value,font.clone());
                                let (row,field)=if fits {
                                    let Some(geometry)=quick_chat_host::field_geometry(base,scale) else{return;};
                                    quick_chat_host::paint_field(p,geometry,screen,label,Some(value),true,scale,font.clone());
                                    (base,geometry.field)
                                }else{
                                    let face=DownloadCapExactField::measure(p,width,scale,label,value,font);
                                    let row=Rect::from_min_size(base.min,vec2(width,face.height));
                                    (row,face.paint(p,row,screen,true,scale))
                                };
                                measured=Some((fits,row,field));
                            });
                            textures.finish(&mut out);
                            let (fits,row,field)=measured.unwrap();
                            if width==320.0&&text==1.5&&!fits{narrow_fallback=true;}
                            if width==1000.0&&text==1.0&&fits{wide_compact=true;}
                            assert!(row.contains_rect(field));
                            let shape=out.shapes.iter().find_map(|shape|match &shape.shape {
                                egui::Shape::Text(t) if t.galley.job.text==value=>Some((shape.clip_rect,t)),
                                _=>None,
                            }).expect("actual exact value+unit galley");
                            let (clip,t)=shape;
                            assert!(!t.galley.elided);
                            assert!(clip.expand(0.1).contains_rect(t.galley.rect.translate(t.pos.to_vec2())));
                            assert!(field.contains_rect(clip),"paint and hit remain in exact value field");
                        }
                    }
                }
            }
        }
        assert!(narrow_fallback&&wide_compact);
    }

    #[cfg(test)]
    #[test]
    fn m35g_wide_email_unconfirmed_value_has_neutral_mark_and_scoped_reason(){
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(800.0,600.0));
        for scale in [1.0_f32,1.42,1.5] {
            let mut seen=Vec::new();
            for value in [Some(false),Some(true),None] {
                let rect=Rect::from_min_size(pos2(80.0,80.0),vec2(60.0*scale,44.0*scale));
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    paint_wide_optional_email(ui.painter(),rect,screen,value,value.is_some(),scale);
                });
                textures.finish(&mut out);
                // The explicit indeterminate dash, not ordinary On/Off.
                let half=(5.0*scale).min(rect.width()*0.18).min(rect.height()*0.18);
                let endpoints=[rect.center()-vec2(half,0.0),rect.center()+vec2(half,0.0)];
                let marked=out.shapes.iter().any(|s|matches!(&s.shape,
                    egui::Shape::LineSegment{points,stroke} if *points==endpoints
                        && stroke.color==SpPalette::GREYNEUTRAL_10));
                seen.push(marked);
            }
            assert_eq!(seen,[false,false,true]);
        }
        let loading="Loading email preferences from Steam.";
        let applying="Waiting for Steam to confirm this change.";
        let missing="Steam did not return this email preference.";
        for note in [loading,applying,missing] {
            assert_eq!(wide_email_reason(true,false,None,None,note),Some(note));
            assert_eq!(wide_email_reason(false,false,None,None,note),None);
        }
        assert_eq!(wide_email_reason(true,true,Some(false),None,""),None);
        assert_eq!(wide_email_reason(true,true,Some(true),None,""),None);
        assert_eq!(wide_email_reason(true,false,Some(false),None,"Read only"),Some("Read only"));
        assert_eq!(wide_email_reason(true,false,None,Some("Expired"),loading),Some("Expired"));
        assert_eq!(wide_email_reason(false,false,None,Some("Expired"),loading),None);
    }

    fn ordinary_controller_mixed_label(
        p: &egui::Painter, label: &str, font: egui::FontId, ink: Color32, width: f32, scale: f32,
    ) -> (f32, f32, std::sync::Arc<egui::Galley>) {
        let inset = steam_skin_settings::settings_field_inset(width, scale);
        let icon = (32.0 * scale).min((width - 2.0 * inset).max(0.0) * 0.33);
        let room = (width - 2.0 * inset - icon).max(1.0);
        (inset, icon, layout_wrapped(p, label, font, ink, room, usize::MAX))
    }

    // The original Power effect owns the backend CAS. The W21 pointer lease
    // owns the physical contact. Join them using the exact sample that built
    // this row, not the newest sample available on the release frame.
    #[allow(clippy::too_many_arguments)]
    fn ordinary_power_activation(
        ui: &Ui, body: &dropdowns::W21BodyInput, key: &str, id: Id, hit: &Hit,
        row: Rect, primary: Option<Rect>, clip: Rect, scales: (f32, f32), enabled: bool,
    ) -> dropdowns::W21BodyActivation {
        use dropdowns::W21BodyActivation as Activation;
        let ctx = ui.ctx();
        let clip = clip.intersect(body.clip).intersect(ui.clip_rect()).intersect(ctx.content_rect());
        let frame = ctx.cumulative_frame_nr();
        let painted = id.with(("power-ordinary-paint", ctx.viewport_id()));
        let rect_bits = |r: Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
        let current = power::ordinary_power_sample(ctx, key).filter(|_| enabled && body.active
            && !body.scrolling && body.direction.is_none() && ui.is_enabled() && ui.is_visible()
            && crate::bigpicture::handoff::focused(ctx)
            && ctx.current_pass_index() == 0 && !ctx.will_discard())
            .map(|sample| sample.with((rect_bits(row), primary.map(rect_bits), rect_bits(clip),
                scales.0.to_bits(), scales.1.to_bits(), ctx.pixels_per_point().to_bits(),
                i18n::language().steam_name())));
        let prior = ctx.data(|d| d.get_temp::<(u64, Id, bool)>(painted));
        let stable = current.is_some_and(|now| prior.is_some_and(|(seen, old, _)|
            seen.checked_add(1) == Some(frame) && old == now));
        ctx.data_mut(|d| if let Some(scope) = current { d.insert_temp(painted, (frame, scope, hit.focused)); }
            else { d.remove::<(u64, Id, bool)>(painted); });
        if current.is_some() && !stable { ctx.request_repaint(); }

        // Visit the same lease even when locked or covered: a press cannot
        // revive after a disabled/unchanged/ready ABA. Never route a lock toast
        // through a retired press. Other Settings controls use their old path.
        let scoped = dropdowns::W21BodyInput { native: true, active: stable,
            scrolling: body.scrolling, direction: body.direction, clip, reveal: std::cell::Cell::new(None) };
        let picked = scoped.activate_scoped(ui, id, hit, row, primary, clip, current);
        if let Some(target) = scoped.reveal.get() { body.reveal.set(Some(target)); }
        match picked {
            Activation::Confirm if !prior.is_some_and(|(_, _, focused)| focused) => Activation::None,
            other => other,
        }
    }

    #[derive(Clone, Copy)]
    struct ControllerMixedPresentation {
        domain: Id,
        face: notifications::ControllerMixedFace,
        rect: Rect,
        clip: Rect,
        frame: u64,
        focused: bool,
    }

    // The ordinary mixed card is a button-shaped, explicitly named action,
    // not the generic unscoped Button path and not an unchecked toggle. Keep a
    // witnessed locked focus as a navigation source only (no hit registration).
    #[allow(clippy::too_many_arguments)]
    fn controller_mixed_notice_hit(
        ui: &Ui, focus: &mut Focus, body: &dropdowns::W21BodyInput,
        id: Id, rect: Rect, clip: Rect, scales: (f32, f32),
        read: Option<(Id, notifications::ControllerMixedFace)>,
    ) -> (bool, Option<Hit>, dropdowns::W21BodyActivation) {
        use dropdowns::W21BodyActivation as Activation;
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        let clip = clip.intersect(body.clip).intersect(ui.clip_rect());
        let receipt_id = id.with(("w53-mixed-controller-presentation", ctx.viewport_id()));
        let prior = ctx.data(|d| d.get_temp::<ControllerMixedPresentation>(receipt_id));
        let read = read.map(|(domain, face)| (domain.with((scales.0.to_bits(), scales.1.to_bits(),
            ctx.pixels_per_point().to_bits(), i18n::language().steam_name())), face));
        let presented = body.active && ui.is_enabled() && ui.is_visible()
            && crate::bigpicture::handoff::focused(ctx)
            && ctx.current_pass_index() == 0 && !ctx.will_discard();
        let live = presented && !body.scrolling;
        let editable = presented && read.is_some_and(|(_, face)| face.enabled);
        let continuous = |p: ControllerMixedPresentation, domain| {
            p.domain == domain && p.frame.checked_add(1) == Some(frame)
                && p.rect == rect && p.clip == clip
        };
        let retain = live && !editable && focus.current == Some(id)
            && read.is_some_and(|(domain, _)| prior.is_some_and(|p| p.focused && continuous(p, domain)));
        if retain { focus.take_press(); }
        let hit = if editable {
            Some(body.focus_item(focus, ui, id, rect, clip))
        } else if retain {
            Some(body.focus_item(focus, ui, id, rect, Rect::NOTHING))
        } else { None };
        let current = read.filter(|_| live && clip.contains_rect(rect));
        let stamp = current.map(|(domain, face)| ControllerMixedPresentation {
            domain, face, rect, clip, frame, focused: hit.as_ref().is_some_and(|h| h.focused),
        });
        if let Some(stamp) = stamp {
            ctx.data_mut(|d| d.insert_temp(receipt_id, stamp));
        } else {
            ctx.data_mut(|d| d.remove::<ControllerMixedPresentation>(receipt_id));
        }
        let scope = current.filter(|(_, face)| face.enabled).map(|(domain, face)|
            Id::unique(("w53-mixed-controller-contact", domain, face)));
        let previously_presented = current.is_some_and(|(domain, face)|
            prior.is_some_and(|p| continuous(p, domain) && p.face == face));
        let empty = Hit { focused: false, activated: false, response: None, glow: 0.0 };
        // Even with no hot zone, visit the production lease with active=false
        // during an interruption so a press cannot revive after an ABA.
        let activation = if !editable || !previously_presented || body.direction.is_some() {
            let inactive = dropdowns::W21BodyInput {
                native: true, active: false, scrolling: body.scrolling,
                direction: body.direction, clip, reveal: std::cell::Cell::new(None),
            };
            inactive.activate_scoped(ui, id, &empty, rect, None, clip, None);
            Activation::None
        } else {
            let activation = body.activate_scoped(ui, id, hit.as_ref().unwrap_or(&empty),
                rect, None, clip, scope);
            match activation {
                Activation::Pointer if scope.is_some() => Activation::Pointer,
                Activation::Confirm if prior.is_some_and(|p| p.focused) => Activation::Confirm,
                _ => Activation::None,
            }
        };
        (editable, hit, activation)
    }

    #[test]
    fn w53_mixed_controller_ordinary_contact_keeps_both_bits_and_retires_old_press() {
        use crate::bigpicture::system::notif_rules::{
            NotificationCategory::{ControllerConnected, ControllerDisconnected},
            NotificationPolicy, PresentationChannel::{Popup, Sound, WhilePlaying},
        };
        use dropdowns::W21BodyActivation as Activation;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.5, 2.0] {
                    // All three columns in the genuine narrow fallback, plus
                    // the real wide matrix's independent While playing card.
                    for (width, paired, index) in [(90., false, 0), (90., false, 1),
                        (90., false, 2), (900., true, 2)]
                    {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let id = Id::unique(("bp-set-row", NOTIFICATIONS,
                            notifications::NOTIFICATION_PAIR_KEYS[1][index]));
                        let channel = [Popup, Sound, WhilePlaying][index];
                        let make_policy = |reverse: bool, master: bool| {
                            let mut policy = NotificationPolicy::default();
                            policy.play_popup_sounds = master;
                            let pair = if reverse { [false, true] } else { [true, false] };
                            for (category, on) in [ControllerConnected, ControllerDisconnected].into_iter().zip(pair) {
                                if policy.cell_value(category, channel) != Some(on) {
                                    assert!(policy.toggle_cell(category, channel));
                                }
                            }
                            assert_eq!(policy.controller_connection_cell(channel), pair);
                            policy
                        };
                        // The real host derives the entire field height from
                        // its galley. Use the maximum actual measured host
                        // height over this fixture's presentations to keep a
                        // deliberately identical hit rectangle for the ABA.
                        // This keeps the semantic fence test strong without
                        // silently clipping the long disabled-reason text.
                        let mut measured_h = 0.0f32;
                        let mut measure = ctx.run_ui(egui::RawInput {
                            focused: true,
                            screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(1200., 1400.))),
                            ..Default::default()
                        }, |ui| {
                            measured_h = 0.0;
                            for reverse in [false, true] {
                                for master in [false, true] {
                                    let policy = make_policy(reverse, master);
                                    for readable in [false, true] {
                                        let (label, _) = notifications::ordinary_controller_mixed_fixture(
                                            &policy, readable, paired, notifications::ControllerMixedColumn::ALL[index]);
                                        for text_scale in [scale, scale + 0.25] {
                                            let (_, _, galley) = ordinary_controller_mixed_label(
                                                ui.painter(), &label, w::font(16. * text_scale),
                                                Color32::WHITE, width, scale);
                                            measured_h = measured_h.max(calibrated_native_field_height(
                                                galley.size().y, 0.0, false, scale, false));
                                        }
                                    }
                                }
                            }
                        });
                        textures.finish(&mut measure);
                        assert!(measured_h.is_finite() && measured_h > 0.0);
                        let rect = Rect::from_min_size(pos2(25., 35.), vec2(width, measured_h));
                        let clip = Rect::from_min_size(pos2(0., 0.), vec2(1200., (rect.bottom() + 35.).max(1400.)));
                        assert!(clip.contains_rect(rect));
                        let point = rect.center();
                        assert_eq!(settings_paint::notification_matrix_geometry(rect, scale).is_some(), paired);
                        let edge = |pressed| egui::Event::PointerButton { pos: point, pressed,
                            button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
                        let mut focus = Focus::default();
                        focus.current = Some(id);
                        let mut receipts = Vec::new();
                        let mut step = |events: Vec<egui::Event>, press, reverse, master, readable,
                            active, visit: u64, text_scale: f32| {
                            let policy = make_policy(reverse, master);
                            let pair = if reverse { [false, true] } else { [true, false] };
                            assert_eq!(policy.controller_connection_cell(channel), pair);
                            let before = policy.clone();
                            let (label, face) = notifications::ordinary_controller_mixed_fixture(
                                &policy, readable, paired, notifications::ControllerMixedColumn::ALL[index]);
                            assert_eq!(face.bits, pair);
                            assert_eq!(face.enabled, readable && (master || channel != Sound));
                            assert!(label.contains(t!("Controller connected")) && label.contains(t!("Controller disconnected")));
                            assert!(label.contains(t!("On")) && label.contains(t!("Off")));
                            if !readable { assert!(label.contains(t!("Notifications unavailable"))); }
                            else if channel == Sound && !master {
                                assert!(label.contains(t!("Enable the notification sound setting above first.")));
                            }
                            let mut out = ctx.run_ui(egui::RawInput {
                                focused: true, screen_rect: Some(clip), events, ..Default::default()
                            }, |ui| {
                                focus.begin(ui, None, press);
                                let body = dropdowns::W21BodyInput { native: true, active, scrolling: false,
                                    direction: None, clip, reveal: std::cell::Cell::new(None) };
                                let (_, _, galley) = ordinary_controller_mixed_label(
                                    ui.painter(), &label, w::font(16. * text_scale), Color32::WHITE, width, scale);
                                assert!(galley.size().x.is_finite() && galley.size().y < rect.height());
                                assert!(calibrated_native_field_height(galley.size().y, 0.0, false, scale, false)
                                    <= rect.height());
                                let (enabled, hit, activation) = controller_mixed_notice_hit(
                                    ui, &mut focus, &body, id, rect, clip, (scale, text_scale),
                                    Some((Id::unique(("synthetic-live-owner", visit)), face)));
                                assert_eq!(enabled, active && face.enabled);
                                if !enabled {
                                    assert!(hit.as_ref().is_none_or(|h| h.response.is_none() && !h.activated));
                                }
                                if activation != Activation::None { receipts.push(activation); }
                                focus.end(&[id], id);
                            });
                            textures.finish(&mut out);
                            assert_eq!(policy, before, "rendering never writes the real policy");
                        };
                        step(vec![], false, false, true, true, true, 7, scale);
                        step(vec![egui::Event::PointerMoved(point), edge(true)], false, false,
                            true, true, true, 7, scale);
                        // A different live pair with the exact same hit box,
                        // then the old bits return before release (ABA).
                        step(vec![], false, true, true, true, true, 7, scale);
                        step(vec![], false, false, true, true, true, 7, scale);
                        step(vec![edge(false)], false, false, true, true, true, 7, scale);
                        step(vec![edge(true)], false, false, true, true, true, 7, scale);
                        step(vec![], false, false, true, false, true, 7, scale);
                        step(vec![edge(false)], false, false, true, true, true, 7, scale);
                        if channel == Sound {
                            step(vec![edge(true)], false, false, true, true, true, 7, scale);
                            step(vec![edge(false)], false, false, false, true, true, 7, scale);
                            step(vec![], true, false, false, true, true, 7, scale);
                        }
                        step(vec![], false, false, true, true, true, 7, scale);
                        step(vec![edge(true)], false, false, true, true, true, 7, scale);
                        step(vec![], false, false, true, true, false, 7, scale);
                        step(vec![edge(false)], false, false, true, true, true, 7, scale);
                        step(vec![edge(true)], false, false, true, true, true, 7, scale);
                        step(vec![edge(false)], false, false, true, true, true, 8, scale);
                        step(vec![edge(true)], false, false, true, true, true, 8, scale);
                        step(vec![edge(false)], false, false, true, true, true, 8, scale + 0.25);
                        step(vec![], false, false, true, true, true, 8, scale);
                        step(vec![edge(true)], false, false, true, true, true, 8, scale);
                        step(vec![edge(false)], false, false, true, true, true, 8, scale);
                        step(vec![], true, false, true, true, true, 8, scale);
                        step(vec![], false, false, true, true, true, 8, scale);
                        assert!(receipts == [Activation::Pointer, Activation::Confirm],
                            "only the independent new touch and A receive original scoped actions");
                    }
                }
            });
        }
    }

    impl SettingsRowPass {
        pub(in crate::bigpicture::settings) fn render(
            self, bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, list_rows: Vec<Row>,
            body_input: &dropdowns::W21BodyInput,
        ) -> RenderedSettingsRows {
            let Self {
                area, rows_top, x, width, header_scrolls, reduced_motion,
                steam_skin, steam_launcher, launcher_page_scale, reference, gap_style, gap_group,
                gap2, gap2_system, gap7_screen, gap8_downloads, gap1b_cards,
                gap19_security, download_unit, controller_inventory, visible_controller_cards, gap18_inventory,
                gap18_advanced, security_grouped, security_more_open, security_more_id, skin_overlay,
                dir,
            } = self;
            // All 21+ SteamOS launcher categories lock to the single 1.42× ruler when
            // calibrated; uncalibrated/accessible/in-game and AuroraDefault retain legacy scale.
            let calibrated = steam_skin && launcher_page_scale.is_some();
            let s = launcher_page_scale.or_else(|| display::recorded_settings_page_scale(ui.ctx())).unwrap_or(f.s);
            let section = bp.settings.section;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let internet_launcher = steam_skin && steam_launcher && section == INTERNET;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let (internet_scan_current, internet_association_current, internet_band_current, internet_scan_empty) = {
                let controls = &bp.sys_status.controls;
                let scan = internet_launcher && !f.app.demo && !f.app.exiting
                    && !controls.unavailable && !controls.loading
                    && controls.radios.wifi == crate::bigpicture::system::RadioState::On
                    && controls.wifi_scan_device_ready;
                let association = scan && !controls.wifi_read_pending();
                let band_current = association && controls.wifi_scan_epoch != 0 && !controls.wifi_busy
                    && !controls.pending_radio && controls.wifi_status.is_none();
                let empty = band_current && controls.wifi_networks.is_empty();
                (scan, association, band_current, empty)
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let (mut internet_connected_heading, mut internet_found_heading) = (false, false);
            let alias_keyboard = if steam_skin && section == CONTROLLER && body_input.active {
                controller::alias_keyboard_input(bp, f, ui.ctx())
            } else { None };
            let pos = bp.scroller("rows").pos;
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
            let row_clip = area.intersect(ui.clip_rect());
            child.set_clip_rect(row_clip);
            let q = child.painter().clone();
            let mut y = rows_top - pos;
            let column = RowColumn { x, width };
            let mut picked: Option<Act> = None;
            let mut volume_pick = None;
            // Consume the preceding-frame reservation once. If this pass no
            // longer paints StorageTabs, nothing can republish it.
            let mut storage_tab_prior = if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
                super::take_storage_tab_reveal(ui.ctx())
            } else { None };
            let mut storage_volume_in_pass = None;
            let mut storage_other_info_scope = None;
            let mut storage_other_hover = None;
            let mut picked_step: Option<(StepAct, ChoiceChange)> = None;
            let mut first_row = None;
            let mut reveal = None;
            let mut rendered_rows: Vec<(Id, f32, f32)> = Vec::new();
            let storage_cards = if steam_skin && steam_launcher && section == STORAGE {
                downloads::storage_copy_cards(bp, f, ui.ctx())
            } else { Default::default() };
            let storage_first_cards = if steam_skin && steam_launcher && section == STORAGE {
                downloads::storage_first_cards(bp, f, ui.ctx())
            } else { Default::default() };
            // When Family's heading scrolls, it contributes to the same extent and
            // focus reveal coordinates as the real rows. No synthetic page offsets.
            let row_top = if header_scrolls { area.top() - pos } else { y };
            let control_scale = steam_settings_control_scale(s, steam_skin && !bp.in_game());
            let row_scale = if calibrated { control_scale } else { s };
            // The same-device official capture uses separated cards (6 CSS px gap).
            // Keep legacy spacing for AuroraDefault and use actual card bounds for focus/reveal.
            let row_gap = if calibrated || gap2 {
                settings_paint::CARD_GAP * control_scale
            } else {
                gap_style.map_or_else(
                    || if steam_skin { SettingsPageLayout::steam_settings_card_gap(s) } else { 10.0 * s },
                    |style| 11.0 * style.unit,
                )
            };
            let text = if steam_skin {
                settings_paint::text_scale_factor(settings_paint::settings_text_scale_pct(ui.ctx()))
            } else { 1.0 };
            // Keep the recording lane and its shared Toggle painter unchanged.
            // The persisted native config is already the shell's source of truth
            // (failed saves do not publish a new preference).
            let body_high_contrast = steam_skin && section != GAME_RECORDING
                && bp.settings.ensure_accessibility_loaded().high_contrast;
            let field_label_font = if calibrated {
                w::font(16.0 * control_scale)
            } else {
                gap_style.map_or_else(
                    || if steam_skin { w::font(16.0 * control_scale) } else { w::font_semibold(22.0 * s) },
                    |style| w::font(30.0 * style.unit),
                )
            };
            let field_note_font = if calibrated {
                w::font(12.0 * control_scale)
            } else {
                w::font(gap_style.map_or(
                    if steam_skin { 12.0 * control_scale } else { 17.5 * s },
                    |style| (if gap1b_cards { 23.0 } else { 25.0 }) * style.unit,
                ))
            };
            let field_label_font = settings_paint::with_text_scale(field_label_font, text);
            let field_note_font = settings_paint::with_text_scale(field_note_font, text);
            let field_height = |label_h: f32, note_h: f32, has_note: bool| -> f32 {
                if calibrated || gap2 {
                    // Measured SteamOS `/zoo/fieldlayouts` fields: 64 CSS px (90.9px @ 1.42) for
                    // described/standard controls and 46/46.5 CSS px (65.3/66.0px @ 1.42) for compact rows.
                    // SteamOS `.Field` uses ~9 CSS px vertical inset + 3 CSS px label-note gap so
                    // single-line described cards stay locked to exact 64 CSS px while multi-line notes expand.
                    calibrated_native_field_height(label_h, note_h, has_note, control_scale, gap2)
                } else if let Some(style) = gap_style {
                    let min = if has_note { 122.0 } else { 87.0 } * style.unit;
                    steam_field_height(label_h, note_h, has_note, s).max(min)
                } else if steam_skin { steam_field_height(label_h, note_h, has_note, s) }
                else { compute_row_height(label_h, note_h, has_note, s) }
            };

            bp.settings.choice_ids.clear();
            bp.settings.choice_can_step_left.clear();
            bp.settings.storage_volume_tab_ids.clear();

            // The Storage body uses an 8-point scaled scroll inset. Fit
            // against its actual clip as well as that reveal extent.
            let storage_action_height = row_clip.height().min(area.height() - 8.0 * s);
            let paint_storage_readout = |y: &mut f32, readout: Option<storage_details::StorageCopyLayout>| {
                if let Some(readout) = readout {
                    let rect = column.next(y, readout.height, row_gap);
                    let clip = rect.intersect(row_clip);
                    if clip.is_positive() {
                        readout.paint_text(&q.with_clip_rect(clip), rect, false);
                    }
                }
            };

            let surface_col = f.t.surface;
            let surface_hover_col = f.t.surface_hover;
            let register_row = |bp: &mut BigPicture,
                                child: &Ui,
                                rendered_rows: &mut Vec<(Id, f32, f32)>,
                                first_row: &mut Option<(Id, f32, f32)>,
                                reveal: &mut Option<(Id, f32, f32)>,
                                key: &str,
                                r: Rect, qa_title: &str| -> (Id, Hit, Rect) {
                paint::qa_record_control(&q, r.intersect(row_clip), qa_title);
                let id = Id::unique(("bp-set-row", section, key));
                let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                let row_idx = rendered_rows.len();
                rendered_rows.push(bounds);
                first_row.get_or_insert(bounds);
                let hit = body_input.focus_item(&mut bp.focus, child, id, r, row_clip);
                if steam_skin && !gap_group.is_some_and(|group| group.key() == key)
                    && !(section == STORAGE && key.starts_with(storage_details::ROOT_SORT_PREFIX))
                    && (!storage_cards.contains_key(&id) || hit.focused)
                    && (!(section == STORAGE && storage_details::first_readout_key(key)) || hit.focused)
                {
                    steam_skin_settings::paint_settings_field_card(&q, r, hit.focused, row_scale);
                    if steam_launcher && child.is_visible() {
                        let visible = r.intersect(row_clip).intersect(q.clip_rect());
                        crate::shell::protect_visible_form_field(child.ctx(), Some(visible), None);
                        if hit.focused && body_input.active && child.is_enabled() && !skin_overlay {
                            crate::shell::protect_visible_settings_target(child.ctx(), visible);
                        }
                    }
                }
                if hit.focused {
                    bp.settings.last_row_index = Some(row_idx);
                    *reveal = Some(bounds);
                }
                if steam_skin {
                    (id, hit, r)
                } else {
                    let shown = if reduced_motion { r } else { paint::grow(r, 1.0 + 0.01 * hit.glow) };
                    q.rect_filled(
                        shown,
                        paint::radius(14.0 * s),
                        w::mix(surface_col.gamma_multiply(0.85), surface_hover_col, hit.glow),
                    );
                    if hit.focused {
                        bp.focus.ring_around_clipped(shown, 14.0 * s, row_clip);
                    }
                    (id, hit, shown)
                }
            };

            use dropdowns::W21BodyActivation as Activation;
            // Borrow the live child only during each dispatch. The color
            // preview row needs a mutable borrow of the same Ui between rows.
            let dispatch_body = |child: &Ui, picked: &mut Option<Act>, actions: &mut Vec<Action>, id: Id,
                hit: &Hit, row: Rect, primary: Option<Rect>, allowed: bool, note: Option<&str>, act: Act| {
                if section == POWER && let Some(key) = power::ordinary_power_key(id) {
                    let activation = ordinary_power_activation(child, body_input, key, id, hit,
                        row, primary, row_clip.intersect(q.clip_rect()), (row_scale, text),
                        allowed && note.is_none() && !skin_overlay);
                    if activation != Activation::None {
                        route_settings_action(picked, actions, true, None, act);
                        body_input.confirm(child.ctx(), activation);
                    }
                    return;
                }
                let activation = body_input.activate(child, id, hit, row, primary);
                if allowed && activation != Activation::None {
                    route_settings_action(picked, actions, true, note, act);
                    if note.is_none() { body_input.confirm(child.ctx(), activation); }
                }
            };

            // Non-native platforms keep a zero budget; the specialised
            // primary faces are compiled on those platforms as well.
            let mut update_card_remaining: u8 = 0;
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            let mut in_system_updates = false;
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            let mut in_system_device = false;
            let mut display_subheader = None;
            let display_output_scope = if steam_skin && steam_launcher && section == DISPLAY {
                display::launcher_output_scope(child.ctx())
            } else {
                display::LauncherOutputScope::Unknown
            };
            let display_dormant_info = super::launcher_display_dormant_info(&list_rows, display_output_scope);
            let mut audio_body_group = None;
            let paint_calibrated_subheader = |y: &mut f32, title: &str, first: bool| {
                let r = settings_paint::section_subheader_rect(pos2(x, *y), width, control_scale, first);
                settings_paint::paint_section_subheader(
                    &q,
                    r,
                    title,
                    w::font_medium(16.0 * control_scale),
                    control_scale,
                );
                *y = r.bottom();
            };
            use notifications::NotificationLayoutRow as NoticeLayout;
            let can_pair = steam_skin && section == NOTIFICATIONS
                && settings_paint::notification_matrix_geometry(column.row(0.0,1.0),control_scale).is_some();
            let (list_rows, matrix_paired) = notifications::notification_matrix_layout(list_rows, can_pair);
            let account_scope=notification_provider::matrix_scope(bp,f,child.ctx());
            let can_account=steam_skin && section==NOTIFICATIONS && account_scope.is_some()
                && settings_paint::account_email_matrix_geometry(column.row(0.0,1.0),control_scale).is_some();
            let list_rows=notifications::account_notification_layout(list_rows,can_account);
            if steam_skin&&steam_launcher&&section==NOTIFICATIONS&&body_input.active&&!skin_overlay {
                notification_provider::notification_email::restore_matrix_focus(bp,f,child.ctx(),body_input.scrolling);
            }
            let account_key=account_matrix_receipt_key(child.ctx().viewport_id());
            let bookmark_key=account_matrix_bookmark_key(child.ctx().viewport_id());
            let account_frame=child.ctx().cumulative_frame_nr();
            let previous_account=child.ctx().data(|d|d.get_temp::<AccountMatrixReceipt>(account_key));
            let mut account_rows=Vec::new();
            let mut account_visible=Vec::new();
            let witnessed_account_cell = account_scope.and_then(|scope| child.ctx()
                .data(|d| d.get_temp::<AccountNoticeBookmark>(bookmark_key))
                .filter(|bookmark| bookmark.matches(scope)).map(|bookmark| bookmark.cell));
            let hold_account_cell = |bp: &BigPicture, child: &Ui, id: Id, email_return: bool| {
                let witnessed = if email_return && bp.preferred == Some(id) { Some(id) }
                    else { witnessed_account_cell };
                notifications::hold_locked_matrix_focus(id, bp.focus.current, witnessed,
                    account_scope.is_some() && body_input.active && child.is_enabled()
                        && child.is_visible() && !skin_overlay && !child.ctx().will_discard())
            };
            let account_pointer_scope = |on| notifications::account_matrix_contact(account_scope, on);
            let mut account_header:Option<(Rect,[std::sync::Arc<egui::Galley>;4])>=None;
            let mut sticky_header:Option<(Rect,[std::sync::Arc<egui::Galley>;4])>=None;
            let draw_account_header=|rect:Rect, headings:&[std::sync::Arc<egui::Galley>;4], sticky:bool|{
                let Some(geometry)=settings_paint::account_email_matrix_geometry(rect,control_scale) else{return;};
                let painter=q.with_clip_rect(row_clip.intersect(rect));
                if sticky {painter.rect_filled(rect,0.0,SpPalette::GREYNEUTRAL_5);}
                for (cell,galley) in geometry.cells.into_iter().zip(headings) {
                    let pos=cell.center()-galley.size()*0.5;
                    painter.with_clip_rect(cell.intersect(row_clip)).galley(pos,galley.clone(),SpPalette::HIGH_EMPHASIS);
                }
            };
            let mut matrix_complete = matrix_paired;
            // Borrow only the adjacent original rows' identities, never an action
            // inferred from status, title or catalog order. Their Acts stay on those rows.
            let movie_pairs: Vec<_> = if steam_skin && section == APPEARANCE {
                list_rows.windows(2).enumerate().map(|(i, pair)| match (&pair[0], &pair[1]) {
                    (NoticeLayout::Ordinary(Row::Button { key: select, .. }),
                     NoticeLayout::Ordinary(Row::Button { key: preview, .. }))
                        if super::startup_movie_cards::paired_preview_key(select, preview) => {
                            let cache = match list_rows.get(i + 2) {
                                Some(NoticeLayout::Ordinary(Row::Button { key, .. })) =>
                                    super::startup_movie_cards::paired_cache_caption(select, key)
                                        .map(|caption| (key.clone(), caption)),
                                _ => None,
                            };
                            Some((preview.clone(), cache))
                        }
                    _ => None,
                }).collect()
            } else { Vec::new() };
            let mut inline_movie_actions = std::collections::HashMap::new();
            for (index, layout_row) in list_rows.into_iter().enumerate() {
                let row = match layout_row {
                    NoticeLayout::Ordinary(row) => row,
                    NoticeLayout::Heading { label, columns } => {
                        // Real group headings and column labels are measured but never focus stops.
                        y += 18.0 * control_scale;
                        let Some(geom) = settings_paint::notification_matrix_geometry(column.row(0.0,1.0),control_scale)
                            else { matrix_complete=false; continue; };
                        let ink = steam_skin_settings::COLOR_SETTING_LABEL;
                        let title_width = if columns { geom.label.width() } else { width };
                        let title = layout_wrapped(&q,&label,field_label_font.clone(),ink,title_width,usize::MAX);
                        let headings = columns.then(|| [
                            i18n::steam_loc_or("#NotificationsSettings_Column_Notification","Show pop-up"),
                            i18n::steam_loc_or("#NotificationsSettings_Column_Sound","Play sound"),
                        ].map(|label| layout_wrapped(&q,&label,
                            settings_paint::with_text_scale(w::font_bold(10.0 * control_scale),text),
                            SpPalette::HIGH_EMPHASIS,geom.cells[0].width(),usize::MAX)));
                        let text_height = headings.as_ref().map_or(title.size().y, |headings|
                            headings.iter().map(|g| g.size().y).fold(title.size().y,f32::max));
                        let rect = column.next(&mut y,text_height + 12.0*control_scale,row_gap);
                        let Some(geom) = settings_paint::notification_matrix_geometry(rect,control_scale)
                            else { matrix_complete=false; continue; };
                        let title_rect = if columns { geom.label } else { rect };
                        let title_pos = pos2(title_rect.left(),title_rect.center().y-title.size().y*0.5);
                        q.with_clip_rect(title_rect.intersect(row_clip)).galley(title_pos,title,ink);
                        if let Some(headings) = headings {
                            for (galley,cell) in headings.into_iter().zip(geom.cells) {
                                let gpos = cell.center()-galley.size()*0.5;
                                q.with_clip_rect(cell.intersect(row_clip)).galley(gpos,galley,SpPalette::HIGH_EMPHASIS);
                            }
                        }
                        continue;
                    }
                    NoticeLayout::AccountHeading { label } => {
                        // The official groups are static, with a separate
                        // column-heading band. Email has its own left lane.
                        y+=18.0*control_scale;
                        let Some(geometry)=settings_paint::account_email_matrix_geometry(
                            column.row(0.0,1.0),control_scale) else {continue;};
                        let ink=steam_skin_settings::COLOR_SETTING_LABEL;
                        let title=layout_wrapped(&q,&label,field_label_font.clone(),ink,width,usize::MAX);
                        let title_row=column.next(&mut y,title.size().y+6.0*control_scale,row_gap);
                        q.with_clip_rect(title_row.intersect(row_clip)).galley(
                            pos2(title_row.left(),title_row.center().y-title.size().y*0.5),title,ink);
                        let headings=notification_provider::matrix_columns().map(|label|
                            layout_wrapped(&q,label,field_note_font.clone(),SpPalette::HIGH_EMPHASIS,
                                geometry.cells[0].width(),usize::MAX));
                        let h=headings.iter().map(|g|g.size().y).fold(0.0,f32::max)+8.0*control_scale;
                        let rect=column.next(&mut y,h,row_gap);
                        draw_account_header(rect,&headings,false);
                        account_header=Some((rect,headings));
                        continue;
                    }
                    account @ (NoticeLayout::Account { .. } | NoticeLayout::AccountMailOnly { .. }) => {
                        use notifications::AccountEmailCell;
                        let (label,cells,email)=match account {
                            NoticeLayout::Account{label,cells,email}=>(label,cells.map(Some),email),
                            NoticeLayout::AccountMailOnly{label,email}=>(label,[None,None,None],email),
                            _=>unreachable!(),
                        };
                        let Some(geometry)=settings_paint::account_email_matrix_geometry(
                            column.row(0.0,1.0),control_scale) else{continue;};
                        let ink=steam_skin_settings::COLOR_SETTING_LABEL;
                        let label_g=layout_wrapped(&q,label,field_label_font.clone(),ink,geometry.label.width(),usize::MAX);
                        // Only a current actual optional email cell may reveal
                        // its provider-generated read reason. Preserve the
                        // focused passive-expiry reason and existing Retry gate.
                        let note_ink=SpPalette::HIGH_EMPHASIS;
                        let current_email_scope=account_scope.is_some() && body_input.active && child.is_enabled()
                            && child.is_visible() && !skin_overlay && !child.ctx().will_discard();
                        let read_note=match &email {
                            AccountEmailCell::Optional(Some(cell)) if current_email_scope=>{
                                let value=notification_provider::notification_email::matrix_value(child.ctx(),&cell.key);
                                let passive=(bp.focus.current==Some(Id::unique(("bp-set-row",section,cell.key.as_str()))))
                                    .then(||notification_provider::notification_email::passive_matrix_reason(
                                        bp,f,child.ctx(),&cell.key)).flatten();
                                wide_email_reason(current_email_scope,cell.enabled,value,passive,&cell.note)
                            }
                            _=>None,
                        };
                        let note_g=read_note.map(|reason|layout_wrapped(&q,reason,field_note_font.clone(),
                            note_ink,geometry.label.width(),usize::MAX));
                        let note_h=note_g.as_ref().map_or(0.0,|g|g.size().y);
                        let feed_note=linked_feed_matrix_reason(&cells).map(|reason|
                            layout_wrapped(&q,reason,field_note_font.clone(),note_ink,
                                geometry.label.width(),usize::MAX));
                        let h=field_height(label_g.size().y,note_h,note_g.is_some()).max((44.0*control_scale).max(44.0));
                        let extra=linked_feed_reason_height(feed_note.as_deref(),control_scale);
                        let card=column.next(&mut y,h+extra,row_gap);
                        let row=Rect::from_min_size(card.min,vec2(card.width(),h));
                        let Some(geometry)=settings_paint::account_email_matrix_geometry(row,control_scale)
                            else{continue;};
                        let mut cell_clip=row_clip;
                        let mut reserve=0.0;
                        if let Some((heading,headings))=account_header.as_ref()
                            && heading.top()<row_clip.top()
                            && heading.height()<row_clip.height()*0.5
                        {
                            let rect=heading.translate(vec2(0.0,row_clip.top()-heading.top()));
                            reserve=rect.height();
                            cell_clip=cell_clip.intersect(Rect::from_min_max(
                                pos2(cell_clip.left(),rect.bottom()),cell_clip.max));
                            if card.intersect(row_clip).is_positive(){
                                sticky_header=Some((rect,headings.clone()));
                            }
                        }
                        steam_skin_settings::paint_settings_field_card(&q,card,false,row_scale);
                        if let Some(note)=feed_note {
                            paint_linked_feed_reason(&q,row,card,geometry.label,cell_clip,note,note_ink,control_scale);
                        }
                        let gap=if note_g.is_some(){3.0*control_scale}else{0.0};
                        let top=geometry.label.center().y-(label_g.size().y+gap+note_h)*0.5;
                        let label_h=label_g.size().y;
                        let labels=q.with_clip_rect(geometry.label.intersect(
                            if note_g.is_some(){cell_clip}else{row_clip}));
                        labels.galley(pos2(geometry.label.left(),top),label_g,ink);
                        if let Some(note)=note_g {
                            labels.galley(pos2(geometry.label.left(),top+label_h+gap),note,note_ink);
                        }
                        let account_body=dropdowns::W21BodyInput{
                            native:body_input.native,
                            active:body_input.active && account_scope.is_some(),
                            scrolling:body_input.scrolling,
                            direction:body_input.direction,
                            clip:cell_clip,
                            reveal:std::cell::Cell::new(None),
                        };
                        let email_rect=geometry.cells[0];
                        match email {
                            AccountEmailCell::Blank => {}
                            AccountEmailCell::Fixed => {
                                settings_paint::paint_account_notification_checkbox(&q,email_rect,true,false,control_scale);
                            }
                            AccountEmailCell::Optional(None) => {
                                settings_paint::paint_account_notification_checkbox(&q,email_rect,false,false,control_scale);
                            }
                            AccountEmailCell::Optional(Some(cell)) => {
                                let value=notification_provider::notification_email::matrix_value(child.ctx(),&cell.key);
                                let enabled=cell.enabled&&value.is_some();
                                let id=Id::unique(("bp-set-row",section,cell.key.as_str()));
                                let control=Rect::from_center_size(email_rect.center(),vec2(email_rect.width(),
                                    email_rect.height().min((44.0*control_scale).max(44.0))));
                                // The existing email provider validates the exact painted
                                // Face from its own current account/visit/connection watch.
                                // Paint even read-only cells so the visit cannot be kept alive
                                // by an invisible or stale token.
                                let stable=notification_provider::notification_email::painted(bp,f,child.ctx(),&cell.key,
                                    control,cell_clip.intersect(q.clip_rect()),
                                    account_body.active&&child.is_enabled()&&child.is_visible()&&!skin_overlay,
                                    !account_body.scrolling&&account_body.visible(email_rect,Some(control)));
                                paint_wide_optional_email(&q,email_rect,cell_clip,value,enabled,control_scale);
                                if !enabled && hold_account_cell(bp, &child, id, true) {
                                    bp.focus.take_press();
                                    let hit = account_body.focus_item(&mut bp.focus, &child, id, email_rect, Rect::NOTHING);
                                    let bounds = (id, row.top()-row_top-reserve, row.bottom()-row_top);
                                    if hit.focused {
                                        bp.settings.last_row_index = Some(rendered_rows.len());
                                        reveal = Some(bounds);
                                        steam_skin_settings::paint_settings_field_card(&q,email_rect,true,row_scale);
                                        paint_wide_optional_email(&q,email_rect,cell_clip,value,false,control_scale);
                                    }
                                    rendered_rows.push(bounds);
                                    account_rows.push(id);
                                }
                                if enabled {
                                    let bounds=(id,row.top()-row_top-reserve,row.bottom()-row_top);
                                    let index=rendered_rows.len();
                                    rendered_rows.push(bounds);
                                    account_rows.push(id);
                                    first_row.get_or_insert(bounds);
                                    paint::qa_record_control(&q,control.intersect(cell_clip),&cell.label);
                                    let hit=account_body.focus_item(&mut bp.focus,&child,id,email_rect,cell_clip);
                                    if hit.focused {
                                        bp.settings.last_row_index=Some(index);
                                        reveal=Some(bounds);
                                        steam_skin_settings::paint_settings_field_card(&q,email_rect,true,row_scale);
                                        paint_wide_optional_email(&q,email_rect,cell_clip,value,true,control_scale);
                                        if let Some(scope)=account_scope && account_body.active && !child.ctx().will_discard(){
                                            let bookmark=AccountNoticeBookmark{owner:scope.0,login:scope.1,viewport:scope.3,cell:id};
                                            child.ctx().data_mut(|d|d.insert_temp(bookmark_key,bookmark));
                                            notification_provider::notification_email::record_reentry_cell(bp,f,child.ctx(),&cell.key);
                                        }
                                    }
                                    if !cell.note.is_empty() && let Some(response)=hit.response.as_ref(){
                                        response.clone().on_hover_text(&cell.note);
                                    }
                                    let visible=account_body.active&&!account_body.scrolling&&child.is_enabled()
                                        && !child.ctx().will_discard()&&child.ctx().current_pass_index()==0
                                        && account_body.visible(email_rect,Some(control));
                                    if visible {account_visible.push((id,email_rect,value.unwrap_or(false),true));}
                                    let contact = notification_provider::notification_email::pointer_scope(bp,f,child.ctx(),&cell.key);
                                    let activation=account_body.activate_scoped(&child,id,&hit,email_rect,Some(control),cell_clip,contact);
                                    if stable && contact.is_some() && activation!=Activation::None {
                                        route_settings_action(&mut picked,f.actions,true,None,cell.act);
                                    } else if hit.focused&&!stable {child.ctx().request_repaint();}
                                }
                            }
                        }
                        for (cell,rect) in cells.into_iter().zip(geometry.cells.into_iter().skip(1)) {
                            let Some(cell)=cell else{continue;};
                            // Locked observations never accept input. Keep just
                            // the previously focused cell as a navigation source
                            // while a receipt is pending or Feed is linked.
                            settings_paint::paint_account_notification_checkbox(&q,rect,cell.on,cell.enabled,control_scale);
                            let id=Id::unique(("bp-set-row",section,cell.key.as_str()));
                            if !cell.enabled {
                                if hold_account_cell(bp, &child, id, false) {
                                    bp.focus.take_press();
                                    let hit = account_body.focus_item(&mut bp.focus, &child, id, rect, Rect::NOTHING);
                                    let bounds = (id, row.top()-row_top-reserve, row.bottom()-row_top);
                                    if hit.focused {
                                        bp.settings.last_row_index = Some(rendered_rows.len());
                                        reveal = Some(bounds);
                                        steam_skin_settings::paint_settings_field_card(&q,rect,true,row_scale);
                                        settings_paint::paint_account_notification_checkbox(&q,rect,cell.on,false,control_scale);
                                    }
                                    rendered_rows.push(bounds);
                                    account_rows.push(id);
                                }
                                continue;
                            }
                            let bounds=(id,row.top()-row_top-reserve,row.bottom()-row_top);
                            let index=rendered_rows.len();
                            rendered_rows.push(bounds);
                            account_rows.push(id);
                            first_row.get_or_insert(bounds);
                            paint::qa_record_control(&q,rect.intersect(cell_clip),&cell.label);
                            let hit=account_body.focus_item(&mut bp.focus,&child,id,rect,cell_clip);
                            if hit.focused {
                                bp.settings.last_row_index=Some(index);
                                reveal=Some(bounds);
                                steam_skin_settings::paint_settings_field_card(&q,rect,true,row_scale);
                                settings_paint::paint_account_notification_checkbox(&q,rect,cell.on,true,control_scale);
                                if let Some(scope)=account_scope && account_body.active && !child.ctx().will_discard(){
                                    let bookmark=AccountNoticeBookmark{owner:scope.0,login:scope.1,viewport:scope.3,cell:id};
                                    child.ctx().data_mut(|d|d.insert_temp(bookmark_key,bookmark));
                                    notification_provider::notification_email::clear_reentry_bookmark(child.ctx());
                                }
                            }
                            if !cell.note.is_empty() && let Some(response)=hit.response.as_ref(){
                                response.clone().on_hover_text(&cell.note);
                            }
                            let control=Rect::from_center_size(rect.center(),vec2(rect.width(),
                                rect.height().min((44.0*control_scale).max(44.0))));
                            let visible=account_body.active && !account_body.scrolling && child.is_enabled()
                                && !child.ctx().will_discard() && child.ctx().current_pass_index()==0
                                && account_body.visible(rect,Some(control));
                            let witness=(id,rect,cell.on,cell.enabled);
                            let stable=visible && account_scope.is_some_and(|scope|previous_account.as_ref()
                                .is_some_and(|prior|prior.presented(scope,account_frame,witness)));
                            if visible {account_visible.push(witness);}
                            let contact = account_pointer_scope(cell.on);
                            let activation=account_body.activate_scoped(&child,id,&hit,rect,Some(control),cell_clip,contact);
                            if stable && contact.is_some() && activation!=Activation::None {
                                // The original CM action retains final authority.
                                route_settings_action(&mut picked,f.actions,true,None,cell.act);
                            } else if visible && hit.focused && !stable {
                                child.ctx().request_repaint();
                            }
                        }
                        if let Some((id,target))=account_body.reveal.get(){
                            body_input.reveal.set(Some((id,Rect::from_min_max(
                                pos2(target.left(),target.top()-reserve),target.max))));
                        }
                        continue;
                    }
                    NoticeLayout::Pair { label, popup, sound } => {
                        // One shared card, two original readback/actions and stable child IDs.
                        // Only cell rectangles are registered, never the label/background.
                        let Some(geom) = settings_paint::notification_matrix_geometry(column.row(0.0,1.0),control_scale)
                            else { matrix_complete=false; continue; };
                        let ink = steam_skin_settings::COLOR_SETTING_LABEL;
                        let note_ink = steam_skin_settings::COLOR_SETTING_SECONDARY;
                        let label_g = layout_wrapped(&q,&label,field_label_font.clone(),ink,
                            geom.label.width(),usize::MAX);
                        // Disabled cells retain their specific reason, with full text wrapping.
                        // Enabled event semantics remain available from each cell's hover help.
                        let mut reasons = Vec::new();
                        if popup.mixed {
                            reasons.push(popup.note.clone());
                        } else if !popup.enabled {
                            reasons.push(format!("{}: {}",t!("Pop-ups"),popup.note));
                        }
                        if sound.mixed {
                            reasons.push(sound.note.clone());
                        } else if !sound.enabled && (popup.mixed || popup.enabled || sound.note != popup.note) {
                            reasons.push(format!("{}: {}",t!("Play sound"),sound.note));
                        }
                        let note_g = (!reasons.is_empty()).then(|| layout_wrapped(&q,&reasons.join("\n"),
                            field_note_font.clone(),note_ink,geom.label.width(),usize::MAX));
                        let h = field_height(label_g.size().y,note_g.as_ref().map_or(0.0,|g|g.size().y),note_g.is_some())
                            .max((44.0*control_scale).max(44.0));
                        let row = column.next(&mut y,h,row_gap);
                        let Some(geom) = settings_paint::notification_matrix_geometry(row,control_scale)
                            else { matrix_complete=false; continue; };
                        steam_skin_settings::paint_settings_field_card(&q,row,false,row_scale);
                        steam_skin_settings::paint_settings_toggle_text(&q,geom.label,label_g,note_g,(ink,note_ink),s);
                        for (cell,rect) in [popup,sound].into_iter().zip(geom.cells) {
                            let id = Id::unique(("bp-set-row",section,cell.key.as_str()));
                            let bounds = (id,row.top()-row_top,row.bottom()-row_top);
                            let row_index = rendered_rows.len();
                            rendered_rows.push(bounds);
                            first_row.get_or_insert(bounds);
                            paint::qa_record_control(&q,rect.intersect(row_clip),&cell.label);
                            let hit = body_input.focus_item(&mut bp.focus,&child,id,rect,row_clip);
                            if hit.focused {
                                bp.settings.last_row_index = Some(row_index);
                                reveal = Some(bounds);
                                steam_skin_settings::paint_settings_field_card(&q,rect,true,row_scale);
                            }
                            let track = notification_matrix_track(rect,control_scale);
                            if cell.mixed {
                                // An indeterminate action, never an Off switch. The
                                // wrapped label above and the reader give both saved bits.
                                let alpha = if !cell.enabled { 30 } else if hit.focused { 72 } else { 48 };
                                q.rect_filled(track, paint::radius(track.height() * 0.5),
                                    Color32::from_white_alpha(alpha));
                                let half = (track.width() * 0.18).min(6.0 * control_scale);
                                q.line_segment([track.center() - vec2(half,0.0), track.center() + vec2(half,0.0)],
                                    egui::Stroke::new((2.0 * control_scale).max(1.0),
                                        if cell.enabled { ink } else { note_ink }));
                                if let Some(response) = &hit.response {
                                    response.widget_info(|| egui::WidgetInfo::labeled(
                                        egui::Role::Button, cell.enabled && child.is_enabled(), &cell.label));
                                }
                            } else {
                                let phase = crate::bigpicture::steam_ui::game_menus::mt38_direct_toggle_phase(
                                    &child,id.with("sp-switch"),track,q.clip_rect(),cell.on,reduced_motion||!cell.enabled,
                                );
                                if cell.enabled {
                                    primitives::sp_toggle(&q,track,cell.on,hit.focused,phase,control_scale);
                                } else {
                                    steam_skin_settings::paint_locked_settings_toggle(&q,track,cell.on);
                                }
                            }
                            if !cell.note.is_empty() && let Some(response) = hit.response.as_ref() {
                                response.clone().on_hover_text(&cell.note);
                            }
                            // Use the existing body/visible pointer gate and one-shot Act. A
                            // left/right direction is consumed as focus only by the host.
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,rect,Some(track),true,
                                (!cell.enabled).then_some(cell.note.as_str()),cell.act);
                        }
                        continue;
                    }
                };
                // A group title is neither a second tab stop nor an action. Height is part of the real scroll extent.
                if gap19_security && index == 0 && let Some(style) = gap_style {
                    if calibrated {
                        paint_calibrated_subheader(&mut y, t!("Lock screen"), true);
                    } else {
                        let h = 68.0 * style.unit;
                        paint::line(&q, pos2(x, y + 0.45 * h), Align2::LEFT_CENTER,
                            t!("Lock screen"), w::font(30.0 * style.unit),
                            steam_skin_settings::COLOR_SETTING_LABEL, width);
                        y += h;
                    }
                }
                if gap7_screen && let Some(style) = gap_style {
                    let group = match &row {
                        Row::Toggle { key, .. } if section == SETTINGS_HOME && key == "gap7-news-updates" =>
                            Some(t!("What's New")),
                        Row::Button { key, .. } if section == LIBRARY && key == "library-activate" =>
                            Some(t!("Add a game")),
                        _ => None,
                    };
                    if let Some(title) = group {
                        if calibrated {
                            paint_calibrated_subheader(&mut y, title, index == 0);
                        } else {
                            let h = 103.0 * style.unit;
                            paint::line(&q, pos2(x, y + h * 0.62), Align2::LEFT_CENTER, title,
                                w::font_bold(33.0 * style.unit), Color32::WHITE, width);
                            y += h;
                        }
                    }
                }
                // The Steam Play heading belongs to the first real Proton control. It
                // contributes to the same scroll/reveal extent without another focus stop.
                #[cfg(target_os = "linux")]
                if section == COMPATIBILITY && matches!(&row, Row::Choice { key, .. } if key == "compat-tool")
                    && let Some(style) = gap_style.filter(|_| gap1b_cards)
                {
                    if calibrated {
                        paint_calibrated_subheader(&mut y, "Steam Play", index == 0);
                    } else {
                        let h = 76.0 * style.unit;
                        paint::line(&q, pos2(x, y + h * 0.48), Align2::LEFT_CENTER, "Steam Play",
                            w::font(30.0 * style.unit), steam_skin_settings::COLOR_SETTING_LABEL, width);
                        y += h;
                    }
                }
                if let Some(u) = download_unit
                    && let Some(group) = crate::bigpicture::gap8::DownloadHeading::before(gap8_download_key(&row))
                {
                    use crate::bigpicture::gap8::DownloadHeading;
                    let (title, font) = match group {
                        DownloadHeading::Updates => (t!("Game updates"), w::font(30.0 * u)),
                        DownloadHeading::Shaders => (t!("Shader pre-caching"), w::font_bold(31.0 * u)),
                    };
                    if calibrated {
                        paint_calibrated_subheader(&mut y, title, index == 0);
                    } else {
                        let (height, center) = group.band(u);
                        paint::line(&q, pos2(x, y + center), Align2::LEFT_CENTER, title, font,
                            steam_skin_settings::COLOR_SETTING_LABEL, width);
                        y += height;
                    }
                }
                // The native page starts with the nickname example card.
                // Remaining section headings are paint-only (no focus stop).
                if steam_skin && section == FRIENDS_CHAT
                    && let Row::Toggle { key, .. } = &row
                    && let Some(title) = match key.as_str() {
                        "friends-qam-compact" => Some(t!("Quick Access")),
                        "friends-chat-disable-inline" => Some(t!("Chat")),
                        "notif-chat" => Some(t!("Chat notifications")),
                        _ => None,
                    }
                {
                    let r = settings_paint::section_subheader_rect(pos2(x, y), width, row_scale, index == 0);
                    settings_paint::paint_section_subheader(
                        &q, r, title,
                        settings_paint::with_text_scale(w::font_medium(16.0 * row_scale), text),
                        row_scale,
                    );
                    y = r.bottom();
                }
                // The paint-only title scrolls with its actual control, but
                // never joins the hit box, action area or focus roster.
                let power_heading = if steam_skin && steam_launcher && section == POWER
                    && let Some(title) = power::power_group_heading(&row)
                    && let Some(key) = super::row_key(&row)
                {
                    let band = power_heading_band(&q, pos2(x, y), width, row_scale, text, index == 0, title);
                    y = band.bottom();
                    let id = Id::unique(("bp-set-row", section, key));
                    Some((id, band.top() - row_top))
                } else {
                    None
                };
                // Scope headings are paint-only. Within the launcher Display list the
                // existing row clip and scroll extent also contain their full height.
                if steam_skin && steam_launcher && section == DISPLAY
                    && let Some(group) = super::launcher_display_heading(&row, display_output_scope,
                        display_dormant_info == Some(index), &mut display_subheader)
                {
                    let r = settings_paint::section_subheader_rect(pos2(x, y), width, row_scale, index == 0);
                    settings_paint::paint_section_subheader(
                        &q, r, group.title(),
                        settings_paint::with_text_scale(w::font_medium(16.0 * row_scale), text),
                        row_scale,
                    );
                    y = r.bottom();
                }
                // Native Audio keeps its body groups in accessible,
                // ordinary and in-game layouts. Bands are paint-only, and
                // share the live row's scroll/clip coordinates.
                if steam_skin && section == AUDIO
                    && let Some((group, first)) = AudioBodyGroup::enter(&mut audio_body_group, super::row_key(&row))
                {
                    let band = settings_paint::section_subheader_rect(pos2(x, y), width, control_scale, first);
                    y = paint_accessible_body_heading(&q, band, control_scale, text, group.title()).bottom();
                }
                match row {
                    Row::Radio { key: _, label, options } => {
                        // This native radiogroup is one paint-only heading and
                        // three real focus/interaction rectangles. No generic
                        // dropdown, hidden extra focus stop, or toggle semantics.
                        if section != FRIENDS_CHAT {continue;}
                        let title=layout_wrapped(&q,&label,field_label_font.clone(),
                            steam_skin_settings::COLOR_SETTING_LABEL,width,usize::MAX);
                        y+=18.0*control_scale;
                        let title_rect=column.next(&mut y,title.size().y+6.0*control_scale,row_gap);
                        q.with_clip_rect(title_rect.intersect(row_clip)).galley(
                            pos2(title_rect.left(),title_rect.center().y-title.size().y*0.5),
                            title,steam_skin_settings::COLOR_SETTING_LABEL);
                        let Some(probe)=settings_paint::chat_font_radio_geometry(pos2(x,y),width,control_scale,0.0)
                            else {continue;};
                        let font=settings_paint::with_text_scale(w::font(14.0*control_scale),text);
                        let labels:[std::sync::Arc<egui::Galley>;3]=std::array::from_fn(|i|
                            layout_wrapped(&q,&options[i].label,font.clone(),Color32::PLACEHOLDER,
                                (probe.cells[i].width()-8.0*control_scale).max(1.0),usize::MAX));
                        let content_h=labels.iter().map(|label|label.size().y).fold(0.0,f32::max);
                        let Some(geometry)=settings_paint::chat_font_radio_geometry(pos2(x,y),width,control_scale,content_h)
                            else {continue;};
                        y=geometry.row.bottom()+row_gap;
                        let painter=q.with_clip_rect(geometry.row.intersect(row_clip));
                        painter.rect_filled(geometry.row,paint::radius(2.0*control_scale),SpPalette::GREYNEUTRAL_6);
                        for ((option,cell),galley) in options.into_iter().zip(geometry.cells).zip(labels) {
                            let id=Id::unique(("bp-set-row",section,option.key));
                            let bounds=(id,cell.top()-row_top,cell.bottom()-row_top);
                            let row_index=rendered_rows.len();
                            rendered_rows.push(bounds);
                            first_row.get_or_insert(bounds);
                            paint::qa_record_control(&q,cell.intersect(row_clip),&option.label);
                            let hit=body_input.focus_item(&mut bp.focus,&child,id,cell,row_clip);
                            if hit.focused {
                                bp.settings.last_row_index=Some(row_index);
                                reveal=Some(bounds);
                            }
                            let p=painter.with_clip_rect(cell.intersect(row_clip));
                            let ink=settings_paint::paint_chat_font_radio_cell(&p,cell,option.selected,hit.focused,control_scale);
                            p.galley(cell.center()-galley.size()*0.5,galley,ink);
                            if let Some(response)=&hit.response {
                                response.widget_info(||egui::WidgetInfo::selected(
                                    egui::Role::RadioButton,child.is_enabled(),option.selected,&option.label));
                            }
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,cell,Some(cell),
                                !skin_overlay&&child.is_enabled()&&!child.ctx().will_discard(),None,option.act);
                        }
                    }
                    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                    Row::SystemGroupHeading { group } => {
                        // In SteamOS settings.system.default, Updates has one 64 CSS px card
                        // followed by a compact 46.5 CSS px status card, while the channel/package
                        // group uses two 64 CSS px cards.
                        update_card_remaining = system_tall_card_budget(gap2_system, group);
                        in_system_updates = group == SystemGroup::Updates;
                        in_system_device = group == SystemGroup::Device;
                        let title = group.title();
                        let r = steam_system_group_rect(pos2(x, y), width, control_scale);
                        // The same measured, scaled heading advances the next
                        // field, preserving the group budget and focus roster.
                        y = paint_accessible_body_heading(&q, r, control_scale, text, title).bottom();
                    }
                    Row::DownloadReadout { identity, label, value } => {
                        // Both skin/layout paths use the same actual app/owner identity
                        // and a single measured rectangle for drawing, focus and reveal.
                        let id = identity.focus_id();
                        let reference = gap_style.filter(|_| gap8_downloads);
                        let status_s = if calibrated { row_scale } else { s };
                        let (inset, vertical, gap, minimum) = if let Some(style) = reference {
                            (34.0 * style.unit, 22.0 * style.unit, 5.0 * style.unit, 120.0 * style.unit)
                        } else if steam_skin {
                            (steam_skin_settings::settings_field_inset(width, status_s),
                             10.0 * status_s, 4.0 * status_s,
                             (46.0 * status_s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX))
                        } else {
                            (16.0 * s, 10.0 * s, 4.0 * s, 76.0 * s)
                        };
                        let layout = gap1a::QueueReadoutLayout::measure(&q, pos2(x,y), width, &label, &value,
                            field_label_font.clone(), field_note_font.clone(), inset, vertical, gap, minimum);
                        let r = layout.rect;
                        let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                        let row_idx = rendered_rows.len();
                        rendered_rows.push(bounds);
                        first_row.get_or_insert(bounds);
                        let hit = body_input.focus_item(&mut bp.focus, &child, id, r, row_clip);
                        let p = q.with_clip_rect(q.clip_rect().intersect(row_clip));
                        let (ink, dim) = if let Some(style) = reference {
                            p.rect_filled(r, paint::radius(5.0 * style.unit),
                                if hit.focused { Color32::from_rgb(60,64,70) } else { Color32::from_rgb(35,38,46) });
                            if hit.focused {
                                p.rect_stroke(r, paint::radius(5.0 * style.unit),
                                    egui::Stroke::new(2.0 * style.unit, Color32::from_gray(180)), egui::StrokeKind::Inside);
                            }
                            (if hit.focused { Color32::WHITE } else { Color32::from_rgb(220,222,223) },
                             Color32::from_rgb(159,169,180))
                        } else if steam_skin {
                            steam_skin_settings::paint_settings_field_card(&p, r, hit.focused, status_s);
                            (if hit.focused { SpPalette::HIGH_EMPHASIS } else { steam_skin_settings::COLOR_SETTING_LABEL },
                             steam_skin_settings::COLOR_SETTING_SECONDARY)
                        } else {
                            p.rect_filled(r, paint::radius(14.0 * s), f.t.surface.gamma_multiply(0.55));
                            if hit.focused { bp.focus.ring_around_clipped(r, 14.0 * s, row_clip); }
                            (f.t.text, f.t.text_dim)
                        };
                        layout.paint(&p, ink, dim);
                        if hit.focused {
                            bp.settings.last_row_index = Some(row_idx);
                            reveal = Some(bounds);
                        }
                        // Read-only: registering a row never creates an Act.
                        y = r.bottom() + row_gap;
                    }
                    Row::Info { label, value } => {
                        if steam_skin && steam_launcher && section == APPEARANCE && index == 0
                            && super::startup_movie_cards::intro_heading(&label)
                        {
                            let layout = super::startup_movie_cards::IntroLayout::new(
                                &q, width, control_scale, &label, &value,
                                field_label_font.clone(), field_note_font.clone());
                            let r = column.next(&mut y, layout.height, row_gap);
                            layout.paint(&q, r, steam_skin_settings::COLOR_SETTING_LABEL,
                                steam_skin_settings::COLOR_SETTING_SECONDARY);
                            continue; // passive measured heading; no new focus/Act
                        }
                        if steam_skin && section == APPEARANCE
                            && super::startup_movie_cards::not_downloaded_heading(&label, &value)
                        {
                            let band = settings_paint::section_subheader_rect(pos2(x, y), width, control_scale, false);
                            y = paint_accessible_body_heading(&q, band, control_scale, text, &label).bottom();
                            continue; // passive group from explicit cache readback
                        }
                        if steam_skin && steam_launcher && section == STORAGE
                            && let Some(card) = storage_first_cards.get(&value).filter(|card|
                                card.title == label && card.row_key() == value)
                        {
                            let (layout, readout) = storage_details::StorageCopyLayout::for_viewport(
                                &q, width, control_scale, &card.title, &card.facts, &card.total,
                                field_label_font.clone(), field_note_font.clone(), storage_action_height);
                            let r = column.next(&mut y, layout.height, row_gap);
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows,
                                &mut first_row, &mut reveal, &value, r, &label);
                            if let Some(response) = &hit.response {
                                response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label,
                                    child.is_enabled(), format!("{} {} {}", card.title,
                                        storage_details::storage_facts_label(&card.facts), card.total)));
                            }
                            if id == card.row_id() && shown.intersect(row_clip).is_positive() {
                                let p = q.with_clip_rect(shown.intersect(row_clip));
                                let art = layout.art_rect(shown);
                                if art.intersect(row_clip).is_positive() {
                                    p.rect_filled(art, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
                                    let uri = model::art::header_for_locale(card.app_id, i18n::language().steam_name(), true);
                                    w::paint_cover_state(&child, art, &uri, egui::CornerRadius::ZERO);
                                }
                                layout.paint_text(&p, shown, hit.focused || bp.settings.ensure_accessibility_loaded().high_contrast);
                            }
                            paint_storage_readout(&mut y, readout);
                            // Focus-only observed readout. No Act, body dispatch,
                            // per-copy footer capabilities, or operation ticket.
                            continue;
                        }
                        let value = if section == STORAGE && storage_details::first_readout_key(&value) {
                            // An absent/stale sidecar never exposes the opaque key,
                            // borrows another card's art, or admits interaction.
                            t!("Scanning…").to_owned()
                        } else { value };
                        if super::native_reader_group_heading(steam_skin,steam_launcher,section,&label,&value) {
                            // Same native group band as adjacent settings: no
                            // background, focus, or action. Nonempty error
                            // readback and the original Retry fall through.
                            let r = settings_paint::section_subheader_rect(pos2(x,y),width,control_scale,false);
                            settings_paint::paint_section_subheader(&q,r,&label,
                                settings_paint::with_text_scale(w::font_medium(16.0*control_scale),text),control_scale);
                            y = r.bottom();
                            continue;
                        }
                        if steam_skin && steam_launcher && section == BLUETOOTH
                            && system::bluetooth_group_heading(&label, &value)
                        {
                            // A presentation-only group header is not registered
                            // as a body row and cannot gain focus or dispatch.
                            let band = settings_paint::section_subheader_rect(pos2(x, y), width, control_scale, false);
                            y = paint_accessible_body_heading(&q, band, control_scale, text, &label).bottom();
                            continue;
                        }
                        if steam_skin && steam_launcher && section==SYSTEM && label==t!("Software Updates")
                            && (value==t!("Checking")||value==t!("Check for updates"))
                        {
                            let face=OsUpdateFace::measure_in_group(&q,&value,width,control_scale,
                                field_label_font.clone(),&mut update_card_remaining);
                            let r=column.next(&mut y,face.height,row_gap);
                            let (_, hit, shown) = register_row(bp, &child, &mut rendered_rows,
                                &mut first_row, &mut reveal, system::OS_CHECK_ROW, r, &label);
                            if let Some(response) = &hit.response {
                                let accessible = format!("{label} · {value}");
                                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, false, &accessible));
                            }
                            steam_skin_settings::paint_settings_field_card(&q, shown, hit.focused, row_scale);
                            face.paint(&q, shown, false, false, control_scale);
                            continue;
                        }
                        if section == OVERLAY && steam_launcher && super::in_game::screenshot_heading(&label, &value) {
                            // The first Hotkeys band follows the page title, not another card.
                            let heading = settings_paint::section_subheader_rect(pos2(x, y), width, control_scale, index == 0);
                            settings_paint::paint_section_subheader(&q, heading, &label,
                                w::font_medium(16.0 * control_scale), control_scale);
                            y = heading.bottom();
                            continue;
                        }
                        if steam_skin && steam_launcher && section == KEYBOARD
                            && keyboard_layout_group_heading(&label, &value) {
                            let band = settings_paint::section_subheader_rect(pos2(x,y),width,control_scale,false);
                            y = KeyboardLayoutHeading::measure(&q,band,control_scale,text,&label,&value).paint(&q).bottom();
                            continue;
                        }
                        if steam_skin && steam_launcher && section == KEYBOARD
                            && quick_chat_host::heading(&label,&value) {
                            paint_calibrated_subheader(&mut y,&label,false);
                            continue;
                        }
                        if section == REMOTE_READOUT && index == 0 && let Some(style) = gap_style {
                            // A read-only OFF switch must not steal the first controller focus.
                            let status = style.remote_status(&q, pos2(x, y), width, &value);
                            y = status.bottom() + row_gap;
                            continue;
                        }
                        if let Some(style) = gap_style.filter(|_| !gap1b_cards || gap8_downloads) {
                            // Retain existing semantic IDs for Cloud/Store/Compatibility readouts.
                            // Read-only focus for controller traversal, never an account or streaming action.
                            let id = Id::unique(("bp-gap1a-readout", section, index, label.as_str()));
                            let local_disclosure = security_grouped && index == 0;
                            let r = if local_disclosure {
                                w201_security_summary(&q, pos2(x, y), width, style.unit, &value,
                                    security_more_open, bp.focus.current == Some(id))
                            } else if section == FAMILY_READOUT {
                                style.family_readout(&q, pos2(x, y), width, &label, &value,
                                    family_readout::is_role_row(&label, &value), bp.focus.current == Some(id))
                            } else {
                                style.readout(&q, pos2(x, y), width, &label, &value,
                                    false, section == GAME_RECORDING, bp.focus.current == Some(id))
                            };
                            let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                            rendered_rows.push(bounds);
                            first_row.get_or_insert(bounds);
                            let hit = body_input.focus_item(&mut bp.focus, &child, id, r, row_clip);
                            if local_disclosure {
                                let activation = body_input.activate(&child, id, &hit, r, None);
                                if activation != Activation::None {
                                    ui.ctx().data_mut(|d| d.insert_temp(security_more_id, !security_more_open));
                                    body_input.confirm(child.ctx(), activation);
                                }
                            }
                            if hit.focused {
                                bp.settings.last_row_index = Some(rendered_rows.len() - 1);
                                reveal = Some(bounds);
                            }
                            y = r.bottom() + row_gap;
                            continue;
                        }
                        if controller_inventory && index == 0 {
                            if calibrated {
                                let title = settings_paint::section_subheader_rect(pos2(x, y), width, control_scale, true);
                                let title_rect = if value.is_empty() {
                                    title
                                } else {
                                    Rect::from_min_max(title.min, pos2(title.left() + title.width() * 0.8, title.bottom()))
                                };
                                settings_paint::paint_section_subheader(
                                    &q,
                                    title_rect,
                                    &label,
                                    w::font_medium(16.0 * control_scale),
                                    control_scale,
                                );
                                if !value.is_empty() {
                                    let cy = title.center().y - 0.5 * control_scale;
                                    paint::line(
                                        &q,
                                        pos2(title.right(), cy),
                                        Align2::RIGHT_CENTER,
                                        &value,
                                        field_note_font.clone(),
                                        steam_skin_settings::COLOR_SETTING_SECONDARY,
                                        title.width() * 0.18,
                                    );
                                }
                                y = title.bottom();
                            } else {
                                let title = steam_controller_heading_rect(pos2(x, y), width, control_scale, false);
                                paint_steam_controller_heading(&q, title, &label,
                                    Some((&value, field_note_font.clone())), control_scale);
                                y = title.bottom() + row_gap;
                            }
                            continue;
                        }
                        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
                        // Read-only status rows must be reachable with a controller too.
                        if section == SYSTEM
                            || (cfg!(all(target_os = "linux", target_arch = "aarch64")) && (matches!(section, LIBRARY | STORAGE) || (section == DOWNLOADS && steam_launcher)))
                        {
                            let storage_info = section == STORAGE;
                            let status_s = if calibrated { row_scale } else { s };
                            let pad = if steam_skin {
                                steam_skin_settings::settings_field_inset(width, status_s)
                            } else {
                                16.0 * s
                            };
                            let full = if steam_skin && !storage_info {
                                (width - 2.0 * pad).max(1.0)
                            } else if calibrated && storage_info {
                                (width - 2.0 * pad).max(40.0)
                            } else {
                                (width - 32.0 * s).max(40.0)
                            };
                            let id = Id::unique(("bp-status", section, label.as_str()));
                            let (text_col, dim_col) = if steam_skin {
                                (steam_skin_settings::COLOR_SETTING_LABEL, steam_skin_settings::COLOR_SETTING_SECONDARY)
                            } else {
                                (f.t.text, f.t.text_dim)
                            };
                            let update_status = section == SYSTEM && steam_skin && steam_launcher
                                && in_system_updates;
                            // Cache failure plus prior observation needs as many wrapped lines as
                            // its actual text, independently of the OS Updates group or scale.
                            let cache_status = section == SYSTEM && steam_skin && steam_launcher
                                && label == system::cache_status_label();
                            // Use the existing measured two-field layout at every text scale;
                            // version strings can have long, unbroken distribution suffixes.
                            let device_version = section == SYSTEM && in_system_device
                                && system_device_version_label(&label, i18n::language());
                            let expanded_status_text = (update_status || cache_status || (device_version && steam_skin))
                                .then_some(text);
                            let system_status = if expanded_status_text.is_some() {
                                Some(if device_version {
                                    SettingsPageLayout::layout_steam_system_device_status_fields(
                                        &q, &label, &value, width, control_scale, false, expanded_status_text)
                                } else {
                                    SettingsPageLayout::layout_steam_system_status_fields(
                                        &q, &label, &value, width, control_scale, false, expanded_status_text)
                                })
                            } else {
                                (section == SYSTEM && steam_skin && !bp.in_game() && text == 1.0)
                                    .then(|| layout_steam_system_status(&q, &label, &value, width, control_scale))
                            };
                            let use_tall_update_card = take_tall_system_card(&mut update_card_remaining)
                                && !update_status;
                            let last_notice=if storage_info && steam_skin
                                && downloads::confirmed_empty_volume_notice_matches(bp, f, ui.ctx(), &label, &value)
                            {
                                Some(super::storage_last_notice_galley(&q, &label, &value, field_label_font.clone(), full))
                            }else{None};
                            let (h, status_galley) = if let Some(g)=last_notice.as_ref(){
                                ((g.size().y+20.0*status_s).max(64.0*status_s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX),None)
                            }else if let Some(status) = system_status.as_ref() {
                                (if use_tall_update_card { gap2_system_card_height(status.height, control_scale, false) } else { status.height }, None)
                            } else if storage_info && text == 1.0 {
                                (if calibrated { (64.0 * status_s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX) } else { 98.0 * s }, None)
                            } else {
                                let font = if steam_skin { field_label_font.clone() } else { w::font(17.5 * s) };
                                let g = layout_wrapped(&q, &format!("{label} · {value}"), font, text_col, full,
                                    settings_text_rows(steam_skin, 3));
                                let h = if steam_skin {
                                    steam_field_height(g.size().y, 0.0, false, s)
                                } else {
                                    (g.size().y + 20.0 * s).max(76.0 * s)
                                };
                                (h, Some(g))
                            };
                            let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                            y += h + row_gap;
                            let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                            let row_idx = rendered_rows.len();
                            rendered_rows.push(bounds);
                            first_row.get_or_insert(bounds);
                            let hit = if steam_skin {
                                steam_settings_row_item(&mut bp.focus, &child, &q, id, r, row_clip, status_s, calibrated || gap2)
                            } else {
                                let hit = bp.focus.item(&child, id, r, row_clip, Place::Bar);
                                q.rect_filled(r, paint::radius(14.0 * s), f.t.surface.gamma_multiply(0.55));
                                hit
                            };
                            if hit.focused {
                                bp.settings.last_row_index = Some(row_idx);
                                if !steam_skin {
                                    bp.focus.ring_around_clipped(r, 14.0 * s, row_clip);
                                }
                                reveal = Some(bounds);
                            }
                            offer_system_device_version(
                                child.ctx(), id, device_version,
                                body_input.active && child.is_enabled() && hit.focused,
                                r, row_clip.intersect(q.clip_rect()), &label, &value,
                            );
                            if let Some(g)=last_notice{
                                let ink=if hit.focused{SpPalette::HIGH_EMPHASIS}else{text_col};
                                let clip=r.intersect(row_clip).intersect(q.clip_rect());
                                if clip.is_positive(){q.with_clip_rect(clip).galley(
                                    pos2(r.left()+pad,r.center().y-g.size().y*0.5),g,ink);}
                            }else if storage_info {
                                // The right-hand column clipped both free-space values
                                // at 1080p in Chinese. Keep the amount on its own line.
                                if calibrated {
                                    let left_x = r.left() + pad;
                                    let val_ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { text_col };
                                    paint::line(&q, pos2(left_x, r.top() + 20.0 * status_s), Align2::LEFT_CENTER,
                                        &label, w::font(12.5 * status_s), dim_col, full);
                                    paint::line(&q, pos2(left_x, r.bottom() - 21.0 * status_s), Align2::LEFT_CENTER,
                                        &value, w::font_medium(15.5 * status_s), val_ink, full);
                                } else {
                                    let left_x = r.left() + 16.0 * s;
                                    paint::line(&q, pos2(left_x, r.top() + 26.0 * s), Align2::LEFT_CENTER,
                                        &label, w::font_medium(18.0 * s), dim_col, full);
                                    paint::line(&q, pos2(left_x, r.top() + 66.0 * s), Align2::LEFT_CENTER,
                                        &value, w::font_semibold(20.0 * s), text_col, full);
                                }
                            } else if let Some(status) = system_status {
                                // The same existing bp-status ID, row hit rectangle and
                                // reveal path remain in use, with no new action.
                                let status = if (calibrated || update_status) && hit.focused {
                                    if device_version {
                                        SettingsPageLayout::layout_steam_system_device_status_fields(
                                            &q, &label, &value, width, control_scale, true, expanded_status_text)
                                    } else {
                                        SettingsPageLayout::layout_steam_system_status_fields(
                                            &q, &label, &value, width, control_scale, true, expanded_status_text)
                                    }
                                } else {
                                    status
                                };
                                if device_version {
                                    SettingsPageLayout::paint_steam_system_device_status(&q, r, status);
                                } else {
                                    SettingsPageLayout::paint_steam_system_status(&q, r, status);
                                }
                            } else if let Some(g) = status_galley {
                                let at = pos2(r.left() + pad, r.center().y - g.size().y * 0.5);
                                if steam_skin {
                                    let ink = r.shrink2(vec2(pad, 0.0)).intersect(q.clip_rect());
                                    q.with_clip_rect(ink).galley(at, g, text_col);
                                } else {
                                    q.galley(at, g, text_col);
                                }
                            }
                            continue;
                        }
                        if steam_skin {
                            let info_s = row_scale;
                            let pad_x = steam_skin_settings::settings_field_inset(width, info_s);
                            let inner_w = (width - 2.0 * pad_x).max(1.0);
                            let label_font = settings_paint::with_text_scale(
                                if calibrated { w::font(16.0 * info_s) } else { w::font_semibold(16.0 * info_s) }, text);
                            let val_font = settings_paint::with_text_scale(
                                if calibrated { w::font(16.0 * info_s) } else { w::font_semibold(15.0 * info_s) }, text);
                            // Large text and long values use the very same galleys
                            // for measuring and drawing. Their full height feeds
                            // the real scroller, including following Save/Cancel.
                            let val_w = paint::text_width(&q, &value, val_font.clone());
                            let label_room = if value.is_empty() { inner_w } else {
                                (inner_w - val_w - 16.0 * info_s).max(1.0)
                            };
                            let needs_wrap = text != 1.0 || value.contains('\n') || label.contains('\n')
                                || val_w > inner_w * 0.45
                                || paint::text_width(&q, &label, label_font.clone()) > label_room;
                            if needs_wrap {
                                let (label_g, val_g) = native_wrapped_info(
                                    &q, &label, &value, label_font, val_font, inner_w,
                                );
                                let label_h = label_g.size().y;
                                let val_h = val_g.size().y;
                                let h = SettingsPageLayout::steam_wrapped_info_row_height(label_h, val_h, info_s);
                                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                                y += h + row_gap;
                                steam_skin_settings::paint_wrapped_settings_info(
                                    &q, r, pad_x, label_g, val_g, info_s,
                                );
                            } else {
                                let base_h = if calibrated { 46.5 } else { steam_skin_settings::STANDARD_ROW_HEIGHT };
                                let h = (base_h * info_s)
                                    .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                                let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                                y += h + row_gap;
                                steam_skin_settings::paint_settings_value_row(&q, r, &label, None, &value, false);
                            }
                            continue;
                        }
                        let (info_label_col, info_val_col, info_bg, info_rad) =
                            (f.t.text_dim, f.t.text, f.t.surface.gamma_multiply(0.55), paint::radius(14.0 * s));
                        let label_g = layout_wrapped(&q, &label, w::font_semibold(21.0 * s), info_label_col, (width * 0.54 - 24.0 * s).max(60.0), 2);
                        let val_g = layout_wrapped(&q, &value, w::font_medium(21.0 * s), info_val_col, (width * 0.42 - 24.0 * s).max(60.0), 3);
                        let h = (label_g.size().y.max(val_g.size().y) + 32.0 * s).max(76.0 * s);
                        let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                        y += h + row_gap;
                        q.rect_filled(r, info_rad, info_bg);
                        q.galley(pos2(r.left() + 24.0 * s, r.center().y - label_g.size().y * 0.5), label_g, info_label_col);
                        let vr = Align2::RIGHT_CENTER.anchor_size(pos2(r.right() - 24.0 * s, r.center().y), val_g.size());
                        q.galley(vr.min, val_g, info_val_col);
                    }
                    Row::StorageTabs { tabs, selected } => {
                        storage_volume_in_pass = Some(selected.clone());
                        let scale = primitives::sanitize_scale(row_scale);
                        let gap = 5.0 * scale;
                        let wide = width.max(1.0);
                        let w = (253.0 * scale).min(wide);
                        let title_offset = if w >= 96.0 * scale { 47.0 * scale } else { 4.0 * scale };
                        let available = (w - title_offset - 12.0 * scale).max(1.0);
                        let labels: Vec<_> = tabs.iter().map(|tab| {
                            let badge = if tab.preferred { 18.0 * scale } else { 0.0 };
                            let title = storage_details::storage_text_galley(&q, &tab.title,
                                field_label_font.clone(), (available - badge).max(1.0));
                            let subtitle = tab.subtitle();
                            let capacity = storage_details::storage_text_galley(&q, &subtitle,
                                field_note_font.clone(), available);
                            (title, capacity)
                        }).collect();
                        let normal_floor=(50.0 * scale).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                        let ideal = labels.iter().map(|(title, capacity)|
                            title.size().y + capacity.size().y + 10.0 * scale)
                            .fold(normal_floor, f32::max);
                        let (h,compact)=storage_tab_reach_height(ideal,normal_floor,storage_action_height);
                        // At normal width preserve the exact old insets.
                        // Compact/narrow targets reserve the badge and ordinal
                        // even when there is room for only one readable line.
                        let title_offset=if compact && w<96.0*scale{title_offset.min(w*0.08)}else{title_offset};
                        let compact_badge_scale=scale.min(w/40.0).min(h/36.0);
                        let compact_available=(w-title_offset-(12.0*scale).min(w*0.08)).max(1.0);
                        let labels=if compact{
                            tabs.iter().enumerate().map(|(i,tab)|{
                                let badge=if tab.preferred{18.0 * compact_badge_scale}else{0.0};
                                let title=storage_tab_compact_galley(&q,i,tab,field_label_font.clone(),
                                    (compact_available-badge).max(1.0),(h-4.0*scale).max(1.0));
                                let subtitle=tab.subtitle();
                                let capacity=storage_tab_one_line(&q,&subtitle,field_note_font.clone(),compact_available);
                                (title,capacity)
                            }).collect::<Vec<_>>()
                        }else{labels};
                        let per_row = (((wide + gap) / (w + gap)).floor() as usize).max(1);
                        let ids: Vec<Id> = tabs.iter().map(|tab| tab.key.tab_id()).collect();
                        let source = bp.focus.direction_source().map(|(id, _)| id);
                        let horizontal_origin = source.and_then(|id| ids.iter().position(|x| *x == id));
                        let horizontal_dir = match (horizontal_origin, dir) {
                            (Some(_), Some(Dir::Left)) => Some(false),
                            (Some(_), Some(Dir::Right)) => Some(true),
                            _ => None,
                        };
                        let horizontal = horizontal_origin.zip(horizontal_dir)
                            .and_then(|(i, forward)| storage_tab_neighbor(i, ids.len(), forward));
                        let current = tabs.iter().position(|tab| tab.key == selected);
                        let shoulder_dir = match (current, f.lb, f.rb) {
                            (Some(_), true, false) => Some(false),
                            (Some(_), false, true) => Some(true),
                            _ => None,
                        };
                        let shoulder = current.zip(shoulder_dir)
                            .and_then(|(i, forward)| storage_tab_neighbor(i, tabs.len(), forward));
                        let direction = horizontal_dir.or(shoulder_dir);
                        let enabled = !skin_overlay && child.is_enabled() && !settings_dropdown_open(bp)
                            && body_input.active && w>=steam_skin_settings::MIN_TOUCH_TARGET_PX
                            && h>=steam_skin_settings::MIN_TOUCH_TARGET_PX;
                        let ctx = child.ctx();
                        let frame = ctx.cumulative_frame_nr();
                        let clip = row_clip.intersect(child.clip_rect()).intersect(ctx.content_rect());
                        let native_reservation = body_input.native && steam_skin && steam_launcher && section == STORAGE
                            && bp.page() == Page::Settings && bp.settings.storage_detail_parent.is_none()
                            && !skin_overlay && !settings_dropdown_open(bp) && child.is_enabled() && child.is_visible()
                            && ctx.viewport_id() == egui::ViewportId::ROOT && ctx.current_pass_index() == 0
                            && !ctx.will_discard() && crate::bigpicture::handoff::focused(ctx);
                        let state = &f.app.state;
                        let scope = super::StorageTabStepScope {
                            session: Id::unique((crate::offline_ui::session_owner(state), state.steam_id,
                                state.launch_epoch, state.connection_attempt, bp.page_focus_epoch, bp.page_since.to_bits())),
                            viewport: ctx.viewport_id(), selected: selected.clone(),
                            roster: tabs.iter().map(|t| t.key.clone()).collect(),
                            // Subpixel normalization removes floating cancellation
                            // of y = unscrolled_y - pos; actual whole-target checks
                            // still use the exact present rect and clip.
                            geometry: Rect::from_min_size(pos2(x, ((y + pos) * 64.0).round() / 64.0), vec2(w,h)),
                            clip, per_row, gap,
                            paint: Id::unique((scale.to_bits(), text.to_bits(), ctx.pixels_per_point().to_bits(),
                                i18n::language().steam_name())),
                        };
                        let prior = storage_tab_prior.take();
                        let origin = if dir.is_some() { source.or(bp.focus.current) } else { bp.focus.current };
                        let pending = prior.as_ref().filter(|_| native_reservation)
                            .and_then(|p| p.matching_target(&scope, frame, origin).map(|index| (index,p.forward)));
                        let pointer = child.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down()
                            || i.pointer.primary_released());
                        let manual = f.stick_scroll != 0.0 || f.lt || f.rt
                            || child.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO);
                        let conflicting = body_input.native && ((horizontal_dir.is_some() && (f.lb || f.rb))
                            || (f.lb && f.rb) || (dir.is_some() && horizontal_dir.is_none() && shoulder_dir.is_some()));
                        let invalid_pending_edge = native_reservation && pending.is_none() && direction.is_some()
                            && prior.as_ref().is_some_and(|p| origin == Some(p.target.tab_id()));
                        let candidate = if enabled {
                            super::storage_tab_step_destination(pending, direction, horizontal, shoulder)
                        } else { None };
                        // A combined with a volume step must not launch the
                        // old selected card or become the fresh completion.
                        let mixed_confirm = (candidate.is_some()
                            || (body_input.native && (conflicting || invalid_pending_edge))) && bp.focus.take_press();
                        let suppress = body_input.native && (conflicting || invalid_pending_edge
                            || (direction.is_some() && pointer) || mixed_confirm);
                        let step = if suppress { None } else { candidate };
                        let keep_pending = native_reservation && !pointer && !manual && !suppress
                            && !matches!(dir, Some(Dir::Up | Dir::Down))
                            && pending.is_some_and(|(_, forward)| direction.is_none_or(|d| d == forward));
                        let mut next_pending = if keep_pending {
                            prior.clone().map(|mut p| { p.frame = frame; p })
                        } else { None };
                        if suppress || (prior.is_some() && !keep_pending) {
                            dropdowns::W21BodyInput::retire_storage_tab_pointer(ctx, &ids);
                        }
                        let reversed_at_boundary = pending.is_some_and(|(_, forward)|
                            direction.is_some_and(|d| d != forward)) && step.is_none();
                        if (suppress || reversed_at_boundary) && prior.is_some()
                            && origin.is_some_and(|o| ids.contains(&o)) {
                            // Retire the stale/mixed edge and return to the real
                            // selected origin, never let a stale B source jump C.
                            if let Some(i) = current { bp.focus.redirect_direction(ids[i]); }
                        }
                        if let Some(i) = step { bp.focus.redirect_direction(ids[i]); }
                        bp.settings.storage_volume_tab_ids = ids.clone();
                        let mut qa_volumes = (enabled && section == STORAGE
                            && crate::bigpicture::qa_state::native_visit_enabled())
                            .then(|| storage_details::RootVolumeQa::new(&ids)).flatten();
                        for (i, tab) in tabs.iter().enumerate() {
                            let r = Rect::from_min_size(
                                pos2(x + (i % per_row) as f32 * (w + gap),
                                     y + (i / per_row) as f32 * (h + gap)), vec2(w, h));
                            let id = ids[i];
                            let active = tab.key == selected;
                            let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                            rendered_rows.push(bounds);
                            first_row.get_or_insert(bounds);
                            let hit = body_input.focus_item(&mut bp.focus, &child, id, r,
                                if enabled { row_clip } else { Rect::NOTHING });
                            if let Some(response) = &hit.response {
                                response.widget_info(|| egui::WidgetInfo::selected(
                                    egui::WidgetType::Button, enabled, active, tab.accessible_label()));
                            }
                            if hit.focused {
                                bp.settings.last_row_index = Some(rendered_rows.len() - 1);
                                reveal = Some(bounds);
                            }
                            if active || hit.focused {
                                let tint = Color32::from_white_alpha(if hit.focused { 55 } else { 38 });
                                q.rect_filled(r, paint::radius(h * 0.5), tint);
                            }
                            let ink = if active { Color32::WHITE } else {
                                steam_skin_settings::COLOR_SETTING_SECONDARY
                            };
                            if w >= 96.0 * scale {
                                tab.paint_device(&q, pos2(r.left() + 25.0 * scale, r.center().y), scale, ink);
                            }
                            let (title, capacity) = &labels[i];
                            let label_x = r.left() + title_offset;
                            let gap_text = 2.0 * scale;
                            let capacity_visible=!compact || title.size().y+capacity.size().y+gap_text<=h-4.0*scale;
                            let label_h=title.size().y+if capacity_visible{capacity.size().y+gap_text}else{0.0};
                            let label_y = r.center().y - label_h / 2.0;
                            let tab_p = q.with_clip_rect(r.intersect(row_clip));
                            let title_rect=Rect::from_min_size(pos2(label_x,label_y),title.size());
                            // Keep the same star in normal geometry. In the
                            // compact case reserve its stable trailing anchor,
                            // independent of any ellipsized volume text.
                            let badge_rect=if compact{
                                Rect::from_min_size(pos2(r.right()-22.0*compact_badge_scale,label_y),vec2(0.0,title.size().y))
                            }else{title_rect};
                            tab.paint_preference(&tab_p,badge_rect,if compact{compact_badge_scale}else{scale});
                            tab_p.galley(pos2(label_x, label_y), title.clone(), if active { Color32::WHITE }
                                else { steam_skin_settings::COLOR_SETTING_LABEL });
                            if capacity_visible{
                                tab_p.galley(pos2(label_x, label_y + title.size().y + gap_text),
                                    capacity.clone(), if active { Color32::WHITE }
                                    else { steam_skin_settings::COLOR_SETTING_SECONDARY });
                            }
                            if let Some(qa) = &mut qa_volumes {
                                qa.observe(i, id, active, hit.focused, enabled && child.is_visible()
                                    && row_clip.contains_rect(r) && child.clip_rect().contains_rect(r)
                                    && child.is_rect_visible(r));
                            }
                            let activation = if suppress { Activation::None } else {
                                body_input.activate_scoped(&child, id, &hit, r, None, clip,
                                    body_input.native.then(|| scope.pointer_scope(&tab.key)))
                            };
                            let step_visible = if step == Some(i) && (!body_input.native || !mixed_confirm) {
                                use dropdowns::W21StorageTabStep as Step;
                                match body_input.storage_tab_step(&child, id, &hit, r, clip) {
                                    Step::Select => true,
                                    Step::Reveal => {
                                        // The existing body edge really asked to reveal
                                        // this exact clipped target. Never select it
                                        // from a scroll settling or neutral repaint.
                                        if native_reservation && !manual
                                            && let Some(forward) = direction {
                                            next_pending = Some(super::StorageTabReveal {
                                                scope: scope.clone(), target: tab.key.clone(), forward, frame,
                                            });
                                        }
                                        false
                                    }
                                    Step::Blocked => false,
                                }
                            } else { false };
                            if enabled && storage_row_whole(r,clip)
                                && (step_visible || (step.is_none() && activation != Activation::None)) {
                                volume_pick = Some(Act::SelectStorageVolume { before: selected.clone(), after: tab.key.clone() });
                                body_input.confirm(child.ctx(), activation);
                                next_pending = None;
                            }
                        }
                        if volume_pick.is_none() && native_reservation
                            && let Some(pending) = next_pending
                            && bp.focus.current == Some(pending.target.tab_id())
                        {
                            ctx.data_mut(|d| d.insert_temp::<super::StorageTabReservation>(super::storage_tab_reveal_key(), Some(pending)));
                        }
                        if volume_pick.is_none()
                            && let Some((focus, receipt)) = qa_volumes.and_then(|qa| qa.finish()) {
                            crate::bigpicture::qa_state::record_native_visit(bp, f.app, &child, focus, None, receipt);
                        }
                        y += ids.len().div_ceil(per_row) as f32 * (h + gap) + row_gap;
                        if compact {
                            // All original selection pills have already been
                            // registered and painted. Long names cannot push
                            // a sibling target down or expand its hit rectangle.
                            // Read the complete title/type/capacity/default badge
                            // in this separate scrollable, non-action surface.
                            let pad=(8.0*scale).min((width*0.15).max(1.0));
                            for (i,tab) in tabs.iter().enumerate(){
                                let full=storage_tab_full_readout(i,tab);
                                let galley=storage_details::storage_text_galley(&q,&full,
                                    field_label_font.clone(),(width-2.0*pad).max(1.0));
                                let (parts,span)=storage_tab_readout_spans(galley.size().y+2.0*pad,storage_action_height);
                                let start=y;
                                for part in 0..parts{
                                    let rect=Rect::from_min_size(pos2(x,y),vec2(width,span));
                                    let id=ids[i].with(("storage-volume-readout",part));
                                    let bounds=(id,rect.top()-row_top,rect.bottom()-row_top);
                                    rendered_rows.push(bounds);
                                    // Logical reading anchors can be revealed
                                    // with a controller, but never register a
                                    // pointer action or spend a selection edge.
                                    let hit=body_input.focus_item(&mut bp.focus,&child,id,rect,Rect::NOTHING);
                                    if hit.focused{
                                        bp.settings.last_row_index=Some(rendered_rows.len()-1);
                                        reveal=Some(bounds);
                                        let shown=rect.intersect(row_clip);
                                        if shown.is_positive(){
                                            q.rect_filled(shown,paint::radius(4.0*scale),Color32::from_white_alpha(24));
                                        }
                                    }
                                    y+=span;
                                }
                                // The unchanged full galley is painted once,
                                // without ellipsis or a tooltip dependency;
                                // the existing body scroller exposes all text.
                                let detail=Rect::from_min_max(pos2(x,start),pos2(x+width,y));
                                let clip=detail.intersect(row_clip);
                                if clip.is_positive(){
                                    q.with_clip_rect(clip).galley(pos2(x+pad,start+pad),galley,
                                        steam_skin_settings::COLOR_SETTING_LABEL);
                                }
                                y+=row_gap;
                            }
                        }
                    }
                    Row::StorageBar { label, detail, segments } => {
                        if steam_skin && section == STORAGE
                            && let Some(capacity) = storage_volume_in_pass.as_ref()
                                .and_then(|volume| storage_details::root_capacity(child.ctx(), volume))
                        {
                            let (after_legend, other) = storage_details::paint_root_capacity(
                                &q, pos2(x, y), width, row_scale, text, &label, &capacity, steam_launcher);
                            y = after_legend;
                            if let Some(rect) = other
                                && let Some(volume) = storage_volume_in_pass.as_ref()
                            {
                                let id = storage_details::root_other_info_id(volume);
                                let scope = storage_details::RootOtherInfoVisit {
                                    visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(), opener: id,
                                };
                                let heading = storage_details::root_other_info_heading();
                                paint::qa_record_control(&q, rect.intersect(row_clip), &heading);
                                let bounds = (id, rect.top() - row_top, rect.bottom() - row_top);
                                let index = rendered_rows.len();
                                rendered_rows.push(bounds);
                                first_row.get_or_insert(bounds);
                                let hit = body_input.focus_item(&mut bp.focus, &child, id, rect, row_clip);
                                if body_input.active && child.is_enabled() {
                                    storage_other_info_scope = Some(scope);
                                }
                                let mut open = storage_other_info_scope.is_some()
                                    && bp.settings.storage_other_info == storage_other_info_scope;
                                if let Some(response) = &hit.response {
                                    response.widget_info(|| egui::WidgetInfo::selected(
                                        egui::WidgetType::Button, body_input.active, open, heading.clone()));
                                }
                                if hit.focused {
                                    bp.settings.last_row_index = Some(index);
                                    reveal = Some(bounds);
                                    q.rect_stroke(rect, paint::radius(4.0 * row_scale),
                                        egui::Stroke::new(1.5 * row_scale, SpPalette::HIGH_EMPHASIS), egui::StrokeKind::Inside);
                                }
                                let activation = body_input.activate(&child, id, &hit, rect, Some(rect));
                                if activation != Activation::None && storage_other_info_scope.is_some() {
                                    open = !open;
                                    bp.settings.storage_other_info = open.then_some(scope);
                                    body_input.confirm(child.ctx(), activation);
                                    child.ctx().request_repaint();
                                }
                                if open {
                                    y = storage_details::paint_root_other_info(
                                        &q, row_clip, rect, Some(y), row_scale, text).unwrap_or(y);
                                } else if body_input.active && !body_input.scrolling
                                    && row_clip.contains_rect(rect) && child.rect_contains_pointer(rect)
                                    && !child.input(|i| i.pointer.primary_down() || i.pointer.primary_released())
                                {
                                    storage_other_hover = Some((scope, rect, row_scale));
                                }
                            }
                            y += row_gap;
                        } else {
                            let styled = steam_skin && calibrated;
                            let card_scale = if styled { row_scale } else { s };
                            let floor = ((if styled { 82.0 } else { 110.0 }) * card_scale)
                                .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                            let inset = if styled {
                                steam_skin_settings::settings_field_inset(width, card_scale)
                            } else { 18.0 * card_scale };
                            let bar_height = if styled {
                                (8.0 * card_scale).max(6.0)
                            } else { (16.0 * card_scale).max(10.0) };
                            let label_font = if styled { w::font_medium(13.5 * card_scale) }
                                else { w::font_semibold(18.0 * card_scale) };
                            let detail_font = w::font((if styled { 12.5 } else { 14.5 }) * card_scale);
                            let layout = storage_details::StorageFallbackLayout::new(
                                &q, width, floor, inset, 5.0 * card_scale, bar_height,
                                &label, &detail, settings_paint::with_text_scale(label_font, text),
                                settings_paint::with_text_scale(detail_font, text),
                            );
                            let r = Rect::from_min_size(pos2(x, y), vec2(width, layout.height));
                            y += layout.height + row_gap;
                            let (label_ink, detail_ink) = if steam_skin {
                                steam_skin_settings::paint_settings_field_card(&q, r, false, card_scale);
                                (steam_skin_settings::COLOR_SETTING_LABEL, steam_skin_settings::COLOR_SETTING_SECONDARY)
                            } else {
                                q.rect_filled(r, paint::radius(14.0 * card_scale), f.t.surface.gamma_multiply(0.65));
                                (f.t.text, f.t.text_dim)
                            };
                            let bar = layout.bar_rect(r);
                            if styled { settings_paint::paint_storage_bar(&q, bar, &segments, card_scale); }
                            else { steam_skin_settings::paint_storage_breakdown_bar(&q, bar, &segments); }
                            layout.paint_text(&q, r, label_ink, detail_ink);
                        }
                    }
                    Row::ColorPreview { params, hdr_bypass } => {
                        let preview_s = if calibrated { row_scale } else { s };
                        let h = (if calibrated { 64.0 } else { 76.0 } * preview_s)
                            .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
                        let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                        y += h + row_gap;
                        if steam_skin {
                            steam_skin_settings::paint_settings_field_card(&q, r, false, preview_s);
                        } else {
                            q.rect_filled(r, paint::radius(14.0 * s), f.t.surface.gamma_multiply(0.65));
                        }
                        let pad_x = if calibrated {
                            steam_skin_settings::settings_field_inset(r.width(), preview_s)
                        } else {
                            18.0 * s
                        };
                        let pad_y = if calibrated { 12.0 * preview_s } else { 14.0 * s };
                        let swatch_rect = Rect::from_min_size(
                            pos2(r.left() + pad_x, r.top() + pad_y),
                            vec2((r.width() - 2.0 * pad_x).max(40.0), (r.height() - 2.0 * pad_y).max(20.0)),
                        );
                        crate::bigpicture::color_pass::paint_color_preview_swatches(&mut child, swatch_rect, &params, hdr_bypass);
                    }
                    Row::Toggle { key, label, note, on, enabled, act } => {
                        let email_row=steam_skin && steam_launcher && section==NOTIFICATIONS
                            && notification_provider::notification_email::owns(&key);
                        let fixed_mail_fallback=steam_skin && section==NOTIFICATIONS
                            && notification_provider::fixed_email_fallback(&key);
                        let account_fallback=steam_skin && section==NOTIFICATIONS
                            && (notification_provider::matrix_position(&key).is_some() || fixed_mail_fallback);
                        let screenshot_row = steam_skin && steam_launcher && section == OVERLAY
                            && super::in_game::screenshot_key(&key);
                        let toggle_id = Id::unique(("bp-set-row", section, key.as_str()));
                        let pre_focused = steam_skin && bp.focus.current == Some(toggle_id);
                        let known_email = email_row && notification_provider::notification_email::known_option(&key);
                        let held_locked = !enabled && ((account_fallback && !fixed_mail_fallback) || known_email)
                            && hold_account_cell(bp, &child, toggle_id, known_email);
                        // Specialized notification fallbacks keep their own
                        // existing visual policy. HC never changes permission.
                        let high_contrast = body_high_contrast && !account_fallback;
                        let readable_locked_reason = locked_auto_resolution_reason(
                            steam_skin && steam_launcher, section, &key, enabled)
                            || unavailable_appearance_reason(steam_skin && steam_launcher, section, &key, enabled)
                            || (steam_skin && steam_launcher && section == APPEARANCE && !enabled
                                && super::startup_movie_cards::fixed_toggle_key(&key)) || (screenshot_row && !enabled);
                        let toggle_label_col = |focused: bool| {
                            if steam_skin {
                                ordinary_toggle_ink(enabled, focused, high_contrast, readable_locked_reason).0
                            } else if enabled {
                                f.t.text
                            } else {
                                f.t.text_faint
                            }
                        };
                        let mut label_col = toggle_label_col(pre_focused);
                        let toggle_note_col = |focused: bool| {
                            if steam_skin {
                                ordinary_toggle_ink(enabled, focused, high_contrast, readable_locked_reason).1
                            } else { f.t.text_dim }
                        };
                        let mut note_col = toggle_note_col(pre_focused);
                        // Keep each original note on focus, in expanded view or for a disabled control.
                        let brief = security_grouped && !security_more_open && enabled
                            && matches!(key.as_str(), "sec-pin-wake" | "sec-pin-desktop")
                            && bp.focus.current != Some(toggle_id);
                        let nickname_preview = steam_skin && steam_launcher && section == FRIENDS_CHAT
                            && key == "friends-nickname-parens";
                        let label = if nickname_preview {
                            t!("Append nicknames to friends' names").to_owned()
                        } else { label };
                        let note_geometry = !nickname_preview && !brief && !note.is_empty();
                        let room = if steam_skin {
                            let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 44.0));
                            steam_skin_settings::settings_toggle_geometry(bounds, control_scale, note_geometry).label.width().max(1.0)
                        } else {
                            (width - 48.0 * s - 68.0 * s - 18.0 * s).max(80.0)
                        };
                        let label_rows = if email_row || account_fallback { usize::MAX } else if nickname_preview || (steam_skin && section == FRIENDS_CHAT
                            && (key == "friends-avatar-motion" || key.starts_with("friends-category-") || key.starts_with("friends-favorites-compact-"))) {
                            4
                        } else { settings_text_rows(steam_skin, 2) };
                        let mut label_g = layout_wrapped(&q, &label, field_label_font.clone(), label_col, room, label_rows);
                        let show_note = note_geometry && !(gap7_screen && matches!(key.as_str(), "gap7-family-copies" | "lib-whats-new"));
                        let note_rows = if email_row || account_fallback || (steam_skin && steam_launcher
                            && section == ACCESSIBILITY && key == "disp-auto-ui-scale") {
                            usize::MAX
                        } else { settings_text_rows(steam_skin, 3) };
                        let mut note_g = show_note.then(|| layout_wrapped(&q, &note, field_note_font.clone(), note_col, room,note_rows));
                        let mut note_height = note_g.as_ref().map_or(0.0, |g| g.size().y);
                        if show_note && section == APPEARANCE && key.ends_with("-resume")
                            && super::startup_movie_cards::fixed_toggle_key(&key)
                        {
                            note_height = SettingsPageLayout::startup_movie_wake_note_height(note_height, |alt| {
                                layout_wrapped(&q, alt, field_note_font.clone(), note_col, room, note_rows).size().y
                            });
                        }
                        let base_h = field_height(label_g.size().y, note_height, note_g.is_some());
                        let reader_hint=(steam_skin&&steam_launcher&&section==ACCESSIBILITY&&key=="disp-reader-enabled"
                            &&enabled&&reader_view_hint_allowed(bp,f,child.ctx()))
                            .then(||layout_reader_view_hint(&q,room,control_scale,field_note_font.clone())).flatten();
                        let hint_h=reader_hint.as_ref().map_or(0.0,|hint|hint.height+5.0*control_scale);
                        let preview_h = if nickname_preview { (44.0 * row_scale).max(36.0 * control_scale) } else { 0.0 };
                        let h = base_h + preview_h + hint_h;
                        let r = column.next(&mut y, h, row_gap);
                        // The explanatory native glyph row has no independent
                        // hit, and does not enlarge the original toggle action.
                        let action_rect=if reader_hint.is_some(){
                            Rect::from_min_max(r.min,pos2(r.right(),r.top()+base_h))
                        }else{r};
                        let (id, hit, shown) = if (email_row || account_fallback) && !enabled {
                            let hit = if held_locked {
                                bp.focus.take_press();
                                let hit = body_input.focus_item(&mut bp.focus, &child, toggle_id, action_rect, Rect::NOTHING);
                                let bounds = (toggle_id, action_rect.top()-row_top, action_rect.bottom()-row_top);
                                bp.settings.last_row_index = Some(rendered_rows.len());
                                rendered_rows.push(bounds);
                                reveal = Some(bounds);
                                hit
                            } else { Hit{focused:false,activated:false,glow:0.0,response:None} };
                            steam_skin_settings::paint_settings_field_card(&q,action_rect,hit.focused,row_scale);
                            (toggle_id,hit,action_rect)
                        } else {
                            register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, action_rect, &label)
                        };
                        if reader_hint.is_some() {
                            let bounds = reader_hint_focus_span(
                                (id, action_rect.top()-row_top, action_rect.bottom()-row_top),
                                r.bottom()-row_top, row_clip.height()-8.0*s);
                            if let Some(last)=rendered_rows.last_mut().filter(|row| row.0==id) {
                                *last=bounds;
                            }
                            if let Some(first)=first_row.as_mut().filter(|row| row.0==id) {
                                *first=bounds;
                            }
                            if hit.focused { reveal=Some(bounds); }
                        }
                        let toggle_row = if nickname_preview {
                            Rect::from_min_max(shown.min, pos2(shown.right(), (shown.top()+base_h).min(shown.bottom())))
                        } else { shown };
                        if steam_skin && enabled && hit.focused != pre_focused {
                            label_col = toggle_label_col(hit.focused);
                            label_g = layout_wrapped(&q, &label, field_label_font.clone(), label_col, room, label_rows);
                        }
                        // Focus can change at item registration (pointer/pad).
                        // Re-layout only this locked reason with the actual
                        // final hit color; text metrics and the action remain unchanged.
                        if readable_locked_reason && hit.focused != pre_focused {
                            note_col = toggle_note_col(hit.focused);
                            note_g = show_note.then(|| layout_wrapped(&q, &note, field_note_font.clone(), note_col, room,note_rows));
                        }
                        if steam_skin {
                            // Match the actual below-toggle card surface without
                            // registering the explanatory strip as an action.
                            if reader_hint.is_some(){
                                steam_skin_settings::paint_settings_field_card(&q,r,hit.focused,row_scale);
                            }
                            let geom = steam_skin_settings::settings_toggle_geometry(toggle_row, control_scale, note_geometry);
                            // A locked row stays static and retires any in-flight visual
                            // phase, without changing its existing action/permission gate.
                            let switch_secs = if reduced_motion || !enabled || screenshot_row { 0.0 } else { SpMotion::TOGGLE_SECS };
                            let anim_t = crate::bigpicture::steam_ui::game_menus::mt38_direct_toggle_phase(
                                &child, id.with("sp-switch"), geom.track, q.clip_rect(),
                                on, switch_secs <= 0.0,
                            );
                            if screenshot_row {
                                paint_screenshot_toggle_readout(&q, geom.track,
                                    super::in_game::screenshot_readout(f.app), enabled, hit.focused, control_scale);
                            } else if account_fallback {
                                settings_paint::paint_account_notification_checkbox(&q,geom.track,on,enabled,control_scale);
                            } else if email_row && notification_provider::notification_email::matrix_option(&key).is_some() {
                                let value=notification_provider::notification_email::matrix_value(child.ctx(),&key);
                                settings_paint::paint_account_notification_checkbox(&q,geom.track,value.unwrap_or(false),enabled&&value.is_some(),control_scale);
                            } else if enabled {
                                primitives::sp_toggle(&q, geom.track, on, hit.focused, anim_t, control_scale);
                            } else if email_row && notification_provider::notification_email::unknown(child.ctx(),&key) {
                                // No optional email flag returned: keep the switch rail without an invented Off thumb.
                                settings_paint::paint_switch_track(&q,geom.track,SpPalette::GREYNEUTRAL_10);
                            } else if section == ACCESSIBILITY
                                && matches!(key.as_str(), "disp-acc-high-contrast" | "disp-acc-reduced-motion") {
                                // The appearance file has no confirmed value. Keep the
                                // native switch slot without inventing an Off/On thumb.
                                settings_paint::paint_switch_track(&q, geom.track, SpPalette::GREYNEUTRAL_10);
                            } else {
                                steam_skin_settings::paint_locked_settings_toggle(&q, geom.track, on);
                            }
                            if steam_launcher && child.is_visible() {
                                let visible_track = geom.track.intersect(shown).intersect(q.clip_rect());
                                if section == SYSTEM && key == "sys-clock-24h" {
                                    crate::shell::protect_visible_clock_toggle(q.ctx(), visible_track);
                                } else {
                                    crate::shell::protect_visible_form_field(q.ctx(), None, Some(visible_track));
                                }
                            }
                            steam_skin_settings::paint_settings_toggle_text(
                                &q, geom.label, label_g, note_g, (label_col, note_col), s,
                            );
                            if let Some(hint)=reader_hint.as_ref(){
                                let origin=pos2(geom.label.left(),action_rect.bottom()+3.0*control_scale);
                                let clip=Rect::from_min_max(pos2(r.left(),action_rect.bottom()),r.max).intersect(row_clip).intersect(q.clip_rect());
                                if clip.is_positive(){paint_reader_view_hint(&q.with_clip_rect(clip),origin,hint,control_scale,note_col);}
                            }
                            if nickname_preview {
                                let example = model::Persona {
                                    name: t!("Example friend").into(),
                                    nickname: Some(t!("Nickname").into()),
                                    state: model::PersonaState::Online,
                                    ..Default::default()
                                };
                                let name = crate::bigpicture::steam_skin_views::friend_display_name(&example, true, on);
                                let preview = Rect::from_min_max(
                                    pos2(geom.label.left(), toggle_row.bottom()),
                                    pos2(shown.right()-((16.0*control_scale).min(shown.width()*0.12)), shown.bottom()),
                                );
                                if let Some((avatar, text_rect)) = nickname_example_geometry(preview, row_scale) {
                                    let p = q.with_clip_rect(preview.intersect(q.clip_rect()));
                                    let accent = crate::bigpicture::steam_skin_views::FriendStatus::Online.accent_color();
                                    p.rect_filled(avatar, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
                                    p.rect_filled(Rect::from_min_max(
                                        pos2(avatar.right()-(3.0*row_scale).min(avatar.width()),avatar.top()),avatar.max),
                                        egui::CornerRadius::ZERO, accent);
                                    // Anonymous silhouette, never actual profile art.
                                    let mid=avatar.center();
                                    p.circle_filled(pos2(mid.x,mid.y-avatar.height()*0.18),avatar.height()*0.15,SpPalette::GREYNEUTRAL_10);
                                    p.circle_filled(pos2(mid.x,mid.y+avatar.height()*0.24),avatar.height()*0.25,SpPalette::GREYNEUTRAL_10);
                                    let p=p.with_clip_rect(text_rect.intersect(p.clip_rect()));
                                    paint::line(&p,pos2(text_rect.left(),text_rect.top()+text_rect.height()*0.26),
                                        Align2::LEFT_CENTER,&name,w::font_semibold((14.0*row_scale).min(text_rect.height()*0.44)),if hit.focused {label_col} else {accent},text_rect.width());
                                    paint::line(&p,pos2(text_rect.left(),text_rect.top()+text_rect.height()*0.73),
                                        Align2::LEFT_CENTER,t!("Online"),w::font_medium((12.0*row_scale).min(text_rect.height()*0.40)),accent,text_rect.width());
                                }
                            }
                        } else {
                            let text_x = shown.left() + 24.0 * s;
                            let right = shown.right() - 24.0 * s;
                            let track = Rect::from_center_size(
                                pos2(right - 34.0 * s, shown.center().y), vec2(68.0 * s, 36.0 * s),
                            );
                            let switch_secs = if reduced_motion { 0.0 } else { 0.14 };
                            let k = child.ctx().animate_bool_with_time(id.with("switch"), on, switch_secs);
                            let fill = if enabled {
                                w::mix(f.t.raised, f.t.accent, k)
                            } else {
                                f.t.raised.gamma_multiply(0.5)
                            };
                            q.rect_filled(track, paint::radius(18.0 * s), fill);
                            q.circle_filled(
                                pos2(track.left() + 18.0 * s + k * 32.0 * s, track.center().y),
                                13.0 * s,
                                if enabled { Color32::WHITE } else { f.t.text_faint },
                            );
                            let total_h = label_g.size().y + note_g.as_ref().map_or(0.0, |g| 6.0 * s + g.size().y);
                            let label_y = shown.center().y - total_h * 0.5;
                            q.galley(pos2(text_x, label_y), label_g, label_col);
                            if let Some(ng) = note_g {
                                q.galley(pos2(text_x, label_y + total_h - ng.size().y), ng, note_col);
                            }
                        }
                        let primary = steam_skin.then(|| steam_skin_settings::settings_toggle_geometry(
                            toggle_row, control_scale, note_geometry).track);
                        if steam_skin && steam_launcher && key == "disp-auto-ui-scale"
                            && SettingsPageLayout::uses_scale_reveal(section, &key)
                            && hit.focused && enabled
                            && let Some(target) = body_input.display_reveal_target(r, primary)
                            && let Some((a, b)) = SettingsPageLayout::display_scale_reveal_span(target, area, row_clip, pos)
                        {
                            // Keep the same measured action in view even when the
                            // whole wrapped row cannot fit in a short aperture.
                            reveal = Some((id, a, b));
                        }
                        if email_row {
                            let stable=notification_provider::notification_email::painted(bp,f,child.ctx(),&key,
                                r,row_clip.intersect(q.clip_rect()),body_input.active&&child.is_enabled()&&child.is_visible()&&!skin_overlay,
                                !body_input.scrolling&&body_input.visible(r,primary));
                            if enabled {
                                let contact=notification_provider::notification_email::pointer_scope(bp,f,child.ctx(),&key);
                                let activation=body_input.activate_scoped(&child,id,&hit,r,primary,row_clip,contact);
                                if stable && contact.is_some() && activation!=Activation::None {
                                    route_settings_action(&mut picked,f.actions,true,None,act);
                                    body_input.confirm(child.ctx(), activation);
                                }
                                if known_email && hit.focused && body_input.active && !child.ctx().will_discard()
                                    && let Some(scope)=account_scope {
                                    let bookmark=AccountNoticeBookmark{owner:scope.0,login:scope.1,viewport:scope.3,cell:id};
                                    child.ctx().data_mut(|d|d.insert_temp(bookmark_key,bookmark));
                                    notification_provider::notification_email::record_reentry_cell(bp,f,child.ctx(),&key);
                                }
                            }
                            if enabled && hit.focused&&!stable {child.ctx().request_repaint();}
                        } else if fixed_mail_fallback {
                            // A known fixed email check is paint-only, never a delivery receipt.
                        } else if account_fallback {
                            // Tiny panes retain all labeled controls and the
                            // same exact-state gate, without pretending they
                            // have three navigable visual columns.
                            let visible=enabled && account_scope.is_some() && body_input.active && !body_input.scrolling
                                && child.is_enabled() && !child.ctx().will_discard()
                                && child.ctx().current_pass_index()==0 && body_input.visible(r,primary);
                            let witness=(id,r,on,enabled);
                            let stable=visible && account_scope.is_some_and(|scope|previous_account.as_ref()
                                .is_some_and(|prior|prior.presented(scope,account_frame,witness)));
                            if visible{account_visible.push(witness);}
                            if let Some(scope)=account_scope && body_input.active && hit.focused && !child.ctx().will_discard(){
                                let bookmark=AccountNoticeBookmark{owner:scope.0,login:scope.1,viewport:scope.3,cell:id};
                                child.ctx().data_mut(|d|d.insert_temp(bookmark_key,bookmark));
                                notification_provider::notification_email::clear_reentry_bookmark(child.ctx());
                            }
                            let contact=account_pointer_scope(on);
                            let activation=if enabled {body_input.activate_scoped(&child,id,&hit,r,primary,row_clip,contact)}
                                else {Activation::None};
                            if stable && contact.is_some() && activation!=Activation::None{
                                route_settings_action(&mut picked,f.actions,true,(!enabled).then_some(note.as_str()),act);
                            }else if visible && hit.focused && !stable{
                                child.ctx().request_repaint();
                            }
                        } else if screenshot_row && !enabled {
                            // Preserve focus/scroll reveal without dispatching a disabled
                            // screenshot preference action or announcing a confirmation.
                            let _ = body_input.activate(&child, id, &hit, action_rect, primary);
                        } else {
                            dispatch_body(&child, &mut picked, f.actions, id, &hit, action_rect, primary, true,
                                (!enabled).then_some(note.as_str()), act);
                        }
                    }
                    Row::Choice { key, label, note, value, at_start, at_end, slider_fraction, wide_slider, step } => {
                        if section == DISPLAY && display::locked_color_choice(&key) {
                            let u = control_scale;
                            let ink = SpPalette::GREYNEUTRAL_11;
                            let g = q.layout(note.clone(), field_note_font.clone(), ink, (width-24.0*u).max(1.0));
                            let label_g = q.layout(format!("{label}  {value}"), field_label_font.clone(), ink, (width-24.0*u).max(1.0));
                            let h = label_g.size().y + g.size().y + if wide_slider.is_some() { 48.0*u } else { 34.0*u };
                            let r = column.next(&mut y, h.max(54.0*u), row_gap);
                            let p = q.with_clip_rect(r.intersect(row_clip));
                            p.rect_filled(r, paint::radius(2.0*u), Color32::from_rgb(36,39,46));
                            let start = r.min + vec2(12.0*u, 8.0*u);
                            p.galley(start, label_g.clone(), ink);
                            if let Some(slider) = wide_slider {
                                let k = slider_fraction.unwrap_or_default();
                                let left = r.left()+16.0*u; let right = (r.right()-16.0*u).max(left);
                                let yy = start.y+label_g.size().y+12.0*u;
                                p.line_segment([pos2(left,yy),pos2(right,yy)], egui::Stroke::new(4.0*u,Color32::from_gray(76)));
                                p.circle_filled(pos2(left+(right-left)*k.clamp(0.0,1.0),yy),7.0*u,Color32::from_gray(142));
                                let _ = slider; // shape only: no registered focus or input.
                            } else {
                                let y = start.y + label_g.size().y + 6.0*u;
                                let selector = Rect::from_min_size(pos2(r.right()-40.0*u,y),vec2(28.0*u,14.0*u));
                                p.rect_filled(selector,paint::radius(2.0*u),Color32::from_gray(61));
                                p.add(egui::Shape::line(vec![selector.center()+vec2(-5.0*u,-2.0*u),
                                    selector.center()+vec2(0.0,2.0*u), selector.center()+vec2(5.0*u,-2.0*u)],egui::Stroke::new(1.4*u,ink)));
                            }
                            p.galley(pos2(start.x,r.bottom()-g.size().y-7.0*u),g,ink);
                            continue;
                        }

                        if steam_skin && section == STORAGE && key.starts_with(storage_details::ROOT_SORT_PREFIX)
                            && let Some(menu) = step.menu.as_ref()
                        {
                            let u = primitives::sanitize_scale(control_scale);
                            let pad = (8.0 * u).min(width * 0.12);
                            let geometry = storage_details::RootSortLayout::new(
                                &q, pos2(x + pad, y), (width - 2.0 * pad).max(1.0), u, &note, &value,
                                menu.entries.iter().map(|(_, text)| text), &field_label_font);
                            let rect = geometry.control;
                            let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row,
                                &mut reveal, &key, rect, t!("Sort"));
                            if let Some(response) = &hit.response {
                                response.widget_info(|| egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button, child.is_enabled() && !skin_overlay, &label));
                            }
                            geometry.paint(&q, u, hit.focused && !skin_overlay);
                            let visible = row_clip.contains_rect(rect);
                            let activation = body_input.activate(&child, id, &hit, rect, Some(rect));
                            let was_open = settings_dropdown_open(bp);
                            dropdowns::route_listed_setting_row(bp, child.ctx(), id, &label, &value, visible,
                                visible && !skin_overlay && child.is_enabled() && volume_pick.is_none()
                                    && activation != Activation::None, step);
                            if !was_open && settings_dropdown_open(bp) {
                                body_input.confirm(child.ctx(), activation);
                            }
                            y = rect.bottom() + row_gap;
                            continue;
                        }

                        if steam_skin && steam_launcher && section == AUDIO
                            && let Some(audio) = system::audio_slider_view(child.ctx(), &key)
                            && matches!(key.as_str(), "audio-master-volume" | "audio-mic-gain")
                        {
                            let u = control_scale;
                            let ink = if audio.enabled { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_12 };
                            let (_, _, _, reason_room) = audio_slider_layout(pos2(x, y), width, u, 0.0);
                            let readout = AudioRailReadout::new(&audio, &label, &note, i18n::language());
                            let reason = readout.measure(&q, field_note_font.clone(), ink, reason_room.width());
                            let (card, track, icon, reason_rect) = audio_slider_layout(pos2(x, y), width, u,
                                reason.as_ref().map_or(0.0, |g| g.size().y));
                            y = card.bottom() + row_gap;
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows,
                                &mut first_row, &mut reveal, &key, card, paint::qa_choice_label(&label).unwrap_or(""));
                            let p = q.with_clip_rect(shown.intersect(row_clip));
                            if let Some(response) = &hit.response {
                                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider,
                                    audio.enabled && !skin_overlay && child.is_enabled(), &readout.accessible));
                            }
                            paint_audio_rail_state(&p, icon, u, ink, key == "audio-mic-gain",
                                audio.mute, reason, reason_rect);
                            let visible = shown.intersect(row_clip);
                            let touch = track.intersect(visible);
                            let allowed = audio.enabled && !skin_overlay && child.is_enabled() && touch.is_positive()
                                && !dropdowns::settings_dropdown_open(bp)
                                && !dropdowns::settings_dropdown_closed_this_frame(bp, child.ctx())
                                && (!body_input.native || (body_input.active && !body_input.scrolling
                                    && body_input.visible(card, Some(track))));
                            // A only reveals this slider, never changes its value or plays a cue.
                            body_input.reveal_range(&child, id, &hit, card, track);
                            if audio.enabled && !skin_overlay && child.is_enabled() {
                                bp.settings.choice_ids.insert(id);
                                if !at_start { bp.settings.choice_can_step_left.insert(id); }
                            }
                            let fraction = audio.percent.map(|pct| f32::from(pct.min(audio.maximum)) / f32::from(audio.maximum.max(1)));
                            let paint_track = |p: &egui::Painter, fraction| {
                                primitives::paint_sp_slider_full_track(p, track, fraction, hit.focused && allowed, u)
                            };
                            let span = if let Some(fraction) = fraction {
                                if audio.enabled { paint_track(&p, fraction) } else {
                                    let mut faded = p.clone();
                                    faded.multiply_opacity(0.45);
                                    paint_track(&faded, fraction)
                                }
                            } else {
                                let rail = Rect::from_center_size(track.center(), vec2(track.width(), 6.0*u));
                                p.rect_filled(rail, paint::radius(3.0*u), SpPalette::SLIDER_TRACK_UNFILLED);
                                track
                            };
                            // Bind the exact drawn rail/control to this visit. Even a
                            // clipped, busy or unavailable slider suppresses false
                            // Select; only a fully shown real adjustable rail gives
                            // the horizontal D-pad Adjust hint.
                            let real_target = audio.target.as_ref().is_some_and(|target| target.serial > 0);
                            let actual_clip = row_clip.intersect(child.ctx().content_rect());
                            let steps = super::audio_footer_steps(
                                allowed && real_target && span.width() > 0.0,
                                audio.percent, audio.maximum, at_start, at_end, track, actual_clip,
                            );
                            super::publish_audio_footer(child.ctx(), id, bp.page_focus_epoch,
                                bp.page_since.to_bits(), track, actual_clip, steps);
                            let (pointer_pick, down, released) = audio_rail_pointer_pick(&child, id,
                                (bp.page_focus_epoch, bp.page_since.to_bits()), &audio, touch, span,
                                allowed, readout.accessible);
                            let change = if pointer_pick.is_some() {
                                pointer_pick
                            } else if audio.enabled && !skin_overlay && child.is_enabled()
                                && (body_input.native || allowed) {
                                let pending = bp.settings.pending_step.filter(|(target, delta)| *target == id
                                    && hit.focused && !released && !down
                                    && ((*delta < 0 && !at_start) || (*delta > 0 && !at_end))).map(|(_, delta)| delta);
                                body_input.step(&child, id, &hit, card, Some(track), pending).map(ChoiceChange::Step)
                            } else { None };
                            if let Some(change) = change { picked_step = Some((step, change)); }
                            continue;
                        }
                        let disabled_update_selector = section == SYSTEM
                            && matches!(key.as_str(), "sys-os-update-channel" | "sys-steam-update-channel" | "sys-client-update-channel");
                        // The managed Proton selector and category exist only in the Linux section map.
                        #[cfg(target_os = "linux")]
                        let disabled_compatibility_selector = section == COMPATIBILITY && key == "compat-tool";
                        #[cfg(not(target_os = "linux"))]
                        let disabled_compatibility_selector = false;
                        if steam_skin && steam_launcher && step.menu.is_none() && at_start && at_end
                            && (section == AUDIO && matches!(key.as_str(), "audio-output-device" | "audio-input-source")
                                || disabled_update_selector || disabled_compatibility_selector)
                        {
                            // Same dropdown-shaped affordance with no hidden action. Compatibility
                            // can explain an unavailable catalog in more than a nominal one-line note.
                            let u = control_scale;
                            let inset = steam_skin_settings::settings_field_inset(width, u);
                            let box_w = (250.0 * u).min(width * 0.44);
                            let room = (width - 2.0 * inset - box_w - 12.0 * u).max(1.0);
                            let ink = SpPalette::GREYNEUTRAL_12;
                            let rows = if disabled_compatibility_selector { usize::MAX } else { 2 };
                            let title = layout_wrapped(&q, &label, field_label_font.clone(),
                                SpPalette::HIGH_EMPHASIS, room, rows);
                            let why = layout_wrapped(&q, &note, field_note_font.clone(), ink, room, rows);
                            let text = layout_wrapped(&q, &value, field_label_font.clone(), ink,
                                (box_w - 24.0 * u).max(1.0),
                                if disabled_compatibility_selector { usize::MAX } else { 1 });
                            let (h, selector_h) = if disabled_compatibility_selector {
                                let selector_h = (40.0 * u).max(text.size().y + 8.0 * u);
                                (field_height(title.size().y, why.size().y, !note.is_empty())
                                    .max(selector_h + 18.0 * u), selector_h)
                            } else {
                                (field_height(16.0 * u, if note.is_empty() { 0.0 } else { 12.0 * u },
                                    !note.is_empty()), 40.0 * u)
                            };
                            let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                            let (hit, shown) = if disabled_update_selector || disabled_compatibility_selector {
                                // An unavailable managed update provider is not an actionable focus stop.
                                q.rect_filled(r, paint::radius(2.*u), Color32::from_rgb(36,39,46));
                                (None, r)
                            } else {
                                let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows,
                                    &mut first_row, &mut reveal, &key, r, paint::qa_choice_label(&label).unwrap_or(""));
                                (Some((id, hit)), shown)
                            };
                            let p = q.with_clip_rect(shown.intersect(row_clip));
                            let selector = Rect::from_center_size(pos2(shown.right()-inset-box_w/2., shown.center().y),
                                vec2(box_w, selector_h.min(shown.height())));
                            p.rect_filled(selector, paint::radius(2.*u), Color32::from_rgb(47,52,61));
                            let value_at = pos2(selector.left()+8.*u, selector.center().y-text.size().y/2.);
                            if disabled_compatibility_selector {
                                // Constrain any oversized fallback glyph to the actual label area
                                // instead of drawing into the caret or outside the passive face.
                                let value_clip = Rect::from_min_max(pos2(value_at.x, selector.top()),
                                    pos2(selector.right() - 16.0 * u, selector.bottom()));
                                if value_clip.is_positive() {
                                    p.with_clip_rect(value_clip.intersect(p.clip_rect())).galley(value_at, text, ink);
                                }
                            } else {
                                p.galley(value_at, text, ink);
                            }
                            let tip = pos2(selector.right()-10.*u, selector.center().y);
                            p.add(egui::Shape::line(vec![tip+vec2(-3.*u,-2.*u), tip+vec2(0.,1.*u), tip+vec2(3.*u,-2.*u)],
                                egui::Stroke::new(1.4*u,ink)));
                            let note_height = if note.is_empty() { 0. } else { why.size().y + 3.*u };
                            let yy = shown.center().y - (title.size().y + note_height)/2.;
                            let bottom = yy + title.size().y;
                            let label_x = shown.left() + inset;
                            let label_p = if disabled_compatibility_selector {
                                let label_clip = Rect::from_min_max(pos2(label_x, shown.top()),
                                    pos2(selector.left() - 12.0 * u, shown.bottom()));
                                p.with_clip_rect(label_clip.intersect(p.clip_rect()))
                            } else { p.clone() };
                            label_p.galley(pos2(label_x, yy), title, SpPalette::HIGH_EMPHASIS);
                            if !note.is_empty() { label_p.galley(pos2(label_x, bottom+3.*u), why, ink); }
                            if hit.as_ref().is_some_and(|(id, hit)|
                                body_input.activate(&child, *id, hit, r, Some(selector)) != Activation::None)
                                && !skin_overlay && child.is_enabled() && shown.intersects(row_clip) && !note.is_empty() {
                                f.actions.push(Action::Toast(note));
                            }
                            y = r.bottom()+row_gap;
                            continue;
                        }
                        let appearance = dropdowns::ChoicePresentation {
                            reference, gap_style, gap2_system, skin_overlay, steam_skin, steam_launcher,
                            section, x, width, control_scale, row_gap, row_clip, s, dir,
                            field_label_font: &field_label_font, field_note_font: &field_note_font,
                        };
                        // Only retain a static title when QA is enabled; never clone a live value.
                        let qa_title = paint::qa_choice_label(&label);
                        let scale_slider = wide_slider.filter(|slider| steam_skin && steam_launcher
                            && super::scale_footer_row(section, &key, slider.kind));
                        let reader_slider=wide_slider.filter(|slider|steam_skin && steam_launcher
                            && super::reader_footer_row(section,&key,slider.kind));
                        let keyboard_slider=wide_slider.and_then(|slider|{
                            let kind=dropdowns::keyboard_rails::row_kind(section,&key)?;
                            (steam_skin && steam_launcher && slider.kind==WideSliderKind::Keyboard(kind))
                                .then_some((kind,slider))
                        });
                        let mut keyboard_footer=None;
                        let mut reader_footer=None;
                        let mut scale_footer = None;
                        let power_readout = (section == POWER && at_start && at_end
                            && power::ordinary_power_readout(&key))
                            .then(|| Id::unique(("bp-set-row", POWER, key.as_str())));
                        let entry = dropdowns::ChoiceEntry {
                            key, label, note, value, at_start, at_end, slider_fraction, wide_slider, step,
                        };
                        let (next_y, next_step) = dropdowns::draw_choice(bp, f, &child, y, appearance, entry,
                            field_height, body_input, |bp, key, rect| {
                                let title = if key == osk_position_dropdown::THEME_PREVIEW_ROW_KEY {
                                    "Keyboard theme preview"
                                } else { qa_title.unwrap_or("") };
                                let row = register_row(bp, &child, &mut rendered_rows,
                                    &mut first_row, &mut reveal, key, rect, title);
                                #[cfg(test)]
                                if key == "disp-acc-text-scale"
                                    && let Some(slider) = scale_slider
                                    && child.ctx().data(|d| d.get_temp::<bool>(super::scale_fixture_probe()).unwrap_or(false))
                                {
                                    let track = dropdowns::settings_wide_slider_track(row.2, slider.kind, control_scale).0;
                                    let clip = row_clip.intersect(body_input.clip).intersect(child.ctx().content_rect());
                                    child.ctx().data_mut(|d| d.insert_temp(super::scale_fixture_probe().with("track"),
                                        (row.2, track, clip, control_scale)));
                                }

                                if row.1.focused && SettingsPageLayout::uses_scale_reveal(section, key)
                                    && let Some(slider) = scale_slider
                                {
                                    let (track, _) = dropdowns::settings_wide_slider_track(row.2, slider.kind, control_scale);
                                    if let Some(target) = body_input.display_reveal_target(rect, Some(track))
                                        && let Some((a, b)) = SettingsPageLayout::display_scale_reveal_span(target, area, row_clip, pos)
                                    {
                                        reveal = Some((row.0, a, b));
                                    }
                                }
                                if let Some((kind,slider))=keyboard_slider && row.1.focused
                                    && let Some(g)=dropdowns::keyboard_rails::geometry(row.2,control_scale)
                                {
                                    let clip=row_clip.intersect(body_input.clip).intersect(child.clip_rect())
                                        .intersect(child.ctx().content_rect());
                                    let pointer_edge=child.input(|i|i.pointer.primary_pressed()
                                        || i.pointer.primary_down() || i.pointer.primary_released());
                                    let ready=body_input.active && !body_input.scrolling && child.is_enabled()
                                        && child.is_visible() && child.is_rect_visible(g.control)
                                        && !pointer_edge && body_input.visible(rect,Some(g.field))
                                        && dropdowns::settings_wide_slider_can_edit(slider,skin_overlay,slider_fraction);
                                    keyboard_footer=Some((row.0,g.control,clip,dropdowns::keyboard_rails::directions(
                                        ready,kind,slider,slider_fraction,(at_start,at_end),g.control,clip)));
                                }
                                if let Some(slider)=reader_slider && row.1.focused {
                                    // Identical geometry to the actual wide
                                    // slider painter's shown row, not a
                                    // reconstructed or generously clipped hit.
                                    let track=dropdowns::settings_wide_slider_track(row.2,slider.kind,control_scale).0;
                                    let clip=row_clip.intersect(body_input.clip).intersect(child.clip_rect())
                                        .intersect(child.ctx().content_rect());
                                    let pointer_edge=child.input(|i|i.pointer.primary_pressed()
                                        || i.pointer.primary_down() || i.pointer.primary_released());
                                    let ready=body_input.active && !body_input.scrolling && child.is_enabled()
                                        && child.is_visible() && child.is_rect_visible(track)
                                        && !pointer_edge && body_input.visible(rect,Some(track))
                                        && dropdowns::settings_wide_slider_can_edit(slider,skin_overlay,slider_fraction);
                                    reader_footer=Some((row.0,track,clip,super::reader_footer_directions(
                                        ready,slider,slider_fraction,(at_start,at_end),track,clip)));
                                }
                                if let Some(slider) = scale_slider && row.1.focused {
                                    let track = dropdowns::settings_wide_slider_track(row.2, slider.kind, control_scale).0;
                                    let clip = row_clip.intersect(body_input.clip).intersect(child.ctx().content_rect());
                                    let pointer_edge = child.input(|i| i.pointer.primary_pressed()
                                        || i.pointer.primary_down() || i.pointer.primary_released());
                                    let ready = body_input.active && !body_input.scrolling && child.is_enabled()
                                        && !pointer_edge && body_input.visible(rect, Some(track))
                                        && dropdowns::settings_wide_slider_can_edit(slider, skin_overlay, slider_fraction);
                                    scale_footer = Some((row.0, super::scale_footer_directions(
                                        ready, slider_fraction, (at_start, at_end), track, clip)));
                                }
                                row
                            });
                        let next_step = if let Some(id) = power_readout {
                            // Unknown is a focusable observation, not a two-state setting.
                            bp.settings.choice_ids.remove(&id);
                            bp.settings.choice_can_step_left.remove(&id);
                            None
                        } else { next_step };
                        if let Some((id,control,clip,steps))=keyboard_footer {
                            // No stale endpoint prompt after a directed edit
                            // that still owes the exact save/readback.
                            dropdowns::keyboard_rails::publish(child.ctx(),id,bp.page_focus_epoch,
                                bp.page_since.to_bits(),control,clip,if next_step.is_none(){steps}else{(false,false)});
                        }
                        if let Some((id,track,clip,steps))=reader_footer {
                            // This frame may already owe an edit/readback;
                            // don't advertise last frame's boundary after it.
                            super::publish_reader_footer(child.ctx(),id,bp.page_focus_epoch,bp.page_since.to_bits(),
                                track,clip,if next_step.is_none(){steps}else{(false,false)});
                        }
                        #[cfg(test)]
                        if scale_slider.is_some_and(|slider| slider.kind == WideSliderKind::TextScale)
                            && child.ctx().data(|d| d.get_temp::<bool>(super::scale_fixture_probe()).unwrap_or(false))
                        {
                            child.ctx().data_mut(|d| d.insert_temp(super::scale_fixture_probe().with("text-step"),
                                next_step.as_ref().is_some_and(|(_, change)| matches!(change, ChoiceChange::Step(-1)))));
                        }

                        if let Some((id, steps)) = scale_footer {
                            super::publish_scale_footer(child.ctx(), id, section, bp.page_focus_epoch,
                                bp.page_since.to_bits(), if next_step.is_none() { steps } else { (false, false) });
                        }
                        y = next_y;
                        if next_step.is_some() { picked_step = next_step; }
                    }
                    Row::Button { key, icon, label, danger, checked, act } => {
                        if steam_skin && steam_launcher && section == NOTIFICATIONS
                            && let Some(mixed) = notifications::ControllerMixedColumn::from_key(&key)
                        {
                            let read = notifications::ordinary_controller_mixed_face(bp, f, child.ctx(), mixed);
                            let ink = if read.is_some_and(|(_, face)| face.enabled) {
                                steam_skin_settings::COLOR_SETTING_LABEL
                            } else {
                                steam_skin_settings::COLOR_SETTING_SECONDARY
                            };
                            let (inset, icon_slot, galley) = ordinary_controller_mixed_label(
                                &q, &label, field_label_font.clone(), ink, width, row_scale);
                            let r = column.next(&mut y, field_height(galley.size().y, 0.0, false), row_gap);
                            let id = Id::unique(("bp-set-row", section, key.as_str()));
                            let (editable, hit, activation) = controller_mixed_notice_hit(
                                &child, &mut bp.focus, body_input, id, r, row_clip, (row_scale, text), read);
                            let focused = hit.as_ref().is_some_and(|h| h.focused);
                            if hit.is_some() {
                                let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                                if focused {
                                    bp.settings.last_row_index = Some(rendered_rows.len());
                                    reveal = Some(bounds);
                                }
                                if editable { first_row.get_or_insert(bounds); }
                                rendered_rows.push(bounds);
                            }
                            if editable { paint::qa_record_control(&q, r.intersect(row_clip), &label); }
                            if child.is_visible() {
                                let visible = r.intersect(row_clip).intersect(q.clip_rect());
                                crate::shell::protect_visible_form_field(child.ctx(), Some(visible), None);
                                if focused && editable && !skin_overlay {
                                    crate::shell::protect_visible_settings_target(child.ctx(), visible);
                                }
                            }
                            steam_skin_settings::paint_settings_field_card(&q, r, focused, row_scale);
                            let p = q.with_clip_rect(r.intersect(row_clip));
                            let ink = if focused && editable { SpPalette::HIGH_EMPHASIS } else { ink };
                            if icon_slot > 0.0 {
                                p.text(pos2(r.left() + inset + icon_slot * 0.35, r.center().y),
                                    Align2::CENTER_CENTER, icon, w::font((20.0 * row_scale).min(icon_slot)), ink);
                            }
                            let text = pos2(r.left() + inset + icon_slot, r.center().y - galley.size().y * 0.5);
                            p.add(egui::Shape::galley_with_override_text_color(text, galley, ink));
                            if let Some(response) = hit.as_ref().and_then(|h| h.response.as_ref()) {
                                response.widget_info(|| egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button, editable, &label));
                            }
                            if activation != Activation::None && picked.is_none() {
                                route_settings_action(&mut picked, f.actions, true, None, act);
                                body_input.confirm(child.ctx(), activation);
                            }
                            continue;
                        }
                        if section == CLOUD_READOUT && cloud_readout::is_presented_check_key(&key) {
                            // Independent cloud check/retry: one full semantic
                            // row, unlimited wrapped feedback, one actual action.
                            // The small refresh glyph is decoration, never the
                            // only pointer hit or the controller landing point.
                            let inset = if steam_skin {
                                steam_skin_settings::settings_field_inset(width,row_scale)
                            } else { 24.0*s };
                            let icon_slot = if steam_skin { 32.0*row_scale } else { 48.0*s };
                            let room = (width-2.0*inset-icon_slot).max(1.0);
                            let ink = if steam_skin { steam_skin_settings::COLOR_SETTING_LABEL } else { f.t.text };
                            let mut galley = layout_wrapped(&q,&label,field_label_font.clone(),ink,room,usize::MAX);
                            let h = field_height(galley.size().y,0.0,false).max(paint::MIN_HIT_TARGET_PX);
                            let r = column.next(&mut y,h,row_gap);
                            let (id,hit,shown) = register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,&key,r,&label);
                            let ink = if steam_skin && hit.focused { SpPalette::HIGH_EMPHASIS } else { ink };
                            if hit.focused {
                                galley = layout_wrapped(&q,&label,field_label_font.clone(),ink,room,usize::MAX);
                            }
                            let p = q.with_clip_rect(shown.intersect(row_clip));
                            p.text(pos2(shown.left()+inset+icon_slot*0.3,shown.center().y),
                                Align2::CENTER_CENTER,icon,w::font(20.0*row_scale),ink);
                            p.galley(pos2(shown.left()+inset+icon_slot,shown.center().y-galley.size().y*0.5),galley,ink);
                            if let Some(response)=&hit.response {
                                response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,
                                    child.is_enabled()&&!skin_overlay,&label));
                            }
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,r,None,
                                !skin_overlay&&child.is_enabled()&&!child.ctx().will_discard(),None,act);
                            continue;
                        }
                        if steam_skin&&steam_launcher&&section==NOTIFICATIONS&&notification_provider::notification_email::owns(&key) {
                            // Email-only rows: full translated label, one native focus/action and an exact painted witness.
                            let u=control_scale;
                            let ink=steam_skin_settings::COLOR_SETTING_LABEL;
                            let (inset,mut galley)=notification_provider::notification_email::button_layout(
                                &q,&label,field_label_font.clone(),ink,width,u);
                            let h=field_height(galley.size().y,0.0,false);
                            let r=column.next(&mut y,h,row_gap);
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,&key,r,&label);
                            let ink=if hit.focused {SpPalette::HIGH_EMPHASIS}else{ink};
                            if hit.focused {galley=notification_provider::notification_email::button_layout(
                                &q,&label,field_label_font.clone(),ink,width,u).1;}
                            steam_skin_settings::paint_settings_field_card(&q,shown,hit.focused,row_scale);
                            let p=q.with_clip_rect(shown.intersect(row_clip));
                            p.galley(pos2(shown.left()+inset,shown.center().y-galley.size().y*0.5),galley,ink);
                            let stable=notification_provider::notification_email::painted(bp,f,child.ctx(),&key,
                                r,row_clip.intersect(q.clip_rect()),body_input.active&&child.is_enabled()&&child.is_visible()&&!skin_overlay,
                                !body_input.scrolling&&body_input.visible(r,None));
                            let contact=notification_provider::notification_email::pointer_scope(bp,f,child.ctx(),&key);
                            let activation=body_input.activate_scoped(&child,id,&hit,r,None,row_clip,contact);
                            if stable && contact.is_some() && activation!=Activation::None {
                                route_settings_action(&mut picked,f.actions,true,None,act);
                                body_input.confirm(child.ctx(),activation);
                            }
                            if hit.focused&&!stable {child.ctx().request_repaint();}
                            continue;
                        }
                        if steam_skin && steam_launcher
                            && let Some((note, caption))=super::host::theme_points_card_copy(section,&key)
                        {
                            // The two native theme entry rows are one official
                            // card: title/optional description and actual CTA.
                            let face=account::chat_filter::ManageCard::measure(&q,width,control_scale,
                                &label,&note,&caption,field_label_font.clone(),field_note_font.clone());
                            let r=column.next(&mut y,face.height,row_gap);
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,
                                &mut first_row,&mut reveal,&key,r,&label);
                            if let Some(response)=&hit.response {
                                response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,
                                    child.is_enabled()&&!skin_overlay,format!("{label} · {caption}")));
                            }
                            steam_skin_settings::paint_settings_field_card(&q,shown,hit.focused,row_scale);
                            let p=q.with_clip_rect(shown.intersect(row_clip));
                            let button=face.paint(&p,shown,hit.focused&&!skin_overlay,control_scale);
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,button,Some(button),
                                !skin_overlay&&child.is_enabled()&&row_clip.contains_rect(button),None,act);
                            continue;
                        }
                        if steam_skin && steam_launcher && section==FRIENDS_CHAT
                            && key==account::chat_filter::MANAGE
                        {
                            let note=account::chat_filter::manage_note(bp,f,child.ctx());
                            let caption=account::chat_filter::manage_caption();
                            let face=account::chat_filter::ManageCard::measure(&q,width,control_scale,
                                &label,&note,&caption,field_label_font.clone(),field_note_font.clone());
                            let r=column.next(&mut y,face.height,row_gap);
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,
                                &mut first_row,&mut reveal,&key,r,&label);
                            if let Some(response)=&hit.response{
                                response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,
                                    child.is_enabled()&&!skin_overlay,format!("{label} · {caption}")));
                            }
                            steam_skin_settings::paint_settings_field_card(&q,shown,hit.focused,row_scale);
                            let p=q.with_clip_rect(shown.intersect(row_clip));
                            let button=face.paint(&p,shown,hit.focused&&!skin_overlay,control_scale);
                            // Exact painted action core, not any surrounding
                            // row text or an old button at another scroll position.
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,button,Some(button),
                                !skin_overlay&&child.is_enabled()&&row_clip.contains_rect(button),None,act);
                            continue;
                        }
                        if section == DISPLAY && key == display::LOCKED_COLOR_RESET {
                            let u=control_scale;
                            let ink=SpPalette::GREYNEUTRAL_11;
                            let g=q.layout(label,field_label_font.clone(),ink,(width-32.0*u).max(1.0));
                            let r=column.next(&mut y,(g.size().y+24.0*u).max(48.0*u),row_gap);
                            let p=q.with_clip_rect(r.intersect(row_clip));
                            p.rect_filled(r,paint::radius(2.0*u),Color32::from_rgb(36,39,46));
                            p.rect_filled(r.shrink(5.0*u),paint::radius(2.0*u),Color32::from_gray(48));
                            p.galley(pos2(r.left()+16.0*u,r.center().y-g.size().y*0.5),g,ink);
                            continue; // same control face, no focus/Hit/dispatch
                        }
                        if native_display_color_face(steam_skin, steam_launcher, section, &key) {
                            let face = DisplayColorFace::measure(&q, &label, width, control_scale, text);
                            let r = column.next(&mut y, face.height, row_gap);
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows,
                                &mut first_row, &mut reveal, &key, r, &label);
                            let button = face.paint(&q, shown, hit.focused);
                            dispatch_body(&child, &mut picked, f.actions, id, &hit, r,
                                Some(button), true, None, act);
                            continue;
                        }
                        if steam_skin && steam_launcher && section == DOWNLOADS
                            && let Act::OpenDownloadCap(offer) = &act
                        {
                            let value=offer.display();
                            let compact_h=quick_chat_host::row_height(control_scale,field_label_font.size);
                            let exact=(!download_cap_compact_fits(&q,column.row(0.0,compact_h),control_scale,
                                &value,field_label_font.clone())).then(||DownloadCapExactField::measure(
                                    &q,width,control_scale,&label,&value,field_label_font.clone()));
                            let h=exact.as_ref().map_or(compact_h,|face|face.height);
                            let r=column.next(&mut y,h,row_gap);
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,
                                &mut first_row,&mut reveal,&key,r,&label);
                            let allowed=offer.editable()&&!skin_overlay&&child.is_enabled();
                            if let Some(response)=&hit.response {
                                response.widget_info(||egui::WidgetInfo::labeled(
                                    egui::Role::Button,allowed,format!("{label}: {value}")));
                            }
                            let field=if let Some(face)=exact {
                                face.paint(&q,r,row_clip,hit.focused&&allowed,control_scale)
                            } else {
                                let Some(geometry)=quick_chat_host::field_geometry(r,control_scale) else{continue;};
                                quick_chat_host::paint_field(&q,geometry,row_clip,&label,Some(&value),
                                    hit.focused&&allowed,control_scale,field_label_font.clone());
                                geometry.field
                            };
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,shown,Some(field),
                                allowed&&field.width()>=paint::MIN_HIT_TARGET_PX&&row_clip.contains_rect(field),None,act);
                            continue;
                        }
                        if steam_skin && steam_launcher && section==SYSTEM
                            && matches!(key.as_str(), system::OS_CHECK_ROW | system::OS_REVIEW_ROW)
                        {
                            let face=OsUpdateFace::measure_in_group(&q,&label,width,control_scale,
                                field_label_font.clone(),&mut update_card_remaining);
                            let r=column.next(&mut y,face.height,row_gap);
                            let title=t!("Software Updates");
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,system::OS_CHECK_ROW,r,title);
                            if let Some(response)=&hit.response {
                                let accessible=format!("{title} · {label}");
                                response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,!skin_overlay&&child.is_enabled(),&accessible));
                            }
                            steam_skin_settings::paint_settings_field_card(&q,shown,hit.focused,row_scale);
                            let button=face.paint(&q,shown,hit.focused&&!skin_overlay,true,control_scale);
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,shown,Some(button),
                                !skin_overlay&&child.is_enabled()&&!child.ctx().will_discard()&&row_clip.contains_rect(button),None,act);
                            continue;
                        }
                        if steam_skin && steam_launcher && section == OVERLAY
                            && let Some((caption,available))=super::in_game::hotkey_card_value(f.app,&key)
                        {
                            let u=control_scale;
                            let inset=(12.0*u).min(width*0.12);
                            let provisional=Rect::from_min_size(pos2(x,y),vec2(width,64.0*u));
                            let Some((text,_))=super::in_game::hotkey_card_geometry(provisional,u) else {continue;};
                            let ink=if available {SpPalette::HIGH_EMPHASIS}else{SpPalette::GREYNEUTRAL_11};
                            let galley=layout_wrapped(&q,&label,field_label_font.clone(),ink,text.width(),usize::MAX);
                            let h=(galley.size().y+2.0*inset).max(64.0*u).max(paint::MIN_HIT_TARGET_PX);
                            let r=column.next(&mut y,h,row_gap);
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,&mut first_row,
                                &mut reveal,&key,r,&label);
                            if let Some(response)=&hit.response {
                                let accessibility=format!("{} · {}", label, caption);
                                response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,
                                    available && !skin_overlay && child.is_enabled(),&accessibility));
                            }
                            steam_skin_settings::paint_settings_field_card(&q,shown,hit.focused,row_scale);
                            if let Some((text,button))=super::in_game::hotkey_card_geometry(shown,u) {
                                let p=q.with_clip_rect(shown.intersect(row_clip));
                                p.with_clip_rect(text.intersect(row_clip)).galley(
                                    pos2(text.left(),text.center().y-galley.size().y*0.5),galley,ink);
                                let button_ink=if available {
                                    settings_paint::paint_action_button_face(&p,button,hit.focused && !skin_overlay,u)
                                } else {
                                    p.rect_filled(button,paint::radius(2.0*u),Color32::from_rgb(30,33,38));
                                    SpPalette::GREYNEUTRAL_11
                                };
                                paint::line(&p.with_clip_rect(button.intersect(row_clip)),button.center(),
                                    Align2::CENTER_CENTER,&caption,field_label_font.clone(),button_ink,
                                    (button.width()-12.0*u).max(1.0));
                                // Do not let the same-ID disabled card arm the
                                // ordinary contact before the availability check.
                                // Keep original access/effect; only present and
                                // activate a fresh eligible parent-card gesture.
                                let source = (available && !skin_overlay).then(|| id.with((
                                    "hotkey-card", bp.page_focus_epoch, bp.page_since.to_bits(),
                                    f.app.state.steam_id, f.app.state.launch_epoch, &caption,
                                )));
                                let activation = body_input.activate_hotkey_card(&child, id, &hit,
                                    shown, button, row_clip.intersect(p.clip_rect()), source);
                                if activation != Activation::None {
                                    route_settings_action(&mut picked, f.actions, true, None, act);
                                    body_input.confirm(child.ctx(), activation);
                                }
                            }
                            continue;
                        }
                        if steam_skin && steam_launcher && section == KEYBOARD
                            && key == dropdowns::keyboard_layout_picker::EDIT_KEY
                        {
                            let u=control_scale;
                            let allowed=dropdowns::keyboard_layout_picker::can_edit(bp,f,child.ctx());
                            let note=if !allowed { Some(t!("Unavailable")) }
                                else if bp.settings.osk_prefs.enabled_languages.len()>1 {
                                    Some(t!("Use the Globe key to switch among active keyboards."))
                                } else { None };
                            let pad=(12.0*u).min(width*0.08);
                            let bw=(160.0*u).min(width*0.38);
                            let tw=(width-3.0*pad-bw).max(1.0);
                            let lg=q.layout(label.clone(),field_label_font.clone(),Color32::PLACEHOLDER,tw);
                            let ng=note.map(|text|q.layout(text.to_owned(),field_note_font.clone(),Color32::PLACEHOLDER,tw));
                            let th=lg.size().y+ng.as_ref().map_or(0.0,|g|g.size().y+3.0*u);
                            let bh=(40.0*u).max(1.0);
                            let h=(th+2.0*pad).max(bh+2.0*pad);
                            let r=column.next(&mut y,h,row_gap);
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,&key,r,&label);
                            let button=Rect::from_min_size(pos2(shown.right()-pad-bw,shown.center().y-bh*0.5),vec2(bw,bh));
                            let p=q.with_clip_rect(shown.intersect(row_clip));
                            let text=Rect::from_min_size(pos2(shown.left()+pad,shown.center().y-th*0.5),vec2(tw,th));
                            let lp=p.with_clip_rect(text.intersect(row_clip));
                            let ink=if hit.focused {SpPalette::HIGH_EMPHASIS}else{steam_skin_settings::COLOR_SETTING_LABEL};
                            lp.galley(text.min,lg.clone(),ink);
                            if let Some(g)=ng {lp.galley(text.min+vec2(0.0,lg.size().y+3.0*u),g,steam_skin_settings::COLOR_SETTING_SECONDARY);}
                            let button_ink=settings_paint::paint_action_button_face(&p,button,hit.focused&&allowed&&!skin_overlay,u);
                            let edit=i18n::steam_loc_or("#Settings_Keyboard_ActiveKeyboards_Edit",t!("Edit"));
                            paint::line(&p.with_clip_rect(button.intersect(row_clip)),button.center(),Align2::CENTER_CENTER,
                                &edit,field_label_font.clone(),if allowed {button_ink}else{SpPalette::GREYNEUTRAL_11},
                                (button.width()-2.0*pad).max(1.0));
                            if let Some(response)=&hit.response {
                                response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,allowed,&label));
                            }
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,shown,Some(button),
                                allowed&&!skin_overlay&&child.is_enabled()&&row_clip.contains_rect(button),None,act);
                            continue;
                        }
                        if steam_skin && steam_launcher && section==KEYBOARD
                            && dropdowns::keyboard_layout_picker::is_current_key(bp,child.ctx(),&key)
                        {
                            let u=control_scale;
                            let pad=(12.0*u).min(width*0.08);
                            let current=i18n::steam_loc_or("#Settings_Keyboard_CurrentLayout",t!("Current Layout"));
                            let vw=if checked {(width*0.42).max(1.0)}else{0.0};
                            let room=(width-2.0*pad-vw-if checked {pad}else{0.0}).max(1.0);
                            let lg=q.layout(label.clone(),field_label_font.clone(),Color32::PLACEHOLDER,room);
                            let vg=checked.then(||q.layout(current.to_string(),field_label_font.clone(),Color32::PLACEHOLDER,vw));
                            let h=(lg.size().y.max(vg.as_ref().map_or(0.0,|g|g.size().y))+2.0*pad).max(48.0*u);
                            let r=column.next(&mut y,h,row_gap);
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,&key,r,&label);
                            let p=q.with_clip_rect(shown.intersect(row_clip));
                            let left=Rect::from_min_size(pos2(shown.left()+pad,shown.top()),vec2(room,shown.height()));
                            p.with_clip_rect(left.intersect(row_clip)).galley(pos2(left.left(),left.center().y-lg.size().y*0.5),lg,
                                if hit.focused {SpPalette::HIGH_EMPHASIS}else{steam_skin_settings::COLOR_SETTING_LABEL});
                            if let Some(g)=vg {
                                let right=Rect::from_min_size(pos2(shown.right()-pad-vw,shown.top()),vec2(vw,shown.height()));
                                p.with_clip_rect(right.intersect(row_clip)).galley(
                                    pos2(right.right()-g.size().x,right.center().y-g.size().y*0.5),g,
                                    steam_skin_settings::COLOR_SETTING_VALUE);
                            }
                            if let Some(response)=&hit.response {
                                response.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::RadioButton,true,checked,&label));
                            }
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,shown,None,
                                !skin_overlay&&child.is_enabled()&&row_clip.contains_rect(shown),None,act);
                            continue;
                        }

                        if steam_skin && steam_launcher && section == KEYBOARD && key == quick_chat::SWAP_KEY {
                            // Keep the same logical row even without a readback, but never
                            // register a live pointer target or confirm a stale action.
                            let pad = steam_skin_settings::settings_field_inset(width, row_scale);
                            let inset = pad + 32.0 * row_scale;
                            let label_room = (width - inset - pad - 8.0 * row_scale).max(1.0);
                            let label_ink = steam_skin_settings::COLOR_SETTING_LABEL;
                            let title = layout_wrapped(&q, &label, field_label_font.clone(), label_ink, label_room,
                                settings_text_rows(steam_skin, 2));
                            let r = column.next(&mut y, field_height(title.size().y, 0.0, false), row_gap);
                            let clip = row_clip.intersect(q.clip_rect());
                            let source = quick_chat::swap_read_scope(bp, f, child.ctx()).filter(|_| !skin_overlay
                                && body_input.active && child.is_enabled() && child.is_visible() && clip.contains_rect(r));
                            let id = Id::unique(("bp-set-row", section, key.as_str()));
                            let bounds = (id, r.top() - row_top, r.bottom() - row_top);
                            let index = rendered_rows.len();
                            rendered_rows.push(bounds);
                            first_row.get_or_insert(bounds);
                            let hit = body_input.focus_item(&mut bp.focus, &child, id, r,
                                if source.is_some() { clip } else { Rect::NOTHING });
                            if hit.focused {
                                bp.settings.last_row_index = Some(index);
                                reveal = Some(bounds);
                            }
                            steam_skin_settings::paint_settings_field_card(&q, r, hit.focused, row_scale);
                            let ink = if source.is_none() { steam_skin_settings::COLOR_SETTING_SECONDARY }
                                else if hit.focused { SpPalette::HIGH_EMPHASIS } else { label_ink };
                            let visible = r.intersect(clip);
                            if visible.is_positive() {
                                q.with_clip_rect(visible).add(egui::Shape::galley_with_override_text_color(
                                    pos2(r.left() + inset, r.center().y - title.size().y * 0.5), title, ink));
                                crate::shell::protect_visible_form_field(child.ctx(), Some(visible), None);
                                if source.is_some() {
                                    paint::qa_record_control(&q, visible, &label);
                                    if hit.focused { crate::shell::protect_visible_settings_target(child.ctx(), visible); }
                                }
                                let inert = source.is_none().then(|| child.interact(visible, id, egui::Sense::hover()));
                                if let Some(response) = hit.response.as_ref().or(inert.as_ref()) {
                                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, source.is_some(), &label));
                                }
                            }
                            // The Settings presentation lease requires a full, neutral paint
                            // of this exact scope before accepting Enter/A or a new contact.
                            let activation = body_input.activate_hotkey_card(&child, id, &hit, r, r, clip, source);
                            if source.is_some() && activation != Activation::None {
                                route_settings_action(&mut picked, f.actions, true, None, act);
                                body_input.confirm(child.ctx(), activation);
                            }
                            continue;
                        }
                        if steam_skin && steam_launcher && section==KEYBOARD && quick_chat::is_field_key(&key) {
                            let h=quick_chat_host::row_height(control_scale,field_label_font.size);
                            let r=column.next(&mut y,h,row_gap);
                            let Some(geometry)=quick_chat_host::field_geometry(r,control_scale) else {continue;};
                            let id=Id::unique(("bp-set-row",KEYBOARD,key.as_str()));
                            let bounds=(id,r.top()-row_top,r.bottom()-row_top);
                            let index=rendered_rows.len();
                            rendered_rows.push(bounds);
                            first_row.get_or_insert(bounds);
                            // No read or clone for offscreen fields; the only
                            // private value destination is the clipped painter.
                            let value=geometry.field.intersect(row_clip).is_positive()
                                .then(||quick_chat::field_value(bp,child.ctx(),&key)).flatten();
                            let allowed=value.is_some() && !skin_overlay && child.is_enabled();
                            let hit=body_input.focus_item(&mut bp.focus,&child,id,r,
                                if allowed {row_clip}else{Rect::NOTHING});
                            steam_skin_settings::paint_settings_field_card(&q,r,hit.focused,row_scale);
                            if hit.focused {
                                bp.settings.last_row_index=Some(index);
                                reveal=Some(bounds);
                            }
                            if let Some(response)=&hit.response {
                                response.widget_info(||egui::WidgetInfo::labeled(
                                    egui::Role::TextInput,allowed,&label));
                            }
                            quick_chat_host::paint_field(&q,geometry,row_clip,&label,
                                value.as_deref(),hit.focused,control_scale,field_label_font.clone());
                            dispatch_body(&child,&mut picked,f.actions,id,&hit,r,Some(geometry.field),
                                allowed && row_clip.contains_rect(geometry.field),None,act);
                            continue;
                        }
                        if steam_skin && steam_launcher && section==STORE_SETTINGS
                            && let Some((title,note))=account::store_manage_card_content(&key)
                            && let Some((measured_text,_))=SettingsPageLayout::store_manage_geometry(
                                Rect::from_min_size(pos2(x,y),vec2(width,64.0*control_scale)),control_scale)
                        {
                            let u=control_scale;
                            let title_ink=steam_skin_settings::COLOR_SETTING_LABEL;
                            let note_ink=steam_skin_settings::COLOR_SETTING_SECONDARY;
                            let title_g=layout_wrapped(&q,&title,field_label_font.clone(),title_ink,measured_text.width(),usize::MAX);
                            let note_g=layout_wrapped(&q,&note,field_note_font.clone(),note_ink,measured_text.width(),usize::MAX);
                            let content_h=title_g.size().y+3.0*u+note_g.size().y;
                            let h=(content_h+18.0*u).max(64.0*u).max(paint::MIN_HIT_TARGET_PX);
                            let r=column.next(&mut y,h,row_gap);
                            // One semantic row and one original scoped Act.
                            // The right button is its real visible core, not
                            // another focus item, response or RPC.
                            let (id,hit,shown)=register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,&key,r,&title);
                            if let Some(response)=&hit.response {
                                let accessible=format!("{} · {}",title,t!("Manage"));
                                response.widget_info(||egui::WidgetInfo::labeled(
                                    egui::Role::Button,child.is_enabled(),&accessible));
                            }
                            let primary=SettingsPageLayout::store_manage_geometry(shown,u);
                            if let Some((text,button))=primary {
                                let p=q.with_clip_rect(shown.intersect(row_clip));
                                let label_p=p.with_clip_rect(text.intersect(row_clip));
                                let top=text.center().y-content_h*0.5;
                                label_p.galley(pos2(text.left(),top),title_g.clone(),title_ink);
                                label_p.galley(pos2(text.left(),top+title_g.size().y+3.0*u),note_g,note_ink);
                                let ink=settings_paint::paint_action_button_face(&p,button,hit.focused,u);
                                paint::line(&p.with_clip_rect(button.intersect(row_clip)),button.center(),
                                    Align2::CENTER_CENTER,t!("Manage"),field_label_font.clone(),ink,
                                    (button.width()-12.0*u).max(1.0));
                                dispatch_body(&child,&mut picked,f.actions,id,&hit,r,Some(button),
                                    !skin_overlay && child.is_enabled() && !child.ctx().will_discard(),None,act);
                            }
                            continue;
                        }
                        // Consume this row's own Act, never the radio's or a neighbor's.
                        if section == APPEARANCE && steam_skin
                            && let Some((expected, button, caption)) = inline_movie_actions.remove(&index)
                            && key == expected
                        {
                            let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row,
                                &mut reveal, &key, button, &label);
                            if let Some(response) = &hit.response {
                                response.widget_info(|| egui::WidgetInfo::labeled(
                                    egui::Role::Button, child.is_enabled(), &label));
                            }
                            let p = q.with_clip_rect(button.intersect(row_clip));
                            let ink = settings_paint::paint_action_button_face(&p, button, hit.focused, control_scale);
                            let caption = layout_wrapped(&p, caption, field_label_font.clone(), ink,
                                (button.width()-12.0*control_scale).max(1.0), 2);
                            p.galley(button.center()-caption.size()*0.5, caption, ink);
                            let active = body_input.active && !skin_overlay && child.is_enabled()
                                && child.is_visible() && !child.ctx().will_discard();
                            let clip = if active { row_clip.intersect(body_input.clip).intersect(q.clip_rect()) }
                                else { Rect::NOTHING };
                            let source = id.with(("movie-inline", bp.page_focus_epoch, bp.page_since.to_bits()));
                            let activation = body_input.activate_scoped(&child, id, &hit, button, Some(button),
                                clip, Some(source));
                            if active && clip.contains_rect(button) && activation != Activation::None {
                                route_settings_action(&mut picked, f.actions, true, None, act);
                                body_input.confirm(child.ctx(), activation);
                            }
                            continue; // one card, no extra full-width scroll row
                        }
                        // Keep the C06 radio identity, select action and poster.
                        if section == APPEARANCE
                            && let Some(card) = super::startup_movie_cards::MovieCard::from_key(&key)
                            && (steam_skin || !card.enabled())
                        {
                            let authenticated = !f.app.demo && !f.app.exiting && !bp.in_game()
                                && f.app.state.account != "demo" && f.app.state.steam_id != 0
                                && f.app.state.launch_epoch != 0 && f.app.state.phase == client::state::Phase::LoggedIn;
                            let current = if authenticated {
                                f.app.state.owned_startup_movies()
                            } else { None };
                            use crate::bigpicture::startup_movie::CardSourceStatus;
                            let status = card.id().filter(|_| authenticated).map_or(CardSourceStatus::Unknown, |id|
                                bp.startup_movie.card_source_status(f.app.state.steam_id,
                                    f.app.state.launch_epoch, id, current, std::time::Instant::now()));
                            if let CardSourceStatus::RecentFailure(remaining) = status {
                                child.ctx().request_repaint_after_for(remaining, egui::ViewportId::ROOT);
                            }
                            // The real source expiry above remains untouched. The
                            // presentation snapshot is shared by paint, reader and QA.
                            let (note,reader_label,qa_status) = super::movie_card_presentation(card,status,&label);
                            // Fail closed if the typed QA vocabulary ever drifts from the actual painted note.
                            let qa_matches_paint = qa_status.label() == note;
                            let layout = super::startup_movie_cards::Layout::new(
                                &q, width, control_scale, &label, note,
                                field_label_font.clone(), field_note_font.clone());
                            let paired = movie_pairs.get(index).and_then(Option::as_ref);
                            let inline = paired.and_then(|(_, cache)| layout.inline_actions(&q, width,
                                field_label_font.clone(), cache.as_ref().map(|(_, caption)| *caption)));
                            let r = column.next(&mut y, inline.map_or(layout.height, |g| g.height), row_gap);
                            let primary = inline.map_or(r, |g| g.primary(r));
                            if let (Some(g), Some((preview, cache))) = (inline, paired) {
                                steam_skin_settings::paint_settings_field_card(&q, r, false, row_scale);
                                inline_movie_actions.insert(index + 1, (preview.clone(), g.button(r), t!("Preview")));
                                if let (Some((key, caption)), Some(button)) = (cache, g.cache_button(r)) {
                                    inline_movie_actions.insert(index + 2, (key.clone(), button, *caption));
                                }
                            }
                            let focused = if card.enabled() {
                                let (id, hit, _) = register_row(bp, &child, &mut rendered_rows,
                                    &mut first_row, &mut reveal, &key, primary, "");
                                if !skin_overlay && child.is_visible() && child.is_enabled()
                                    && !child.ctx().will_discard() && row_clip.contains_rect(primary) {
                                    if let Some(response) = &hit.response {
                                        response.widget_info(|| egui::WidgetInfo::selected(
                                            egui::Role::RadioButton, child.is_enabled(), checked, &reader_label));
                                    } else if !body_input.active {
                                        // During a fenced roster transition the painted radio still
                                        // has a current status; a hover-only response cannot accept input.
                                        child.interact(primary, id, egui::Sense::hover()).widget_info(||
                                            egui::WidgetInfo::selected(egui::Role::RadioButton, false, checked, &reader_label));
                                    }
                                }
                                dispatch_body(&child, &mut picked, f.actions, id, &hit, primary, None,
                                    !skin_overlay && child.is_enabled() && !child.ctx().will_discard(),
                                    None, act);
                                hit.focused
                            } else {
                                // Passive owned-but-unplayable inventory never
                                // registers an activation, even outside Steam skin.
                                q.rect_filled(r, paint::radius(2.0*control_scale),
                                    Color32::from_rgb(35,38,46));
                                let visible = r.intersect(row_clip);
                                if !skin_overlay && child.is_visible() && child.is_enabled() && !child.ctx().will_discard()
                                    && visible.is_positive() && row_clip.contains_rect(r) {
                                    let id = Id::unique(("bp-set-row", section, key.as_str()));
                                    // Hover-only label: no BP focus stop, selected state or click action.
                                    child.interact(visible, id, egui::Sense::hover()).widget_info(||
                                        egui::WidgetInfo::labeled(egui::Role::Label, child.is_enabled(), &reader_label));
                                }
                                false
                            };
                            layout.paint_with_primary(&child, &q, r, primary, card, checked, focused, current);
                            if qa_matches_paint && !skin_overlay && child.is_visible() && child.is_enabled()
                                && !child.ctx().will_discard() && row_clip.contains_rect(primary) {
                                paint::qa_record_movie_card_status(&q, primary, qa_status);
                            }
                            continue;
                        }
                        if steam_skin && section == CONTROLLER && key == controller::ALIAS_FIELD
                            && let Some((text, editing, caret, selected_all)) = controller::alias_field_state(ui.ctx()) {
                            let h = (52.0 * control_scale).max(paint::MIN_HIT_TARGET_PX);
                            let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                            let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal,
                                &key, r, t!("Controller alias"));
                            let p = q.with_clip_rect(r.intersect(row_clip));
                            let corner = paint::radius(2.0 * control_scale);
                            let bg = if editing || hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_6 };
                            p.rect_filled(r, corner, bg);
                            let mut theme = f.t.clone();
                            theme.text = if editing || hit.focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
                            theme.text_faint = if editing || hit.focused { SpPalette::FOCUS_INK } else { SpPalette::GREYNEUTRAL_11 };
                            let inset = (12.0 * control_scale).min(r.width() * 0.15);
                            crate::bigpicture::osk::paint_single_line_field(&p, r.shrink2(vec2(inset, 4.0 * control_scale)),
                                &text, t!("Controller alias"), field_label_font.clone(), &theme, f.now, editing, caret, selected_all);
                            if alias_keyboard.is_none() {
                                dispatch_body(&child, &mut picked, f.actions, id, &hit, r, None,
                                    !skin_overlay && child.is_enabled() && row_clip.contains_rect(r), None, act);
                            }
                            y = r.bottom() + row_gap;
                            continue;
                        }
                        if section == GAME_RECORDING && key.starts_with("rec-job-cancel-") {
                            let u = control_scale;
                            let pad = (12.0 * u).min(width * 0.08);
                            let galley = layout_wrapped(&q, &label, field_label_font.clone(),
                                SpPalette::HIGH_EMPHASIS, (width - 2.0 * pad).max(1.0), usize::MAX);
                            let h = (galley.size().y + 2.0 * pad).max(48.0 * u).max(paint::MIN_HIT_TARGET_PX);
                            let r = column.next(&mut y, h, row_gap);
                            let id = Id::unique(("bp-set-row", section, key.as_str()));
                            let scope = (body_input.active && !body_input.scrolling && !skin_overlay
                                && child.is_visible() && child.is_enabled() && !child.ctx().will_discard()
                                && child.ctx().current_pass_index() == 0)
                                .then(|| id.with((bp.page_focus_epoch, child.ctx().viewport_id())));
                            let gesture = crate::bigpicture::steam_ui::game_menus::begin_complete_property_row(
                                &child, &mut bp.focus, id, r, row_clip.intersect(body_input.clip), scope);
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows,
                                &mut first_row, &mut reveal, &key, r, &label);
                            if !steam_skin {
                                steam_skin_settings::paint_settings_field_card(&q, shown, hit.focused, row_scale);
                            }
                            q.with_clip_rect(shown.intersect(row_clip)).galley(
                                pos2(shown.left() + pad, shown.center().y - galley.size().y * 0.5),
                                galley, SpPalette::HIGH_EMPHASIS);
                            if gesture.accept(&child, id, hit.activated) {
                                route_settings_action(&mut picked, f.actions, true, None, act);
                            }
                            continue;
                        }
                        if steam_skin && section == GAME_RECORDING && let Some(kind) = super::recording_button_for_key(&key) {
                            let disabled = key.ends_with(".disabled");
                            let cta = kind.cta();
                            let u = control_scale;
                            if kind==super::RecordingSettingsButton::Manage
                                && let Some(usage)=super::recording_summary::current(child.ctx(),bp.page_focus_epoch,&key)
                            {
                                let layout=super::recording_summary::Layout::measure(&q,pos2(x,y),width,u,&usage,cta,
                                    disabled.then_some(label.as_str()),field_label_font.clone(),field_note_font.clone());
                                layout.paint_background(&q);
                                // The same existing authenticated B return is
                                // re-bound to the same Manage lease row,
                                // now its actual button rather than the passive card.
                                #[cfg(target_os="linux")]
                                if crate::bigpicture::screens::media::take_recording_manage_return(bp,f.app,child.ctx()) && !disabled {
                                    bp.focus.take_press(); bp.recording_fresh_a=false;
                                    bp.focus.current=Some(Id::unique(("bp-set-row",section,key.as_str())));
                                    bp.focus.by_pointer=false; bp.focus.moved=true;
                                }
                                let focused=if disabled {false} else {
                                    let button=layout.button;
                                    let (id,hit,_)=register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,
                                        &key,button,&label);
                                    if let Some(response)=&hit.response {
                                        response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,child.is_enabled(),&label));
                                    }
                                    dispatch_body(&child,&mut picked,f.actions,id,&hit,button,Some(button),
                                        !skin_overlay && child.is_enabled() && !child.ctx().will_discard(),None,act);
                                    hit.focused
                                };
                                layout.paint(&q,focused,disabled);
                                y=layout.card.bottom()+row_gap;
                                continue;
                            }
                            let inset = 12.0*u;
                            let button_w = (160.0*u).min(width*0.42).max(1.0);
                            let label_w = (width-button_w-3.0*inset).max(1.0);
                            let label_ink = if disabled { SpPalette::GREYNEUTRAL_11 } else if danger {
                                steam_skin_settings::COLOR_SETTING_DANGER
                            } else { SpPalette::HIGH_EMPHASIS };
                            let galley = layout_wrapped(&q,&label,field_label_font.clone(),label_ink,label_w,usize::MAX);
                            let h = (galley.size().y+2.0*inset).max(64.0*u).max(paint::MIN_HIT_TARGET_PX);
                            let rect = Rect::from_min_size(pos2(x,y),vec2(width,h));
                            let button = Rect::from_center_size(pos2(rect.right()-inset-button_w/2.0,rect.center().y),
                                vec2(button_w,(40.0*u).max(paint::MIN_HIT_TARGET_PX).min(h)));
                            // Only the direct authenticated Manage return may
                            // rebind the old logical opener to this new lease.
                            #[cfg(target_os="linux")]
                            if kind==super::RecordingSettingsButton::Manage {
                                if crate::bigpicture::screens::media::take_recording_manage_return(bp,f.app,child.ctx()) && !disabled {
                                    bp.focus.take_press(); bp.recording_fresh_a=false;
                                    bp.focus.current=Some(Id::unique(("bp-set-row",section,key.as_str())));
                                    bp.focus.by_pointer=false; bp.focus.moved=true;
                                }
                            }
                            let focused = if disabled {
                                q.rect_filled(rect,paint::radius(2.0*u),Color32::from_rgb(35,38,46));
                                false
                            } else {
                                // Both the logical row and actual action core
                                // participate in the same production W21 lease.
                                let (id,hit,_) = register_row(bp,&child,&mut rendered_rows,&mut first_row,&mut reveal,&key,rect,&label);
                                if let Some(response) = &hit.response {
                                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, child.is_enabled(), &label));
                                }
                                dispatch_body(&child, &mut picked, f.actions, id, &hit, rect, Some(button),
                                    !skin_overlay && child.is_enabled() && !child.ctx().will_discard(), None, act);
                                hit.focused
                            };
                            q.rect_filled(button,paint::radius(2.0*u),if disabled {Color32::from_rgb(30,33,38)}
                                else if focused {SpPalette::FOCUS_BG} else {Color32::from_rgb(66,69,76)});
                            let ink = if disabled {SpPalette::GREYNEUTRAL_11} else if focused {SpPalette::FOCUS_INK} else {SpPalette::HIGH_EMPHASIS};
                            paint::line(&q,button.center(),Align2::CENTER_CENTER,cta,field_label_font.clone(),ink,(button.width()-8.0*u).max(1.0));
                            let label_h = galley.size().y;
                            q.galley(pos2(rect.left()+inset,rect.center().y-label_h/2.0),galley,label_ink);
                            y = rect.bottom()+row_gap;
                            continue;
                        }

                        if steam_skin && steam_launcher && section == AUDIO && key == "audio-reset-settings" {
                            let u = control_scale;
                            let h = (58.0*u).max(paint::MIN_HIT_TARGET_PX);
                            let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                            let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r, &label);
                            let pad = steam_skin_settings::settings_field_inset(width, u);
                            let btn_w = (160.0*u).min(width*0.44);
                            let button = Rect::from_center_size(pos2(r.right()-pad-btn_w/2.0, r.center().y),
                                vec2(btn_w, (40.0*u).min(h)));
                            let p = q.with_clip_rect(r.intersect(row_clip));
                            paint::line(&p, pos2(r.left()+pad, r.center().y), Align2::LEFT_CENTER,
                                system::audio_reset_caption(false), field_label_font.clone(), SpPalette::HIGH_EMPHASIS,
                                (button.left()-r.left()-pad-10.0*u).max(1.0));
                            let caption = if label == system::audio_reset_caption(true) { t!("Undo") } else { t!("Reset") };
                            let ink = settings_paint::paint_action_button_face(&p, button, hit.focused, u);
                            paint::line(&p, button.center(), Align2::CENTER_CENTER, caption,
                                field_label_font.clone(), ink, (button.width()-12.0*u).max(1.0));
                            let deliberate = child.input(|i| {
                                if i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released() {
                                    i.pointer.primary_released() && i.pointer.interact_pos().is_some_and(|point| button.intersect(row_clip).contains(point))
                                } else { true }
                            });
                            dispatch_body(&child, &mut picked, f.actions, id, &hit, r, Some(button),
                                deliberate && !skin_overlay && child.is_enabled() && button.intersects(row_clip)
                                    && !dropdowns::settings_dropdown_open(bp), None, act);
                            y = r.bottom()+row_gap;
                            continue;
                        }
                        if gap7_screen && let Some(style) = gap_style
                            && matches!(key.as_str(), "manage-hidden-games" | "library-activate") {
                            let u = style.unit;
                            let h = if calibrated {
                                (64.0 * control_scale).max(paint::MIN_HIT_TARGET_PX)
                            } else {
                                (122.0 * u).max(paint::MIN_HIT_TARGET_PX)
                            };
                            let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                            let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r, &label);
                            let (pad, cw, ch) = gap7::action(width, h, u);
                            let button = Rect::from_center_size(pos2(r.right()-pad-cw/2.0, r.center().y), vec2(cw,ch));
                            let hidden = key == "manage-hidden-games";
                            let cta = if hidden { t!("Manage") } else { t!("Add a game") };
                            let title = if hidden {
                                let owner = f.app.state.steam_id;
                                let n = crate::bigpicture::screens::with_library(f.app, f.actions, |lib, cx|
                                    lib.managed_hidden(owner, cx.state.steam_id).map(|set| set.len())).flatten();
                                n.map(|n| format!("{} · {n}", t!("Hidden Games"))).unwrap_or_else(|| label.clone())
                            } else { label };
                            let title_ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { steam_skin_settings::COLOR_SETTING_LABEL };
                            let title_font = if calibrated { field_label_font.clone() } else { w::font_medium(30.0 * u) };
                            let pad_l = if calibrated { steam_skin_settings::settings_field_inset(width, control_scale) } else { 26.0 * u };
                            paint::line(&q, pos2(r.left() + pad_l, r.center().y), Align2::LEFT_CENTER, &title,
                                title_font, title_ink, (button.left() - r.left() - pad_l - 12.0 * row_scale).max(1.0));
                            let btn_ink = settings_paint::paint_action_button_face(&q, button, hit.focused, row_scale);
                            let cta_font = if calibrated { w::font(16.0 * control_scale) } else { w::font_medium(28.0 * u) };
                            paint::line(&q, button.center(), Align2::CENTER_CENTER, cta, cta_font,
                                btn_ink, (button.width() - 12.0 * row_scale).max(1.0));
                            dispatch_body(&child, &mut picked, f.actions, id, &hit, r, Some(button), true, None, act);
                            y = r.bottom()+row_gap;
                            continue;
                        }
                        if let Some((style, group)) = gap_style.zip(gap_group).filter(|(_, group)| group.key() == key) {
                            let closed = group.is_closed(bp.settings.gap1a_fold_toggled[group as usize]);
                            if group == gap1a::Group::Remote {
                                let (row, button) = style.remote_help_bounds(pos2(x, y), width);
                                let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, row, &label);
                                style.paint_remote_help(&q, row, button, closed, hit.focused);
                                dispatch_body(&child, &mut picked, f.actions, id, &hit, row, Some(button), true, None, act);
                                y = row.bottom() + row_gap;
                                continue;
                            }
                            let h = (82.0 * style.unit).max(paint::MIN_HIT_TARGET_PX);
                            let r = Rect::from_min_size(pos2(x, y), vec2(width, h));
                            let (id, hit, _) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r, &label);
                            style.paint_group(&q, r, &label, closed, hit.focused);
                            dispatch_body(&child, &mut picked, f.actions, id, &hit, r, None, true, None, act);
                            y = r.bottom() + row_gap;
                            continue;
                        }
                        let c = if steam_skin {
                            if danger { steam_skin_settings::COLOR_SETTING_DANGER } else { steam_skin_settings::COLOR_SETTING_LABEL }
                        } else if danger {
                            f.t.danger
                        } else {
                            f.t.text
                        };
                        if (gap18_inventory && !gap18_advanced && key == gap18_inventory::ADVANCED)
                            || (!gap18_inventory && steam_controller_advanced_heading(controller_inventory, &key)) {
                            // Advance the normal scroll cursor before registering the
                            // original action, never adding a focus stop or a second button.
                            if calibrated {
                                paint_calibrated_subheader(&mut y, t!("Advanced Settings"), false);
                            } else {
                                let heading = if gap18_inventory {
                                    steam_controller_heading_rect(pos2(x, y), width, control_scale, true)
                                } else {
                                    steam_controller_advanced_heading_rect(pos2(x, y), width, control_scale, visible_controller_cards)
                                };
                                paint_steam_controller_heading(&q, heading, t!("Advanced Settings"),
                                    None, control_scale);
                                y = heading.bottom();
                            }
                        }
                        let add_controller_field=gap18_inventory && key==gap18_inventory::ADD;
                        let add_button=add_controller_field.then(gap18_inventory::add_button_label);
                        let affordance: Option<(&str, &str)> = if controller_inventory && reference.is_some() && key == HUB_ENTRY {
                            // The real global route previews templates; do not promise a desktop editor.
                            Some((t!("Button layout"), t!("View")))
                        } else if controller_inventory {
                            gap18_inventory::action(&key, &label)
                                .map(|(title,button)|(title,add_button.as_deref().unwrap_or(button)))
                                .or_else(|| controller_action_field(&key, &label, &act))
                        } else if steam_skin && section == APPEARANCE
                            && super::startup_movie_cards::preview_key(&key) {
                            Some((label.as_str(), t!("Preview")))
                        } else if steam_skin && section == DISPLAY {
                            display_color_labels(&key, &label)
                        } else {
                            None
                        };
                        let gap18_unit = reference.filter(|_| controller_inventory).map(|style| style.unit);
                        use super::SettingsActionLead;
                        let action_lead = SettingsActionLead::for_row(controller_inventory, &key, icon);
                        // The qualified row identity is already captured by the
                        // action. Resolve the passive caption from this frame's
                        // existing inventory only (no second hardware probe).
                        let transport = if controller_inventory && key.starts_with("ctrl-w13-device-") {
                            Some(bp.settings.controller_cache.as_ref()
                                .and_then(|(_, snapshot)| controller::inventory_transport_for_key(&snapshot.controllers, &key))
                                .unwrap_or(t!("Unknown")))
                        } else { None };
                        let transport_font = w::font(16.0 * control_scale);
                        let transport_width = transport.map(|caption| q.layout_no_wrap(caption.to_owned(), transport_font.clone(), c).size().x);
                        let action_field = |rect: Rect,button_min_height:f32| {
                            let mut field = if add_controller_field {
                                gap3::gap18_add_inventory_field(rect,control_scale,gap18_unit,button_min_height)?
                            }else{gap18_inventory_field(rect, control_scale, gap18_unit)?};
                            if !add_controller_field && gap18_inventory && icon.is_empty() && transport.is_none() {
                                field.title.min.x = rect.left() + steam_skin_settings::settings_field_inset(rect.width(), control_scale);
                            }
                            let connection = transport_width.map(|width| {
                                let (split, connection) = gap3::inventory_transport_field(field, width, control_scale);
                                field = split;
                                connection
                            });
                            Some((field, connection))
                        };
                        if let Some((title, button)) = affordance
                            && let Some((field, connection)) = action_field(Rect::from_min_size(
                                pos2(x, y), vec2(width, settings_action_card_height(0.0, control_scale)),
                            ),0.0)
                        {
                            let title_rows=if add_controller_field{4}else{2};
                            let mut label_g = layout_wrapped(&q, title, field_label_font.clone(), c, field.title.width(), title_rows);
                            let connection_height = connection.zip(transport).map_or(0.0, |(rect, caption)| {
                                layout_wrapped(&q, caption, transport_font.clone(), c, rect.width().max(1.0), 2).size().y
                            });
                            let button_min_height=if add_controller_field {
                                let label=layout_wrapped(&q,button,w::font(16.0*control_scale),c,
                                    (field.button.width()-16.0*control_scale).max(1.0),2);
                                label.size().y+6.0*control_scale
                            }else{0.0};
                            let button_growth=if button_min_height>field.button.height(){button_min_height}else{0.0};
                            let h = settings_action_card_height(label_g.size().y.max(connection_height).max(button_growth), control_scale);
                            let r = column.next(&mut y, h, row_gap);
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r, &label);
                            let field = action_field(shown,button_min_height);
                            let primary = field.as_ref().map(|(field, _)| field.button);
                            if let Some((field, connection)) = field {
                                let title_col = if steam_skin && !danger && hit.focused {
                                    label_g = layout_wrapped(&q, title, field_label_font.clone(), SpPalette::HIGH_EMPHASIS, field.title.width(), title_rows);
                                    SpPalette::HIGH_EMPHASIS
                                } else {
                                    c
                                };
                                if add_controller_field {
                                    SettingsPageLayout::paint_add_controller_field(&q,field,&label_g,title_col,button,hit.focused,control_scale);
                                }else{
                                    match action_lead {
                                        SettingsActionLead::Text(icon) => SettingsPageLayout::paint_settings_action_field(
                                            &q, field, icon, &label_g, title_col, button, hit.focused, control_scale,
                                        ),
                                        lead @ SettingsActionLead::InventoryGamepad => SettingsPageLayout::paint_settings_action_field_with_lead(
                                            &q, field, lead, &label_g, title_col, button, hit.focused, control_scale,
                                        ),
                                    }
                                }
                                if let Some((rect, caption)) = connection.zip(transport) {
                                    let galley = layout_wrapped(&q, caption, transport_font.clone(), title_col, rect.width().max(1.0), 2);
                                    q.with_clip_rect(rect.intersect(q.clip_rect())).galley(
                                        pos2((rect.right()-galley.size().x).max(rect.left()), rect.center().y-galley.size().y*0.5),
                                        galley, title_col,
                                    );
                                }
                            }
                            // One semantic row focus. Only Add Controller has
                            // non-action description text and a dedicated CTA hit.
                            if add_controller_field {
                                let activation = gap3::gap18_add_inventory_activation(
                                    body_input, &child, id, &hit, r, primary);
                                if activation != Activation::None {
                                    route_settings_action(&mut picked, f.actions, true, None, act);
                                    body_input.confirm(child.ctx(), activation);
                                }
                            } else {
                                dispatch_body(&child, &mut picked, f.actions, id, &hit, r, primary, true, None, act);
                            }
                            continue;
                        }
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if internet_scan_empty && key == "net-wifi-scan" {
                            // A successful, idle empty scan, not unavailable,
                            // radio OFF, discovery in progress or wired state.
                            paint_calibrated_subheader(&mut y, t!("No Wi-Fi networks found."), false);
                        }
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if internet_launcher && key.starts_with(INTERNET_AP_PREFIX) {
                            let peer = internet_peer(&key, &bp.sys_status.controls.wifi_networks,
                                internet_scan_current, internet_association_current, checked, internet_band_current);
                            let connected = peer.is_some_and(|p| p.connected);
                            if peer.is_some() {
                                let (painted, title) = if connected {
                                    (&mut internet_connected_heading, t!("Connected networks"))
                                } else {
                                    (&mut internet_found_heading, t!("Found networks"))
                                };
                                if !*painted {
                                    paint_calibrated_subheader(&mut y, title, false);
                                    *painted = true;
                                }
                            }
                            // Reference/calibration is a geometry aid, not a
                            // capability gate. Do not replace a real AP with a
                            // generic action row at narrow widths or 150% text.
                            let u = internet_peer_scale(width, control_scale);
                            let (inset,check_slot,label_room) = internet_peer_text_room(width,u,peer);
                            let mut galley = internet_peer_text(&q,&label,peer,field_label_font.clone(),c,label_room);
                            let h = field_height(hard_row_text_bounds(&galley).height(), 0.0, false);
                            let r = column.next(&mut y, h, row_gap);
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r, &label);
                            let peer_ink = if hit.focused {
                                galley = internet_peer_text(&q,&label,peer,field_label_font.clone(),
                                    SpPalette::HIGH_EMPHASIS,label_room);
                                SpPalette::HIGH_EMPHASIS
                            } else {
                                c
                            };
                            let p = q.with_clip_rect(shown.intersect(row_clip));
                            if let Some(peer) = peer {
                                let size = vec2(24.0, 24.0) * u;
                                let cy = shown.center().y - 2.25 * u;
                                let cx = shown.right() - 24.0 * u;
                                let secure_slot = pos2(cx - 32.0 * u, cy);
                                let secured = matches!(peer.security, WifiSecurity::Wep | WifiSecurity::Wpa2
                                    | WifiSecurity::Wpa3 | WifiSecurity::Enterprise);
                                settings_paint::PeerGlyphs {
                                    security: secured.then(|| Rect::from_center_size(secure_slot, size)),
                                    signal: Rect::from_center_size(pos2(cx, cy), size),
                                    strength: peer.strength,
                                    signal_ink: peer_ink,
                                    row_surface: if hit.focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 },
                                }.paint(&p);
                                if peer.security == WifiSecurity::Unknown {
                                    p.text(secure_slot, Align2::CENTER_CENTER, icons::QUESTION,
                                        w::font(16.0 * u), SpPalette::GREYNEUTRAL_10);
                                }
                            }
                            let left = shown.left() + inset;
                            if connected {
                                p.text(pos2(left + 9.0 * u, shown.center().y), Align2::CENTER_CENTER,
                                    icons::CHECK, w::font(20.0 * u), SpPalette::PLAY_GREEN);
                            }
                            // Center the actual measured face/mesh within its
                            // lane, without borrowing the check/lock/signal slots.
                            let text_left = left + check_slot;
                            let label_clip = Rect::from_min_size(pos2(text_left, shown.top()), vec2(label_room, shown.height()));
                            let origin = hard_row_text_origin(&galley, label_clip, false);
                            p.with_clip_rect(label_clip.intersect(p.clip_rect())).galley(origin, galley, peer_ink);
                            dispatch_body(&child, &mut picked, f.actions, id, &hit, r, None,
                                peer.is_some(), None, act);
                            continue;
                        }
                        if steam_skin && section == BLUETOOTH
                            && (key.starts_with("bt-dev-") || key.starts_with("bt-forget-"))
                        {
                            // Only this Bluetooth row's exact current ticket
                            // supplies its separate title/status/value fields.
                            let current = system::bluetooth_button_presentation(bp, &key, std::time::Instant::now());
                            let btn_s = row_scale;
                            let pad = steam_skin_settings::settings_field_inset(width, btn_s).min(width * 0.10);
                            let icon_slot = (32.0 * btn_s).min(width * 0.16);
                            let check_slot = if checked { (32.0 * btn_s).min(width * 0.16) } else { 0.0 };
                            let room = (width - 2.0 * pad - icon_slot - check_slot).max(1.0);
                            let low = steam_skin_settings::COLOR_SETTING_DANGER;
                            let (mut text_layout, mut identity_visible) = bluetooth_native_button_text(&q, room, field_label_font.clone(),
                                btn_s, current.as_ref(), c, low);
                            let h = field_height(text_layout.height, 0.0, false);
                            let r = column.next(&mut y, h, row_gap);
                            let caption = if current.is_some() { label.as_str() } else { t!("Bluetooth unavailable") };
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row,
                                &mut reveal, &key, r, caption);
                            let row_ink = if !danger && hit.focused { SpPalette::HIGH_EMPHASIS } else { c };
                            if row_ink != c {
                                (text_layout, identity_visible) = bluetooth_native_button_text(&q, room, field_label_font.clone(),
                                    btn_s, current.as_ref(), row_ink, low);
                            }
                            let p = q.with_clip_rect(shown.intersect(row_clip));
                            let icon_cx = shown.left() + pad + icon_slot * 0.42;
                            let primary = p.text(pos2(icon_cx, shown.center().y), Align2::CENTER_CENTER,
                                icon, w::font((20.0 * btn_s).min(icon_slot).max(1.0)), row_ink);
                            let text_base = pos2(shown.left() + pad + icon_slot,
                                shown.center().y - text_layout.height * 0.5);
                            let identity_painted = text_layout.paint(&p, text_base, room);
                            if checked && current.is_some() {
                                let check_col = if hit.focused { SpPalette::HIGH_EMPHASIS }
                                    else { steam_skin_settings::COLOR_SETTING_VALUE };
                                p.text(pos2(shown.right() - pad - check_slot * 0.5, shown.center().y),
                                    Align2::CENTER_CENTER, icons::CHECK,
                                    w::font((20.0 * btn_s).min(check_slot).max(1.0)), check_col);
                            }
                            // Keep the original focus/confirm and ticket validation. A
                            // projected click must also end the same physical row contact.
                            let paint_clip = row_clip.intersect(q.clip_rect());
                            let eligible = current.is_some() && identity_visible && identity_painted && !skin_overlay
                                && child.is_enabled() && child.is_visible() && paint_clip.contains_rect(r)
                                && !child.ctx().will_discard();
                            let released = bluetooth_overview::current_row_release(&child, id, r, paint_clip, eligible);
                            let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
                            if current.is_some() {
                                dispatch_body(&child, &mut picked, f.actions, id, &hit, r, Some(primary),
                                    eligible && (!clicked || released), None, act);
                            }
                            continue;
                        }
                        let (r, id, hit, primary) = if steam_skin && steam_launcher && section == STORAGE
                            && let Act::InspectStorageCopy(copy) = &act
                            && let Some(card) = storage_cards.get(&copy.row_id()).filter(|card| &card.copy == copy)
                        {
                            let (layout, readout) = storage_details::StorageCopyLayout::for_viewport(
                                &q, width, control_scale, &card.title, &card.facts, &card.total,
                                field_label_font.clone(), field_note_font.clone(), storage_action_height);
                            let r = column.next(&mut y, layout.height, row_gap);
                            let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows,
                                &mut first_row, &mut reveal, &key, r, &label);
                            if let Some(response) = &hit.response {
                                response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button,
                                    child.is_enabled(), format!("{} {} {}", card.title,
                                        storage_details::storage_facts_label(&card.facts), card.total)));
                            }
                            if shown.intersect(row_clip).is_positive() {
                                let p = q.with_clip_rect(shown.intersect(row_clip));
                                let art = layout.art_rect(shown);
                                if art.intersect(row_clip).is_positive() {
                                    // Public, exact AppID header through the same cached artwork
                                    // pipeline as Library/Search; no fixture image or borrowed art.
                                    p.rect_filled(art, egui::CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
                                    let uri = model::art::header_for_locale(copy.app_id, i18n::language().steam_name(), true);
                                    w::paint_cover_state(&child, art, &uri, egui::CornerRadius::ZERO);
                                }
                                layout.paint_text(&p, shown, hit.focused || bp.settings.ensure_accessibility_loaded().high_contrast);
                            }
                            paint_storage_readout(&mut y, readout);
                            (r, id, hit, None)
                        } else {
                        let btn_s = row_scale;
                        let icon_slot = if steam_skin { 32.0 * btn_s } else { 48.0 * s };
                        let pad_est = if steam_skin {
                            steam_skin_settings::settings_field_inset(width, btn_s)
                        } else {
                            24.0 * s
                        };
                        let room = (width - 2.0 * pad_est - icon_slot - if checked { 32.0 * btn_s } else { 8.0 * btn_s }).max(80.0);
                        let mut label_g = layout_wrapped(&q, &label, field_label_font.clone(), c, room, settings_text_rows(steam_skin, 2));
                        let h = field_height(label_g.size().y, 0.0, false);
                        let r = column.next(&mut y, h, row_gap);
                        let (id, hit, shown) = register_row(bp, &child, &mut rendered_rows, &mut first_row, &mut reveal, &key, r, &label);
                        let row_ink = if steam_skin && !danger && hit.focused {
                            label_g = layout_wrapped(&q, &label, field_label_font.clone(), SpPalette::HIGH_EMPHASIS, room, settings_text_rows(steam_skin, 2));
                            SpPalette::HIGH_EMPHASIS
                        } else {
                            c
                        };
                        let pad = if steam_skin {
                            steam_skin_settings::settings_field_inset(shown.width(), btn_s)
                        } else {
                            24.0 * s
                        };
                        let text_x = shown.left() + pad;
                        let right = shown.right() - pad;
                        let icon_cx = if steam_skin { text_x + 10.0 * btn_s } else { text_x + 14.0 * s };
                        let icon_sz = if steam_skin { 20.0 * btn_s } else { 25.0 * s };
                        let icon_center = pos2(icon_cx, shown.center().y);
                        let primary = if action_lead == SettingsActionLead::InventoryGamepad {
                            super::paint_compact_inventory_gamepad(
                                &q.with_clip_rect(shown.intersect(row_clip)), icon_center, icon, icon_sz, btn_s, row_ink,
                            )
                        } else {
                            q.text(icon_center, Align2::CENTER_CENTER, icon, w::font(icon_sz), row_ink)
                        };
                        q.galley(pos2(text_x + icon_slot, shown.center().y - label_g.size().y * 0.5), label_g, row_ink);
                        if checked {
                            let check_col = if steam_skin {
                                if hit.focused {
                                    SpPalette::HIGH_EMPHASIS
                                } else {
                                    steam_skin_settings::COLOR_SETTING_VALUE
                                }
                            } else {
                                f.t.accent
                            };
                            q.text(pos2(right - 14.0 * btn_s, shown.center().y), Align2::CENTER_CENTER, icons::CHECK, w::font(20.0 * btn_s), check_col);
                        }
                            (r, id, hit, Some(primary))
                        };
                        // Publish only the current fully visible exact copy. A
                        // later picked action, focus/mount/scroll change or
                        // another egui pass cannot borrow this proof.
                        if steam_skin && steam_launcher && section == STORAGE && body_input.active
                            && !body_input.scrolling && dir.is_none() && !bp.focus.moved && hit.focused
                            && child.is_enabled() && super::storage_row_whole(r, row_clip)
                            && let Act::InspectStorageCopy(copy) = &act
                            && id == copy.row_id()
                            && let Some(owner) = crate::offline_ui::session_owner(&f.app.state)
                            && f.app.state.launch_epoch != 0
                        {
                            let capabilities = downloads::storage_shortcut_capabilities(bp, f, child.ctx(), copy);
                            let stamp = super::StorageFooterStamp {
                                viewport: child.ctx().viewport_id(), frame: child.ctx().cumulative_frame_nr(),
                                pass: child.ctx().cumulative_pass_nr(), visit: bp.page_focus_epoch,
                                opened: bp.page_since.to_bits(), owner, login: f.app.state.launch_epoch,
                                inventory: f.app.local_rev, row: id, copy: copy.clone(), rect: r, clip: row_clip,
                                capabilities,
                            };
                            let key = super::storage_footer_keys(child.ctx()).0;
                            child.ctx().data_mut(|data| data.insert_temp(key, stamp));
                        }
                        let storage_reveal = matches!(&act, Act::InspectStorageCopy(_) | Act::EnterStorageDetails(_))
                            || (section == STORAGE && key.contains("-storage-media-"));
                        dispatch_body(&child, &mut picked, f.actions, id, &hit, r, primary,
                            !storage_reveal || (!skin_overlay && child.is_enabled() && row_clip.contains_rect(r)),
                            None, act);
                    }
                }
                if body_input.active && let Some(heading) = power_heading && let Some(row) = reveal {
                    reveal = Some(power_group_focus_span(row, heading, row_clip.height() - 8.0 * s));
                }
            }
            if let Some((rect,headings))=sticky_header.as_ref(){
                // Sticky, paint-only band. Actual account cell clips above
                // exclude precisely this area, so labels cannot be hit.
                draw_account_header(*rect,headings,true);
            }
            if let Some(nav) = alias_keyboard {
                // Local keyboard owns this frame. Never let its confirm or
                // pointer release reach Save, Cancel, or another settings row.
                controller::draw_alias_keyboard(bp, ui, f, nav);
                picked = None;
                picked_step = None;
                volume_pick = None;
            }
            if let Some(scope)=account_scope
                && (!account_rows.is_empty() || !account_visible.is_empty()) && body_input.active && child.is_enabled()
                && !child.ctx().will_discard() && child.ctx().current_pass_index()==0
                && !skin_overlay && !settings_dropdown_open(bp)
            {
                let receipt=AccountMatrixReceipt{scope,frame:account_frame,rows:account_rows,visible:account_visible};
                child.ctx().data_mut(|d|d.insert_temp(account_key,receipt));
            }
            if matrix_complete && body_input.active && child.is_enabled() && !child.ctx().will_discard()
                && !skin_overlay && !settings_dropdown_open(bp)
            {
                let receipt = (child.ctx().cumulative_frame_nr(),bp.page_focus_epoch,child.ctx().viewport_id());
                let key = notification_matrix_receipt_id(receipt.2);
                child.ctx().data_mut(|d| d.insert_temp(key,receipt));
                bp.settings.notification_matrix_receipt = Some(receipt);
            }
            if bp.settings.storage_other_info != storage_other_info_scope {
                // No verified positive receipt, changed owner, hidden page, or
                // another input owner: never carry the disclosure to a new mount.
                bp.settings.storage_other_info = None;
            }
            if let Some((rect, scale)) =
                storage_details::root_other_hover_ready(child.ctx(), storage_other_hover)
            {
                // Paint after rows so a below-anchor fallback stays above the
                // list; this hover-only card never registers a control.
                storage_details::paint_root_other_info(&q, row_clip, rect, None, scale, text);
            }
            let height = y - row_top + if steam_skin { 60.0 * s } else { 0.0 };
            RenderedSettingsRows { height, first_row, reveal, rendered_rows, picked: volume_pick.or(picked), picked_step }
        }
    }
}

// Category construction and both skins share the same actions and row IDs.
mod categories {
    use super::host::*;
    impl SettingsPageLayout {
        pub(in crate::bigpicture::settings) fn section_to_steam_category(
            section: usize,
        ) -> steam_skin_settings::SteamSettingsCategory {
            use steam_skin_settings::SteamSettingsCategory as C;
            match section {
                GENERAL => C::General,
                DOWNLOADS => C::Downloads,
                STORAGE => C::Storage,
                LIBRARY => C::Library,
                NOTIFICATIONS => C::Notifications,
                CONTROLLER => C::Controller,
                OVERLAY => C::Overlay,
                APPEARANCE => C::Customization,
                ACCOUNT => C::Account,
                #[cfg(target_os = "linux")]
                COMPATIBILITY => C::Compatibility,
                SYSTEM => C::System,
                DISPLAY => C::Display,
                AUDIO => C::Audio,
                BLUETOOTH => C::Bluetooth,
                INTERNET => C::Internet,
                POWER => C::Power,
                SECURITY => C::Security,
                KEYBOARD => C::Keyboard,
                GAME_RECORDING => C::GameRecording,
                ACCESSIBILITY => C::Accessibility,
                FRIENDS_CHAT => C::FriendsChat,
                SETTINGS_HOME => C::Home,
                INTERFACE => C::Interface,
                CLOUD_READOUT => C::Cloud,
                FAMILY_READOUT => C::Family,
                REMOTE_READOUT => C::RemotePlay,
                STORE_SETTINGS => C::Store,
                VOICE_READOUT => C::Voice,
                _ => C::General,
            }
        }

        pub(in crate::bigpicture::settings) fn sections() -> Vec<(&'static str, &'static str)> {
            let mut list = vec![
                (icons::MONITOR, t!("General")),
                (icons::DOWNLOAD, t!("Downloads")),
                (icons::DRIVES, t!("Storage")),
                (icons::BOOKS, t!("Library")),
                (icons::BELL, t!("Notifications")),
                (icons::CONTROLLER, t!("Controller")),
                (icons::STACK, t!("In-game overlay")),
                (icons::PALETTE, t!("Appearance")),
                (icons::USER_CIRCLE, t!("Account")),
            ];
            #[cfg(target_os = "linux")]
            list.push((icons::WINDOWS, t!("Compatibility")));
            list.push((icons::INFO, t!("System")));
            list.push((icons::MONITOR, t!("Display")));
            list.push((icons::SPEAKER_HIGH, t!("Audio")));
            list.push((icons::LINK, t!("Bluetooth")));
            list.push((icons::GLOBE, t!("Internet")));
            list.push((icons::POWER, t!("Power")));
            list.push((icons::SHIELD, t!("Security")));
            list.push((icons::KEYBOARD, t!("Keyboard")));
            list.push((icons::CAMERA, t!("Game Recording")));
            list.push((icons::USER_CIRCLE, t!("Accessibility")));
            list.push((icons::USERS, t!("Friends & Chat")));
            list.push((icons::HOUSE, t!("Home")));
            list.push((icons::MONITOR, t!("Interface")));
            list.push((icons::CLOUD_CHECK, t!("Cloud")));
            list.push((icons::USERS, t!("Family")));
            list.push((icons::STORE, t!("Store")));
            list
        }

        pub(in crate::bigpicture::settings) fn recording_steam_usage_text(
            usage: Option<Result<recording::RecordingUsage, &'static str>>,
        ) -> String {
            match usage {
                Some(Ok(u)) => format!(
                    "{} · {}: {}",
                    recording::format_size_bytes(u.saved_bytes.saturating_add(u.ring_bytes)),
                    t!("Saved recordings"),
                    u.saved_count
                ),
                Some(Err(reason)) => i18n::tr(reason).into(),
                None => t!("Measuring local recording usage").into(),
            }
        }

        fn recording_steam_rows(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Vec<Row> {
            use recording::{RecordingManager, RecordingMode};
            // Keep the Steam layout, but share the authorization-sensitive
            // mode/status/session rows with the classic settings surface.
            let (mut base, mode, no_session, retained_index) = Self::scoped_recording_rows(bp, f, ctx);
            let (usage,manager_quiet) = {
                let mgr = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
                (mgr.recording_usage_snapshot(),mgr.confirmed_off_quiet())
            };
            // The exact retained-replay row was added by this same scoped
            // projection. Any *other* session/status/exception row blocks
            // consolidation, even when the global preference is Off.
            let extra_session = base.iter().enumerate().skip(1)
                .any(|(i,row)|i!=retained_index && super::steam_recording_session_row(row));
            let quiet = mode==RecordingMode::Off && manager_quiet && no_session && !bp.in_game()
                && !extra_session && matches!(base.get(retained_index),Some(Row::Info{..}))
                && base.iter().any(|r|matches!(r,Row::Choice{key,..} if key=="rec-mode"));
            if quiet { base.remove(retained_index); }
            // Remove only the shared *status* row. Preserve the remaining
            // game/override/review and actual session result readouts.
            let status = if matches!(base.first(), Some(Row::Info { .. })) {
                match base.remove(0) {
                    Row::Info { value, .. } => value,
                    _ => unreachable!(),
                }
            } else { t!("No authorized game recording session").into() };
            ctx.request_repaint_after(Duration::from_secs(1));
            // Status belongs below the mode cards; retain existing actual parameter effects.
            let mode_row = base.iter().position(|r| matches!(r,Row::Choice {key,..} if key=="rec-mode"));
            let mode_row = mode_row.map(|i| base.remove(i));
            // Keep the provider's real parameter effects and preserve scoped
            // status/action rows even when the global preference is Off.
            let parameter_mode = super::recording_parameters_for_visit(bp, f, ctx, mode);
            let (mut out, session_rows) = super::partition_steam_recording_rows(parameter_mode, base);
            if parameter_mode != mode {
                for row in &mut out {
                    if let Row::Choice { key, note, .. } = row && key == "rec-buffer-min" {
                        *note = format!("{} {}", t!("Shared by all games using background recording."), note);
                    }
                }
            }
            if let Some(row) = mode_row { out.insert(0, row); }
            let info = |label: &str, value: String| Row::Info { label: label.into(), value };
            let usage_text = Self::recording_steam_usage_text(usage);
            if !quiet {
                out.push(info(if mode == RecordingMode::Off && manager_quiet && no_session {
                    t!("Background recording is off")
                } else { t!("Recording status") },
                    format!("{status}\n{}",t!("Existing recordings remain on this device."))));
                out.push(info(t!("Current total usage"), usage_text));
            }
            let visit_key = super::recording_settings_visit_id(ctx);
            let lease = ctx.data(|data| data.get_temp::<super::SettingsRecordingVisit>(visit_key))
                .map_or_else(super::next_recording_lease, |visit| visit.lease);
            super::recording_summary::publish(ctx,bp.page_focus_epoch,lease,
                quiet.then(||super::recording_summary::Usage::from_snapshot(usage)));
            let button = |kind: super::RecordingSettingsButton,label:&str,reason:Option<&str>,action:Act| Row::Button {
                key: if reason.is_some() {format!("{}.disabled", kind.scoped_key(lease))} else {kind.scoped_key(lease)},
                icon: icons::CAMERA, label: reason.map_or_else(||label.into(), |why|format!("{label} · {why}")),
                danger:false,checked:false,act:action,
            };
            out.extend(session_rows);
            // Manage uses the same existing Media surface as the launcher menu,
            // which already owns per-file review/confirmation. Never bulk-delete here.
            #[cfg(target_os = "linux")]
            {
                use crate::bigpicture::screens::media;
                let owner=media::recording_manage_owner(f.app);
                let origin=bp.page_focus_epoch;
                let opener=Id::unique(("bp-set-row",GAME_RECORDING,super::RecordingSettingsButton::Manage.scoped_key(lease).as_str()));
                let reason = (owner.is_none() || bp.in_game()).then_some(t!("Available in the launcher"));
                out.push(button(super::RecordingSettingsButton::Manage,t!("Manage recordings"),reason,act(move |bp,f,ctx|{
                    if Self::recording_navigation_current(bp, ctx, lease) && let Some(owner)=owner {
                        media::open_recording_manage_clips(bp,f,ctx,owner,origin,opener);
                    }
                })));
            }
            #[cfg(not(target_os = "linux"))]
            if quiet {
                // Keep the informational summary shape on an unavailable
                // platform without registering any Manage activation.
                out.push(button(super::RecordingSettingsButton::Manage,t!("Manage recordings"),
                    Some(t!("Unavailable")),act(|_,_,_|{})));
            } else {
                out.push(info(t!("Manage recordings"),t!("Unavailable").into()));
            }
            let help_id = Id::unique("bp-rec-local-help");
            let show_help = ctx.data(|d| d.get_temp::<bool>(help_id)).unwrap_or(false);
            let help_title=t!("Learn more about game recording");
            let help_label=if show_help {
                format!("{help_title}\n{}",t!("Choose a mode, then authorize recording for the current game. Background recording retains only that game for replay. Open Media to review saved clips."))
            } else {help_title.to_owned()};
            // The FAQ remains an independent complete wrapping card with
            // its own existing button. No fake Guide+A shortcut or external link.
            out.push(button(super::RecordingSettingsButton::Help,&help_label,None,act(move|bp,_,ctx|{
                if Self::recording_navigation_current(bp, ctx, lease) {
                    ctx.data_mut(|d| d.insert_temp(help_id,!show_help));
                    ctx.request_repaint();
                }
            })));
            // Appended after the native mode/status/FAQ layout. Also visible
            // in Off; unsupported/unauthenticated visits get real read-only text.
            super::in_game::append_recording_hotkey_link(&mut out, bp, f, ctx);
            out
        }

        pub(in crate::bigpicture::settings) fn rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, steam_skin: bool, _gap2_system: bool) -> Vec<Row> {
            let flags = *f.app.shared_flags().lock().unwrap_or_else(|e| e.into_inner());
            let steam_launcher = steam_skin && !bp.in_game();
            let section = if steam_skin { super::steam_section(bp.settings.section, steam_launcher) } else { bp.settings.section };
            if section != CLOUD_READOUT { cloud_readout::retire_presentation(ctx); }
            match section {
                DOWNLOADS => downloads::downloads_rows(f, flags, steam_launcher),
                STORAGE => downloads::storage_rows(bp, f, ctx),
                LIBRARY => account::library_rows(bp, f, flags),
                FRIENDS_CHAT => account::native_friends_chat_rows(bp,f,ctx,flags,steam_launcher),
                SETTINGS_HOME => account::home_rows(bp, f, flags),
                INTERFACE => account::interface_rows(bp, f, ctx, flags, steam_launcher),
                CLOUD_READOUT => cloud_readout::rows(bp, f, ctx, flags.cloud),
                REMOTE_READOUT => gap1a::remote_rows(),
                FAMILY_READOUT => security::family_readout_rows(bp, f, ctx),
                STORE_SETTINGS => account::store_rows(bp, f, steam_launcher),
                NOTIFICATIONS => {
                    // Read live native route facts only; a connection is not
                    // an acknowledgement that this event was painted.
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let download_scanout_unreachable = crate::bigpicture::odin::download_popup_scanout_scope(
                        bp, &f.app.state, bp.active && !f.app.demo && !f.app.exiting,
                        f.app.overlay.ingame.is_some(),
                    ).is_some();
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let download_scanout_unreachable = false;
                    notifications::notification_rows(bp, f, ctx, flags, download_scanout_unreachable)
                },
                CONTROLLER => controller::controller_rows(bp, f, ctx, steam_skin),
                OVERLAY => {
                    let mut rows = notifications::overlay_rows(flags);
                    if steam_launcher { super::in_game::append_rows(bp, f, ctx, &mut rows); }
                    rows
                },
                APPEARANCE => notifications::appearance_rows(bp, f, ctx),
                ACCOUNT => account::account_rows(bp, f, ctx, flags, steam_launcher),
                #[cfg(target_os = "linux")]
                COMPATIBILITY => notifications::compatibility_rows(bp, f, ctx),
                SYSTEM => system::system_rows(bp, f, ctx, steam_skin, _gap2_system),
                ACCESSIBILITY => display::accessibility_settings_rows(bp, f, steam_skin, ctx),
                DISPLAY => display::display_rows(bp, f, ctx, steam_skin),
                AUDIO => system::audio_rows(bp, f, ctx),
                BLUETOOTH => system::bluetooth_rows(bp, f, ctx),
                INTERNET => system::internet_rows(bp, f, ctx),
                POWER => power::power_rows(bp, f, ctx),
                SECURITY => family_pin_rows(bp, "sec-pin"),
                KEYBOARD => notifications::keyboard_rows(bp, f, ctx),
                GAME_RECORDING if steam_skin => Self::recording_steam_rows(bp, f, ctx),
                GAME_RECORDING => Self::scoped_recording_rows(bp, f, ctx).0,
                _ => account::general_rows(bp, f, flags),
            }
        }

        fn recording_navigation_current(bp: &BigPicture, ctx: &egui::Context, lease: u64) -> bool {
            let visit_key = super::recording_settings_visit_id(ctx);
            bp.page() == Page::Settings && bp.settings.section == GAME_RECORDING && !ctx.will_discard()
                && ctx.data(|data| data.get_temp::<super::SettingsRecordingVisit>(visit_key))
                    .is_some_and(|visit| visit.lease == lease && visit.frame == ctx.cumulative_frame_nr()
                        && visit.page_epoch == bp.page_focus_epoch)
        }

        fn recording_authority(f: &Frame, control: &super::RecordingControlSnapshot) -> super::RecordingSettingsAuthority {
            use crate::bigpicture::recording_identity;
            let observed = recording_identity(f.app);
            let launch = observed.filter(|&(owner, _, _)| f.app.recording_ui.matches_session(
                owner, f.app.state.launch_epoch, observed));
            let now = Instant::now();
            super::RecordingSettingsAuthority::from_control(f.app.state.launch_epoch, launch,
                f.app.recording_ui.target(launch).cloned(),
                f.app.recording_ui.sealed(launch, now).cloned(),
                control.sealed_ticket.or_else(|| f.app.recording_ui.sealed_ticket(launch, now)), control)
        }

        fn dispatch_recording_button(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
            lease: u64, button: super::RecordingSettingsButton) {
            use crate::bigpicture::{recording_controls, request_recording_control};
            use super::RecordingSettingsButton as B;
            let surface = super::RecordingSurface::Settings;
            if bp.page() != Page::Settings || bp.settings.section != GAME_RECORDING || ctx.will_discard() { return; }
            let frame = ctx.cumulative_frame_nr();
            let key = super::recording_settings_visit_id(ctx);
            let Some(mut visit) = ctx.data(|data| data.get_temp::<super::SettingsRecordingVisit>(key)) else { return; };
            let live = Self::recording_authority(f, &recording_controls(f.app, surface));
            if !visit.current(lease, frame, bp.page_focus_epoch, &live) || !visit.permits(button, frame) {
                f.actions.push(Action::Toast(super::recording_missing_text(super::RecordingMissingText::Changed).into()));
                return;
            }
            let focus = |bp: &mut BigPicture, row: B, lease: u64| {
                let id = Id::unique(("bp-set-row", GAME_RECORDING, row.scoped_key(lease)));
                bp.focus.current = Some(id);
                bp.settings.last_focus = Some(id);
                bp.settings.last_row_index = None;
            };
            match button {
                B::AskDiscard(ticket) => {
                    visit.open_discard(ticket, frame);
                    focus(bp, B::CancelDiscard(ticket), visit.lease);
                }
                B::CancelDiscard(ticket) => {
                    visit.close_discard();
                    focus(bp, B::AskDiscard(ticket), visit.lease);
                }
                other => {
                    let Some(action) = other.action() else { return; };
                    if let Err(reason) = request_recording_control(f.app, surface, action) {
                        f.actions.push(Action::Toast(i18n::tr(reason).into()));
                        return;
                    }
                    if other == B::Review { visit.consent_started = Some(frame); }
                    else { visit.consent_started = None; }
                    if matches!(other, B::ConfirmDiscard(_)) { visit.close_discard(); }
                }
            }
            ctx.data_mut(|data| data.insert_temp(key, visit));
            ctx.request_repaint();
        }

        fn scoped_recording_rows(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> (Vec<Row>, recording::RecordingMode,bool,usize) {
            use crate::app::client_lifecycle::{RecentRecordingState, RecordingSurface};
            use crate::bigpicture::{GameRecordingPolicy, game_recording_policy,
                recording_controls, recording_identity};
            use super::RecordingSettingsButton as B;
            use crate::bigpicture::settings::recording_property_input::{
                observed_settings_save, recording_replay_instruction, recording_save_status,
            };
            use crate::bigpicture::system::recording::{RecordingManager, RecordingMode};
            let surface = RecordingSurface::Settings;
            let control = recording_controls(f.app, surface);
            let authority = Self::recording_authority(f, &control);
            let frame = ctx.cumulative_frame_nr();
            let visit_key = super::recording_settings_visit_id(ctx);
            let mut visit = ctx.data(|data| data.get_temp::<super::SettingsRecordingVisit>(visit_key))
                .unwrap_or_else(|| super::SettingsRecordingVisit::new(frame, bp.page_focus_epoch, authority.clone()));
            let on_rail = (0..Self::sections().len()).any(|section| bp.focus.current == Some(nav_id(section)));
            let retained_target = authority.target.clone();
            visit.observe(frame, bp.page_focus_epoch, authority, on_rail);
            ctx.data_mut(|data| data.insert_temp(visit_key, visit.clone()));
            let mode = control.mode;
            let mut rows = system::game_recording_rows(bp, f, ctx);
            let (global_mode, retained_replay, source) = {
                let manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
                // Use the *same* source observation for both phase and window.
                let source = retained_target.as_ref().and_then(|scope| manager.scope_capability_readback(scope));
                (manager.config().mode, system::recording_retained_replay_row(
                    retained_target.as_ref(), |_| source,
                ), source)
            };
            let reentry = (!bp.pin_modal_open() && !bp.is_lock_screen_active()
                && !bp.activate_product.is_open()).then(|| observed_settings_save(f.app, None)).flatten();
            let feedback = reentry.as_ref().map(|save| save.state).or(control.recent);
            let no_session = feedback.is_none() && super::recording_summary::no_session(&control,&visit.authority,
                visit.discard_review.is_some() || visit.consent_started.is_some()
                || f.app.recording_ui.has_review() || f.app.recording_ui.awaiting_return());
            let status = if let Some(save) = &reentry {
                save.label.clone()
            } else if let Some(feedback) = feedback {
                recording_save_status(feedback, None)
            } else if control.awaiting_return {
                t!("Return to the game to start recording").to_owned()
            } else if control.reviewing {
                t!("Record only this game, without audio").to_owned()
            } else if mode == RecordingMode::Off && !bp.is_steam_skin() {
                t!("Off").to_owned()
            } else if mode == RecordingMode::Off {
                // The existing manager provider supplies its real safe status
                // and save failures. Off preference is not evidence of a
                // completed stop; never replace a transition with quiet text.
                match rows.first() {
                    Some(Row::Info{value,..})=>value.clone(),
                    _=>t!("Unknown").into(),
                }
            } else {
                super::recording_summary::session_status(source, control.state.as_ref())
            };
            if let Some(row) = rows.first_mut() {
                *row = Row::Info { label: t!("Game Recording").into(), value: status };
            }
            let modes = super::GLOBAL_RECORDING_MODES;
            for row in &mut rows {
                if let Row::Choice { key, note, value, at_start, at_end, step, .. } = row && key == "rec-mode" {
                    *note = t!("Capture requires authorization for the current game. Clips stay on this device.").into();
                    let selected = super::global_recording_mode_index(global_mode);
                    *value = system::recording_mode_label(global_mode).into();
                    *at_start = selected == 0;
                    *at_end = selected + 1 == modes.len();
                    *step = menu_step(modes.map(system::recording_mode_label), Some(selected), move |_, f, _, change| {
                        let result = {
                            let mut manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
                            let mut config = manager.config().clone();
                            super::commit_presented_recording_mode(change, global_mode, config.mode, |next| {
                                config.mode = next;
                                manager.update_config(config)?;
                                Ok(manager.config().mode)
                            })
                        };
                        // Only a saved, changed preference revokes the review
                        // here. Explicit Stop/Revoke remains a separate action.
                        if let Some(reason) = super::finish_recording_mode_choice(result, || {
                            crate::bigpicture::revoke_capture_for_mode_change(f.app)
                        }) {
                            f.actions.push(Action::Toast(reason));
                        }
                    });
                }
            }
            // Display the current game's own preference separately from the
            // global cards. Only the current signed-in, same-launch scope
            // supplies a game name; never infer an override from old controls.
            if let Some(launch @ (owner, app_id, _)) = recording_identity(f.app)
                && f.app.recording_ui.matches_session(owner, f.app.state.launch_epoch, Some(launch))
            {
                if let Some(name) = f.app.state.app_name(app_id) {
                    rows.push(Row::Info { label: t!("Game").into(), value: name.into() });
                }
                let value = match game_recording_policy(f.app, app_id) {
                    Ok(policy) => {
                        let source = match policy {
                            GameRecordingPolicy::Inherit => t!("Default"),
                            GameRecordingPolicy::Disabled => t!("Off"),
                            GameRecordingPolicy::RequestManual => t!("Manual recording"),
                            GameRecordingPolicy::RequestBackground => t!("Background recording"),
                        };
                        format!("{source} → {}", system::recording_mode_label(mode))
                    }
                    Err(reason) => i18n::tr(reason).into(),
                };
                rows.push(Row::Info {
                    label: format!("{} · {}", t!("Game"), t!("Recording mode")), value,
                });
            } else if control.reviewing && let Some(name) = control.app_id.and_then(|id| f.app.state.app_name(id)) {
                // Preserve the authoritative review target name when supplied
                // by the existing scoped control.
                rows.push(Row::Info { label: t!("Game").into(), value: name.into() });
            }
            let retained_index=rows.len();
            rows.push(retained_replay);
            if let Some(save) = reentry.as_ref() {
                if let Some(cancel) = save.cancel.clone() {
                    let key = format!("rec-job-cancel-{:?}-{}", cancel.witness(), visit.lease);
                    let viewport = ctx.viewport_id();
                    let page = bp.page_focus_epoch;
                    rows.push(Row::Button {
                        key, icon: icons::X, label: t!("Cancel save").into(), danger: false, checked: false,
                        act: act(move |bp, f, ctx| {
                            if bp.page() != Page::Settings || bp.settings.section != GAME_RECORDING
                                || bp.page_focus_epoch != page || ctx.viewport_id() != viewport
                                || ctx.will_discard() || ctx.current_pass_index() != 0
                                || bp.pin_modal_open() || bp.is_lock_screen_active() || bp.menu.is_some()
                            { return; }
                            if !cancel.request(f.app) {
                                f.actions.push(Action::Toast(t!("Save cancellation was not accepted").into()));
                            }
                            bp.focus.take_press();
                            ctx.request_repaint();
                        }),
                    });
                }
            }
            if feedback == Some(RecentRecordingState::Saving) {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            if global_mode != RecordingMode::Off && !f.app.recording_private_surface()
                && let Some((label, instruction)) = recording_replay_instruction(
                    control.app_id, mode, control.state.as_ref(),
                    source.filter(|_| retained_target.as_ref().map(|scope| scope.app_id) == control.app_id),
                    feedback,
                )
            {
                rows.push(Row::Info { label: label.into(), value: instruction.into() });
            }
            let lease = visit.lease;
            let discard = visit.discard_review;
            if discard.is_some_and(|(expected, _)| super::recording_manual_ticket(&control) == Some(expected)) {
                rows.push(Row::Info { label: super::recording_missing_text(super::RecordingMissingText::ConfirmDiscard).into(),
                    value: String::new() });
            }
            let mut add = |button: B, icon: &'static str, danger: bool| {
                rows.push(Row::Button {
                    key: button.scoped_key(lease), icon, label: button.title(mode).into(), danger, checked: false,
                    act: act(move |bp, f, ctx| Self::dispatch_recording_button(bp, f, ctx, lease, button)),
                });
            };
            if control.reviewing || control.awaiting_return || control.review_elsewhere {
                if visit.permits(B::Cancel, frame) { add(B::Cancel, icons::X, false); }
                if visit.permits(B::Confirm, frame) { add(B::Confirm, icons::CHECK, false); }
            } else if let Some(ticket) = super::recording_manual_ticket(&control) {
                // Keep the actual one-use manual ticket on both steps. The
                // first Discard only opens a local review; a fresh confirmation
                // can discard the same sealed tail, never a replacement.
                if discard.is_some_and(|(expected, _)| expected == ticket) {
                    if visit.permits(B::CancelDiscard(ticket), frame) { add(B::CancelDiscard(ticket), icons::CARET_LEFT, false); }
                    if visit.permits(B::ConfirmDiscard(ticket), frame) { add(B::ConfirmDiscard(ticket), icons::X, true); }
                } else {
                    if visit.permits(B::SaveManual(ticket), frame) { add(B::SaveManual(ticket), icons::DOWNLOAD, false); }
                    if visit.permits(B::AskDiscard(ticket), frame) { add(B::AskDiscard(ticket), icons::X, true); }
                }
            } else if !matches!(&control.recent, Some(RecentRecordingState::Saving))
                && !reentry.as_ref().is_some_and(|save| save.busy)
            {
                if visit.permits(B::Review, frame) { add(B::Review, icons::CAMERA, false); }
                if visit.permits(B::SaveRecent, frame) { add(B::SaveRecent, icons::DOWNLOAD, false); }
            }
            // Revocation/stop is independent of a busy save or local review;
            // it is never an extra confirmation or a delayed action.
            if visit.permits(B::Stop, frame) { add(B::Stop, icons::STOP, false); }
            else if visit.permits(B::RevokeSealed, frame) { add(B::RevokeSealed, icons::STOP, false); }
            (rows, global_mode,no_session,retained_index)
        }

        pub(in crate::bigpicture::settings) fn settings_rows_for_skin(bp: &BigPicture, mut rows: Vec<Row>, steam_skin: bool) -> Vec<Row> {
            if !steam_skin {
                return rows;
            }
            if controller_calibration_scope(bp) && !controller_calibration_active(bp) && bp.settings.controller_hub.is_none() {
                let mut inventory = steam_controller_inventory_first(rows, Row::Button {
                    key: CONTROLLER_CALIBRATION_ENTRY.into(),
                    icon: icons::CONTROLLER,
                    label: controller_calibration_title().into(),
                    danger: false,
                    checked: false,
                    act: Act::OpenControllerCalibration,
                });
                let at = inventory.iter().position(|r| matches!(r, Row::Button { key, .. }
                    if key == CONTROLLER_CALIBRATION_ENTRY)).map_or(0, |i| i + 1);
                inventory.insert(at, hub_button(HUB_ENTRY, hub_title(HubPane::Overview), act(|bp, _, _| open_hub(bp))));
                for (offset, (panel, icon)) in [(ControllerPanel::GUIDE, icons::QUESTION), (ControllerPanel::WIZARD, icons::CONTROLLER)].into_iter().enumerate() {
                    inventory.insert(at + 1 + offset, panel_button(panel_entry(panel), icon, panel_title(panel), Act::OpenControllerPanel(panel)));
                }
                return inventory;
            }
            if bp.settings.section == DISPLAY && !bp.in_game() {
                super::readout::remove_inline_color_group(&mut rows);
                return rows;
            }
            if bp.settings.section == BLUETOOTH {
                // A confirmed normal off already explains itself via the
                // controls. Retain Refresh and every exceptional entry.
                if !bp.in_game() && system::bluetooth_quiet_off_rows(&rows) {
                    return rows;
                }
                rows.insert(0, Row::Button {
                    key: bluetooth_overview::ENTRY_KEY.into(),
                    icon: icons::INFO,
                    label: t!("Bluetooth device overview").into(),
                    danger: false,
                    checked: false,
                    act: Act::EnterBluetoothOverview,
                });
                return rows;
            }
            if bp.settings.section == INTERNET {
                rows.insert(0, Row::Button {
                    key: network_details::ENTRY_KEY.into(),
                    icon: icons::LINK,
                    label: t!("Network details").into(),
                    danger: false,
                    checked: false,
                    act: Act::EnterNetworkDetails,
                });
                return rows;
            }
            steam_theme_nav::project_real_rows(bp, rows)
        }

        pub(in crate::bigpicture::settings) fn steam_settings_row_item(
            focus: &mut Focus, ui: &Ui, painter: &Painter, id: Id, rect: Rect, clip: Rect, scale: f32, _gap2: bool,
        ) -> Hit {
            let hit = focus.item(ui, id, rect, clip, Place::Bar);
            let clipped = painter.with_clip_rect(painter.clip_rect().intersect(clip));
            steam_skin_settings::paint_settings_field_card(&clipped, rect, hit.focused, scale);
            hit
        }

        pub(in crate::bigpicture::settings) fn route_settings_action(
            picked: &mut Option<Act>,
            actions: &mut Vec<Action>,
            activated: bool,
            disabled_note: Option<&str>,
            act: Act,
        ) {
            if activated {
                if let Some(note) = disabled_note {
                    actions.push(Action::Toast(disabled_toggle_toast(note)));
                } else {
                    *picked = Some(act);
                }
            }
        }

        pub(in crate::bigpicture::settings) fn adapt_category_rows(bp: &mut BigPicture, f: &mut Frame, ui: &Ui, mut list_rows: Vec<Row>, gap7_screen: bool, gap2: bool, steam_skin: bool, reference: Option<gap1a::Reference>) -> Vec<Row> {
            if gap7_screen && bp.settings.section == LIBRARY {
                if let Some(i) = list_rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == "library-activate")) {
                    let product = list_rows.remove(i);
                    let more_id = Id::unique("bp-gap7-library-more");
                    let expanded = ui.ctx().data(|d| d.get_temp::<bool>(more_id).unwrap_or(false));
                    let more = action_row("gap7-library-more", if expanded { icons::CARET_DOWN } else { icons::CARET_RIGHT },
                        t!("Other library settings"), act(move |_, _, ctx| {
                            ctx.data_mut(|d| d.insert_temp(more_id, !expanded));
                        }));
                    let mut primary = vec![
                        toggle("gap7-deck-badges", t!("Steam Deck compatibility information"), "",
                            f.app.prefs.bp_library_deck_badges, act(|bp, f, _| {
                                f.app.prefs.bp_library_deck_badges = !f.app.prefs.bp_library_deck_badges;
                                bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
                            })),
                        toggle("gap7-family-copies", t!("Steam Families copy counts"),
                            t!("Show verified copies for the focused game."), f.app.prefs.bp_library_copy_counts,
                            act(|_, f, _| f.app.prefs.bp_library_copy_counts = !f.app.prefs.bp_library_copy_counts)),
                        product, more,
                    ];
                    if expanded { primary.append(&mut list_rows); }
                    list_rows = primary;
                }
            }
            if bp.settings.section == SYSTEM && (gap2 || (steam_skin && bp.in_game())) {
                bp.settings.insert_gap2_launcher_timezone(&mut list_rows);
            } else if gap2 && bp.settings.controller_hub.as_ref().is_some_and(|h| h.pane == HubPane::Overview) {
                list_rows.push(gap2_hub_help_row());
            }
            if reference.is_some() && bp.settings.section == CONTROLLER
                && bp.settings.controller_hub.as_ref().is_some_and(|h| h.pane == HubPane::Overview) {
                // Tab -> Help -> layout follows the observed focus order, using W194's real Help page.
                if let (Some(help), Some(layout)) = (list_rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == GAP2_HUB_HELP)),
                    list_rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == HUB_LAYOUT)))
                    && help > layout {
                    let help = list_rows.remove(help);
                    list_rows.insert(layout, help);
                }
            }
            if !account::desktop_settings_available(bp, f) {
                // Native storage, account and settings continue to work; only
                // secondary routes that would leave this shell are filtered.
                list_rows.retain(|row| !matches!(row, Row::Button { key, .. }
                    if matches!(key.as_str(), "gen-desktop" | "storage-desktop")));
            }
            if bp.in_game() {
                for row in &mut list_rows {
                    let label = match row {
                        Row::Button { key, label, .. }
                            if matches!(key.as_str(), "ctrl-advanced" | "acct-signout") => label,
                        Row::Toggle { key, label, .. } if key == "gen-fullscreen" => label,
                        _ => continue,
                    };
                    *row = Row::Info { label: std::mem::take(label), value: t!("Available in the launcher").into() };
                }
            }
            list_rows
        }

        pub(in crate::bigpicture::settings) fn active_sections(bp: &mut BigPicture, semantic_rows: bool, steam_skin: bool) -> Vec<(&'static str, &'static str)> {
            let mut list = sections();
            if semantic_rows {
                list.push((icons::MONITOR, t!("Remote Play")));
            }
            bp.settings.section = bp.settings.section.min(list.len().saturating_sub(1));
            if !steam_skin && is_new_local_steam_category(bp.settings.section) {
                bp.settings.section = GENERAL;
                bp.focus.current = Some(nav_id(GENERAL));
                bp.settings.last_focus = None;
            }
            list
        }

        pub(in crate::bigpicture::settings) fn dispatch_row_action(picked: Option<Act>, picked_step: Option<(StepAct, ChoiceChange)>, bp: &mut BigPicture, f: &mut Frame, ctx: egui::Context) {
            match (picked, picked_step) {
                (Some(Act::Themes(intent)), _) => {
                    intent.apply(bp);
                    ctx.request_repaint();
                }
                (Some(Act::EnterNetworkDetails), _) => {
                    if enter_network_details(bp) {
                        ctx.request_repaint();
                    }
                }
                (Some(Act::EnterBluetoothOverview), _) => {
                    if enter_bluetooth_overview(bp) {
                        ctx.request_repaint();
                    }
                }
                (Some(Act::OpenControllerCalibration), _) => {
                    if open_controller_calibration(bp) {
                        ctx.request_repaint();
                    }
                }
                (Some(Act::OpenControllerPanel(panel)), _) => {
                    if open_controller_panel(bp, panel) { ctx.request_repaint(); }
                }
                (Some(Act::ControllerPanelNext), _) => {
                    if navigate_controller_panel(bp, true) { ctx.request_repaint(); }
                }
                (Some(Act::BackControllerCalibration), _) => {
                    if navigate_controller_panel(bp, false) {
                        ctx.request_repaint();
                    }
                }
                (Some(Act::TestController(request)), _) => {
                    pad_test::activate(bp, request, &ctx, f.app.prefs.bigpicture_swap_ab, f.app._rt.handle());
                }
                (Some(Act::SelectStorageVolume { before, after }), _) => {
                    downloads::choose_storage_tab(bp, f, &ctx, before, after);
                }
                (Some(Act::InspectStorageCopy(copy)), _) => {
                    downloads::inspect_storage_copy(bp, f, &ctx, copy);
                }
                (Some(Act::ManageStorageApp(id)), _) => {
                    open_storage_top_app(bp, id, f.now);
                }
                (Some(Act::EnterStorageDetails(selected)), _) => {
                    if downloads::storage_details_selection_is_live(bp, f, &ctx, &selected)
                        && enter_storage_details(bp, &f.app.local.libraries, Instant::now(), selected)
                    {
                        downloads::stamp_storage_detail_session(bp, f);
                        ctx.request_repaint();
                    }
                }
                (Some(Act::OpenDownloadCap(offer)), _) => downloads::open_cap_editor(bp, f, &ctx, offer),
                (_, Some((s_act, change))) => (s_act.run)(bp, f, &ctx, change),
                (Some(Act::Effect(effect)), None) => effect(bp, f, &ctx),
                (None, None) => {}
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn category_table_keeps_display_and_home_at_the_host_indices() {
        let rows = SettingsPageLayout::sections();
        assert_eq!(rows[DISPLAY].1, t!("Display"));
        assert_eq!(rows[SETTINGS_HOME].1, t!("Home"));
        assert_eq!(rows.len(), STORE_SETTINGS + 1);
    }
}

// Local projections for unrecorded routes; no official geometry is inferred.
mod readout {
    use super::host::*;

    const COLOR_ENTRY: &str = DISPLAY_COLOR_DISCLOSURE;
    const COLOR_BACK: &str = "disp-color-readout-back";

    fn color_scope(settings: bool, steam: bool, launcher: bool, section: usize) -> bool {
        settings && steam && launcher && section == DISPLAY
    }

    fn color_scope_for(bp: &BigPicture) -> bool {
        color_scope(bp.page() == Page::Settings, bp.is_steam_skin(), !bp.in_game(), bp.settings.section)
    }

    pub(super) fn display_color_open(bp: &BigPicture) -> bool {
        bp.settings.display_color_readout_parent.is_some() && color_scope_for(bp)
    }

    fn focus_color_row(bp: &mut BigPicture, key: &'static str) {
        let id = Id::unique(("bp-set-row", DISPLAY, key));
        bp.focus.redirect_direction(id);
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = None;
        bp.settings.root_row_ids.clear();
        bp.settings.root_rendered = false;
        bp.settings.pending_step = None;
        bp.settings.choice_ids.clear();
        bp.settings.choice_can_step_left.clear();
        bp.settings.rows_paused = None;
    }

    pub(super) fn remove_inline_color_group(rows: &mut Vec<Row>) {
        // The original launcher button is the one entry into the independent
        // editor. Neither inline color duplicates nor a second readout button
        // can register a stale focus/action alongside it.
        rows.retain(|row| !display_color_group_member(row));
    }

    impl SettingsPageLayout {
        pub(in crate::bigpicture::settings) fn close_display_color_readout(bp: &mut BigPicture) -> bool {
            if !display_color_open(bp) { return false; }
            bp.settings.retire_display_color_editor();
            let (pos, target) = bp.settings.display_color_readout_parent.take().unwrap();
            let sc = bp.scroller("rows");
            sc.pos = pos;
            sc.target = target;
            bp.settings.display_color_readout_focus_pending = true;
            bp.focus.take_press();
            bp.focus.suppress_drawer_pointer();
            bp.settings.pending_step = None;
            bp.settings.choice_ids.clear();
            bp.settings.choice_can_step_left.clear();
            bp.settings.root_row_ids.clear();
            bp.settings.root_rendered = false;
            bp.settings.last_row_index = None;
            bp.settings.rows_paused = None;
            true
        }
    }

    fn retire_display_color_navigation(settings: &mut SettingsState, visible: bool) {
        if !visible {
            settings.retire_color_navigation();
        }
    }

    pub(super) fn sync_display_color_scope(bp: &mut BigPicture) {
        let visible = color_scope_for(bp);
        retire_display_color_navigation(&mut bp.settings, visible);
    }

    fn take_display_color_focus(settings: &mut SettingsState, visible: bool) -> Option<&'static str> {
        retire_display_color_navigation(settings, visible);
        if !std::mem::take(&mut settings.display_color_readout_focus_pending) {
            return None;
        }
        Some(if settings.display_color_readout_parent.is_some() { COLOR_BACK } else { COLOR_ENTRY })
    }

    pub(super) fn apply_display_color_transition(bp: &mut BigPicture) -> bool {
        // Focus::end may discard an ID not registered in the old frame, so
        // apply the new semantic target during the new frame's registration.
        let visible = color_scope_for(bp);
        let Some(key) = take_display_color_focus(&mut bp.settings, visible) else { return false; };
        focus_color_row(bp, key);
        true
    }

    fn color_values(settings: Option<color_pass::DisplayColorSettings>) -> Vec<Row> {
        let info = |label: &str, value: String| Row::Info { label: label.into(), value };
        let temp = settings.map_or_else(|| t!("Unknown").into(), |s| format!("{}K", s.temperature_k));
        let vibrancy = settings.map_or_else(|| t!("Unknown").into(), |s| format!("{:.2}×", s.vibrancy));
        vec![
            info(t!("Display colors"), t!("Read-only").into()),
            info(t!("Color temperature"), temp),
            // This is Aurora's configured Rec.709 multiplier, not a Steam
            // notch, measured panel saturation, or claim it is applied in HDR.
            info(t!("Color vibrancy"), vibrancy),
        ]
    }

    pub(super) fn display_color_view(settings: &SettingsState) -> Vec<Row> {
        let mut rows = vec![action_row(COLOR_BACK, icons::CARET_LEFT, t!("Back"), act(|bp, _, ctx| {
            if SettingsPageLayout::close_display_color_readout(bp) {
                ctx.request_repaint();
            }
        }))];
        // Read the existing provider's in-memory configuration only. No load,
        // edit, compositor/device probe, reset, preview transform or persistence.
        rows.extend(color_values(settings.color_loaded.then(|| settings.color_settings().sanitized())));
        rows
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn display_color_readout_only_routes_in_launcher_display_and_echoes_real_values() {
            assert!(color_scope(true, true, true, DISPLAY));
            for (page, steam, launcher, section) in [
                (false, true, true, DISPLAY), (true, false, true, DISPLAY),
                (true, true, false, DISPLAY), (true, true, true, AUDIO),
            ] {
                assert!(!color_scope(page, steam, launcher, section));
            }
            let mut colors = color_pass::DisplayColorSettings::default();
            colors.set_temperature_k(4200);
            colors.set_vibrancy(1.37);
            let rows = color_values(Some(colors));
            assert!(matches!(&rows[1], Row::Info { value, .. } if value == "4200K"));
            assert!(matches!(&rows[2], Row::Info { value, .. } if value == "1.37×"));
            assert!(matches!(&color_values(None)[2], Row::Info { value, .. } if value == t!("Unknown")));
        }

        #[test]
        fn ui_w52_color_editor_retains_the_single_original_entry_not_inline_duplicates() {
            let mut closed = vec![action_row(DISPLAY_COLOR_DISCLOSURE, icons::PAINT, "Colors", act(|_, _, _| {}))];
            remove_inline_color_group(&mut closed);
            assert_eq!(closed.len(), 1);
            closed.push(action_row("disp-color-reset", icons::PAINT, "Reset", act(|_, _, _| {})));
            remove_inline_color_group(&mut closed);
            assert_eq!(closed.len(), 1);
            assert!(matches!(closed.last(), Some(Row::Button {key, ..}) if key == COLOR_ENTRY));
        }

        #[test]
        fn display_color_focus_is_one_shot_and_scope_loss_retires_both_directions() {
            for (parent, key) in [(Some((20.0, 30.0)), COLOR_BACK), (None, COLOR_ENTRY)] {
                let mut settings = SettingsState {
                    display_color_readout_parent: parent,
                    display_color_readout_focus_pending: true,
                    ..Default::default()
                };
                assert_eq!(take_display_color_focus(&mut settings, true), Some(key));
                assert_eq!(take_display_color_focus(&mut settings, true), None);
                assert_eq!(settings.display_color_readout_parent, parent);
                settings.display_color_readout_focus_pending = true;
                retire_display_color_navigation(&mut settings, false);
                assert_eq!(settings.display_color_readout_parent, None);
                assert_eq!(take_display_color_focus(&mut settings, true), None);
            }
        }

        #[test]
        fn default_readout_has_only_a_navigation_back_action() {
            let rows = display_color_view(&SettingsState::default());
            assert!(matches!(&rows[0], Row::Button { key, .. } if key == COLOR_BACK));
            assert!(rows[1..].iter().all(|row| matches!(row, Row::Info { .. })));
        }
    }
}

// Both skins share focus, title, activation and scroll orchestration after modal dispatch.
mod columns {
    use super::host::notification_provider;
    use super::host::*;

    // A disabled settings body is still painted by the caller. The PIN/lock
    // owner is read-only here; this gate affects only the background UI.
    fn settings_background_covered(enabled: bool, pin_open: bool, lock_active: bool) -> bool {
        !enabled || pin_open || lock_active
    }

    fn settings_background_last_focus<T: Copy>(
        covered: bool, current: Option<T>, last: Option<T>,
    ) -> Option<T> {
        if covered { last } else { current }
    }

    fn settings_background_wheel(ui: &Ui, area: Rect, blocked: bool) -> f32 {
        if !blocked && ui.rect_contains_pointer(area) {
            ui.input(|i| i.smooth_scroll_delta.y)
        } else { 0.0 }
    }

    // An ordinary ROOT Settings visit alone may return its own manually
    // scrolled-away, still-logical row after a disabled background paint.
    // This is not a general Focus restore signal or an input permission.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct SettingsResumeScope {
        owner: u64,
        login: u64,
        visit: u64,
        opened: u64,
        section: usize,
    }

    #[derive(Clone, Copy)]
    struct SettingsResumeCover {
        scope: SettingsResumeScope,
        row: Id,
        // None is an actual live manually-paused row, not a return ticket.
        cover_frame: Option<u64>,
        observed_frame: u64,
    }

    impl SettingsResumeCover {
        fn adjacent(self, scope: Option<SettingsResumeScope>, row: Option<Id>, frame: u64) -> bool {
            scope == Some(self.scope) && row == Some(self.row)
                && self.observed_frame.checked_add(1) == Some(frame)
        }
        fn covered(self, scope: Option<SettingsResumeScope>, row: Option<Id>, frame: u64) -> Option<Self> {
            self.adjacent(scope, row, frame).then_some(Self {
                cover_frame: Some(frame), observed_frame: frame, ..self
            })
        }
        fn live(self, scope: Option<SettingsResumeScope>, row: Option<Id>, frame: u64) -> Option<Self> {
            (self.adjacent(scope, row, frame) && self.cover_frame.is_some_and(|cover| frame > cover))
                .then_some(self)
        }
    }

    fn settings_resume_key(ctx: &egui::Context) -> Id {
        Id::unique(("m39v-settings-resume-covered-row", ctx.viewport_id()))
    }

    fn store_settings_resume(ctx: &egui::Context, next: Option<SettingsResumeCover>) {
        if ctx.will_discard() { return; }
        let frame = ctx.cumulative_frame_nr();
        let key = settings_resume_key(ctx);
        ctx.data_mut(|d| {
            // Do not renew, retire, or use a second ticket in the same paint.
            if d.get_temp::<SettingsResumeCover>(key).is_some_and(|old| old.observed_frame == frame) {
                return;
            }
            d.remove::<SettingsResumeCover>(key);
            if let Some(next) = next { d.insert_temp(key, next); }
        });
    }

    fn settings_resume_fresh_wheel(ui: &Ui, wheel: f32) -> bool {
        wheel != 0.0 && ui.input(|i| i.raw.events.iter().any(|event| matches!(event,
            egui::Event::MouseWheel { source, phase, delta, .. }
            if *source != egui::MouseWheelSource::Momentum
                && !matches!(*phase, egui::TouchPhase::Cancel | egui::TouchPhase::End)
                && delta.x.is_finite() && delta.y.is_finite() && (delta.x != 0.0 || delta.y != 0.0))))
    }

    fn settings_resume_input_busy(ui: &Ui) -> bool {
        use egui::Key;
        let keys = [Key::ArrowUp, Key::ArrowDown, Key::ArrowLeft, Key::ArrowRight,
            Key::W, Key::A, Key::S, Key::D, Key::Enter, Key::Space];
        ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released()
            || keys.iter().any(|&key| i.key_down(key))
            || i.events.iter().any(|e| matches!(e, egui::Event::Key { key, .. } if keys.contains(key))))
    }

    fn settings_resume_exact_span(
        ticket: SettingsResumeCover, observed: Option<dropdowns::W21ResumeRow>,
        reveal: Option<(Id, f32, f32)>,
    ) -> bool {
        let (Some(dropdowns::W21ResumeRow::Offscreen(rect)), Some((id, top, bottom))) = (observed, reveal) else {
            return false;
        };
        id == ticket.row && top.is_finite() && bottom.is_finite() && bottom > top
            && ((bottom - top) - rect.height()).abs() < 0.5
    }

    fn settings_layout_from_view(
        frame_scale: f32, view: Option<f32>, compute: impl FnOnce(f32) -> f32,
    ) -> f32 {
        view.map_or(frame_scale, compute)
    }

    // Legacy Prefs can also resolve to Manual, but that is not proof of an
    // explicitly committed global mode. Only the ordinary local Settings
    // pages consume a matching, currently published ROOT scale. Remote Play
    // and non-section routes are outside this change.
    fn settings_manual_root(
        section: usize,
        explicit_saved: Option<crate::bigpicture::system::display_ergonomics::ViewScalePreference>,
        current_root: Option<f32>,
    ) -> bool {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference::Manual;
        section <= STORE_SETTINGS && current_root.is_some_and(|s| s.is_finite() && s > 0.0)
            && matches!(explicit_saved, Some(Manual(value)) if (0.85..=1.5).contains(&value)
                && (value - 1.0).abs() > f32::EPSILON)
    }

    fn settings_uses_view_layout(
        section: usize,
        explicit_saved: Option<crate::bigpicture::system::display_ergonomics::ViewScalePreference>,
        current_root: Option<f32>,
    ) -> bool {
        matches!(section, DISPLAY | ACCESSIBILITY | INTERFACE)
            || settings_manual_root(section, explicit_saved, current_root)
    }

    // Reference eligibility is not a scale cap: it owns real category
    // projections (Library's switches, Security's disclosure, controller
    // inventory and independent subpages). Keep the prior eligibility on all
    // categories, including the previously signed manual/draft sections.
    fn settings_reference_scale_eligible(section: usize, user_view: f32, committed_manual: bool) -> bool {
        let prior_view_layout = matches!(section, DISPLAY | ACCESSIBILITY | INTERFACE)
            || (committed_manual && matches!(section, SYSTEM | NOTIFICATIONS | FRIENDS_CHAT));
        !prior_view_layout || (user_view - 1.0).abs() <= f32::EPSILON
    }

    fn settings_body_policy(
        stock_shell: bool, manual_root: bool, reference: Option<gap1a::Reference>, body_control_scale: f32,
    ) -> (bool, bool, Option<gap1a::Reference>) {
        let calibrated = stock_shell || (manual_root && reference.is_some());
        let primary_columns = stock_shell || manual_root;
        let body_reference = reference.map(|r| if calibrated {
            gap1a::Reference { unit: super::settings_paint::calibrated_gap_unit(body_control_scale) }
        } else { r });
        (calibrated, primary_columns, body_reference)
    }

    #[test]
    fn w52_manual_root_preserves_reference_business_eligibility_and_body_ruler() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
        for user in [1.25, 1.5] {
            let s = 1.38 * user;
            for section in [LIBRARY, SECURITY, CONTROLLER, INTERNET, STORAGE, DOWNLOADS] {
                let manual = settings_manual_root(section, Some(View::Manual(user)), Some(s));
                assert!(manual && settings_reference_scale_eligible(section, user, manual));
                let reference = gap1a::Reference::detect(screen, view, s, 1.0, true, || true);
                assert!(reference.is_some());
                let control = steam_settings_control_scale(s, true);
                let (calibrated, primary, body) = settings_body_policy(false, manual, reference, control);
                assert!(calibrated && primary);
                assert_eq!(body.unwrap().unit, super::settings_paint::calibrated_gap_unit(control));
            }
            for section in [SYSTEM, NOTIFICATIONS, FRIENDS_CHAT, DISPLAY, INTERFACE, ACCESSIBILITY] {
                assert!(!settings_reference_scale_eligible(section, user, true));
            }
            // Text/contrast or invalid viewport cannot manufacture a reference.
            let (calibrated, primary, body) = settings_body_policy(false, true, None, s);
            assert!(!calibrated && primary && body.is_none());
        }
        for invalid in [None, Some(0.0), Some(f32::NAN), Some(f32::INFINITY)] {
            assert!(!settings_manual_root(LIBRARY, Some(View::Manual(1.25)), invalid));
        }
        for saved in [None, Some(View::Manual(1.0)), Some(View::Auto { restore: 1.5 }), Some(View::Manual(f32::NAN))] {
            assert!(!settings_manual_root(LIBRARY, saved, Some(1.7)));
            assert!(settings_reference_scale_eligible(LIBRARY, 1.0, false));
        }
        // A view draft still follows the original scale-section rule rather
        // than inventing a new ordinary-page preview/committed cap policy.
        assert!(settings_reference_scale_eligible(DISPLAY, 1.0, true));
        assert!(!settings_reference_scale_eligible(DISPLAY, 1.25, false));
    }

    #[test]
    fn w52_settings_confirmed_manual_uses_same_layout_on_system_and_display() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
        let compute = |user| 1.38 * user;
        for user in [1.15, 1.25, 1.5] {
            let root = Some(compute(user));
            let manual = Some(View::Manual(user));
            let system = settings_layout_from_view(1.0,
                settings_uses_view_layout(SYSTEM, manual, root).then_some(user), compute);
            let display = settings_layout_from_view(1.0,
                settings_uses_view_layout(DISPLAY, manual, root).then_some(user), compute);
            assert!(settings_uses_view_layout(INTERNET, manual, root));
            assert_eq!(system, display);
            let a = steam_settings_paint_layout(view, system, true, None);
            let b = steam_settings_paint_layout(view, display, true, None);
            assert_eq!(a.rail, b.rail);
            for section in 0..=STORE_SETTINGS {
                let actual = settings_layout_from_view(1.0,
                    settings_uses_view_layout(section,manual,root).then_some(user),compute);
                assert_eq!(actual,system);
                let layout = steam_settings_paint_layout(view,actual,true,None);
                assert_eq!(layout.rail,a.rail);
                assert_eq!((layout.content_x,layout.content_w),(a.content_x,a.content_w));
                assert_eq!(layout.list,a.list);
                assert!((layout.rail.width()-1920.0*0.1325*actual).abs()<0.2);
                assert!((layout.content_x-layout.rail.right()-1920.0*0.028).abs()<0.1);
            }
            if user == 1.5 {
                // The observed 384 vs 527 split must not merely become
                // equally capped: the committed manual width must win.
                assert!((a.rail.width() - 526.608).abs() < 0.1);
            }
            assert_eq!((a.content_x, a.content_w), (b.content_x, b.content_w));
            assert!(a.rail.top() >= view.top() && a.list.bottom() <= view.bottom());
            assert!(a.rows_top < view.bottom() && a.content_w > 0.0);
            let row_h = a.rail_row_height(1.0);
            let (slots, extent) = super::layout_launcher_rail_rows(super::launcher_rail_entries(), row_h, a.rail_scale);
            let first = slots.iter().find(|slot| slot.entry.section() == Some(SYSTEM)).unwrap();
            let last = slots.iter().rev().find(|slot| slot.entry.section().is_some()).unwrap();
            let mut scroll = crate::bigpicture::focus::Scroller::default();
            let visible = a.list.height() - 8.0 * a.rail_scale;
            scroll.reveal(last.top, last.top + last.height, visible, 16.0 * system);
            scroll.clamp(extent + 40.0 * system, visible);
            assert!(last.top >= scroll.target && last.top + last.height <= scroll.target + visible + 0.001);
            scroll.reveal(first.top, first.top + first.height, visible, 16.0 * system);
            assert!(first.top >= scroll.target && first.top + first.height <= scroll.target + visible);
            assert!(screen.contains_rect(a.rail));
        }
        // Stock 100%, Auto, invalid/missing committed evidence and child
        // scale previews retain their distinct pre-existing paths.
        for saved in [None, Some(View::Manual(1.0)), Some(View::Auto { restore: 1.5 })] {
            for section in [SYSTEM,NOTIFICATIONS,FRIENDS_CHAT] {
                assert!(!settings_uses_view_layout(section,saved,Some(1.42)));
            }
            assert!(settings_uses_view_layout(DISPLAY, saved, Some(1.42)));
        }
        for section in [SYSTEM,NOTIFICATIONS,FRIENDS_CHAT] {
            assert!(!settings_uses_view_layout(section,Some(View::Manual(1.5)),None));
        }
        assert!(settings_uses_view_layout(LIBRARY,Some(View::Manual(1.5)),Some(2.07)));
        for section in [REMOTE_READOUT, VOICE_READOUT, usize::MAX] {
            assert!(!settings_uses_view_layout(section, Some(View::Manual(1.5)), Some(2.07)));
        }
    }

    #[test]
    fn w53_m34u_unavailable_appearance_reason_ink_in_real_renderer() {
        use crate::bigpicture::steam_skin::{SpPalette, wcag_contrast_ratio};
        use crate::bigpicture::system::accessibility::AccessibilityConfig;
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        m29zi_isolated_settings_fixture("m34u-appearance-ink", || {
            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
                i18n::set_language(lang);
                for mode in [View::Auto { restore: 1.25 }, View::Manual(1.25)] {
                    for pct in [100, 150] {
                        for long in [false, true] {
                            let ctx = egui::Context::default();
                            ui::install_fonts(&ctx);
                            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                            let mut app = crate::app::SteamApp::new(&cc, None);
                            assert!(app.demo);
                            let mut bp = BigPicture::default();
                            bp.open_settings_at(ACCESSIBILITY, 1.0);
                            apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
                            bp.sync_skin_with_ctx(&ctx);
                            let keys = ["disp-acc-high-contrast", "disp-acc-reduced-motion", "fixture-other-disabled"];
                            let ids = keys.map(|key| Id::unique(("bp-set-row", ACCESSIBILITY, key)));

                            let reason = if long { format!("{}  {}", t!("Unavailable"), "Readback not available. ".repeat(5)) }
                                else { t!("Unavailable").to_owned() };
                            let other = "Unrelated disabled reason";
                            let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0));
                            let area = Rect::from_min_size(pos2(260.0,30.0),vec2(720.0,1000.0));
                            let mut textures = crate::test_textures::FrameTextures::default();
                            let mut baseline = None;
                            bp.focus.current = Some(ids[0]);
                            // Real same-frame directional focus movement, disabled A, high contrast
                            // switch and readback recovery, without invoking any settings action.
                            for (step, dir, high, recovered, confirm, covered, expected) in [
                                (0,None,false,false,false,false,0),
                                (1,Some(Dir::Down),false,false,false,false,1),
                                (2,None,false,false,true,false,1),
                                (3,None,true,false,false,false,1),
                                (4,Some(Dir::Up),true,false,false,false,0),
                                (5,None,true,false,true,true,0),
                                (6,None,true,false,false,false,0),
                                (7,None,true,true,false,false,0),
                                (8,None,false,false,false,false,0),
                            ] {
                                let cfg = AccessibilityConfig { high_contrast:high,
                                    ui_text_scale_pct:pct, ui_view_scale:Some(mode), ..Default::default() };
                                let mut rows = display::appearance_ink_rows_fixture(&mut bp,cfg, long, recovered);
                                for (i,row) in rows.iter_mut().enumerate() {
                                    let Row::Toggle { key,note,on,enabled,.. } = row else { panic!("real appearance row") };
                                    assert_eq!(key.as_str(),keys[i]);
                                    assert_eq!(*enabled,recovered);
                                    if recovered { assert_eq!(*on,i==0 && high); }
                                    else {
                                        assert_eq!(note.as_str(),t!("Unavailable"));
                                        if long { *note=reason.clone(); }
                                    }
                                }
                                let mut ordinary=toggle(keys[2],"Other disabled",other,false,
                                    act(|_,_,_| panic!("test must not execute a write")));
                                if let Row::Toggle { enabled,.. }=&mut ordinary { *enabled=false; }
                                rows.push(ordinary);
                                let notes=rows.iter().map(|row| match row {
                                    Row::Toggle {note,..}=>note.clone(), _=>panic!("real fixture"),
                                }).collect::<Vec<_>>();
                                let now=1.0+f64::from(step)/30.0;
                                let mut reported = Vec::new();
                                let mut rows=Some(rows);
                                let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen),focused:true,
                                    time:Some(now), ..Default::default() }, |ui| {
                                    let scale = bp.compute_scale(ui.ctx(),screen,mode.effective_multiplier());
                                    super::settings_paint::publish_native_text_scale(ui.ctx(),pct);
                                    let mut actions = Vec::new();
                                    let mut f = Frame { app:&mut app,actions:&mut actions,t:ui::Theme::default(),s:scale,
                                        view:screen,pad:24.0,now,x:false,y:false,lt:false,rt:false,lb:false,rb:false,
                                        start:false,stick_scroll:0.0 };
                                    bp.focus.begin(ui,dir,confirm);
                                    let pass = SettingsRowPass { area,rows_top:area.top(),x:area.left(),width:area.width(),
                                        header_scrolls:false,reduced_motion:true,steam_skin:true,steam_launcher:true,
                                        launcher_page_scale:Some(scale),reference:None,gap_style:None,gap_group:None,gap2:false,
                                        gap2_system:false,gap7_screen:false,gap8_downloads:false,gap1b_cards:false,gap19_security:false,
                                        download_unit:None,controller_inventory:false,visible_controller_cards:0,gap18_inventory:false,
                                        gap18_advanced:false,security_grouped:false,security_more_open:false,security_more_id:Id::NULL,
                                        skin_overlay:covered,dir };
                                    let clip=if covered { Rect::NOTHING } else { area.intersect(ui.clip_rect()) };
                                    let body=dropdowns::W21BodyInput {native:true,active:!covered,scrolling:false,direction:dir,
                                        clip,reveal:std::cell::Cell::new(None)};
                                    let painted=pass.render(&mut bp,ui,&mut f,rows.take().expect("single frame"),&body);
                                    reported=painted.rendered_rows;
                                    assert!(painted.picked.is_none() && painted.picked_step.is_none());
                                    if covered { assert!(actions.is_empty(),"covered confirm cannot activate"); }
                                    if !covered { assert_eq!(bp.focus.current,Some(ids[expected])); }
                                    bp.focus.end(&[],nav_id(ACCESSIBILITY));
                                });
                                textures.finish(&mut out);
                                if covered { continue; }
                                assert_eq!(reported.iter().map(|r|r.0).collect::<Vec<_>>(),ids);
                                if !recovered {
                                    if let Some(before)=&baseline { assert_eq!(&reported,before,"ink must not move or reorder any row"); }
                                    else { baseline=Some(reported.clone()); }
                                }
                                for (i,(_,top,bottom)) in reported.iter().copied().enumerate() {
                                    let r=Rect::from_min_max(pos2(area.left(),area.top()+top),pos2(area.right(),area.top()+bottom));
                                    let surface=if i==expected { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
                                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(card)
                                        if card.rect == r && card.fill == surface)));
                                    let note=notes[i].as_str();
                                    let shape=out.shapes.iter().find_map(|s| match &s.shape {
                                        egui::Shape::Text(t) if r.contains(t.pos) && t.galley.text()==note
                                            && s.clip_rect.is_positive() => Some(t), _=>None,
                                    }).expect("actual note painted in own card");
                                    assert!(!shape.galley.elided);
                                    let ink=shape.galley.job.sections[0].format.color;
                                    if i==2 {
                                        assert_eq!(ink,SpPalette::GREYNEUTRAL_10,"unrelated disabled reason unchanged");
                                    } else if !recovered {
                                        assert!(wcag_contrast_ratio(ink,surface)>=if high {7.0}else{4.5});
                                    } else {
                                        assert_eq!(ink,SpPalette::HIGH_EMPHASIS,"enabled high-contrast reason unchanged");
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn w53_os_review_close_restores_native_primary_row() {
        use egui::{Event, Key, Modifiers, PointerButton};
        const CHILD: &str = "AURORA_W53_OS_REVIEW_CLOSE_FIXTURE";
        const DONE: &str = "w53-os-review-close-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread.name().unwrap(), "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                    "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("RUST_MIN_STACK", "8388608").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("isolated profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        app.prefs.bigpicture_instant_menus = true;
        let screen = Rect::from_min_size(pos2(0.0,0.0), vec2(1353.0,900.0));
        let area = Rect::from_min_max(pos2(200.0,40.0), pos2(1320.0,860.0));
        let primary = Id::unique(("bp-set-row", SYSTEM, system::OS_CHECK_ROW));
        let close = Id::unique(("bp-set-row", SYSTEM, "sys-update-preview-cancel"));
        let neighbor = Id::unique(("bp-set-row", SYSTEM, "fixture-neighbor"));
        let mut now = 1.0;
        for (lang, s) in [(i18n::Lang::SimplifiedChinese, 1.42), (i18n::Lang::English, 1.0)] {
            i18n::set_language(lang);
            for input in ["enter", "pad", "touch"] {
                let rows_for = system::os_review_render_fixture();
                let mut bp = BigPicture::default();
                bp.open_settings_at(SYSTEM, now);
                apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                bp.sync_skin_with_ctx(&ctx);
                bp.focus.current = Some(primary);
                let mut center = area.center();
                for phase in 0..9 {
                    now += 1.0 / 30.0;
                    if phase == 1 { bp.focus.current = Some(close); }
                    let touch = |pressed| Event::PointerButton { pos: center, button: PointerButton::Primary,
                        pressed, modifiers: Modifiers::NONE };
                    let enter = |pressed| Event::Key { key: Key::Enter, physical_key: Some(Key::Enter),
                        pressed, repeat: false, modifiers: Modifiers::NONE };
                    let events = match (input, phase) {
                        ("touch", 3) => vec![Event::PointerMoved(center)],
                        ("touch", 4) => vec![touch(true)], ("touch", 5) => vec![touch(false)],
                        ("touch", 6) => vec![Event::PointerGone],
                        ("enter", 5) => vec![enter(true)], ("enter", 6) => vec![enter(false)],
                        (_, 7) => vec![enter(true)], (_, 8) => vec![enter(false)],
                        _ => vec![],
                    };
                    let mut consumed = false;
                    let mut cache_expected = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                        time: Some(now), events, ..Default::default() }, |ui| {
                        let mut actions = Vec::new();
                        let mut f = Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(), s,
                            view: screen, pad: 24.0, now, x:false,y:false,lt:false,rt:false,lb:false,rb:false,
                            start:false,stick_scroll:0.0 };
                        let edge = ui.input(|i| i.key_pressed(Key::Enter)) || (input == "pad" && phase == 5);
                        bp.focus.begin(ui, None, edge && !consumed);
                        let pass = SettingsRowPass { area, rows_top: area.top(), x: area.left(), width: area.width(),
                            header_scrolls:false,reduced_motion:true,steam_skin:true,steam_launcher:true,
                            launcher_page_scale:Some(s),reference:None,gap_style:None,gap_group:None,gap2:false,
                            gap2_system:false,gap7_screen:false,gap8_downloads:false,gap1b_cards:false,gap19_security:false,
                            download_unit:None,controller_inventory:false,visible_controller_cards:0,gap18_inventory:false,
                            gap18_advanced:false,security_grouped:false,security_more_open:false,security_more_id:Id::NULL,
                            skin_overlay:false,dir:None };
                        let body = dropdowns::W21BodyInput { native:true,active:true,scrolling:false,direction:None,
                            clip:area.intersect(ui.clip_rect()),reveal:std::cell::Cell::new(None) };
                        let failure = match phase { 0 => Some(false), 6 => Some(true), _ => None };
                        let mut rows = if phase < 8 { rows_for(phase == 1, phase == 7, failure) } else { Vec::new() };
                        if failure.is_some() {
                            cache_expected = rows.iter().find_map(|row| match row {
                                Row::Info { value, .. } if value.contains("fixture-prior-1") && value.lines().count() == 2 => Some(value.clone()),
                                _ => None,
                            });
                            assert!(cache_expected.is_some(), "failure and prior comparison remain independently identifiable");
                        }
                        rows.push(action_row("fixture-neighbor", "", "Neighbor", act(|_,_,_| panic!("neighbor activated"))));
                        let painted = pass.render(&mut bp, ui, &mut f, rows, &body);
                        let ids: Vec<_> = painted.rendered_rows.iter().map(|r| r.0).collect();
                        if phase < 8 { assert!(ids.contains(&primary)); }
                        if (1..=5).contains(&phase) && !consumed {
                            let &(_, top, bottom) = painted.rendered_rows.iter().find(|r| r.0 == close).expect("real Close");
                            center = pos2(area.center().x, area.top() + (top + bottom) * 0.5);
                        }
                        if phase == 5 && !consumed {
                            assert!(painted.picked.is_some(), "{input} must choose the real Close");
                            // Only the already selected local Close can execute; no provider, check or preview-opening
                            // action is ever dispatched, and the profile stays disposable throughout the test.
                            f.app.demo = false;
                            SettingsPageLayout::dispatch_row_action(painted.picked, painted.picked_step, &mut bp, &mut f, ui.ctx().clone());
                            f.app.demo = true;
                            assert_eq!((bp.focus.current, bp.preferred, bp.settings.last_focus), (Some(primary),Some(primary),Some(primary)));
                            assert!(bp.settings.pending_step.is_none());
                            consumed = true;
                        } else {
                            assert!(painted.picked.is_none() && painted.picked_step.is_none());
                            if (6..=7).contains(&phase) {
                                assert!(!ids.contains(&close));
                                assert_eq!(SettingsPageLayout::resolve_row_focus(bp.focus.current,&ids,Some(0)),Some(primary));
                            } else if phase == 8 {
                                assert_eq!(SettingsPageLayout::resolve_row_focus(Some(primary),&ids,Some(0)),Some(neighbor));
                            }
                        }
                        bp.focus.end(&[], nav_id(SYSTEM));
                        assert!(actions.is_empty());
                    });
                    textures.finish(&mut out);
                    if let Some(expected) = cache_expected {
                        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                            if t.galley.text().contains(&expected) && !t.galley.elided && s.clip_rect.is_positive())),
                            "native System status did not paint the complete latest failure and prior observation");
                    }
                }
            }
        }
        println!("{DONE}");
    }

    #[test]
    fn w52_manual_root_library_and_security_rows_stay_actionable() {
        // Same isolated preview-child contract as the existing slim Settings
        // renderer tests. Never construct a production account or PIN store.
        const CHILD: &str = "AURORA_SETTINGS_MANUAL_ROOT_FIXTURE";
        const DONE: &str = "manual-root-settings-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                    "--skip", "--no-auto-login"])
                // The real SteamApp and Settings renderer share the child
                // test thread. ARM debug frames can exceed libtest's default
                // stack before reaching any focus or action assertion.
                .env(CHILD, "1")
                .env("RUST_MIN_STACK", "8388608")
                .output()
                .expect("launch offline Settings fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        app.prefs.bigpicture_instant_menus = true;
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
        let mut now = 1.0;
        let disclosure = Id::unique("bp-w201-security-local-options");
        for user in [1.25, 1.5] {
            let s = 1.38 * user;
            for section in [LIBRARY, SECURITY] {
                let mut bp = BigPicture::default();
                bp.open_settings_at(section, now);
                apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                bp.sync_skin_with_ctx(&ctx);
                ctx.data_mut(|d| d.remove::<bool>(disclosure));
                let committed = Some(View::Manual(user));
                let manual = settings_manual_root(section, committed, Some(s));
                let reference = gap1a::Reference::detect(screen, view, s, 1.0,
                    settings_reference_scale_eligible(section, user, manual), || true);
                let (calibrated, primary, body_reference) = settings_body_policy(
                    false, manual, reference, steam_settings_control_scale(s, true));
                assert!(calibrated && primary && body_reference.is_some());
                let layout = steam_settings_paint_layout(view, s, true, None);
                let area = Rect::from_min_max(pos2(layout.content_x - 12.0*s, layout.rows_top - 8.0*s),
                    pos2(layout.content_x + layout.content_w + 12.0*s, view.bottom()));
                let gap7 = section == LIBRARY && reference.is_some();
                let gap19 = section == SECURITY && reference.is_some();
                let badge_id = Id::unique(("bp-set-row", LIBRARY, "gap7-deck-badges"));
                let copies_id = Id::unique(("bp-set-row", LIBRARY, "gap7-family-copies"));
                let security_id = Id::unique(("bp-gap1a-readout", SECURITY, 0usize, "PIN"));
                let local_id = Id::unique(("bp-set-row", SECURITY, "sec-pin-login"));
                let first = if gap7 { badge_id } else { security_id };
                let second = if gap7 { copies_id } else { security_id };
                let initial_badge = app.prefs.bp_library_deck_badges;
                let initial_copies = app.prefs.bp_library_copy_counts;
                let initial_rev = bp.library_cache_rev;
                for (focus, confirm) in [(first,false),(first,false),(first,true),(second,false),(second,true),(second,false)] {
                    bp.focus.current = Some(focus);
                    now += 1.0/60.0;
                    let mut confirm = confirm;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                        time: Some(now), ..Default::default() }, |ui| {
                        let mut actions = Vec::new();
                        let mut f = Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(), s,
                            view, pad: 24.0, now, x: false, y: false, lt: false, rt: false,
                            lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        let pressed = std::mem::take(&mut confirm);
                        bp.focus.begin(ui, None, pressed);
                        let security_more_open = ui.ctx().data(|d| d.get_temp::<bool>(disclosure).unwrap_or(false));
                        let mut rows = if gap7 {
                            vec![action_row("library-activate", "", "Product", act(|_, _, _| {}))]
                        } else {
                            vec![Row::Info { label: "PIN".into(), value: "fixture policy".into() },
                                toggle("sec-pin-wake", "Wake", "note", true, act(|_,_,_| {})),
                                toggle("sec-pin-desktop", "Desktop", "note", false, act(|_,_,_| {})),
                                toggle("sec-pin-login", "Local", "note", true, act(|_,_,_| {}))]
                        };
                        let grouped = gap19 && security::project(&mut rows, security_more_open, w201_security_role);
                        if gap19 { assert!(grouped); }
                        let rows = SettingsPageLayout::adapt_category_rows(&mut bp, &mut f, ui, rows, gap7, false, true, reference);
                        let pass = SettingsRowPass { area, rows_top: layout.rows_top, x: layout.content_x,
                            width: layout.content_w, header_scrolls: false, reduced_motion: true,
                            steam_skin: true, steam_launcher: true, launcher_page_scale: calibrated.then_some(s),
                            reference: body_reference, gap_style: body_reference, gap_group: None,
                            gap2: false, gap2_system: false, gap7_screen: gap7, gap8_downloads: false,
                            gap1b_cards: false, gap19_security: gap19, download_unit: None,
                            controller_inventory: false, visible_controller_cards: 0, gap18_inventory: false,
                            gap18_advanced: false, security_grouped: grouped, security_more_open,
                            security_more_id: disclosure, skin_overlay: false, dir: None };
                        let body_input = dropdowns::W21BodyInput { native: true, active: ui.is_enabled()
                            && matches!(bp.page(), Page::Settings) && crate::bigpicture::handoff::focused(ui.ctx()),
                            scrolling: false, direction: None, clip: area.intersect(ui.clip_rect()),
                            reveal: std::cell::Cell::new(None) };
                        let rows = pass.render(&mut bp, ui, &mut f, rows, &body_input);
                        let has = |id| rows.rendered_rows.iter().any(|(row, a, b)| *row == id && b > a);
                        if gap7 { assert!(has(badge_id) && has(copies_id)); }
                        else { assert!(has(security_id)); assert_eq!(has(local_id), security_more_open); }
                        assert_eq!(rows.picked.is_some(), gap7 && pressed);
                        assert!(rows.picked_step.is_none());
                        if gap19 && pressed {
                            assert_eq!(ui.ctx().data(|d| d.get_temp::<bool>(disclosure).unwrap_or(false)), !security_more_open);
                        }
                        SettingsPageLayout::dispatch_row_action(rows.picked, rows.picked_step, &mut bp, &mut f, ui.ctx().clone());
                        assert!(actions.is_empty());
                        bp.focus.end(&[], nav_id(section));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                }
                if gap7 {
                    assert_ne!(app.prefs.bp_library_deck_badges, initial_badge);
                    assert_ne!(app.prefs.bp_library_copy_counts, initial_copies);
                    assert_eq!(bp.library_cache_rev, initial_rev.wrapping_add(1));
                } else {
                    assert!(!ctx.data(|d| d.get_temp::<bool>(disclosure).unwrap_or(false)));
                    assert_eq!(app.prefs.bp_library_deck_badges, initial_badge);
                    assert_eq!(app.prefs.bp_library_copy_counts, initial_copies);
                }
            }
        }
        println!("{DONE}");
    }

    #[test]
    fn w53_movie_cache_retarget_reveals_actual_painted_cta_without_old_confirm() {
        m29zi_isolated_settings_fixture("movie-cache-retarget", || {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = crate::app::SteamApp::new(&cc, None);
            assert!(app.demo);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,900.0));
            let area = Rect::from_min_size(pos2(130.0,40.0),vec2(460.0,550.0));
            let key = |stamp:&str,verb:&str,item:u64| format!("startup-movie-{stamp}-{verb}-{item}");
            let id = |stamp,verb,item| Id::unique(("bp-set-row",APPEARANCE,key(stamp,verb,item).as_str()));
            let a = "0123456789abcdef";
            let b = "1234567890abcdef";
            let build = |entries:&[(&str,&str,u64)]| entries.iter().map(|(stamp,verb,item)|
                Row::Button { key:key(stamp,verb,*item),icon:icons::PLAY,label:"Synthetic title".repeat(6),
                    danger:false,checked:false,act:act(|_,_,_| panic!("stale edge")) }).collect::<Vec<_>>();
            let before = [(b,"select",2),(b,"preview",2),(a,"select",1),(a,"preview",1),(a,"cache-download",1)];
            let while_downloading = [(a,"select",1),(a,"preview",1),(a,"cache-cancel",1),(b,"select",2),(b,"preview",2)];
            let complete = [(a,"select",1),(a,"preview",1),(b,"select",2),(b,"preview",2)];
            for s in [1.0,1.42,1.5] {
                let mut bp = BigPicture::default();
                bp.open_settings_at(APPEARANCE,1.0);
                apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
                bp.sync_skin_with_ctx(&ctx);
                bp.focus.current = Some(id(a,"cache-download",1));
                let scope = Some((11,2,8,13));
                let mut previous = None;
                for (frame,entries,expected) in [
                    (1,&before[..],id(a,"cache-download",1)),
                    (2,&while_downloading[..],id(a,"cache-cancel",1)),
                    (3,&complete[..],id(a,"select",1)),
                ] {
                    let rows = build(entries);
                    let (mut next,block,changed) = super::movie_focus_visit(previous.as_ref(),scope,frame,
                        super::movie_focus_rows(&rows),false,false);
                    let target = if changed { previous.as_ref().and_then(|old|
                        super::movie_cache_target(old,scope,frame,&next.rows,bp.focus.current)) } else { None };
                    let mut outcome = None;
                    let mut rows = Some(rows);
                    let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),focused:true,
                        ..Default::default()}, |ui| {
                        let mut actions = Vec::new();
                        let mut f = Frame {app:&mut app,actions:&mut actions,t:ui::Theme::default(),s,
                            view:screen,pad:24.0,now:frame as f64,x:false,y:false,lt:false,rt:false,lb:false,
                            rb:false,start:false,stick_scroll:0.0};
                        // An A edge from the old cache row arrives with the roster change.
                        bp.focus.begin(ui,None,block);
                        if block {
                            bp.focus.take_press();
                            bp.focus.retire_drawer_pointer_for_repaint();
                        }
                        if let Some(target)=target { super::apply_movie_cache_focus(&mut bp,target); }
                        let pass = SettingsRowPass {area,rows_top:area.top(),x:area.left(),width:area.width(),
                            header_scrolls:false,reduced_motion:true,steam_skin:true,steam_launcher:true,
                            launcher_page_scale:Some(s),reference:None,gap_style:None,gap_group:None,gap2:false,
                            gap2_system:false,gap7_screen:false,gap8_downloads:false,gap1b_cards:false,
                            gap19_security:false,download_unit:None,controller_inventory:false,
                            visible_controller_cards:0,gap18_inventory:false,gap18_advanced:false,
                            security_grouped:false,security_more_open:false,security_more_id:Id::NULL,
                            skin_overlay:false,dir:None};
                        let body = dropdowns::W21BodyInput {native:true,active:!block,scrolling:false,
                            direction:None,clip:area.intersect(ui.clip_rect()),reveal:std::cell::Cell::new(None)};
                        let painted = pass.render(&mut bp,ui,&mut f,rows.take().unwrap_or_else(||build(entries)),&body);
                        next.rows.retain(|row|painted.rendered_rows.iter().any(|(id,_,_)|*id==row.id));
                        let reveal = target.and_then(|target|super::finish_movie_cache_focus(&mut bp,target,&painted.rendered_rows))
                            .or(painted.reveal);
                        outcome = Some((reveal,bp.focus.current,painted.picked.is_some()||painted.picked_step.is_some()));
                        bp.focus.end(&[nav_id(APPEARANCE)],nav_id(APPEARANCE));
                    });
                    textures.finish(&mut out);
                    let (reveal,current,picked)=outcome.expect("rendered actual cache row");
                    assert!(!picked);
                    assert_eq!(current,Some(expected));
                    let (row,top,bottom)=reveal.expect("actual registered focus bounds");
                    assert_eq!(row,expected);
                    assert!(bottom>top);
                    previous=Some(next);
                }
            }
        });
    }

    #[test]
    fn m36h_inline_cache_routes_only_its_original_row_across_switches_and_receipts() {
        m29zi_isolated_settings_fixture("movie-inline-cache", || {
            use egui::{Event, Modifiers, PointerButton};
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = crate::app::SteamApp::new(&cc, None);
            assert!(app.demo);
            app.prefs.bp_startup_movie_id = 99;
            app.prefs.bp_startup_movie_shuffle = false;
            app.prefs.bp_startup_movie_resume = false;
            let mut bp = BigPicture::default();
            bp.open_settings_at(APPEARANCE, 1.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 1000.0));
            let area = Rect::from_min_size(pos2(100.0, 30.0), vec2(560.0, 900.0));
            let a = "0123456789abcdef";
            let b = "1234567890abcdef";
            let key = |stamp: &str, verb: &str, item: u64| format!("startup-movie-{stamp}-{verb}-{item}");
            let id = |key: &str| Id::unique(("bp-set-row", APPEARANCE, key));
            let movie = |stamp, verb, item| id(&key(stamp, verb, item));
            let sw = |verb| format!("startup-movie-{a}-{verb}");
            let scope = Some((11, 2, bp.page_focus_epoch, bp.page_since.to_bits()));
            let mut previous = None;
            struct Seen { face: Option<Rect>, ids: Vec<Id>, effects: Vec<String>, prefs: (bool, bool, u64) }
            let mut frame = |stamp: &str, offered: Option<&str>, playable: bool, target: Option<Id>,
                             press: bool, events: Vec<Event>, clip: Rect, covered: bool| {
                let mut seen = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                    events, ..Default::default() }, |ui| {
                    // The rows stand in for the admitted upstream projection. Each Act has
                    // a distinct observable *local* effect; none can fetch or play anything.
                    let mut rows = Vec::new();
                    for (shuffle, verb, on) in [(true, "shuffle", app.prefs.bp_startup_movie_shuffle),
                                                (false, "resume", app.prefs.bp_startup_movie_resume)] {
                        rows.push(Row::Toggle { key: sw(verb), label: verb.into(), note: String::new(),
                            enabled: true, on, act: act(move |_, f, _| {
                                if shuffle { f.app.prefs.bp_startup_movie_shuffle = !on; }
                                else { f.app.prefs.bp_startup_movie_resume = !on; }
                                f.actions.push(Action::Toast(verb.to_owned()));
                            }) });
                    }
                    let mut button = |stamp: &str, verb: &str, item: u64| {
                        let k = key(stamp, verb, item);
                        let marker = k.clone();
                        let selects = verb == "select";
                        rows.push(Row::Button {key: k, label: "Same synthetic title".into(), icon: icons::PLAY,
                            danger: false, checked: false, act: act(move |_, f, _| {
                                if selects { f.app.prefs.bp_startup_movie_id = item; }
                                f.actions.push(Action::Toast(marker));
                            }) });
                    };
                    if playable {
                        button(stamp, "select", 7); button(b, "preview", 7);
                        if let Some(verb) = offered { button(stamp, verb, 7); }
                    } else { button(stamp, "unavailable", 7); }
                    button(b, "select", 8); button(b, "preview", 8);
                    let now = ctx.cumulative_frame_nr();
                    let (down, released) = ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_released()));
                    let (next, blocked, changed) = super::movie_focus_visit(previous.as_ref(), scope, now,
                        super::movie_focus_rows(&rows), down, released);
                    if let Some(target) = target { bp.focus.current = Some(target); bp.focus.by_pointer = false; }
                    let retire = previous.as_ref().filter(|_| changed).and_then(|old|
                        super::movie_cache_target(old, scope, now, &next.rows, bp.focus.current));
                    bp.focus.begin(ui, None, press);
                    if blocked {
                        bp.focus.take_press();
                        bp.focus.retire_drawer_pointer_for_repaint();
                        if let Some(to) = retire { super::apply_movie_cache_focus(&mut bp, to); }
                    }
                    let mut effects = Vec::new();
                    let mut f = Frame { app: &mut app, actions: &mut effects, t: ui::Theme::default(), s: 1.0,
                        view: screen, pad: 24.0, now: now as f64, x: false, y: false, lt: false, rt: false,
                        lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    let pass = SettingsRowPass { area, rows_top: area.top(), x: area.left(), width: area.width(),
                        header_scrolls:false,reduced_motion:true,steam_skin:true,steam_launcher:true,
                        launcher_page_scale:Some(1.0),reference:None,gap_style:None,gap_group:None,gap2:false,
                        gap2_system:false,gap7_screen:false,gap8_downloads:false,gap1b_cards:false,
                        gap19_security:false,download_unit:None,controller_inventory:false,
                        visible_controller_cards:0,gap18_inventory:false,gap18_advanced:false,
                        security_grouped:false,security_more_open:false,security_more_id:Id::NULL,
                        skin_overlay:covered,dir:None };
                    let body = dropdowns::W21BodyInput { native: true, active: !covered && !blocked, scrolling: false,
                        direction: None, clip: area.intersect(clip), reveal: std::cell::Cell::new(None) };
                    let painted = pass.render(&mut bp, ui, &mut f, rows, &body);
                    let face = bp.focus.focused().map(|(r, _)| r);
                    let ids = painted.rendered_rows.iter().map(|r| r.0).collect();
                    SettingsPageLayout::dispatch_row_action(painted.picked, painted.picked_step, &mut bp, &mut f, ctx.clone());
                    let prefs = (f.app.prefs.bp_startup_movie_shuffle, f.app.prefs.bp_startup_movie_resume,
                        f.app.prefs.bp_startup_movie_id);
                    bp.focus.end(&[], nav_id(APPEARANCE));
                    previous = Some(next);
                    seen = Some(Seen {face, ids, prefs, effects: effects.into_iter().filter_map(|a| match a {
                        Action::Toast(s) => Some(s), _ => None,
                    }).collect()});
                });
                textures.finish(&mut out);
                seen.expect("real SettingsRowPass and Focus sample")
            };
            let tap = |at, pressed| Event::PointerButton { pos: at, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE };
            let download = "cache-download";
            let mut switches = (false, false, 99);
            for (i, verb) in [download, "cache-cancel", "cache-retry"].into_iter().enumerate() {
                let k = key(a, verb, 7);
                let to = Some(id(&k));
                // The old A edge on a roster change is retired, not handed to the new role.
                let old = frame(a, Some(verb), true, to, i != 0, vec![], area, false);
                assert!(old.effects.is_empty());
                let current = frame(a, Some(verb), true, to, false, vec![], area, false);
                let face = current.face.expect("cache target registered");
                assert!(area.contains_rect(face) && face.width() < area.width() * 0.75, "not the generic full row");
                let preview = frame(a, Some(verb), true, Some(movie(b, "preview", 7)), false, vec![], area, false);
                assert!(preview.face.unwrap().bottom() < face.top());
                let accepted = frame(a, Some(verb), true, to, true, vec![], area, false);
                assert_eq!(accepted.effects, [k.clone()]);
                assert_eq!(accepted.prefs, switches);
                if i == 0 {
                    for (switch, expected) in [("shuffle", (true, false, 99)), ("resume", (true, true, 99))] {
                        let toggled = frame(a, Some(verb), true, Some(id(&sw(switch))), true, vec![], area, false);
                        assert_eq!(toggled.effects, [switch]);
                        assert_eq!(toggled.prefs, expected);
                        switches = expected;
                    }
                    let still = frame(a, Some(verb), true, to, true, vec![], area, false);
                    assert_eq!(still.effects, [k.clone()]);
                    assert_eq!(still.prefs, switches);
                }
                let crop = Rect::from_min_max(area.min, pos2(area.right(), face.bottom() - 1.0));
                assert!(frame(a, Some(verb), true, to, true, vec![], crop, false).effects.is_empty());
                assert!(frame(a, Some(verb), true, to, true, vec![], area, true).effects.is_empty());
                let at = face.center();
                if i == 1 {
                    // Neither a press hidden by an overlay nor a press on the same-name
                    // neighbor can arm the visible cache face on a later release.
                    let idle = frame(a, Some(verb), true, to, false, vec![Event::PointerMoved(at)], area, false);
                    assert!(idle.effects.is_empty());
                    let hidden = frame(a, Some(verb), true, to, false, vec![tap(at, true)], area, true);
                    assert!(hidden.effects.is_empty());
                    assert!(frame(a, Some(verb), true, to, false, vec![tap(at, false)], area, false).effects.is_empty());
                    let neighbor = frame(a, Some(verb), true, Some(movie(b, "select", 8)), false, vec![], area, false);
                    let there = neighbor.face.unwrap().center();
                    let _ = frame(a, Some(verb), true, None, false, vec![Event::PointerMoved(there)], area, false);
                    assert!(frame(a, Some(verb), true, None, false, vec![tap(there, true)], area, false).effects.is_empty());
                    let crossed = frame(a, Some(verb), true, None, false,
                        vec![Event::PointerMoved(at), tap(at, false)], area, false);
                    assert!(crossed.effects.is_empty() && crossed.prefs.2 == 99);
                }
                assert!(frame(a, Some(verb), true, to, false, vec![Event::PointerMoved(at)], area, false).effects.is_empty());
                assert!(frame(a, Some(verb), true, to, false, vec![tap(at, true)], area, false).effects.is_empty());
                let touch = frame(a, Some(verb), true, None, false, vec![tap(at, false)], area, false);
                assert_eq!(touch.effects, [k]);
                assert_eq!(touch.prefs, switches);
            }
            let retry = Some(movie(a, "cache-retry", 7));
            let before = frame(a, Some("cache-retry"), true, retry, false, vec![], area, false);
            let at = before.face.unwrap().center();
            assert!(frame(a, Some("cache-retry"), true, retry, false, vec![tap(at, true)], area, false).effects.is_empty());
            // The release now reaches another exact-source stamp for the same title/item.
            assert!(frame(b, Some("cache-retry"), true, None, false, vec![tap(at, false)], area, false).effects.is_empty());
            // Completed/unknown/offline all lack a supplied cache row; passive lacks Preview too.
            for playable in [true, false] {
                let closed = frame(b, None, playable, retry, true, vec![], area, false);
                for verb in [download, "cache-cancel", "cache-retry"] {
                    assert!(!closed.ids.contains(&movie(a, verb, 7)) && !closed.ids.contains(&movie(b, verb, 7)));
                }
                assert_eq!(closed.ids.contains(&movie(b, "preview", 7)), playable);
                assert!(closed.effects.is_empty());
                assert_eq!(closed.prefs, switches);
            }
        });
    }

    #[test]
    fn w53_movie_card_reader_and_qa_use_current_painted_status_without_exporting_titles() {
        m29zi_isolated_settings_fixture("movie-card-reader", || {
            use crate::bigpicture::startup_movie::{CardSourceStatus as Source, owned_cache::{self, CacheStatus as Cache}};
            use super::startup_movie_cards::MovieCard;
            use egui::accesskit::{Action as AccessAction, Toggled};
            let cc_ctx = egui::Context::default();
            let cc = eframe::CreationContext::_new_kittest(cc_ctx.clone());
            let mut app = crate::app::SteamApp::new(&cc, None);
            assert!(app.demo);
            let title = "synthetic private owner /private/fixture https://example.invalid/ ".repeat(4);
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                i18n::set_language(lang);
                // Real note and typed QA vocab must be identical for every projection,
                // including independent current cache state and expiry of playback cooldown.
                for (card, source) in [
                    (MovieCard::Default,Source::Unknown),
                    (MovieCard::Owned(1),Source::Unknown),
                    (MovieCard::Owned(1),Source::Missing),
                    (MovieCard::Unavailable(1),Source::Unknown),
                    (MovieCard::UnavailableCached(1,8),Source::Unknown),
                    (MovieCard::OwnedCached(1,Cache::CachedOnly,8),Source::Missing),
                    (MovieCard::OwnedCached(1,Cache::Downloaded,8),Source::RecentFailure(std::time::Duration::from_secs(1))),
                    (MovieCard::OwnedCached(1,Cache::Downloaded,8),Source::Unknown),
                    (MovieCard::OwnedCached(1,Cache::Downloading,8),Source::Unknown),
                    (MovieCard::OwnedCached(1,Cache::Failed,8),Source::Unknown),
                    (MovieCard::OwnedCached(1,Cache::NotDownloaded,8),Source::Unknown),
                ] {
                    assert_eq!(super::movie_card_qa_status(card,source).label(), card.note(source));
                }
                use crate::bigpicture::paint::MovieCardQaStatus as Q;
                let recent=Source::RecentFailure(std::time::Duration::from_secs(2));
                // Same scoped playback failure -> explicit new download ->
                // failed/cancelled/completed cache readout -> cooldown expiry.
                // Distinct scopes never inherit the old cache readout.
                for (card,source,expected) in [
                    (MovieCard::Owned(1),recent,Q::PlaybackFailed),
                    (MovieCard::OwnedCached(1,Cache::Downloading,8),recent,Q::Downloading),
                    (MovieCard::OwnedCached(1,Cache::Failed,8),recent,Q::Failed),
                    (MovieCard::OwnedCached(1,Cache::NotDownloaded,8),recent,Q::PlaybackFailed),
                    (MovieCard::OwnedCached(1,Cache::Downloaded,8),recent,Q::PlaybackFailed),
                    (MovieCard::OwnedCached(1,Cache::Downloaded,8),Source::Unknown,Q::Downloaded),
                    (MovieCard::OwnedCached(1,Cache::Downloading,8),Source::Unknown,Q::Downloading),
                    (MovieCard::OwnedCached(1,Cache::Failed,8),Source::Unknown,Q::Failed),
                    (MovieCard::Owned(1),Source::Unknown,Q::Unknown),
                    (MovieCard::OwnedCached(2,Cache::Downloaded,9),Source::Unknown,Q::Downloaded),
                    (MovieCard::OwnedCached(1,Cache::Downloading,8),Source::Missing,Q::Unavailable),
                    (MovieCard::OwnedCached(1,Cache::Failed,8),Source::Missing,Q::Unavailable),
                    (MovieCard::OwnedCached(1,Cache::CachedOnly,8),Source::Missing,Q::CachedOnly),
                    (MovieCard::OwnedCached(1,Cache::CachedOnly,8),recent,Q::PlaybackFailed),
                    (MovieCard::UnavailableCached(1,8),Source::Unknown,Q::CachedOnly),
                    (MovieCard::Unavailable(1),Source::Unknown,Q::Unavailable),
                    (MovieCard::Default,recent,Q::Default),
                ] {
                    let (note,reader,qa)=super::movie_card_presentation(card,source,&title);
                    assert_eq!(note,expected.label());
                    assert_eq!(qa.label(),note);
                    assert_eq!(reader,super::movie_card_reader_label(&title,&note));
                    assert!(!qa.label().contains("private"));
                }
                for s in [1.0, 1.42, 1.5] {
                    for (cache, passive, overlay, hidden) in [
                        (Some(Cache::NotDownloaded),false,false,false),
                        (Some(Cache::Downloading),false,false,false),
                        (Some(Cache::Downloaded),false,false,false),
                        (Some(Cache::Failed),false,false,false),
                        (None,false,false,false),
                        (Some(Cache::CachedOnly),true,false,false),
                        (None,true,false,false),
                        (Some(Cache::Downloaded),false,true,false),
                        (Some(Cache::Failed),true,false,true),
                    ] {
                        let ctx = egui::Context::default();
                        ctx.enable_accesskit();
                        ui::install_fonts(&ctx);
                        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,900.0));
                        let area = Rect::from_min_size(pos2(130.0,40.0),vec2(460.0,800.0));
                        let verb = if passive {"unavailable"} else {"select"};
                        let key = format!("startup-movie-0123456789abcdef-{verb}-1");
                        let id = Id::unique(("bp-set-row",APPEARANCE,key.as_str()));
                        let mut bp = BigPicture::default();
                        bp.open_settings_at(APPEARANCE,1.0);
                        apply_live_skin_with_path(&ctx,&mut bp.settings,ActiveSkin::SteamGameMode,None);
                        bp.sync_skin_with_ctx(&ctx);
                        if hidden {
                            bp.scroller("rows").pos = 1200.0;
                            bp.scroller("rows").target = 1200.0;
                        }
                        bp.focus.current = Some(id);
                        owned_cache::clear_card_readouts();
                        if let Some(status) = cache { owned_cache::publish_card_readout(key.clone(),1,status,None); }
                        let card = MovieCard::from_key(&key).unwrap();
                        let note = card.note(Source::Unknown);
                        let expected = super::movie_card_reader_label(&title,&note);
                        let mut qa_label = None;
                        let mut listed = false;
                        let mut picked = false;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen),focused:true,
                            ..Default::default() }, |ui| {
                            paint::qa_begin_frame(true);
                            let mut actions = Vec::new();
                            let mut f = Frame { app:&mut app,actions:&mut actions,t:ui::Theme::default(),s,
                                view:screen,pad:24.0,now:1.0,x:false,y:false,lt:false,rt:false,lb:false,rb:false,
                                start:false,stick_scroll:0.0 };
                            bp.focus.begin(ui,None,false);
                            let pass = SettingsRowPass {area,rows_top:area.top(),x:area.left(),width:area.width(),
                                header_scrolls:false,reduced_motion:true,steam_skin:true,steam_launcher:true,
                                launcher_page_scale:Some(s),reference:None,gap_style:None,gap_group:None,gap2:false,
                                gap2_system:false,gap7_screen:false,gap8_downloads:false,gap1b_cards:false,
                                gap19_security:false,download_unit:None,controller_inventory:false,
                                visible_controller_cards:0,gap18_inventory:false,gap18_advanced:false,
                                security_grouped:false,security_more_open:false,security_more_id:Id::NULL,
                                skin_overlay:overlay,dir:None};
                            let body = dropdowns::W21BodyInput {native:true,active:!overlay,scrolling:false,
                                direction:None,clip:area.intersect(ui.clip_rect()),reveal:std::cell::Cell::new(None)};
                            let rows = vec![Row::Button{key:key.clone(),icon:icons::PLAY,label:title.clone(),
                                danger:false,checked:!passive,act:act(|_,_,_| panic!("synthetic readout must never activate"))}];
                            let rendered = pass.render(&mut bp,ui,&mut f,rows,&body);
                            listed = rendered.rendered_rows.iter().any(|(row,_,_)| *row == id);
                            picked = rendered.picked.is_some() || rendered.picked_step.is_some();
                            // One card in the first row; query its actual measured
                            // extent (passive rows deliberately have no focus stop).
                            let height = rendered.height.min(area.height());
                            let rect = Rect::from_min_size(area.min,vec2(area.width(),height.max(1.0)));
                            qa_label = paint::qa_lookup_label(rect);
                            paint::qa_begin_frame(false);
                            bp.focus.end(&[nav_id(APPEARANCE)],nav_id(APPEARANCE));
                        });
                        crate::test_textures::finish_frame(&ctx,&mut out);
                        owned_cache::clear_card_readouts();
                        assert!(!picked);
                        assert_eq!(listed,!passive);
                        let update = out.platform_output.accesskit_update.expect("AccessKit frame");
                        let node = update.nodes.iter().find(|(key,_)| *key==id.accesskit_id()).map(|(_,node)|node);
                        if overlay || hidden {
                            assert!(node.is_none_or(|n| n.label()!=Some(expected.as_str()) && n.value()!=Some(expected.as_str())));
                            assert_eq!(qa_label,None);
                        } else {
                            let node = node.expect("painted card");
                            if passive {
                                assert_eq!(node.role(),egui::Role::Label);
                                assert_eq!(node.value(),Some(expected.as_str()));
                                assert!(!node.supports_action(AccessAction::Click) && !node.supports_action(AccessAction::Focus));
                            } else {
                                assert_eq!(node.role(),egui::Role::RadioButton);
                                assert_eq!(node.label(),Some(expected.as_str()));
                                assert_eq!(node.toggled(),Some(Toggled::True));
                            }
                            assert_eq!(qa_label,crate::bigpicture::qa_state::safe_title(&note));
                            assert!(!qa_label.as_deref().unwrap_or_default().contains("private"));
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn w52_manual_root_controller_advanced_and_help_keep_real_back_bookmarks() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
        for user in [1.25, 1.5] {
            let s = 1.38 * user;
            let manual = settings_manual_root(CONTROLLER, Some(View::Manual(user)), Some(s));
            let reference = gap1a::Reference::detect(screen, view, s, 1.0,
                settings_reference_scale_eligible(CONTROLLER, user, manual), || true);
            assert!(reference.is_some());
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            let inventory = || vec![Row::Info { label: "Connected".into(), value: "0".into() },
                controller_refresh_row(), action_row(HUB_ENTRY, "", "Layout", act(|_,_,_| {})),
                action_row(CONTROLLER_CALIBRATION_ENTRY, "", "Calibration", act(|_,_,_| {}))];
            let root = gap18_inventory::project(inventory(), false);
            assert!(root.iter().any(|row| matches!(row, Row::Button { key, .. } if key == gap18_inventory::ADVANCED)));
            bp.scroller("rows").pos = 32.0;
            bp.scroller("rows").target = 44.0;
            gap18_inventory::enter(&mut bp);
            apply_controller_calibration_transition(&mut bp);
            assert!(bp.settings.gap18_advanced_parent.is_some());
            assert!(gap18_inventory::project(inventory(), true).iter().any(|row|
                matches!(row, Row::Button { key, .. } if key == HUB_ENTRY)));
            assert!(consume_active_settings_back(&mut bp));
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(gap18_inventory::ADVANCED)));
            assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target),(32.0,44.0));
            open_hub(&mut bp);
            bp.scroller("rows").pos = 73.0;
            bp.scroller("rows").target = 86.0;
            assert!(matches!(gap2_hub_help_row(), Row::Button { key, .. } if key == GAP2_HUB_HELP));
            enter_hub_pane(&mut bp, HubPane::Help);
            assert_eq!(bp.settings.controller_hub.as_ref().unwrap().pane, HubPane::Help);
            assert!(consume_active_settings_back(&mut bp));
            apply_controller_calibration_transition(&mut bp);
            assert_eq!(bp.focus.current, Some(controller_calibration_row_id(GAP2_HUB_HELP)));
            assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target),(73.0,86.0));
        }
    }


    #[test]
    fn m26s_deep_settings_back_restores_exact_parent_then_original_rail() {
        let ctx = egui::Context::default();
        let root = std::path::PathBuf::from("/fixture/removable");
        for section in [INTERNET, BLUETOOTH, STORAGE] {
            for pct in [100, 110, 120, 130, 140, 150] {
                let mut bp = BigPicture::default();
                bp.open_settings_at(section, 1.0);
                apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
                bp.sync_skin_with_ctx(&ctx);
                super::settings_paint::publish_native_text_scale(&ctx, pct);
                // The leaf retains the settled root offset independent of
                // text reflow; the root painter reconciles the actual row.
                let pos = f32::from(pct) * 0.31;
                let target = pos + 10.0;
                bp.settings.last_row_index = Some(3);
                let scroll = bp.scroller("rows");
                scroll.pos = pos;
                scroll.target = target;
                let now = std::time::Instant::now();
                let (opener, leaf, apply): (Id, Id, fn(&mut BigPicture)) = match section {
                    INTERNET => {
                        assert!(enter_network_details(&mut bp));
                        (network_details::entry_id(), network_details::back_id(), apply_network_transition_focus)
                    }
                    BLUETOOTH => {
                        assert!(enter_bluetooth_overview(&mut bp));
                        (bluetooth_overview::entry_id(), bluetooth_overview::back_id(), apply_bluetooth_transition_focus)
                    }
                    STORAGE => {
                        bp.settings.storage_cache = Some((now, vec![StorageEntry {
                            path: root.clone(), free_bytes: None, summary: Default::default(),
                            breakdown: Default::default(), per_game: Default::default(),
                            cached_copies: vec![], orphaned: Default::default(),
                            mount_summary: Default::default(), verified_removable_mount: None,
                        }], 0));
                        let selection = storage_details::ReadOnlyLibrarySelection::from_visible_row(now, &root);
                        let opener = selection.row_id();
                        assert!(enter_storage_details(&mut bp, std::slice::from_ref(&root), now, selection));
                        (opener, storage_details::back_id(), apply_storage_transition_focus)
                    }
                    _ => unreachable!(),
                };
                apply(&mut bp);
                assert_eq!(bp.focus.current, Some(leaf));
                assert!(consume_active_settings_back(&mut bp));
                apply(&mut bp);
                assert_eq!(bp.focus.current, Some(opener));
                assert_eq!(bp.settings.last_row_index, Some(3));
                assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), (pos, target));
                // Model the actual parent registration before the next B.
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids = vec![opener];
                assert!(consume_active_settings_back(&mut bp));
                assert_eq!(bp.focus.current, Some(nav_id(section)));
                assert_eq!(bp.settings.section, section);
                assert_eq!(bp.page(), Page::Settings);
                assert!(!consume_active_settings_back(&mut bp));
            }
        }
    }

    #[cfg(test)]
    fn m29zi_isolated_settings_fixture(tag: &str, run: impl FnOnce()) {
        const CHILD: &str = "AURORA_M29ZI_SETTINGS_FIXTURE";
        const DONE: &str = "m29zi-settings-fixture-finished";
        if std::env::var(CHILD).as_deref() != Ok(tag) {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip",
                    "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, tag)
                .env("RUST_MIN_STACK", "8388608")
                .output()
                .expect("launch isolated Settings demo");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        run();
        println!("{DONE}");
    }

    #[cfg(test)]
    type FixtureViewMode = crate::bigpicture::system::display_ergonomics::ViewScalePreference;

    #[cfg(test)]
    struct ScaleFixture {
        ctx: egui::Context,
        app: crate::app::SteamApp,
        bp: BigPicture,
        screen: Rect,
        view: Rect,
        now: f64,
    }

    #[cfg(test)]
    #[derive(Default)]
    struct ScaleFrame {
        readback: Option<(u8, f32, f32, bool)>,
        ruler: Option<(Rect, Rect, Rect, bool, bool)>,
        control: Option<(Rect, Rect, Rect, f32)>,
        footer: Option<(bool, bool)>,
        focus: Option<Id>,
        target: f32,
        painted_step: bool,
    }

    #[cfg(test)]
    impl ScaleFixture {
        fn new(section: usize, lang: i18n::Lang) -> Self {
            let ctx = egui::Context::default();
            let cc = eframe::CreationContext::_new_kittest(ctx.clone());
            let mut app = crate::app::SteamApp::new(&cc, None);
            assert!(app.demo);
            app.prefs.bigpicture_instant_menus = true;
            let mut bp = BigPicture { active: true, ..Default::default() };
            bp.open_settings_at(section, 1.0);
            i18n::set_language(lang);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            ctx.data_mut(|d| d.insert_temp(super::scale_fixture_probe(), true));
            Self { ctx, app, bp, screen: Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)),
                view: Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0)), now: 1.0 }
        }

        fn text_row(&self) -> Id {
            Id::unique(("bp-set-row", self.bp.settings.section, "disp-acc-text-scale"))
        }

        fn restore_row(&mut self) {
            self.restore_row_at(0.0);
        }

        fn restore_row_at(&mut self, pos: f32) {
            let row = self.text_row();
            self.bp.focus.current = Some(row);
            self.bp.settings.last_focus = Some(row);
            self.bp.settings.rows_paused = None;
            let scroll = self.bp.scroller("rows");
            scroll.pos = pos;
            scroll.target = pos;
        }

        // Measure navigation to this real row before restoring it. Native Accessibility
        // places the text slider after the reader; scroll zero is not a saved row
        // position. Use a separate Context so neither a paint receipt nor a draft can
        // warm the frame under test. Carry only the resulting vertical scroll offset.
        fn text_row_landing(lang: i18n::Lang, mode: FixtureViewMode, shown: u8) -> f32 {
            let mut visit = Self::new(ACCESSIBILITY, lang);
            visit.restore_row();
            let initial = visit.frame(mode, shown, None, true, None, 0.0, None, vec![]);
            assert_eq!(initial.focus, Some(visit.text_row()));
            let (card, track, clip, _) = initial.control.expect("real Accessibility text row at scroll zero");
            assert!(card.contains_rect(track) && clip.is_positive());
            assert!(clip.left() <= track.left() && track.right() <= clip.right(),
                "a vertical reveal cannot fix a horizontally cropped track");
            assert!(!initial.painted_step);
            if !clip.contains_rect(track) {
                assert!(!initial.footer.is_some_and(|(left, right)| left || right),
                    "the offscreen track must not advertise a step");
                assert!(initial.target > 0.0, "the native scroller must reveal the restored text row");
            }
            // Instant menus snap the production scroller after the row was painted.
            assert_eq!(visit.bp.scroller("rows").pos, initial.target);
            initial.target
        }

        fn frame(&mut self, mode: FixtureViewMode, saved: u8, draft: Option<(u64, u8, u8)>,
            focused: bool, dir: Option<Dir>, stick_scroll: f32, clip: Option<Rect>, events: Vec<egui::Event>,
        ) -> ScaleFrame {
            use crate::bigpicture::{steam_ui::chrome, system::accessibility::AccessibilityConfig};
            let cfg = AccessibilityConfig { ui_text_scale_pct: saved, ui_view_scale: Some(mode),
                ..Default::default() };
            self.bp.settings.set_accessibility_for_test(cfg.clone());
            self.now += 1.0 / 60.0;
            let Self { ctx, app, bp, screen, view, now } = self;
            let mut result = ScaleFrame::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(*screen),
                focused, time: Some(*now), events, ..Default::default() }, |ui| {
                if let Some(clip) = clip {
                    ui.set_clip_rect(clip);
                }
                let ctx = ui.ctx().clone();
                let s = bp.compute_scale(&ctx, *screen, mode.effective_multiplier());
                chrome::publish_root_launcher_geometry_with_text(&ctx, *screen, Some(mode), s, f32::from(saved) / 100.0);
                super::settings_paint::publish_native_text_scale(&ctx, saved);
                if bp.settings.section == ACCESSIBILITY {
                    display::prime_scale_appearance_for_test(bp, &ctx);
                }
                if let Some((visit, expected, next)) = draft {
                    display::seed_text_scale_preview_for_test(&ctx, bp.settings.section, visit, expected, next);
                }
                let mut actions = Vec::new();
                let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(), s,
                    view: *view, pad: 24.0, now: *now, x: false, y: false, lt: false, rt: false,
                    lb: false, rb: false, start: false, stick_scroll };
                bp.focus.begin(ui, dir, false);
                SettingsPageLayout::draw_columns(bp, ui, &mut f, true, s);
                result = ScaleFrame {
                    readback: super::settings_paint::settings_scale_readback(&ctx),
                    // Rect has no Default. Preserve None for an absent paint
                    // and take the real recorded geometry, including empty clips.
                    ruler: ctx.data_mut(|d| {
                        let key = super::scale_fixture_probe().with("ruler");
                        let value = d.get_temp::<(Rect, Rect, Rect, bool, bool)>(key);
                        d.remove::<(Rect, Rect, Rect, bool, bool)>(key);
                        value
                    }),
                    control: ctx.data_mut(|d| {
                        let key = super::scale_fixture_probe().with("track");
                        let value = d.get_temp::<(Rect, Rect, Rect, f32)>(key);
                        d.remove::<(Rect, Rect, Rect, f32)>(key);
                        value
                    }),
                    footer: bp.settings_scale_footer_adjust(&ctx),
                    focus: bp.focus.current,
                    target: bp.scroller("rows").target,
                    painted_step: ctx.data_mut(|d| d.remove_temp(super::scale_fixture_probe().with("text-step"))).unwrap_or(false),
                };
                let _ = bp.focus.end(&[], nav_id(bp.settings.section));
                assert_eq!(bp.settings.accessibility_cfg, cfg);
                assert!(actions.is_empty(), "offline scale fixture must not emit app actions");
                assert_eq!(super::settings_paint::native_text_scale_pct(&ctx), saved);
            });
            crate::test_textures::finish_frame(ctx, &mut out);
            result
        }
    }

    #[test]
    fn w53_m36h_customization_paints_live_auto_root_and_reacquires_on_return() {
        use crate::bigpicture::{steam_skin::SpPalette, steam_ui::chrome, system::accessibility::AccessibilityConfig, Tab};
        m29zi_isolated_settings_fixture("m36h-customization", || {
            let mut physical: Option<(f32, f32)> = None;
            for ppp in [1.0_f32, 1.25] {
                let mut fx = ScaleFixture::new(APPEARANCE, i18n::Lang::English);
                let auto = FixtureViewMode::Auto { restore: 1.5 };
                let mut stale_geometry: Option<(f32, f32)> = None;
                // A real navigation boundary on the same Context. The first returning
                // Settings pass must not borrow Home's witness; the next must reacquire.
                for step in 0..11 {
                    let size = if step == 9 { vec2(960.0, 600.0) } else { vec2(1920.0, 1080.0) };
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, size / ppp);
                    fx.now += 1.0;
                    if step == 1 {
                        fx.bp.back(fx.now);
                        assert_eq!(fx.bp.page(), Page::Tab(Tab::Home));
                    } else if step == 2 {
                        fx.bp.open_settings_at(APPEARANCE, fx.now);
                    }
                    let mode = match step {
                        4 => Some(FixtureViewMode::Manual(1.0)),
                        5 => Some(FixtureViewMode::Manual(1.25)),
                        6 => None,
                        _ => Some(auto),
                    };
                    fx.bp.settings.set_accessibility_for_test(AccessibilityConfig {
                        ui_view_scale: mode, ui_text_scale_pct: if step == 7 { 150 } else { 100 },
                        high_contrast: step == 8, ..Default::default()
                    });
                    let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true,
                        time: Some(fx.now), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut evidence = None;
                    let mut out = fx.ctx.run_ui(raw, |ui| {
                        let ctx = ui.ctx().clone();
                        let bp = &mut fx.bp;
                        let mut paint = bp.root_view_scale_paint(screen, ppp, ctx.zoom_factor(), Some(110.0), 1.0);
                        let (s, text) = bp.finalize_root_view_scale_paint(&mut paint);
                        if step != 2 {
                            let mode = if step == 8 { None } else { paint.committed };
                            chrome::publish_root_launcher_geometry_with_text(&ctx, screen, mode, paint.picture, f32::from(text) / 100.0);
                        }
                        if step == 10 { ui.set_clip_rect(screen.shrink(3.0)); }
                        if step == 1 { return; }
                        super::settings_paint::publish_native_text_scale(&ctx, text);
                        let top = chrome::reserved_header_height(bp, ui, screen, s, false);
                        let bottom = chrome::reserved_footer_height(bp, ui, screen, s);
                        let view = Rect::from_min_max(pos2(0.0, top), pos2(screen.right(), screen.bottom() - bottom));
                        let mut actions = Vec::new();
                        let mut f = Frame { app: &mut fx.app, actions: &mut actions, t: ui::Theme::default(),
                            s, view, pad: 24.0, now: fx.now, x: false, y: false, lt: false, rt: false,
                            lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        bp.focus.current = Some(nav_id(APPEARANCE));
                        bp.focus.begin(ui, None, false);
                        SettingsPageLayout::draw_columns(bp, ui, &mut f, true, s);
                        let hit = ctx.read_response(nav_id(APPEARANCE)).map(|response| response.rect);
                        // This is the real producer of QA's settings_physical_page_scale.
                        let read = super::settings_paint::settings_scale_readback(&ctx);
                        let fallback = if step == 5 { bp.compute_scale(&ctx, screen, 1.25) } else { s };
                        evidence = Some((chrome::root_launcher_geometry_scale(&ctx), hit, read, view,
                            paint.picture, fallback, bp.focus.current, actions.is_empty()));
                        bp.focus.end(&[], nav_id(APPEARANCE));
                    });
                    crate::test_textures::finish_frame(&fx.ctx, &mut out);
                    if step == 1 { assert!(evidence.is_none()); continue; }
                    let (root, rail, read, view, picture, fallback, focus, no_actions) = evidence.unwrap();
                    let (text, _, settings_physical_page_scale, preview) = read.expect("real painted Settings readback");
                    assert_eq!((text, preview, focus, no_actions),
                        (if step == 7 { 150 } else { 100 }, false, Some(nav_id(APPEARANCE)), true));
                    if step >= 7 {
                        // Large text, high contrast, compact physical viewport and partial
                        // clip keep the existing picture/touch path, even after an Auto frame.
                        assert!((settings_physical_page_scale - steam_settings_control_scale(fallback, true) * ppp).abs() < 0.001);
                        continue;
                    }
                    let rail = rail.expect("registered visible Customization rail row");
                    let label = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text == t!("Startup") && t.pos.x >= rail.right()
                            && shape.clip_rect.contains(t.pos) => Some(t.pos),
                        _ => None,
                    }).expect("painted offline Startup readout label");
                    let card = out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6 && r.rect.contains(label)
                            && shape.clip_rect.contains_rect(r.rect) => Some(r.rect),
                        _ => None,
                    }).expect("whole painted Startup readout card, not the bounding pane");
                    assert!(view.contains_rect(rail) && view.contains_rect(card));
                    let geom = (rail.height() * ppp, card.height() * ppp);
                    if matches!(step, 0 | 3) {
                        let ruler = root.expect("current Auto ROOT");
                        assert!((picture * ppp - 1.0).abs() < 0.001);
                        assert!((ruler * ppp - 1.42).abs() < 0.001);
                        assert!((settings_physical_page_scale - ruler * ppp).abs() < 0.001);
                        let rail_h = steam_theme_nav::fit_launcher_rail_row_height(
                            view.height(), ruler, ppp, steam_skin_settings::MIN_TOUCH_TARGET_PX);
                        assert!((rail.height() - rail_h).abs() < 0.1);
                        assert!((card.height() - (46.5 * ruler).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)).abs() < 0.1);
                        if let Some((row, field)) = physical {
                            assert!((geom.0 - row).abs() < 1.1 && (geom.1 - field).abs() < 1.1);
                        } else { physical = Some(geom); }
                        if let Some((row, field)) = stale_geometry {
                            assert!(geom.0 > row && geom.1 > field);
                        }
                    } else {
                        if step == 2 { assert!(root.is_none()); stale_geometry = Some(geom); }
                        assert!((settings_physical_page_scale - steam_settings_control_scale(fallback, true) * ppp).abs() < 0.001);
                    }
                }
            }
        });
    }

    #[test]
    fn w53_m36m_root_auto_rail_reflow_retires_only_the_old_primary_contact() {
        use crate::bigpicture::{steam_ui::chrome, system::accessibility::AccessibilityConfig};
        m29zi_isolated_settings_fixture("m36m-rail-release", || {
            fn frame(fx: &mut ScaleFixture, size: egui::Vec2, events: Vec<egui::Event>,
                dir: Option<Dir>, confirm: bool)
                -> (Rect, f32, Option<f32>, bool) {
                fx.now += 1.0 / 120.0; // genuine short click, not a timeout
                let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
                let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true,
                    time: Some(fx.now), events, ..Default::default() };
                if let Some(vp) = raw.viewports.get_mut(&egui::ViewportId::ROOT) {
                    vp.native_pixels_per_point = Some(1.0);
                }
                let mut evidence = None;
                let mut out = fx.ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx().clone();
                    let bp = &mut fx.bp;
                    let mut paint = bp.root_view_scale_paint(screen, 1.0, ctx.zoom_factor(), Some(110.0), 1.0);
                    let (s, text) = bp.finalize_root_view_scale_paint(&mut paint);
                    chrome::publish_root_launcher_geometry_with_text(&ctx, screen, paint.committed, paint.picture,
                        f32::from(text) / 100.0);
                    super::settings_paint::publish_native_text_scale(&ctx, text);
                    let view = Rect::from_min_max(pos2(0.0, chrome::reserved_header_height(bp, ui, screen, s, false)),
                        pos2(screen.right(), screen.bottom() - chrome::reserved_footer_height(bp, ui, screen, s)));
                    let mut actions = Vec::new();
                    let mut f = Frame { app: &mut fx.app, actions: &mut actions, t: ui::Theme::default(),
                        s, view, pad: 24.0, now: fx.now, x: false, y: false, lt: false, rt: false,
                        lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    bp.focus.begin(ui, dir, confirm);
                    SettingsPageLayout::draw_columns(bp, ui, &mut f, true, s);
                    let rail = ctx.read_response(nav_id(SYSTEM)).map(|r| (r.rect, r.interact_rect));
                    let physical = super::settings_paint::settings_scale_readback(&ctx).map(|(_, _, r, _)| r);
                    evidence = Some((rail, chrome::root_launcher_geometry_scale(&ctx), physical, actions.is_empty()));
                    bp.focus.end(&[], nav_id(bp.settings.section));
                });
                crate::test_textures::finish_frame(&fx.ctx, &mut out);
                let (row, ruler, physical, no_actions) = evidence.unwrap();
                let (row, visible) = row.expect("real System pointer registration");
                assert!(visible.contains_rect(row), "not a whole System row");
                (row, ruler.expect("current ROOT Auto ruler"), physical, no_actions)
            }

            let btn = |pos, pressed| egui::Event::PointerButton { pos,
                button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            let wide = vec2(1920.0, 1080.0);
            let narrow = vec2(1280.0, 720.0);
            for return_while_held in [false, true] {
                let mut fx = ScaleFixture::new(APPEARANCE, i18n::Lang::English);
                fx.bp.settings.set_accessibility_for_test(AccessibilityConfig {
                    ui_view_scale: Some(FixtureViewMode::Auto { restore: 1.5 }),
                    ui_text_scale_pct: 100, ..Default::default()
                });
                fx.bp.focus.current = Some(nav_id(APPEARANCE));
                let (large, ruler, physical, quiet) = frame(&mut fx, wide, vec![], None, false);
                assert!(quiet && (large.width()-384.0).abs() < 0.1 && large.height() >= 56.8-0.01);
                assert!((ruler-1.42).abs() < 0.001 && physical.is_some_and(|v| (v-ruler).abs() < 0.001));
                let old = pos2(320.0, large.top()+52.0);
                assert!(large.contains(old));
                frame(&mut fx, wide, vec![egui::Event::PointerMoved(old)], None, false);
                frame(&mut fx, wide, vec![btn(old, true)], None, false);
                assert_eq!((fx.bp.settings.section, fx.bp.focus.current), (APPEARANCE, Some(nav_id(APPEARANCE))));
                let (small, floor, _, quiet) = frame(&mut fx, narrow,
                    if return_while_held { vec![] } else { vec![btn(old, false)] }, None, false);
                assert!(quiet && (floor-1.0).abs() < 0.001 && (small.width()-256.0).abs() < 0.1);
                assert!(old.x > small.right() && !small.contains(old));
                assert_eq!((fx.bp.settings.section, fx.bp.focus.current), (APPEARANCE, Some(nav_id(APPEARANCE))));
                let (restored, ruler, physical, quiet) = frame(&mut fx, wide,
                    if return_while_held { vec![btn(old, false)] } else { vec![] }, None, false);
                assert!(quiet && (ruler-1.42).abs() < 0.001 && physical.is_some_and(|v| (v-ruler).abs() < 0.001));
                assert_eq!(restored, large);
                assert_eq!((fx.bp.settings.section, fx.bp.focus.current), (APPEARANCE, Some(nav_id(APPEARANCE))));
                frame(&mut fx, wide, vec![], None, false);
                frame(&mut fx, wide, vec![btn(old, true)], None, false);
                let (_, _, _, quiet) = frame(&mut fx, wide, vec![btn(old, false)], None, false);
                assert!(quiet && fx.bp.settings.section == SYSTEM);
                assert!(fx.bp.focus.current.is_some_and(|id| fx.bp.settings.root_row_ids.contains(&id)),
                    "only the new whole tap enters a real rendered System body row");
                for (dir, confirm) in [(None, true), (Some(Dir::Right), false)] {
                    assert!(SettingsPageLayout::back_from_root_body(&mut fx.bp));
                    assert_eq!((fx.bp.page(), fx.bp.focus.current), (Page::Settings, Some(nav_id(SYSTEM))));
                    frame(&mut fx, wide, vec![], None, false);
                    frame(&mut fx, wide, vec![], dir, confirm);
                    assert!(fx.bp.focus.current.is_some_and(|id| fx.bp.settings.root_row_ids.contains(&id)));
                }
            }
        });
    }

    #[test]
    fn m29zi_scale_preview_and_readback_share_effective_shell_policy() {
        m29zi_isolated_settings_fixture("shell", || {
            for (lang, mode) in [i18n::Lang::SimplifiedChinese, i18n::Lang::French].into_iter()
                .flat_map(|lang| [FixtureViewMode::Auto { restore: 1.0 }, FixtureViewMode::Manual(1.25)]
                    .map(|mode| (lang, mode)))
            {
                let cases = [(150, 100), (100, 150)].map(|(saved, shown)|
                    (saved, shown, ScaleFixture::text_row_landing(lang, mode, shown)));
                let mut fixture = ScaleFixture::new(ACCESSIBILITY, lang);
                let visit = fixture.bp.page_focus_epoch;
                let row = fixture.text_row();
                for (saved, shown, landed) in cases {
                    fixture.restore_row_at(landed);
                    let preview = fixture.frame(mode, saved, Some((visit, saved, shown)), true, None, 0.0, None, vec![]);
                    assert_eq!(preview.focus, Some(row));
                    let draft = preview.readback.expect("draw_columns did not paint the preview");
                    assert_eq!((draft.0, draft.3), (shown, true));
                    assert_eq!(preview.ruler.expect("real Settings ruler").4, matches!(mode, FixtureViewMode::Manual(_)));
                    let preview_track = preview.control.expect("focused real text track");
                    assert!(preview_track.2.contains_rect(preview_track.1));
                    assert!(preview.footer.is_some_and(|(left, right)| left || right));

                    // Substitute synthetic saved readback, not an app command
                    // or a user/profile write. This also retires the matching draft.
                    fixture.restore_row_at(landed);
                    let readback = fixture.frame(mode, shown, None, true, None, 0.0, None, vec![]);
                    assert_eq!(readback.readback, Some((shown, draft.1, draft.2, false)));
                    assert_eq!(readback.focus, Some(row));
                    assert_eq!(readback.ruler, preview.ruler, "rail, heading, pane, and shell mode");
                    assert_eq!(readback.control, preview.control, "same real row, track, and clip");
                    assert_eq!(readback.footer, preview.footer, "same current-frame footer directions");

                    // Leaving the body (the real Back route) cancels the draft.
                    fixture.restore_row();
                    let _ = fixture.frame(mode, saved, Some((visit, saved, shown)), true, None, 0.0, None, vec![]);
                    fixture.bp.focus.current = Some(nav_id(ACCESSIBILITY));
                    let no_draft = fixture.frame(mode, saved, None, true, None, 0.0, None, vec![]);
                    assert_eq!(no_draft.readback.map(|x| (x.0, x.3)), Some((saved, false)));
                    assert!(no_draft.footer.is_none());

                    fixture.restore_row();
                    let unfocused = fixture.frame(mode, saved, Some((visit, saved, shown)), false, None, 0.0, None, vec![]);
                    assert_eq!(unfocused.readback.map(|x| (x.0, x.3)), Some((saved, false)));
                    assert!(unfocused.footer.is_none());
                    fixture.restore_row();
                    let stale = fixture.frame(mode, saved, Some((visit.wrapping_add(1), saved, shown)),
                        true, None, 0.0, None, vec![]);
                    assert_eq!(stale.readback.map(|x| (x.0, x.3)), Some((saved, false)));
                }
            }
        });
    }

    #[test]
    fn m29zi_text_scale_reveal_uses_actual_track_on_restored_focus() {
        m29zi_isolated_settings_fixture("track", || {
            let mode = FixtureViewMode::Manual(1.25);
            let landed = ScaleFixture::text_row_landing(i18n::Lang::French, mode, 150);
            let mut fixture = ScaleFixture::new(ACCESSIBILITY, i18n::Lang::French);
            let row = fixture.text_row();
            fixture.restore_row_at(landed);
            let full = fixture.frame(mode, 150, None, true, None, 0.0, None, vec![]);
            let (card, track, original_clip, u) = full.control.expect("the real text scale track");
            assert!(original_clip.contains_rect(track));
            fixture.restore_row_at(landed);
            // Narrow the actual Settings viewport and intersect the Ui clip,
            // leaving 55 rendered units from the start of the taller text card.
            fixture.view.max.y = card.top() + 76.0 * u;
            let short = Rect::from_min_max(pos2(original_clip.left(), card.top()),
                pos2(original_clip.right(), card.top() + 55.0 * u));
            assert!(track.bottom() > short.bottom());
            let first = fixture.frame(mode, 150, None, true, None, 0.0, Some(short), vec![]);
            assert_eq!(first.focus, Some(row));
            assert_eq!(first.footer, Some((false, false)));
            assert!(first.target > 0.0);
            let (_, clipped_track, aperture, _) = first.control.expect("painted but cropped track");
            assert!(aperture.intersects(clipped_track) && !aperture.contains_rect(clipped_track));
            assert!(first.target > landed, "revealing the cropped track must advance from the saved row");
            let settled = fixture.frame(mode, 150, None, true, None, 0.0, Some(short), vec![]);
            let (_, visible_track, effective_clip, _) = settled.control.unwrap();
            assert!(effective_clip.contains_rect(visible_track));
            assert_eq!(settled.footer, Some((true, false)));
            let stepped = fixture.frame(mode, 150, None, true, Some(Dir::Left), 0.0, Some(short), vec![]);
            assert_eq!(stepped.focus, Some(row));
            assert!(stepped.painted_step, "only the newly visible real range can accept a direction");
            assert_eq!(stepped.footer, Some((false, false)));

            fixture.restore_row();
            let manual = fixture.frame(mode, 150, None, true, None, 1.0, Some(short), vec![]);
            assert_eq!(manual.target, 1.0, "manual input must not be replaced by auto reveal");
            assert_eq!(manual.footer, Some((false, false)));
            let paused = fixture.frame(mode, 150, None, true, None, 0.0, Some(short), vec![]);
            assert_eq!(paused.target, 1.0, "same-row follow remains paused after manual input");

            fixture.restore_row_at(landed);
            let tiny = Rect::from_min_max(short.min, pos2(short.right(), short.top() + 12.0 * u));
            let pointer = pos2(short.center().x, tiny.center().y);
            let click = |pressed| egui::Event::PointerButton { pos: pointer,
                button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            for (dir, events) in [(Some(Dir::Left), vec![]), (None, vec![egui::Event::PointerMoved(pointer), click(true)]),
                (None, vec![click(false)])] {
                let blocked = fixture.frame(mode, 150, None, true, dir, 0.0, Some(tiny), events);
                let (_, track, clip, _) = blocked.control.unwrap();
                assert!(track.height() > clip.height());
                assert_eq!(blocked.footer.unwrap_or((false, false)), (false, false));
                assert!(!blocked.painted_step);
            }
        });
    }



    #[test]
    fn w19_settings_cold_manual_and_auto_preview_recompute_in_the_same_frame() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        let stored = View::Manual(1.3);
        let candidate = View::Manual(1.0); // also the stale legacy Prefs value
        let auto = stored.request_auto(true).expect("manual to auto");
        let scale = |v: f32| v * 1.7;
        let old_frame = scale(stored.effective_multiplier());
        assert_eq!(settings_layout_from_view(old_frame, None, scale), old_frame);
        assert_eq!(settings_layout_from_view(old_frame, Some(candidate.effective_multiplier()), scale), 1.7);
        assert_eq!(settings_layout_from_view(old_frame, Some(auto.effective_multiplier()), scale), 1.7);
        let restored = auto.request_auto(false).expect("restore manual");
        assert_eq!(restored, stored);
        assert_eq!(settings_layout_from_view(1.7, Some(restored.effective_multiplier()), scale), old_frame);
    }

    #[test]
    fn w53_settings_security_pin_cover_blocks_wheel_scroll_and_focus_rebind() {
        use crate::bigpicture::focus::Scroller;

        for steam in [true, false] {
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                crate::builtin::with_language(lang, || {
                    for scale in [1.0_f32, 1.5] {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        ui::install_fonts(&ctx);
                        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
                        let view = screen.shrink2(vec2(0.0, 50.0));
                        let (rail, body) = if steam {
                            let layout = steam_settings_paint_layout(view, scale, true, None);
                            (layout.list.intersect(view), layout.pane.intersect(view))
                        } else {
                            SettingsPageLayout::default_settings_columns(view, 24.0, scale)
                        };
                        let nav_id = Id::unique(("m39r-synthetic-security-rail", steam));
                        let rows = [
                            Id::unique(("m39r-synthetic-security-row", "summary")),
                            Id::unique(("m39r-synthetic-security-row", "expanded")),
                        ];
                        let mut nav = Scroller::default();
                        let mut body_scroll = Scroller::default();
                        // Both columns are already partway to a target when
                        // the synthetic blank cover arrives.
                        nav.pos = 40.0;
                        nav.target = 70.0;
                        body_scroll.pos = 90.0;
                        body_scroll.target = 140.0;
                        let mut nav_paused = None;
                        let mut rows_paused = None;
                        let mut current = Some(rows[1]);
                        let mut last_focus = current;
                        let mut root_row_ids = vec![rows[0], rows[1], Id::unique("m39r-prior-row")];
                        let mut now = 1.0_f64;

                        // PIN + disabled on each column, then standalone lock
                        // and disabled-only. Closing receives fresh wheel on
                        // both columns. No actual controller, PIN, account or
                        // preference is constructed, and no action is routed.
                        for (pin, locked, enabled, right, amount, fresh) in [
                            (true, false, false, false, -32.0, false),
                            (true, false, false, true, -32.0, false),
                            (false, true, true, false, -24.0, false),
                            (false, true, true, true, -24.0, false),
                            (false, false, false, false, -24.0, false),
                            (false, false, false, true, -24.0, false),
                            (false, false, true, false, -32.0, true),
                            (false, false, true, true, -32.0, true),
                        ] {
                            now += 1.0 / 60.0;
                            // Wake-lock clears focus independently, not by
                            // asking the Settings renderer to generate a row.
                            if !fresh { current = None; }
                            let before = ((nav.pos, nav.target), (body_scroll.pos, body_scroll.target),
                                nav_paused, rows_paused, current, last_focus, root_row_ids.clone());
                            let point = if right { body.center() } else { rail.center() };
                            let mut observed = None;
                            let mut out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(screen), focused: true, time: Some(now),
                                events: vec![egui::Event::PointerMoved(point)], ..Default::default()
                            }, |ui| {
                                if !enabled { ui.disable(); }
                                // Inject the exact smooth-wheel channel that
                                // disabled rect_contains_pointer still observes.
                                ui.ctx().input_mut(|input| input.smooth_scroll_delta.y = amount);
                                let covered = settings_background_covered(ui.is_enabled(), pin, locked);
                                if covered && ui.is_enabled() { ui.disable(); }
                                let skin_overlay = covered;
                                let body_scroll_blocked = covered;
                                let nav_wheel = settings_background_wheel(ui, rail, skin_overlay);
                                let body_wheel = settings_background_wheel(ui, body, body_scroll_blocked);
                                last_focus = settings_background_last_focus(covered, current, last_focus);
                                let p = ui.painter();
                                p.rect_filled(rail, 0.0, Color32::from_gray(32));
                                p.rect_filled(body, 0.0, Color32::from_gray(38));
                                p.with_clip_rect(rail).text(rail.left_top()+vec2(10.0,18.0-nav.pos), Align2::LEFT_TOP,
                                    if lang == i18n::Lang::English { "Security" } else { "安全性" },
                                    egui::FontId::proportional(18.0*scale), Color32::WHITE);
                                // Expanded synthetic rows are paint-only. No
                                // actual security values, setup, or input.
                                for (i, label) in (if lang == i18n::Lang::English {
                                    ["Security", "More options", "Local settings"]
                                } else { ["安全性", "更多选项", "本地设置"] }).into_iter().enumerate() {
                                    p.with_clip_rect(body).text(body.left_top()+vec2(12.0,18.0+i as f32*40.0*scale-body_scroll.pos),
                                        Align2::LEFT_TOP, label, egui::FontId::proportional(18.0*scale), Color32::WHITE);
                                }
                                // Gate the rail and body update stages exactly
                                // as the production call sites do, using their
                                // real follow-row/focus and scroller helpers.
                                if !skin_overlay {
                                    let follow = SettingsPageLayout::follow_row(&mut nav_paused,
                                        Some((nav_id, 30.0, 70.0)), nav_wheel != 0.0, false);
                                    nav.target -= nav_wheel;
                                    if let Some((top, bottom)) = follow {
                                        nav.reveal(top, bottom, rail.height(), 16.0);
                                    }
                                    nav.clamp(rail.height()+500.0, rail.height());
                                    nav.step(ui);
                                }
                                if !skin_overlay {
                                    root_row_ids = rows.to_vec();
                                    current = SettingsPageLayout::resolve_row_focus(current, &root_row_ids, Some(1));
                                    last_focus = current;
                                    let follow = SettingsPageLayout::follow_row(&mut rows_paused,
                                        current.map(|id| (id, 90.0, 140.0)), body_wheel != 0.0, false);
                                    if !body_scroll_blocked { body_scroll.target -= body_wheel; }
                                    if let Some((top, bottom)) = follow {
                                        body_scroll.reveal(top, bottom, body.height(), 20.0);
                                    }
                                    body_scroll.clamp(body.height()+500.0, body.height());
                                    body_scroll.step(ui);
                                }
                                observed = Some((covered, nav_wheel, body_wheel));
                            });
                            textures.finish(&mut out);
                            assert!(rail.is_positive() && body.is_positive()
                                && !rail.intersect(body).is_positive(), "separate real layout apertures");
                            let (covered, nav_wheel, body_wheel) = observed.expect("actual frame");
                            if !fresh {
                                assert!(covered);
                                assert_eq!((nav_wheel, body_wheel), (0.0, 0.0));
                                assert_eq!(((nav.pos, nav.target), (body_scroll.pos, body_scroll.target),
                                    nav_paused, rows_paused, current, last_focus, root_row_ids.clone()), before);
                                assert_eq!((nav_paused, rows_paused, current), (None, None, None));
                            } else {
                                assert!(!covered);
                                assert_eq!(current, Some(rows[1]), "normal focus recovery");
                                assert_eq!(last_focus, current);
                                assert_eq!(root_row_ids, rows);
                                if right {
                                    assert_eq!((nav_wheel, body_wheel), (0.0, amount));
                                    assert!(body_scroll.target > before.1.1);
                                    assert_eq!(rows_paused, Some(rows[1]));
                                } else {
                                    assert_eq!((nav_wheel, body_wheel), (amount, 0.0));
                                    assert!(nav.target > before.0.1);
                                    assert_eq!(nav_paused, Some(nav_id));
                                }
                            }
                        }
                    }
                });
            }
        }
    }

    #[test]
    fn w53_settings_resume_paused_body_reveals_only_retained_row() {
        use crate::bigpicture::focus::{Focus, Scroller};
        use egui::{Event, Key, Modifiers, PointerButton};

        // No SteamApp or real settings. This uses the production W21 row
        // registration/activation, actual card painter, Focus begin/pause/end,
        // actual Scroller and the very same local cover ticket/span/follow.
        // The legacy control omits only the new resume ticket, reproducing the
        // original composed row/scroll loop rather than a table of helper booleans.
        for (fix, wheel_away, retired, changed_scope, next_dir) in [
            (false, true, false, false, Dir::Down),
            (true, true, false, false, Dir::Down),
            (true, true, false, false, Dir::Up),
            (true, false, false, false, Dir::Down),
            (true, true, true, false, Dir::Down),
            (true, true, false, true, Dir::Down),
        ] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, false);
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(440.0, 240.0));
            let r = Id::unique("m39v-retained-row");
            let prev = Id::unique("m39v-previous-row");
            let next = Id::unique("m39v-next-row");
            let rows = [(prev, 90.0), (r, 138.0), (next, 198.0)];
            let mut focus = Focus::default();
            focus.current = Some(r);
            let mut sc = Scroller::default();
            let mut paused = None;
            let mut now = 1.0_f64;
            let scope = SettingsResumeScope { owner: 1, login: 1, visit: 8, opened: 9, section: SECURITY };
            let mut saw_cover = false;
            let point = pos2(400.0, 225.0); // real wheel aperture, outside row hits
            let key = match next_dir { Dir::Up => Key::ArrowUp, _ => Key::ArrowDown };
            let edge = |pressed, repeat| Event::Key { key, physical_key: None, pressed, repeat,
                modifiers: Modifiers::NONE };
            let pointer = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary, pressed,
                modifiers: Modifiers::NONE };
            let wheel_event = |source, y| Event::MouseWheel { source, delta: vec2(0.0,y),
                unit: egui::MouseWheelUnit::Point, phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE };

            // Returned evidence is captured from the actual frame before
            // advancing the scroller. Assertions happen after texture consumption.
            let mut frame = |covered: bool, wheel: f32, dir: Option<Dir>, confirm: bool,
                omit_row: bool, events: Vec<Event>| {
                now += 1.0 / 60.0;
                let scope = if changed_scope && saw_cover && !covered {
                    SettingsResumeScope { login: 2, ..scope }
                } else { scope };
                saw_cover |= covered;
                let mut observed = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    time: Some(now), screen_rect: Some(clip), focused: true, events,
                    ..Default::default()
                }, |ui| {
                    ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = wheel);
                    if covered {
                        ui.disable();
                        focus.pause_frame();
                    } else {
                        focus.begin(ui, dir, confirm);
                    }
                    let wheel = settings_background_wheel(ui, clip, covered);
                    let input = dropdowns::W21BodyInput {
                        native: true, active: !covered, scrolling: wheel != 0.0 || (sc.pos-sc.target).abs()>0.5,
                        direction: focus.last_dir, clip: clip.intersect(ui.clip_rect()),
                        reveal: std::cell::Cell::new(None),
                    };
                    let frame_nr = ui.ctx().cumulative_frame_nr();
                    let row = focus.current.filter(|&id| id == r && paused == Some(r) && !focus.by_pointer);
                    let key = settings_resume_key(ui.ctx());
                    let prior = ui.ctx().data(|d| d.get_temp::<SettingsResumeCover>(key));
                    let ticket = prior.and_then(|t| t.live(Some(scope), row, frame_nr)).filter(|_| fix && input.active);
                    dropdowns::begin_w21_resume_probe(ui.ctx(), ticket.map(|t| t.row));
                    let mut reveal = None;
                    let mut accepted = false;
                    let mut visible_r = false;
                    for (id, y) in rows {
                        if omit_row && id == r { continue; }
                        let rect = Rect::from_min_size(pos2(20.0, y-sc.pos), vec2(250.0, 44.0));
                        let hit = input.focus_item(&mut focus, ui, id, rect, clip);
                        steam_skin_settings::paint_settings_field_card(ui.painter(), rect, hit.focused, 1.0);
                        accepted |= input.activate(ui, id, &hit, rect, None) != dropdowns::W21BodyActivation::None;
                        if hit.focused { reveal = Some((id, y, y+44.0)); }
                        if id == r { visible_r = rect.intersect(clip).is_positive(); }
                    }
                    let proof = dropdowns::take_w21_resume_probe(ui.ctx());
                    let mut follow_return = false;
                    if covered {
                        if fix {
                            store_settings_resume(ui.ctx(), prior.and_then(|t|
                                t.covered(Some(scope), row.filter(|_| !omit_row), frame_nr)));
                        }
                    } else {
                        let manual = wheel != 0.0 || focus.by_pointer;
                        let live = ticket.filter(|t| !omit_row && !settings_resume_fresh_wheel(ui, wheel)
                            && !focus.by_pointer && focus.last_dir.is_none() && !accepted
                            && focus.current == Some(t.row) && paused == Some(t.row)
                            && matches!(proof, Some(dropdowns::W21ResumeRow::Offscreen(_)
                                | dropdowns::W21ResumeRow::WaitingForScroll)));
                        follow_return = !manual && live.is_some_and(|t| !settings_resume_input_busy(ui)
                            && settings_resume_exact_span(t, proof, reveal));
                        let bounds = SettingsPageLayout::follow_row(&mut paused, reveal, manual,
                            focus.last_dir.is_some() || accepted || follow_return);
                        let live_paused = focus.current.filter(|&id| fix && id == r && !omit_row
                            && paused == Some(r) && !focus.by_pointer).map(|row| SettingsResumeCover {
                                scope, row, cover_frame: None, observed_frame: frame_nr });
                        store_settings_resume(ui.ctx(), live.filter(|_| !follow_return).map(|t|
                            SettingsResumeCover { observed_frame: frame_nr, ..t }).or(live_paused));
                        sc.target -= wheel;
                        if let Some((a,b)) = bounds { sc.reveal(a,b,clip.height(),20.0); }
                        sc.clamp(1000.0, clip.height());
                        sc.step(ui);
                        focus.end(&[prev], next);
                    }
                    observed = Some((focus.current, focus.last_dir, accepted, paused, sc.pos, sc.target,
                        visible_r, follow_return));
                });
                textures.finish(&mut out);
                observed.expect("actual W21 rendered frame")
            };

            let initial = frame(false, 0.0, None, false, false, vec![Event::PointerMoved(point)]);
            assert_eq!(initial.0, Some(r));
            assert!(initial.6 && !initial.2);
            let away = if wheel_away { -600.0 } else { -10.0 };
            let mut moving = frame(false, away, None, false, false,
                vec![wheel_event(egui::MouseWheelSource::Wheel, away)]);
            for _ in 0..4 {
                moving = frame(false, 0.0, None, false, false, vec![]);
            }
            assert_eq!(moving.0, Some(r));
            assert_eq!(moving.3, Some(r), "ordinary wheel-away keeps its manual follow latch");
            assert!((moving.4 - moving.5).abs() > 0.5, "real in-flight inertia");
            assert_eq!(moving.6, !wheel_away);
            // Actual disabled frames hold the logical focus and both endpoints.
            for events in [vec![edge(true,false), pointer(true)], vec![edge(true,true)]] {
                let covered = frame(true, -32.0, Some(next_dir), true, false, events);
                assert_eq!((covered.0,covered.3,covered.4,covered.5),
                    (moving.0,moving.3,moving.4,moving.5));
                assert!(!covered.2 && !covered.7);
            }
            // Old held/repeated direction, A and contact release cannot select
            // anything on the underlying row; removal cannot resurrect R.
            let held = frame(false,0.0,Some(next_dir),true,retired,vec![edge(true,true)]);
            assert!(!held.2 && !held.7);
            let release = frame(false,0.0,None,false,retired,vec![edge(false,false),pointer(false)]);
            assert!(!release.2 && !release.7);
            let residue = frame(false,-8.0,None,false,retired,
                vec![wheel_event(egui::MouseWheelSource::Momentum,-8.0)]);
            assert!(!residue.2 && !residue.7, "old momentum cannot reauthorize or renew an action");
            let mut returns = 0;
            let mut settled = residue;
            for _ in 0..50 {
                settled = frame(false,0.0,None,false,retired,vec![]);
                assert!(!settled.2);
                if settled.7 { returns += 1; }
            }
            assert!((settled.4-settled.5).abs()<0.5);
            if retired {
                assert_ne!(settled.0, Some(r));
                assert_eq!(returns, 0, "a missing row never receives the restore hint");
                continue;
            }
            if changed_scope {
                assert!(!settled.6 && settled.3 == Some(r));
                assert_eq!(returns, 0, "a new local owner epoch may not inherit old covered row geometry");
                continue;
            }
            if !fix {
                assert!(!settled.6 && settled.3 == Some(r));
                let stuck = frame(false,0.0,Some(next_dir),false,false,vec![edge(true,false)]);
                assert_eq!((stuck.0,stuck.1), (Some(r),None),
                    "unmodified follow latch leaves the independently fresh direction blocked");
                assert!(!stuck.2);
            } else {
                assert!(settled.6, "retained row must be physically painted before direction");
                assert_eq!(settled.0, Some(r));
                assert_eq!(returns, if wheel_away { 1 } else { 0 });
                let moved = frame(false,0.0,Some(next_dir),false,false,vec![edge(true,false)]);
                assert_eq!((moved.0,moved.1), (Some(if next_dir == Dir::Up {prev} else {next}),Some(next_dir)));
                assert!(!moved.2, "fresh direction is not activation");
                let released = frame(false,0.0,None,false,false,vec![edge(false,false)]);
                assert_eq!(released.0,moved.0);
                assert!(!released.2);
            }
        }
    }

    impl SettingsPageLayout {
        pub(in crate::bigpicture::settings) fn draw_columns(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, steam_skin: bool, s: f32) -> f32 {
            let steam_launcher = !bp.in_game();
            let ctx = &ui.ctx().clone();
            super::clear_audio_footer(ctx); // even early return/another same-pass layout retires old rows
            super::clear_scale_footer(ctx);
            super::clear_reader_footer(ctx);
            dropdowns::keyboard_rails::clear(ctx);
            let screen = ctx.content_rect();
            let ppp = ctx.pixels_per_point();
            let section = bp.settings.section;
            if !steam_skin || !steam_launcher || section != STORAGE || bp.page() != Page::Settings
                || ctx.viewport_id() != egui::ViewportId::ROOT || bp.settings.storage_detail_parent.is_some() {
                // A different page or input owner never carries a revealed
                // target into a later Storage visit.
                ctx.data_mut(|d| d.remove::<super::StorageTabReservation>(super::storage_tab_reveal_key()));
            }
            let text_scale_section = matches!(section, DISPLAY | ACCESSIBILITY);
            let scale_section = text_scale_section || section == INTERFACE;
            // The existing Back action gives focus to the rail. That retires a
            // preview as does leaving Settings, changing section or losing focus.
            let in_body = display::scale_preview_in_body(bp);
            let legacy = f.app.prefs.bigpicture_scale;
            let saved_view = bp.settings.loaded_view_scale_multiplier(legacy);
            let saved_preference = bp.settings.cached_view_scale_preference(legacy);
            let saved_accessibility = bp.settings.ensure_accessibility_loaded();
            let saved_text = saved_accessibility.ui_text_scale_pct;
            let saved_high_contrast = saved_accessibility.high_contrast;
            let explicit_saved = saved_accessibility.ui_view_scale.and(saved_preference);
            let current_root = (steam_skin && steam_launcher).then(|| {
                use crate::bigpicture::steam_ui::chrome;
                // These pages decide their own text density. Read the same-pass
                // committed ROOT geometry without the unrelated stock-text
                // projection used by other body/menu consumers.
                if text_scale_section {
                    chrome::root_launcher_glass_scale(ctx)
                } else {
                    chrome::root_launcher_geometry_scale(ctx)
                }
            }).flatten();
            let committed_manual = settings_manual_root(section, explicit_saved, current_root);
            let use_view_layout = settings_uses_view_layout(section, explicit_saved, current_root);
            let draft = display::refresh_scale_preview(ctx, section, bp.page_focus_epoch,
                steam_skin && scale_section && in_body && matches!(bp.page(), Page::Settings)
                    && crate::bigpicture::handoff::focused(ctx));
            let preview = draft.filter(|p| (text_scale_section || p.text().is_none())
                && p.matches_saved(saved_text, saved_preference));
            if draft.is_some() && preview.is_none() {
                display::refresh_scale_preview(ctx, section, bp.page_focus_epoch, false);
            }
            let text_preview = preview.and_then(|draft| draft.text()).map(|(_, next)| next);
            super::settings_paint::publish_settings_text_preview(ctx, text_preview);
            let user_view = preview.and_then(|draft| draft.view())
                .map_or(saved_view, |(_, next)| next.effective_multiplier());
            // Recompute from the actual persisted V or matching draft. On a
            // cold open the incoming frame may already reflect persisted V
            // while legacy Prefs still says 100%; equality with that legacy
            // value is therefore never a shortcut to reusing frame geometry.
            let s = settings_layout_from_view(s, use_view_layout.then_some(user_view),
                |view| bp.compute_scale(ctx, screen, view));
            // A text draft is not a pending change to the committed V mode.
            // A view draft cannot present itself as a committed manual ROOT.
            let manual_root = committed_manual && preview.and_then(|draft| draft.view()).is_none();
            let reference_accessible = if let Some(shown_text) = text_preview {
                // Only the matching draft above can override the saved text
                // gate, and only for this page with a current ROOT witness.
                current_root.is_some() && shown_text == 100 && !saved_high_contrast
                    && !ctx.data(|d| d.get_temp::<bool>(
                        Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false))
            } else {
                settings_reference_accessible(bp, ui)
            };
            let standard = steam_skin && steam_launcher && reference_accessible
                && settings_reference_scale_eligible(section, user_view, committed_manual);
            let reference = gap1a::Reference::detect(
                screen, f.view, s, ppp, standard && bp.is_steam_skin(), || true);
            // The native Steam launcher shell owns its scale even when an
            // optional page-body reference is not available on this frame.
            let rail_bias = steam_settings_reference_scale(1.0);
            // Picture scale is not the CSS ruler. Only the committed Auto mode can
            // borrow this pass's ROOT ruler, never a requested view or its restore value.
            // An Auto ruler at its one-physical-pixel floor is not evidence to
            // enlarge a compact view. Covered/partial views and Manual retain their fallback.
            let ordinary_auto_rail = current_root.is_some() && explicit_saved.is_some_and(|mode| mode.is_auto())
                    && section <= STORE_SETTINGS
                    && reference.is_some() && listed_dropdown_root(bp)
                    && !bp.settings.steam_theme_nav.is_open() && bp.settings.controller_hub.is_none()
                    && bp.settings.gap18_advanced_parent.is_none() && !settings_dropdown_open(bp)
                    && !settings_dropdown_closed_this_frame(bp, ctx)
                    && ui.is_enabled() && ui.is_visible() && ui.clip_rect().contains_rect(f.view)
                    && screen.contains_rect(f.view) && f.view.x_range() == screen.x_range()
                    && draft.is_none_or(|_| text_preview.is_some());
            let auto_root = current_root.filter(|&rail| rail > ppp.recip() && ordinary_auto_rail);
            let shell = (standard && !manual_root).then(|| super::settings_paint::launcher_shell_metrics(
                screen, f.view, auto_root.map_or(s, |rail| rail / rail_bias), ppp, user_view,
                rail_bias)).flatten();
            let frame_scale = s;
            let s = shell.map_or(s, |m| m.page_scale);
            let mut mixed_section = false;
            let body_view = shell.map_or(f.view, |m| {
                super::settings_paint::calibrated_launcher_view_for_root(
                    screen, f.view, frame_scale, m.rail_scale, current_root)
            });
            let left = body_view.left() + f.pad;
            let top = body_view.top() + 8.0 * s - 88.0 * s * bp.bar_hide;
            let p = ui.painter().clone();
            let steam_layout = steam_skin.then(|| {
                let mut layout = steam_settings_paint_layout(
                    body_view, s, steam_launcher, shell.map(|m| m.rail_scale),
                );
                if let Some(m) = shell {
                    // Align calibrated 1.42× launcher rail & right pane directly to the
                    // painted 40 CSS px top bar / 41.5 CSS px footer (`settings.{system,internet}.default`).
                    layout.list = layout.rail;
                    layout.header_top = body_view.top() + super::settings_paint::CALIBRATED_HEADER_TOP_CSS * m.rail_scale;
                    layout.rows_top = body_view.top() + super::settings_paint::CALIBRATED_ROWS_TOP_CSS * m.rail_scale;
                }
                layout
            });
            let first_rail_trace = steam_launcher && steam_layout.is_some()
                && super::settings_paint::claim_first_launcher_rail_trace(screen, body_view, ppp);
            if steam_launcher && let Some(layout) = steam_layout
                && (first_rail_trace || super::settings_paint::launcher_rail_trace_enabled())
            {
                let (high_contrast, text_scale_pct) = {
                    let cfg = bp.settings.ensure_accessibility_loaded();
                    (cfg.high_contrast, cfg.ui_text_scale_pct)
                };
                let decky_high_contrast = ui.ctx().data(|d| d.get_temp::<bool>(
                    Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
                let (native_qam, launcher_material) = bp.tb0c_qam_gate_snapshot(ui.ctx(), decky_high_contrast);
                let fps_high_contrast = f.app.prefs.fps_high_contrast;
                let calibrated = shell.is_some();
                let row_height = layout.rail_row_height(ppp);
                let sample = super::settings_paint::LauncherRailTrace {
                    screen, view: body_view, ppp, egui_zoom: ui.ctx().zoom_factor(),
                    user_scale: f.app.prefs.bigpicture_scale, frame_scale, page_scale: s,
                    high_contrast, text_scale_pct, decky_high_contrast, fps_high_contrast,
                    native_qam, launcher_material,
                    standard, calibrated, system_selected: bp.settings.section == SYSTEM,
                    rail_scale: layout.rail_scale, rail: layout.rail, row_height,
                };
                if first_rail_trace {
                    tracing::info!(frame = ui.ctx().cumulative_frame_nr(), scope = "settings",
                        standard, acc_high_contrast = high_contrast, ui_text_scale_pct = text_scale_pct,
                        fps_high_contrast, native_qam, launcher_material,
                        rail_right_px = (sample.rail.right() - sample.screen.left()) * sample.ppp,
                        view_settled = sample.view_settled(),
                        qam_eligibility_only = true, "tb0c_launcher_gates");
                }
                if super::settings_paint::claim_launcher_rail_trace(sample) {
                    // Keep motion evidence without labeling it as settled geometry.
                    let event = if sample.view_settled() {
                        "settings_launcher_rail_geometry"
                    } else {
                        "settings_launcher_rail_motion"
                    };
                    tracing::info!(
                        frame = ui.ctx().cumulative_frame_nr(),
                        screen = ?sample.screen, view = ?sample.view, ppp = sample.ppp,
                        egui_zoom = sample.egui_zoom, user_scale = sample.user_scale,
                        frame_scale = sample.frame_scale, page_scale = sample.page_scale,
                        high_contrast = sample.high_contrast, text_scale_pct = sample.text_scale_pct,
                        decky_high_contrast = sample.decky_high_contrast, fps_high_contrast = sample.fps_high_contrast,
                        native_qam = sample.native_qam, launcher_material = sample.launcher_material,
                        standard = sample.standard,
                        calibrated = sample.calibrated, system_selected = sample.system_selected,
                        rail_scale = sample.rail_scale, rail = ?sample.rail,
                        rail_right_px = (sample.rail.right() - sample.screen.left()) * sample.ppp,
                        rail_width_px = sample.rail.width() * sample.ppp,
                        view_settled = sample.view_settled(),
                        reference_frame_candidate = sample.reference_frame_candidate(),
                        row_height_px = sample.row_height * sample.ppp,
                        "{event}"
                    );
                }
            }
            let mut footer_backdrop_columns: Option<(Rect, Rect)> = None;
            let body_top = if let Some(layout) = steam_layout {
                if steam_launcher {
                    let high_contrast = !standard && {
                        let cfg = bp.settings.ensure_accessibility_loaded();
                        cfg.high_contrast || ui.ctx().data(|d| {
                            d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
                        })
                    };
                    let top_bar_policy = super::settings_paint::SettingsTopBarPolicy::for_surface(
                        steam_launcher,
                        high_contrast,
                        settings_dropdown_open(bp),
                    );
                    if top_bar_policy.transparent_backdrop {
                        super::settings_paint::paint_header_backdrop(&p, screen, layout.rail, layout.pane);
                        footer_backdrop_columns = Some((layout.rail, layout.pane));
                        bp.set_header_bg_opacity(0.0);
                    }
                }
                paint_steam_settings_columns(&p, layout);
                layout.list.top()
            } else {
                p.text(pos2(left, top), Align2::LEFT_TOP, t!("Settings"), w::font_bold(38.0 * s), f.t.text);
                top + 68.0 * s
            };

            let background_covered = settings_background_covered(
                ui.is_enabled(), bp.pin_modal_open(), bp.is_lock_screen_active());
            // Normally the root has already disabled the content. Keep this
            // local background paint inert if a cover is present independently.
            if background_covered && ui.is_enabled() {
                ui.disable();
            }
            if let Some(reference) = reference && gap3::show(bp, ui, f, reference) {
                if let Some((rail, pane)) = footer_backdrop_columns {
                    super::settings_paint::paint_footer_backdrop(&p, screen, rail, pane);
                }
                return f.view.height();
            }
            // These return projections must also wait for an uncovered body.
            if reference.is_none() && !background_covered {
                gap3::restore_legacy_focus(bp);
                gap18_inventory::restore_flat(bp);
            }
            let restoring_color_focus = !background_covered && steam_skin
                && super::readout::apply_display_color_transition(bp);
            let recording_hotkey_transition = bp.settings.recording_hotkey_route.is_some_and(|route|
                matches!(route.stage, RecordingHotkeyStage::Reveal | RecordingHotkeyStage::ReturnReveal));
            let semantic_rows = gap1a::has_semantic_rows(steam_skin, steam_launcher);
            let list = SettingsPageLayout::active_sections(bp, semantic_rows, steam_skin);
            let cur = bp.focus.current;
            // begin() has already taken its geometric step. Use the registered
            // pre-step item, not a tentative top-bar/same-column neighbour.
            let source = if restoring_color_focus || recording_hotkey_transition { None }
                else { bp.focus.direction_source().map(|(id, _)| id) };
            let is_nav = |id: Option<Id>| (0..list.len()).any(|i| id == Some(nav_id(i)));
            let is_tab = |id: Option<Id>| crate::bigpicture::TABS.iter().any(|tab| id == Some(crate::bigpicture::tab_id(*tab)));
            let dir = if restoring_color_focus || recording_hotkey_transition { None } else { bp.focus.last_dir };
            let skin_overlay = background_covered
                || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ui.ctx())
                || quick_chat::is_editing(bp,ctx) || quick_chat_host::fenced(ctx)
                || (section == OVERLAY && crate::bigpicture::input::menu_chords::modal_fenced(ctx));

            let root_owns_input = steam_skin && !skin_overlay
                && !bp.settings.steam_theme_nav.is_open() && bp.settings.controller_hub.is_none()
                && bp.settings.gap18_advanced_parent.is_none() && !controller_calibration_active(bp);
            let was = if root_owns_input { source.or(bp.settings.last_focus) } else { bp.settings.last_focus };
            let from_row = was.is_some() && !is_nav(was) && !is_tab(was)
                && !(root_owns_input && was.is_some_and(crate::bigpicture::is_bar_id));
            let storage_tab_has_left = bp.settings.section == STORAGE
                && source.and_then(|id| bp.settings.storage_volume_tab_ids.iter().position(|item| *item == id))
                    .is_some_and(|i| i > 0);
            let radio_move=if root_owns_input && steam_launcher && section==FRIENDS_CHAT && bp.settings.root_rendered {
                was.zip(dir).and_then(|(id,d)|super::chat_font_radio_neighbor(&bp.settings.root_row_ids,id,d))
            } else { None };
            let keyboard_preview_move = if root_owns_input && steam_launcher && section == KEYBOARD {
                keyboard_preview::neighbor(&bp.settings.root_row_ids, was, dir)
            } else { None };
            let column_move = SettingsPageLayout::settings_column_move(dir, was, is_nav(was), &bp.settings.root_row_ids,
                storage_tab_has_left || radio_move.is_some() || keyboard_preview_move.is_some()
                    || was.is_some_and(|id| bp.settings.choice_can_step_left.contains(&id)), root_owns_input);

            // Only the active System launcher root owns a single ordered
            // column across its visual headings. Start with the last actual
            // rendered list; recheck against this pass below before reveal.
            let system_vertical = if root_owns_input && steam_launcher && section == SYSTEM
                && bp.settings.root_rendered {
                source.zip(dir).and_then(|(id, direction)| {
                    let index = bp.settings.root_row_ids.iter().position(|row| *row == id)?;
                    let target = system::system_vertical_row(&bp.settings.root_row_ids, id, direction, None)?;
                    Some((id, direction, index, target))
                })
            } else { None };

            // Intercept Left/Right on Choice rows so D-pad adjusts values directly instead of leaving rows.
            bp.settings.pending_step = None;
            let mut handled_choice_dir = false;
            if let Some(next)=radio_move.or(keyboard_preview_move) {
                // Horizontal navigation selects a focus target, not a value.
                // The same mixed edge cannot confirm the newly focused choice.
                bp.focus.take_press();
                bp.focus.redirect_direction(next);
                handled_choice_dir=true;
            } else if let (Some(was_id), Some(d @ (Dir::Left | Dir::Right))) = (was, dir)
                && !skin_overlay && from_row
                && bp.settings.choice_ids.contains(&was_id)
            {
                if d == Dir::Right {
                    bp.focus.current = Some(was_id);
                    bp.settings.pending_step = Some((was_id, 1));
                    handled_choice_dir = true;
                } else if d == Dir::Left && bp.settings.choice_can_step_left.contains(&was_id) {
                    bp.focus.current = Some(was_id);
                    bp.settings.pending_step = Some((was_id, -1));
                    handled_choice_dir = true;
                }
            }

            if let Some((_, _, _, target)) = system_vertical {
                // Direction wins over a mixed stale confirmation. A heading
                // cannot acquire focus or dispatch an update action.
                bp.focus.take_press();
                if bp.focus.current != Some(target) { bp.focus.redirect_direction(target); }
            } else if column_move == SettingsColumnMove::ReturnToRail {
                focus_current_section_rail(bp);
            } else if column_move == SettingsColumnMove::EnterRows {
                // Keep the actual source category selected until the current body has
                // registered a real first row (including rows initially offscreen).
                if let Some(id) = was { bp.focus.redirect_direction(id); }
            } else if !skin_overlay && !handled_choice_dir {
                if bp.focus.moved && is_nav(cur) && from_row {
                    bp.focus.current = if dir == Some(Dir::Left) { Some(nav_id(bp.settings.section)) } else { was };
                }
                // The columns aren't the same height: nothing may be right beside you.
                if !bp.focus.moved && dir == Some(Dir::Left) && from_row && cur == was {
                    bp.focus.current = Some(nav_id(bp.settings.section));
                }
            }
            let into_rows = column_move == SettingsColumnMove::EnterRows
                || (!root_owns_input && !skin_overlay && !handled_choice_dir && dir == Some(Dir::Right)
                    && is_nav(was) && !is_tab(cur) && (bp.focus.moved || cur == was));
            // A lock may have cleared current while the underlying visit
            // still owns its last visible row. Do not replace that return hint.
            bp.settings.last_focus = settings_background_last_focus(
                background_covered, bp.focus.current, bp.settings.last_focus);

            let reduced_motion = f.app.prefs.bigpicture_instant_menus;

            let native_root_right = steam_skin && steam_launcher && root_owns_input
                && column_move == SettingsColumnMove::EnterRows;
            let (x, width, enter_rows, right_admitted) =
                gap1a::rail::draw(bp, ui, f, steam_layout, body_top, &list, semantic_rows, skin_overlay,
                    root_owns_input && steam_launcher, root_owns_input && ordinary_auto_rail, if native_root_right { was } else { None });
            let into_rows = into_rows && (!native_root_right || right_admitted);

            quick_chat::prepare(bp,f,ctx);
            // Read section *after* processing the rail hit, so drawing and input agree on the same frame.
            if bp.settings.section != section {
                // Section changes revoke the old policy visit before any new
                // Settings row can be picked, even in the mixed rail frame.
                if section==FRIENDS_CHAT || bp.settings.section==FRIENDS_CHAT {
                    bp.settings.retire_chat_filter_visit();
                }
                retire_saver_power_on_section_change(bp);
                let ctx = ui.ctx();
                mixed_section = true;
                display::refresh_scale_preview(ctx, bp.settings.section, bp.page_focus_epoch, false);
                super::settings_paint::publish_settings_text_preview(ctx, None);
                // This frame's reference is still the originating section's
                // witness; mixed-section input is fenced below. Always paint
                // the new section in a fresh frame before accepting actions.
                ctx.request_repaint();
            }
            let body_control_scale = steam_settings_control_scale(s, steam_skin && steam_launcher);
            let css_physical = body_control_scale * ppp;
            display::record_settings_page_scale(ctx, Some((s, (!mixed_section).then_some(css_physical))));
            let (calibrated_body, primary_columns, body_reference) = settings_body_policy(
                shell.is_some(), manual_root, reference, body_control_scale);
            let color_readout = steam_skin && super::readout::display_color_open(bp);
            let gap_group = gap1a::Group::for_section(bp.settings.section).filter(|_| semantic_rows);
            let gap7_screen = reference.is_some() && bp.settings.section == LIBRARY;
            let gap8_downloads = reference.is_some() && bp.settings.section == DOWNLOADS;
            let order_downloads = bp.settings.section == DOWNLOADS
                && crate::bigpicture::gap8::order_downloads(steam_skin && steam_launcher, client::STANDALONE_ARM, reference.is_some());
            let download_unit = crate::bigpicture::gap8::download_flow_unit(order_downloads, body_reference.map(|r| r.unit), s,
                || settings_reference_accessible(bp, ui));
            let gap19_security = reference.is_some() && bp.settings.section == SECURITY;
            let gap1b_cards = reference.is_some() && gap1a::gap1b_cards(bp.settings.section);
            let gap_style = body_reference.filter(|_| gap_group.is_some() || gap7_screen || gap8_downloads || gap19_security || gap1b_cards);
            // Calibrated 1.42× launcher keeps all 21+ categories aligned on the single
            // 2.8vw column (`x=438..1866` @ 1080p) instead of legacy 1.90× `x=510` offsets.
            let (x, width) = if primary_columns {
                (x, width)
            } else {
                gap_style.zip(steam_layout).map_or((x, width),
                    |(style, layout)| style.columns(f.view, layout.pane))
            };
            // Reference eligibility also owns the already shipped System
            // package grouping and clock insertion. Manual layout may bypass
            // its stock-size cap, not those real rows or their actions.
            let gap2_system = steam_skin && steam_launcher && bp.settings.section == SYSTEM
                && (reference.is_some() || (settings_uses_view_layout(SYSTEM, explicit_saved, current_root)
                    && settings_reference_accessible(bp, ui)));
            let scroll_shell_heading = gap2_system || download_unit.is_some()
                || (steam_skin && steam_launcher && !bp.settings.steam_theme_nav.is_open()
                    && gap1a::heading_scrolls(bp.settings.section));
            let header_scrolls = scroll_shell_heading || (gap_style.is_some() && gap1a::heading_scrolls(bp.settings.section));
            // The rows on the right, scrolling on their own with semantic IDs & clipped focus ring.
            let rows_top = if let Some(layout) = steam_layout {
                let (header_rect, title_scale) = if let Some(m) = shell {
                    (
                        Rect::from_min_size(
                            // Align the calibrated Chromium line-box ink without
                            // moving the title/row ruler, divider or first focus target.
                            pos2(layout.content_x, layout.header_top - 2.5 * m.rail_scale),
                            vec2(layout.content_w, super::settings_paint::CALIBRATED_HEADER_HEIGHT_CSS * m.rail_scale),
                        ),
                        m.rail_scale,
                    )
                } else {
                    steam_settings_heading_geometry(layout, s, steam_launcher)
                };
                #[cfg(test)]
                if ctx.data(|d| d.get_temp::<bool>(super::scale_fixture_probe()).unwrap_or(false)) {
                    ctx.data_mut(|d| d.insert_temp(super::scale_fixture_probe().with("ruler"),
                        (body_view, layout.rail, header_rect, shell.is_some(), manual_root)));
                }

                let active_title = match bp.settings.section {
                    APPEARANCE if bp.settings.steam_theme_nav.is_open() => t!("Themes"),
                    CONTROLLER if bp.settings.controller_hub.is_some() => hub_title(bp.settings.controller_hub.as_ref().unwrap().pane),
                    CONTROLLER if controller_calibration_active(bp) => panel_title(current_controller_panel(bp).unwrap()),
                    CONTROLLER if bp.settings.gap18_advanced_parent.is_some() => gap18_inventory::title(),
                    DISPLAY if color_readout => t!("Display colors"),
                    OVERLAY => t!("In Game"),
                    SECURITY if gap19_security => t!("Security|gap19-title"),
                    APPEARANCE => t!("Customization"),
                    i => list.get(i).map(|(_, l)| *l).unwrap_or(""),
                };
                if let Some(style) = gap_style.filter(|_| !primary_columns) {
                    let pane = Rect::from_min_max(pos2(x, body_view.top()), pos2(x + width, body_view.bottom()));
                    let pos = bp.scroller("rows").pos;
                    style.heading(&p, pane, active_title, bp.settings.section, pos)
                } else {
                    if header_scrolls {
                        // Scroll the heading and rows in the same coordinates. Do not paint into the top bar.
                        let offset = bp.scroller("rows").pos;
                        let clip = Rect::from_min_max(pos2(x, body_view.top()), pos2(x + width, body_view.bottom()));
                        steam_skin_settings::paint_settings_page_title(&p.with_clip_rect(p.clip_rect().intersect(clip)),
                            header_rect.translate(vec2(0.0, -offset)), active_title, title_scale);
                    } else {
                        steam_skin_settings::paint_settings_page_title(&p, header_rect, active_title, title_scale);
                    }
                    layout.rows_top
                }
            } else {
                body_top
            };
            let display_pane = steam_skin && steam_launcher && bp.settings.section == DISPLAY;
            let area = if display_pane {
                // Deep Display scrolls the title with its fields. Keep the bounded
                // pane shared by registration, clipped painting and reveal.
                let viewport_top = if header_scrolls { body_view.top() } else { rows_top };
                steam_skin_settings::display_rows_viewport(body_view, x, width, viewport_top, s)
            } else {
                Rect::from_min_max(
                    pos2(x - 12.0 * s, if header_scrolls { body_view.top() } else { rows_top - 8.0 * s }),
                    pos2(x + width + 12.0 * s, if calibrated_body { body_view.bottom() } else { body_view.bottom() - 6.0 * s }),
                )
            };
            let gap2 = gap2_system || (steam_skin && steam_launcher && bp.settings.section == CONTROLLER
                && reference.is_some());
            // Never execute the ordinary Display builder (dock/panel probes and
            // actionable edits) while the read-only color view owns the pane.
            let mut list_rows = if color_readout {
                super::readout::display_color_view(&bp.settings)
            } else {
                let mut root = rows(bp, f, ui.ctx(), steam_skin, gap2_system);
                if display_pane {
                    if let Some(target) = super::project_display_view_slider(&mut root, bp.focus.current.or(bp.settings.last_focus)) {
                        // Expiry, Back and Cancel may have just restored a now-hidden owner.
                        bp.focus.take_press();
                        bp.focus.redirect_direction(target);
                        bp.settings.last_focus = Some(target);
                        bp.settings.last_row_index = None;
                        bp.settings.rows_paused = None;
                        bp.settings.pending_step = None;
                    }
                    gap4_display_order(&mut root);
                    super::group_launcher_display_image_scale(&mut root);
                }
                root
            };
            let security_more_id = Id::unique("bp-w201-security-local-options");
            let security_more_open = gap19_security && ui.ctx().data(|d| d.get_temp::<bool>(security_more_id).unwrap_or(false));
            let security_grouped = gap19_security && security::project(&mut list_rows, security_more_open, w201_security_role);
            let list_rows = SettingsPageLayout::adapt_category_rows(bp, f, ui, list_rows, gap7_screen, gap2, steam_skin, reference);
            let mut list_rows = if color_readout { list_rows }
                else { Self::settings_rows_for_skin(bp, list_rows, steam_skin) };
            if order_downloads {
                list_rows.sort_by_key(|r| crate::bigpicture::gap8::download_rank(gap8_download_key(r)));
            }
            let list_rows = if let Some(group) = gap_group {
                group.project(list_rows, group.is_closed(bp.settings.gap1a_fold_toggled[group as usize]))
            } else { list_rows };
            let controller_inventory = steam_skin && controller_calibration_scope(bp) && !controller_calibration_active(bp)
                && bp.settings.controller_hub.is_none();
            let gap18_inventory = reference.is_some() && controller_inventory && bp.settings.input_test.is_none();
            let gap18_advanced = gap18_inventory && bp.settings.gap18_advanced_parent.is_some();
            let list_rows = if gap18_inventory { gap18_inventory::project(list_rows, gap18_advanced) } else { list_rows };
            let hotkey_route = if steam_skin && steam_launcher && !mixed_section && !skin_overlay {
                super::in_game::select_recording_hotkey_route(bp, f, ctx, &list_rows)
            } else { None };
            let hotkey_route_block = recording_hotkey_transition || hotkey_route.is_some();
            // A prior queue app can survive reordered rows and both renderer
            // layouts, but a removed or different-login app cannot transfer
            // its old directional/confirm edge to a replacement.
            let mut queue_focus_retargeted = false;
            if bp.settings.section == DOWNLOADS && steam_skin && steam_launcher
                && !mixed_section && !skin_overlay
            {
                let next = list_rows.iter().filter_map(|row| match row {
                    Row::DownloadReadout { identity, .. } => Some(identity.focus_id()),
                    _ => None,
                }).collect::<Vec<_>>();
                let prior = &bp.settings.download_readout_rows;
                let current = bp.focus.current;
                let in_body = current.is_some_and(|id| !is_nav(Some(id)) && !is_tab(Some(id))
                    && !crate::bigpicture::is_bar_id(id));
                let selected = was.filter(|id| prior.contains(id)).or(current);
                if column_move == SettingsColumnMove::Stay && in_body
                    && let Some(target) = super::download_readout_correction(prior, &next, selected)
                {
                    queue_focus_retargeted = true;
                    bp.focus.take_press();
                    bp.settings.last_row_index = None;
                    bp.settings.rows_paused = None;
                    bp.settings.pending_step = None;
                    if let Some(id) = target {
                        bp.focus.redirect_direction(id);
                        bp.settings.last_focus = Some(id);
                    } else {
                        focus_current_section_rail(bp);
                    }
                }
                bp.settings.download_readout_rows = next;
            } else if bp.settings.section != DOWNLOADS || !steam_skin || !steam_launcher {
                bp.settings.download_readout_rows.clear();
            }
            // The preview cover left the real Settings body untouched. On
            // its first actual return, bind the exact opener or a current
            // explicit Retry/rail, never the vanished movie's old index.
            let mut movie_return_block = false;
            if let Some(ticket) = super::take_startup_movie_return(ctx)
                && bp.settings.section == APPEARANCE && !mixed_section && !skin_overlay
                && !bp.settings.steam_theme_nav.is_open() && column_move == SettingsColumnMove::Stay
            {
                let state = &f.app.state;
                let scope = (!f.app.demo && !f.app.exiting
                    && state.account != "demo" && state.steam_id != 0 && state.launch_epoch != 0
                    && state.phase == client::state::Phase::LoggedIn)
                    .then_some((state.steam_id, state.launch_epoch, bp.page_focus_epoch, bp.page_since.to_bits()));
                if let Some(target) = super::startup_movie_return_target(ticket, scope,
                    bp.focus.current, was, dir.is_some(), &list_rows)
                {
                    movie_return_block = true;
                    bp.focus.take_press();
                    bp.focus.retire_drawer_pointer_for_repaint();
                    bp.settings.pending_step = None;
                    bp.settings.last_row_index = None;
                    if let Some(id) = target {
                        if bp.focus.current != Some(id) { bp.focus.redirect_direction(id); }
                        bp.settings.last_focus = Some(id);
                        bp.settings.rows_paused = None;
                    } else {
                        focus_current_section_rail(bp);
                    }
                    ctx.request_repaint();
                }
            }
            // Compare the current projection to the prior *rendered* movie
            // cache roster, before the generic index fallback or dispatch.
            // Do not consume or change the existing preview-return ticket.
            let movie_focus_key = Id::unique(("w53-movie-cache-focus", ctx.viewport_id()));
            let mut movie_focus_next = None;
            let mut movie_cache_block = false;
            let mut movie_cache_target = None;
            if steam_skin && steam_launcher && bp.settings.section == APPEARANCE
                && root_owns_input && !mixed_section && !skin_overlay
                && !bp.settings.steam_theme_nav.is_open() && matches!(bp.page(), Page::Settings)
                && ui.is_enabled() && crate::bigpicture::handoff::focused(ctx)
                && !movie_return_block
            {
                let state = &f.app.state;
                let scope = (!f.app.demo && !f.app.exiting && !bp.in_game()
                    && state.account != "demo" && state.steam_id != 0 && state.launch_epoch != 0
                    && state.phase == client::state::Phase::LoggedIn)
                    .then_some((state.steam_id, state.launch_epoch, bp.page_focus_epoch, bp.page_since.to_bits()));
                let previous = ctx.data(|d| d.get_temp::<super::MovieFocusVisit>(movie_focus_key));
                let frame = ctx.cumulative_frame_nr();
                let rows = super::movie_focus_rows(&list_rows);
                let (down, released) = ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_released()));
                let (next, blocked, changed) = super::movie_focus_visit(previous.as_ref(), scope, frame, rows, down, released);
                movie_cache_block = blocked;
                if changed && column_move == SettingsColumnMove::Stay {
                    movie_cache_target = previous.as_ref().and_then(|old|
                        super::movie_cache_target(old, scope, frame, &next.rows, was.or(bp.focus.current)));
                }
                if movie_cache_block {
                    bp.focus.take_press();
                    bp.focus.retire_drawer_pointer_for_repaint();
                    bp.settings.pending_step = None;
                    if let Some(target) = movie_cache_target {
                        super::apply_movie_cache_focus(bp,target);
                    }
                    if !down { ctx.request_repaint(); }
                }
                movie_focus_next = Some(next);
            } else if bp.settings.section != APPEARANCE || !steam_skin || !steam_launcher {
                ctx.data_mut(|d| d.remove::<super::MovieFocusVisit>(movie_focus_key));
            }
            // Resolve the projected Controller roster before stale previous
            // geometry or a cached row index can admit a same-frame action.
            let mut controller_focus=None;
            let mut controller_retargeted=false;
            let mut controller_block_input=false;
            if steam_skin && bp.settings.section==CONTROLLER && matches!(bp.page(),Page::Settings)
                && !mixed_section && !skin_overlay && ui.is_enabled()
                && crate::bigpicture::handoff::focused(ctx)
            {
                let key=Id::unique(("w42-controller-focus-roster",ctx.viewport_id()));
                let route=bp.settings.controller_hub.as_ref()
                    .or_else(|| bp.settings.controller_calibration_parent.as_ref()
                        .and_then(|parent| parent.return_hub.as_ref()))
                    .and_then(|hub| hub.device.as_ref())
                    .map(|device| controller_calibration_row_id(&device.row_key()));
                let scope=(bp.page_focus_epoch,bp.page_since.to_bits(),f.app.state.launch_epoch,route);
                let mut projected=super::ControllerFocusRows::from_rows(&list_rows);
                // No new device probe: use the snapshot already produced by
                // this route, and the existing Detail owner's generation lookup.
                if let Some((_,snapshot))=bp.settings.controller_cache.as_ref() {
                    for pad in &snapshot.controllers {
                        let Some(instance)=pad_details::ControllerInstance::current(&snapshot.controllers,pad) else { continue; };
                        let card=controller_calibration_row_id(&instance.row_key());
                        let test=controller_calibration_row_id(&pad_details::controller_test_row_key(pad));
                        let generation=client::ActionSetSummary::input_action_device_generation(&pad.id);
                        for id in [card,test] {
                            if projected.contains(id) || route==Some(id) {
                                projected.generation.push((id,generation));
                            }
                        }
                    }
                }
                let prior=ctx.data(|d|d.get_temp::<super::ControllerFocusVisit>(key));
                let previous_route=prior.as_ref().map(|p|p.scope.3);
                let stale_source=source.filter(|id| prior.as_ref().is_some_and(|p|p.rows.contains(*id)));
                let (pointer_down,pointer_released)=ui.input(|i|(i.pointer.primary_down(),i.pointer.primary_released()));
                let (visit,blocked,retired)=super::controller_focus_visit(prior,ctx.cumulative_frame_nr(),
                    scope,projected,pointer_down,pointer_released);
                controller_block_input=blocked;
                if blocked {
                    bp.focus.take_press();
                    bp.settings.pending_step=None;
                    // Explicit Details/Test B return marker is owner-validated.
                    // Otherwise discard old direction and keep only exact IDs.
                    let current=bp.focus.current;
                    let marked=current.is_some() && bp.settings.rows_paused==current;
                    let body=current.is_some_and(|id| !is_nav(Some(id)) && !is_tab(Some(id))
                        && !crate::bigpicture::is_bar_id(id));
                    let source_lost=stale_source.is_some_and(|id| !visit.rows.contains(id) || retired.contains(&id));
                    let route_retired=route.is_some_and(|id| retired.contains(&id));
                    let route_changed=previous_route.is_some_and(|old|old!=route) || route_retired;
                    if body || (source_lost && !marked) {
                        let requested=if marked && !route_retired {current} else if route_changed {None}
                            else {stale_source.or(current)};
                        let ids=visit.rows.shape.iter().flatten().copied().collect::<Vec<_>>();
                        let target=super::controller_semantic_focus(requested,&ids,&visit.rows.safe,&retired);
                        if target!=current || (!marked && (source_lost || route_changed)) || route_retired {
                            controller_retargeted=true;
                            bp.settings.rows_paused=None;
                            bp.settings.last_row_index=None;
                            if let Some(target)=target {
                                bp.focus.redirect_direction(target);
                                bp.settings.last_focus=Some(target);
                            } else {
                                focus_current_section_rail(bp);
                            }
                        }
                    }
                    // A held pointer is already being drained; wake only
                    // after a neutral/release boundary rather than busy-loop.
                    if !pointer_down { ctx.request_repaint(); }
                }
                controller_focus=Some((visit.rows.safe.clone(),retired));
                ctx.data_mut(|d|d.insert_temp(key,visit));
            }
            let visible_controller_cards = if controller_inventory {
                // Count the actual rows the renderer has, not the detected total,
                // which may include devices that cannot receive a test button.
                list_rows.iter()
                    .filter(|row| matches!(row, Row::Button { act: Act::TestController(_), .. }))
                    .take(2)
                    .count()
            } else {
                0
            };
            let storage_returning = bp.settings.storage_return_expected.is_some()
                || bp.settings.storage_copy_return.is_some();
            check_storage_return_row(bp, &list_rows);
            let mut storage_focus = None;
            let mut storage_block_input = false;
            let mut storage_retargeted = false;
            if steam_skin && steam_launcher && bp.settings.section == STORAGE
                && bp.settings.storage_detail_parent.is_none() && matches!(bp.page(), Page::Settings)
            {
                let first_cards = downloads::storage_first_cards(bp, f, ctx);
                let mature_cards = downloads::storage_copy_cards(bp, f, ctx);
                let projected = storage_details::StorageRootFocusRows::from_rows(&list_rows)
                    .with_first_readouts(&list_rows, &first_cards)
                    .with_current_layout(&mature_cards, area.intersect(ui.clip_rect()), x, width,
                        rows_top, s, body_control_scale, super::settings_paint::settings_text_scale_pct(ctx),
                        header_scrolls, ppp);
                if root_owns_input && !mixed_section && !skin_overlay && ui.is_enabled()
                    && crate::bigpicture::handoff::focused(ctx)
                {
                    let scope = storage_details::StorageRootFocusScope {
                        visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(),
                        owner: crate::offline_ui::session_owner(&f.app.state),
                        login: f.app.state.launch_epoch,
                        connection: f.app.state.connection_attempt, viewport: ctx.viewport_id(),
                    };
                    let restored = downloads::restore_storage_copy_anchor(bp, f, ctx, &projected, &list_rows);
                    let key = storage_details::StorageRootFocusVisit::key(ctx);
                    let prior = ctx.data(|d| d.get_temp::<storage_details::StorageRootFocusVisit>(key));
                    let frame = ctx.cumulative_frame_nr();
                    let (down, edge) = ui.input(|i| (i.pointer.primary_down(),
                        i.pointer.primary_pressed() || i.pointer.primary_released()));
                    let scroll_pos = bp.scroller("rows").pos;
                    // A one-shot return is a new boundary even if the old
                    // root geometry survived on a warm scan. Quarantine the
                    // same contact through release before enabling new rows.
                    let (next, blocked, changed) = storage_details::StorageRootFocusVisit::advance_at_scroll(
                        if restored { None } else { prior.as_ref() }, frame, scope, projected.clone(), scroll_pos, down, edge);
                    storage_retargeted = restored;
                    storage_block_input = blocked;
                    if blocked {
                        // The previous geometry may already have taken a tentative direction
                        // step; never let its confirm, held pointer, release or wheel reach
                        // a newly bound copy. Keep a genuine Back/return marker intact.
                        bp.focus.take_press();
                        bp.focus.suppress_drawer_pointer();
                        bp.settings.pending_step = None;
                        if changed {
                            bp.settings.last_row_index = None;
                            bp.settings.rows_paused = None;
                            let mount_changed = prior.as_ref().is_some_and(|old|
                                old.scope != scope || (old.rows.selected.is_some()
                                    && !projected.same_selected_mount(&old.rows)));
                            if mount_changed && !storage_returning {
                                let scroll = bp.scroller("rows");
                                scroll.pos = 0.0;
                                scroll.target = 0.0;
                            }
                            let current = bp.focus.current;
                            let old = prior.as_ref().and_then(|p| p.prior_rows(scope, frame));
                            let previous_body = source.or(bp.settings.last_focus)
                                .filter(|id| old.is_some_and(|p| p.contains(*id)));
                            let in_body = current.is_some_and(|id| !is_nav(Some(id))
                                && !is_tab(Some(id)) && !crate::bigpicture::is_bar_id(id));
                            if !storage_returning && (in_body || (previous_body.is_some()
                                && column_move == SettingsColumnMove::Stay))
                            {
                                let requested = if projected.selected_tab() == current {
                                    current
                                } else { previous_body.or(current) };
                                storage_retargeted = true;
                                let last_selected_retired=prior.as_ref().is_some_and(|p|
                                    p.scope==scope && p.rows.selected.is_some()) && projected.selected.is_none();
                                if let Some(id) = super::storage_root_retarget_after_change(last_selected_retired, projected.selected.is_some(),
                                    ||projected.focus_after_change(old,requested)) {
                                    bp.focus.redirect_direction(id);
                                    bp.settings.last_focus = Some(id);
                                } else {
                                    focus_current_section_rail(bp);
                                }
                            }
                        }
                        if !down { ctx.request_repaint(); }
                    }
                    if let Some(selected) = projected.selected.as_ref() {
                        bp.settings.storage_volume_view = Some(selected.clone());
                    }
                    ctx.data_mut(|d| d.insert_temp(key, next));
                }
                storage_focus = Some(projected);
            } else if bp.settings.section == STORAGE
                && bp.settings.storage_detail_parent.is_none() && matches!(bp.page(), Page::Settings)
                && root_owns_input && !mixed_section && !skin_overlay && ui.is_enabled()
                && crate::bigpicture::handoff::focused(ctx)
            {
                if downloads::restore_storage_detail_return_compat(bp, f, ctx, &list_rows) {
                    storage_block_input = true;
                    storage_retargeted = true;
                }
            }
            let painted_contents = !list_rows.is_empty() && area.intersect(ui.clip_rect()).is_positive();
            let painted_text = super::settings_paint::settings_text_scale_pct(ctx);
            // A new or unavailable appearance receipt may have retired a
            // text preview while building rows. Report what survived to paint.
            let painted_preview = preview.is_some_and(|draft| {
                draft.text().is_none_or(|(_, next)| next == painted_text
                    && display::scale_preview(ctx, section) == Some(draft))
            });
            // The rail may have changed the section after this frame's body
            // geometry and directional source were chosen. Keep the
            // destination title/content current, but discard motion and
            // cached row witnesses from the departing section.
            let body_scroll_blocked = background_covered
                || mixed_section || storage_block_input || hotkey_route_block || movie_cache_block;
            let body_direction = if body_scroll_blocked || queue_focus_retargeted || movie_return_block || hotkey_route_block {
                None
            } else {
                dir
            };
            let wheel = settings_background_wheel(ui, area, body_scroll_blocked);
            let scroll = bp.scroller("rows");
            let scrolling = wheel != 0.0 || f.stick_scroll != 0.0 || f.lt || f.rt
                || (scroll.pos - scroll.target).abs() > 0.5;
            let body_input = dropdowns::W21BodyInput {
                native: steam_skin || movie_return_block,
                active: !mixed_section && !skin_overlay && ui.is_enabled()
                    && !controller_block_input && !storage_block_input && !queue_focus_retargeted
                    && !movie_return_block && !hotkey_route_block && !movie_cache_block
                    && matches!(bp.page(), Page::Settings) && crate::bigpicture::handoff::focused(ctx),
                scrolling,
                direction: body_direction,
                clip: area.intersect(ui.clip_rect()),
                reveal: std::cell::Cell::new(None),
            };
            let resume_scope = (steam_skin && steam_launcher && bp.page() == Page::Settings
                && ctx.viewport_id() == egui::ViewportId::ROOT && bp.settings.root_rendered
                && ui.is_visible() && !mixed_section
                && !bp.settings.steam_theme_nav.is_open() && bp.settings.controller_hub.is_none()
                && bp.settings.gap18_advanced_parent.is_none() && !controller_calibration_active(bp))
                .then_some(SettingsResumeScope {
                    owner: f.app.state.steam_id, login: f.app.state.launch_epoch,
                    visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(), section: bp.settings.section,
                });
            let resume_row = bp.focus.current.filter(|id| resume_scope.is_some() && !bp.focus.by_pointer
                && bp.settings.rows_paused == Some(*id)
                && bp.settings.root_row_ids.iter().filter(|row| **row == *id).count() == 1);
            let resume_frame = ctx.cumulative_frame_nr();
            let resume_key = settings_resume_key(ctx);
            let prior_resume = ctx.data(|d| d.get_temp::<SettingsResumeCover>(resume_key));
            let resume_ticket = prior_resume
                .and_then(|ticket| ticket.live(resume_scope, resume_row, resume_frame))
                .filter(|_| root_owns_input && body_input.active && !background_covered
                    && !ctx.will_discard());
            dropdowns::begin_w21_resume_probe(ctx, resume_ticket.map(|ticket| ticket.row));
            let RenderedSettingsRows { height, first_row, mut reveal, rendered_rows, picked, picked_step } =
                SettingsRowPass {
                    area, rows_top, x, width, header_scrolls, reduced_motion,
                    steam_skin, steam_launcher, launcher_page_scale: calibrated_body.then_some(s),
                    reference: body_reference, gap_style, gap_group, gap2, gap2_system, gap7_screen, gap8_downloads, gap1b_cards,
                    gap19_security, download_unit, controller_inventory, visible_controller_cards, gap18_inventory,
                    gap18_advanced, security_grouped, security_more_open, security_more_id, skin_overlay,
                    dir: body_direction,
                }.render(bp, ui, f, list_rows, &body_input);
            let resume_observed = dropdowns::take_w21_resume_probe(ctx);
            let resume_rendered = resume_row.filter(|id| rendered_rows.iter()
                .filter(|(row, top, bottom)| *row == *id && top.is_finite() && bottom.is_finite() && bottom > top)
                .count() == 1 && rendered_rows.iter().filter(|(row, _, _)| *row == *id).count() == 1);
            if let Some(mut next) = movie_focus_next {
                // Actual rendered IDs and bounds, not the projected index.
                next.rows.retain(|row| rendered_rows.iter().any(|(id, _, _)| *id == row.id));
                if ctx.current_pass_index() == 0 && !ctx.will_discard() {
                    ctx.data_mut(|d| d.insert_temp(movie_focus_key, next));
                }
            }
            if let Some(target) = movie_cache_target {
                reveal = super::finish_movie_cache_focus(bp,target,&rendered_rows);
            }
            if steam_skin {
                bp.settings.pending_step = None;
            }
            let reveal_only = body_input.reveal.get();
            if let Some((id, target)) = reveal_only {
                let pos = bp.scroller("rows").pos;
                let origin = if header_scrolls { area.top() } else { rows_top } - pos;
                let native_scale = steam_skin && steam_launcher
                    && ["disp-auto-ui-scale", "gen-scale", "disp-acc-text-scale"].into_iter()
                    .any(|key| Self::uses_scale_reveal(section, key) && id == Id::unique(("bp-set-row", section, key)));
                let (a, b) = if native_scale && (display_pane || section == ACCESSIBILITY) {
                    Self::display_scale_reveal_span(target, area, body_input.clip, pos)
                } else {
                    None
                }.unwrap_or((target.top() - origin, target.bottom() - origin));
                reveal = Some((id, a, b));
            }
            if let Some((rail, pane)) = footer_backdrop_columns {
                super::settings_paint::paint_footer_backdrop(&p, screen, rail, pane);
            }
            if steam_skin && !mixed_section && !skin_overlay && !settings_dropdown_open(bp)
                && painted_contents && height.is_finite() && height > 0.0 && !color_readout
                && matches!(bp.page(), Page::Settings) {
                super::settings_paint::publish_settings_scale_readback(
                    ui.ctx(), Some((painted_text, s, css_physical, painted_preview)),
                );
            }
            // Keep both scroll endpoints (including in-flight inertia), row
            // IDs, paused-follow state and focus untouched under a background
            // cover, as well as on the existing picker open/dismiss frame.
            if skin_overlay || settings_dropdown_open(bp) {
                let covered = if background_covered {
                    let row = resume_rendered.filter(|row| bp.focus.current == Some(*row)
                        && bp.settings.rows_paused == Some(*row));
                    prior_resume.and_then(|prior| prior.covered(resume_scope, row, resume_frame))
                } else { None };
                store_settings_resume(ctx, covered);
                return f.view.height();
            }
            bp.settings.root_row_ids.clear();
            if mixed_section && !enter_rows {
                bp.settings.root_rendered = false;
            } else if root_owns_input {
                bp.settings.root_rendered = true;
                bp.settings.root_row_ids.extend(rendered_rows.iter().map(|(id, _, _)| *id));
            }
            if !mixed_section && let Some((source, direction, index, _)) = system_vertical {
                let target = system::system_vertical_row(
                    &bp.settings.root_row_ids, source, direction, Some(index),
                );
                if let Some((idx, bounds)) = target.and_then(|target| rendered_rows.iter()
                    .copied().enumerate().find(|(_, (id, _, _))| *id == target && bp.focus.exists(target)))
                {
                    if bp.focus.current != Some(bounds.0) {
                        bp.focus.redirect_direction(bounds.0);
                        ctx.request_repaint();
                    }
                    bp.settings.last_focus = Some(bounds.0);
                    bp.settings.last_row_index = Some(idx);
                    bp.settings.rows_paused = None;
                    reveal = Some(bounds);
                } else {
                    // Empty/ambiguous current projection: the real rail is
                    // safer than a stale/unknown row from the preceding pass.
                    focus_current_section_rail(bp);
                    bp.settings.last_focus = bp.focus.current;
                    bp.settings.last_row_index = None;
                    reveal = None;
                }
            }
            let view = if display_pane { area.height() } else { area.height() - 8.0 * s };
            if let Some((target, recording_pair)) = hotkey_route {
                reveal = rendered_rows.iter().find(|(id, _, _)| *id == target).copied();
                let next = recording_pair.then(|| rendered_rows.iter()
                    .find(|(id, _, _)| *id == super::in_game::recording_hotkey_rows()[1]).copied()).flatten();
                if reveal.is_none() || (recording_pair && next.is_none()) {
                    bp.settings.recording_hotkey_route = None;
                    focus_current_section_rail(bp);
                    reveal = None;
                } else if let (Some((id, top, bottom)), Some((_, _, next_bottom))) = (reveal, next)
                    && next_bottom - top <= view - 40.0 * s
                { reveal = Some((id, top, bottom.max(next_bottom))); }
            }
            // Keep gamepad focus inside the right pane if a conditional or theme-option row vanished.
            if !hotkey_route_block && movie_cache_target.is_none() && !mixed_section && column_move == SettingsColumnMove::Stay && from_row
                && !is_nav(bp.focus.current)
                && !is_tab(bp.focus.current)
                && !(root_owns_input && bp.focus.current.is_some_and(crate::bigpicture::is_bar_id))
                && reveal.is_none()
                && !(steam_skin && bp.settings.section==CONTROLLER && controller_focus.is_none())
                && (!rendered_rows.is_empty() || controller_focus.is_some() || storage_focus.is_some())
            {
                let ids: Vec<Id> = rendered_rows.iter().map(|(id, _, _)| *id).collect();
                let fallback=if let Some(projected)=storage_focus.as_ref() {
                    projected.rendered_focus(bp.focus.current, &ids)
                } else if let Some((safe,retired))=controller_focus.as_ref() {
                    super::controller_semantic_focus(bp.focus.current,&ids,safe,retired)
                } else {
                    Self::resolve_row_focus(bp.focus.current,&ids,bp.settings.last_row_index)
                };
                if let Some(fallback_id)=fallback
                    && let Some(idx) = rendered_rows.iter().position(|(id, _, _)| *id == fallback_id)
                {
                    if (controller_focus.is_some() || storage_focus.is_some() || display_pane)
                        && bp.focus.current!=Some(fallback_id) {
                        // A retired external row cannot carry its old press
                        // into the surviving internal/launcher scale row.
                        bp.focus.take_press();
                        bp.focus.redirect_direction(fallback_id);
                        bp.settings.rows_paused=None;
                    }
                    bp.focus.current = Some(fallback_id);
                    bp.settings.last_focus = Some(fallback_id);
                    bp.settings.last_row_index = Some(idx);
                    reveal = Some(rendered_rows[idx]);
                } else if controller_focus.is_some() || storage_focus.is_some() {
                    bp.focus.take_press();
                    focus_current_section_rail(bp);
                }
            }
            if storage_retargeted && reveal.is_none() && !bp.focus.by_pointer {
                // The same semantic card may have new actual bounds.
                reveal = bp.focus.current.and_then(|current| rendered_rows.iter()
                    .find(|(id, _, _)| *id == current).copied());
            }
            // Leading info rows can fill the entire viewport. Reveal the first
            // actionable row before stepping the scroller, including on A / Right.
            // A deliberate activation on the new rail item still enters its
            // body. An inferred Right step from the old column does not.
            let mut entry = first_row.filter(|_| (enter_rows || (!mixed_section && into_rows))
                && !controller_retargeted && !storage_retargeted && !storage_block_input && !queue_focus_retargeted && !movie_return_block && !movie_cache_block && !hotkey_route_block);
            // User explicitly entered Notifications' body. A previously
            // focused real account cell is restored only for this login and
            // when current rows actually contain it; never submit on return.
            let restore_key=account_matrix_restore_key(ctx.viewport_id());
            let bookmark_key=account_matrix_bookmark_key(ctx.viewport_id());
            let scope=notification_provider::matrix_scope(bp,f,ctx);
            let pending=ctx.data(|d|d.get_temp::<AccountNoticeRestore>(restore_key));
            use notification_provider::notification_email as mail_focus;
            let mail_navigation = dir.is_some() || bp.focus.moved || wheel!=0.0 || f.stick_scroll!=0.0
                || f.lt || f.rt || f.lb || f.rb || f.start || mixed_section || !body_input.active || skin_overlay;
            let selected = picked.is_some() || picked_step.is_some();
            let pointer = ui.input(|i| i.pointer.primary_pressed() || i.pointer.primary_down() || i.pointer.primary_released());
            let mail_deliberate = mail_navigation || selected || pointer;
            mail_focus::retire_moved_reentry_anchor(bp,f,ctx,mail_navigation);
            let mail_return = mail_focus::finish_reentry_focus(bp,f,ctx,mail_deliberate);
            let passive_retry = mail_focus::finish_passive_retry(bp,f,ctx,mail_deliberate || entry.is_some());
            let mail_anchor = passive_retry.or_else(||mail_focus::email_reentry_anchor(bp,f,ctx,entry.is_some(),mail_deliberate));
            let bounds = |target| rendered_rows.iter().find(|(id,_,_)| *id == target).copied();
            let mut mail_anchor_reveal = false;
            if let Some(found) = mail_return.and_then(bounds) {
                entry = Some(found);
            } else if let Some(mail_focus::ReentryAnchor::Focus(anchor)) = mail_anchor
                && let Some(found) = bounds(anchor)
            {
                entry = Some(found);
                bp.focus.take_press();
                ctx.data_mut(|d|d.remove::<AccountNoticeRestore>(restore_key));
            } else if let Some(mail_focus::ReentryAnchor::Reveal(anchor)) = mail_anchor
                && let Some(found) = bounds(anchor)
            {
                entry = None;
                reveal = Some(found);
                mail_anchor_reveal = true;
                bp.focus.take_press();
                ctx.data_mut(|d|d.remove::<AccountNoticeRestore>(restore_key));
            } else if let Some(scope)=scope {
                if let Some((first,_,_))=entry {
                    ctx.data_mut(|d|d.remove::<AccountNoticeRestore>(restore_key));
                    if let Some(bookmark)=ctx.data(|d|d.get_temp::<AccountNoticeBookmark>(bookmark_key))
                        .filter(|bookmark|bookmark.matches(scope) && !mail_focus::is_email_bookmark(bookmark.cell))
                    {
                        if let Some(found)=rendered_rows.iter().find(|(id,_,_)|*id==bookmark.cell).copied() {
                            entry=Some(found);
                            bp.focus.take_press();
                        } else {
                            // Real account GET may not be ready yet. Keep the
                            // previous axis while the default row is stable;
                            // deliberate user input cancels the pending move.
                            let pending=AccountNoticeRestore{scope,cell:bookmark.cell,waiting_at:first};
                            ctx.data_mut(|d|d.insert_temp(restore_key,pending));
                        }
                    }
                } else if let Some(pending)=pending {
                    let deliberate=dir.is_some() || bp.focus.moved || wheel!=0.0 || f.stick_scroll!=0.0
                        || f.lt || f.rt || picked.is_some() || picked_step.is_some()
                        || ui.input(|i|i.pointer.primary_pressed()||i.pointer.primary_down()||i.pointer.primary_released());
                    if pending.scope!=scope || deliberate || bp.focus.current!=Some(pending.waiting_at){
                        ctx.data_mut(|d|d.remove::<AccountNoticeRestore>(restore_key));
                    } else if let Some(found)=rendered_rows.iter().find(|(id,_,_)|*id==pending.cell).copied(){
                        entry=Some(found);
                        bp.focus.take_press();
                        ctx.data_mut(|d|d.remove::<AccountNoticeRestore>(restore_key));
                    }
                }
            } else {ctx.data_mut(|d|d.remove::<AccountNoticeRestore>(restore_key));}
            if let Some((id, _, _)) = entry {
                bp.focus.current = Some(id);
                bp.settings.last_focus = Some(id);
                bp.settings.last_row_index = rendered_rows.iter().position(|(row,_,_)|*row==id);
            }
            let activated_row = picked.is_some() || picked_step.is_some();
            let manual = !body_scroll_blocked && !queue_focus_retargeted && !movie_return_block && !hotkey_route_block
                && (wheel != 0.0 || f.stick_scroll != 0.0 || f.lt || f.rt || bp.focus.by_pointer);
            // Keep a distinct neutral-return opportunity for the exact covered
            // row. A new manual direction/wheel or different owner retires it.
            // The existing W21 Focus registration still determines visibility
            // and admission of a *later* fresh action; this only clears follow.
            let resume_input_busy = settings_resume_input_busy(ui);
            // Residual smooth wheel from the covered interval may still be
            // settling. Defer the reveal, but only a fresh manual edge retires
            // the ticket (ordinary wheel scrolling itself remains untouched).
            let fresh_wheel = settings_resume_fresh_wheel(ui, wheel);
            let resume_user_manual = fresh_wheel || f.stick_scroll != 0.0 || f.lt || f.rt || bp.focus.by_pointer;
            let resume_quiet = !resume_user_manual && body_direction.is_none() && !activated_row && entry.is_none()
                && !f.x && !f.y && !f.lb && !f.rb && !f.start && reveal_only.is_none()
                && !storage_retargeted && !controller_retargeted && !queue_focus_retargeted
                && !movie_return_block && !hotkey_route_block && movie_cache_target.is_none() && !mail_anchor_reveal;
            let live_resume = resume_ticket.filter(|ticket| resume_quiet
                && resume_rendered == Some(ticket.row) && bp.focus.current == Some(ticket.row)
                && bp.settings.rows_paused == Some(ticket.row)
                && matches!(resume_observed, Some(dropdowns::W21ResumeRow::Offscreen(_)
                    | dropdowns::W21ResumeRow::WaitingForScroll)));
            let resume_follow = !ctx.will_discard() && !manual && live_resume.is_some_and(|ticket| !resume_input_busy
                && settings_resume_exact_span(ticket, resume_observed, reveal));
            let reveal = Self::follow_row(
                &mut bp.settings.rows_paused,
                entry.or(reveal),
                entry.is_none() && !activated_row && reveal_only.is_none() && manual,
                entry.is_some() || storage_retargeted || queue_focus_retargeted || movie_return_block
                    || hotkey_route_block || movie_cache_target.is_some() || mail_anchor_reveal
                    || (body_direction.is_some() && !controller_block_input)
                    || activated_row || reveal_only.is_some() || resume_follow,
            );
            // Only a continuously observed actual live paused row can seed
            // the next cover. A new login/visit cannot inherit an old roster.
            let active_paused = resume_scope.filter(|_| root_owns_input && body_input.active && !bp.focus.by_pointer)
                .and_then(|scope| bp.focus.current.filter(|id| bp.settings.rows_paused == Some(*id)
                    && rendered_rows.iter().filter(|(row, _, _)| *row == *id).count() == 1
                    && rendered_rows.iter().any(|(row, top, bottom)| *row == *id
                        && top.is_finite() && bottom.is_finite() && bottom > top))
                    .map(|row| SettingsResumeCover { scope, row, cover_frame: None, observed_frame: resume_frame }));
            store_settings_resume(ctx, live_resume.filter(|_| !resume_follow).map(|ticket|
                SettingsResumeCover { observed_frame: resume_frame, ..ticket }).or(active_paused));
            let reveal = if reveal_only.is_some() || mail_anchor_reveal { reveal }
                else { Self::adjust_first_row_reveal(reveal, bp.focus.current, first_row, view) };
            let final_section = bp.settings.section;
            let sc = bp.scroller("rows");
            let painted_scroll_pos = sc.pos;
            if !body_scroll_blocked {
                sc.target -= wheel;
                if f.stick_scroll != 0.0 {
                    sc.target += f.stick_scroll;
                }
                if f.lt {
                    sc.target -= view * 0.75;
                }
                if f.rt {
                    sc.target += view * 0.75;
                }
            }
            if entry.is_some() {
                sc.target = 0.0;
            }
            if let Some((a, b)) = reveal {
                sc.reveal(a, b, view, 20.0 * s);
            }
            sc.clamp(height, view);
            if reduced_motion {
                sc.pos = sc.target;
            }
            let animating = sc.step(ui);
            if (hotkey_route_block || super::settings_final_scroll_paint_scope(display_pane,root_owns_input,steam_launcher,final_section))
                && Self::display_needs_final_scroll_paint(painted_scroll_pos, sc.pos, animating) {
                ui.ctx().request_repaint();
            }
            let ctx = ui.ctx().clone();
            // Cancellation/normal row selection, scroll reveal, a mixed
            // input batch and focus boundary win over X/Y. Only a fresh
            // edge over the exact previous AND current visible copy may
            // open a review; never forward the edge into the destination.
            if steam_skin && steam_launcher && bp.settings.section == STORAGE && (f.x || f.y) {
                let (key, prior, accepted) = super::storage_footer_keys(&ctx);
                let previous = ctx.data(|data| data.get_temp::<super::StorageFooterStamp>(prior));
                let current = super::current_storage_stamp(&ctx, bp);
                let blocked = picked.is_some() || picked_step.is_some() || reveal_only.is_some()
                    || entry.is_some() || !body_input.active || body_input.scrolling || dir.is_some()
                    || bp.focus.moved || f.lb || f.rb || f.start || f.lt || f.rt
                    || ctx.current_pass_index() != 0 || ctx.will_discard()
                    || !bp.w21_settings_body_confirm_scope() || !downloads::storage_details_scope(bp);
                let edge = current.as_ref().and_then(|stamp| {
                    (crate::offline_ui::session_owner(&f.app.state) == Some(stamp.owner)
                        && f.app.state.launch_epoch == stamp.login && f.app.local_rev == stamp.inventory)
                    .then(|| super::storage_shortcut_edge(previous.as_ref(), stamp, f.x, f.y, blocked))
                    .flatten()
                });
                f.x = false;
                f.y = false;
                if let (Some(edge), Some(stamp)) = (edge, current) {
                    // Retire the consumed proof before any page transition.
                    ctx.data_mut(|data| {
                        data.remove::<super::StorageFooterStamp>(key);
                        data.remove::<super::StorageFooterStamp>(prior);
                    });
                    if downloads::open_storage_shortcut_review(bp, f, &ctx, stamp.copy, stamp.owner,
                        stamp.login, edge == super::StorageShortcut::Move)
                    {
                        let receipt = super::StorageActionAccepted { frame: ctx.cumulative_frame_nr(),
                            viewport: ctx.viewport_id(), visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(),
                            app: match bp.page() { Page::GameManage(id) => id, _ => 0 } };
                        ctx.data_mut(|data| data.insert_temp(accepted, receipt));
                        ctx.request_repaint();
                        return f.view.height();
                    }
                }
            }
            SettingsPageLayout::dispatch_row_action(picked, picked_step, bp, f, ctx);
            f.view.height()
        }
    }
}

// Shared page lifecycle; both skins use the same host state and dispatch paths.
mod page_session {
    use super::host::*;

    impl BigPicture {
        pub(in crate::bigpicture) fn open_property_recording_settings(&mut self, ctx: &egui::Context,
            f: &Frame, game: model::AppId) {
            self.open_recording_link(ctx, game, super::RecordingSettingsLink::login(f), f.now);
        }

        pub(super) fn open_recording_link(&mut self, ctx: &egui::Context, game: model::AppId,
            login: Option<(u64, u64, u64)>, now: f64) {
            let prior = self.stack.len();
            // open_settings_at remembers this exact button for B/Back.
            // A PIN challenge that never pushed Settings has no link.
            self.open_settings_at(GAME_RECORDING, now);
            if self.stack.len() == prior + 1 && let Some(login) = login {
                let link = super::RecordingSettingsLink { game, login, visit: self.page_focus_epoch, depth: prior + 1 };
                if link.current(&self.stack, self.page_focus_epoch, Some(login)) {
                    let key = super::RecordingSettingsLink::key(ctx);
                    ctx.data_mut(|data| data.insert_temp(key, link));
                }
            }
        }

        /// Chrome consumes this only after the actual Settings body pass.
        /// Some(false,false) means a real focused range with no currently
        /// executable direction, not permission to invent a Select action.
        pub(in crate::bigpicture) fn settings_audio_footer_adjust(&self, ctx: &egui::Context) -> Option<(bool, bool)> {
            if self.in_game() || self.settings.section != AUDIO || !self.w21_settings_body_confirm_scope()
                || !crate::bigpicture::handoff::focused(ctx) { return None; }
            super::read_audio_footer(ctx, self.focus.current?, self.page_focus_epoch, self.page_since.to_bits())
        }

        /// Only the exact three Reader rails can suppress root Select.
        /// An absent current proof on that focus remains non-adjustable;
        /// a different actual control retains its own footer actions.
        pub(in crate::bigpicture) fn settings_reader_footer_adjust(&self,ctx:&egui::Context)->Option<(bool,bool)>{
            if self.in_game() || !self.is_steam_skin() || !matches!(self.page(),Page::Settings)
                || self.settings.section!=ACCESSIBILITY{return None;}
            let row=self.focus.current?;
            if !super::reader_footer_focus(row){return None;}
            // A modal or separate Settings owner keeps its own real
            // Select prompt. Only the uncovered reader body suppresses A.
            if !self.w21_settings_body_confirm_scope(){return None;}
            if !crate::bigpicture::handoff::focused(ctx){return Some((false,false));}
            super::read_reader_footer(ctx,row,self.page_focus_epoch,self.page_since.to_bits())
        }

        /// Only a real focused native keyboard range owns the adjustment
        /// footer. A clipped/disabled/stale range has no generic Select.
        pub(in crate::bigpicture) fn settings_keyboard_footer_adjust(&self,ctx:&egui::Context)->Option<(bool,bool)> {
            if self.in_game() || !self.is_steam_skin() || self.page()!=Page::Settings
                || self.settings.section!=KEYBOARD {return None;}
            let row=self.focus.current?;
            dropdowns::keyboard_rails::focus_kind(row)?;
            if !self.w21_settings_body_confirm_scope(){return None;}
            if !crate::bigpicture::handoff::focused(ctx){return Some((false,false));}
            dropdowns::keyboard_rails::read(ctx,row,self.page_focus_epoch,self.page_since.to_bits())
        }

        /// Current-pass focused Display/TextScale range: no Select, plus the
        /// real horizontal step capabilities available on the painted row.
        pub(in crate::bigpicture) fn settings_scale_footer_adjust(&self, ctx: &egui::Context) -> Option<(bool, bool)> {
            if self.in_game() || !self.w21_settings_body_confirm_scope()
                || !crate::bigpicture::handoff::focused(ctx) { return None; }
            super::read_scale_footer(ctx, self.focus.current?, self.settings.section,
                self.page_focus_epoch, self.page_since.to_bits())
        }

        /// Current-pass exact Storage copy capability, in order X (uninstall)
        /// and Y (move). Chrome may only advertise this real rendered row.
        pub(in crate::bigpicture) fn settings_storage_footer(&self, ctx: &egui::Context) -> Option<(bool, bool)> {
            if self.in_game() || self.settings.section != STORAGE || !self.w21_settings_body_confirm_scope()
                || !downloads::storage_details_scope(self) || !crate::bigpicture::handoff::focused(ctx) {
                return None;
            }
            super::current_storage_stamp(ctx, self).map(|stamp| stamp.capabilities)
        }

        /// One actual admitted review route on this frame; not a destructive
        /// operation result. After navigation the page is already GameManage.
        pub(in crate::bigpicture) fn settings_storage_action_accepted(&self, ctx: &egui::Context) -> bool {
            let key = super::storage_footer_keys(ctx).2;
            ctx.data(|data| data.get_temp::<super::StorageActionAccepted>(key))
                .is_some_and(|receipt| receipt.frame == ctx.cumulative_frame_nr()
                    && receipt.viewport == ctx.viewport_id()
                    && receipt.visit == self.page_focus_epoch && receipt.opened == self.page_since.to_bits()
                    && receipt.app != 0 && self.page() == Page::GameManage(receipt.app))
        }

        /// The actual category hit, including pointer focus, is the boundary:
        /// retire unissued consent before the new body or its first Back edge.
        pub(in crate::bigpicture) fn hit_settings_category(&mut self, ui: &Ui,
            id: Id, row: Rect, clip: Rect, section: usize,
        ) -> (crate::bigpicture::focus::Hit, bool) {
            self.hit_settings_category_at(ui, id, row, clip, section, false)
        }

        pub(in crate::bigpicture::settings) fn hit_settings_category_at(&mut self, ui: &Ui,
            id: Id, row: Rect, clip: Rect, section: usize, whole_primary_up: bool,
        ) -> (crate::bigpicture::focus::Hit, bool) {
            let hit = if whole_primary_up {
                self.focus.item_with_terminal_up(ui, id, row, clip, crate::bigpicture::focus::Place::Bar)
            } else {
                self.focus.item(ui, id, row, clip, crate::bigpicture::focus::Place::Bar)
            };
            let changed = hit.focused && self.settings.section != section;
            if changed {
                crate::bigpicture::quick_access::steam_offline_switch::retire_settings_draft();
                self.settings.section = section;
            }
            (hit, changed)
        }

        pub(in crate::bigpicture) fn offline_review_root(&self) -> bool {
            matches!(self.page(), Page::Settings)
                && !self.activate_product.is_open() && !settings_dropdown_open(self)
                && (!self.is_steam_skin() || listed_dropdown_root(self))
                && !storage_details_open(self) && !network_details_open(self)
                && self.settings.bluetooth_overview_parent.is_none() && !controller_calibration_active(self)
                && self.settings.input_test.is_none() && self.settings.bt_pair_modal.is_none()
                && self.settings.eject_confirm.is_none() && !self.settings.steam_theme_nav.is_open()
        }

        /// Pre-input ownership for the ordinary Settings body only. The cue
        /// still requires a current-pass acceptance after this owner's draw.
        pub(in crate::bigpicture) fn w21_settings_body_confirm_scope(&self) -> bool {
            self.is_steam_skin()
                && matches!(self.page(), Page::Settings)
                && !settings_dropdown_visible(self)
                && self.settings.bt_pair_modal.is_none()
                && self.settings.eject_confirm.is_none()
                && self.settings.input_test.is_none()
                && !self.settings.steam_theme_nav.is_open()
                && self.settings.controller_hub.is_none()
                && self.settings.gap18_advanced_parent.is_none()
                && !controller_calibration_active(self)
                && self.settings.bluetooth_overview_parent.is_none()
                && !storage_details_open(self)
                && !network_details_open(self)
                && self.focus.current.or(self.settings.last_focus)
                    .is_some_and(|id| !crate::bigpicture::is_bar_id(id)
                        && !(0..=VOICE_READOUT).any(|i| id == nav_id(i)))
                && {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { self.settings.wifi_modal.is_none() }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    { true }
                }
        }
    }

    impl SettingsState {
        pub(in crate::bigpicture) fn stop_input_test(&mut self) {
            // Also called when Big Picture loses visibility or the window loses focus.
            self.cancel_bt_pair();
            self.input_test = None;
        }

        /// Begin ordinary Steam Settings at System without overriding deep links.
        pub(in crate::bigpicture::settings) fn initialize_section(
            &mut self,
            steam_skin: bool,
            launcher: bool,
        ) -> bool {
            if !self.section_initialized {
                self.section_initialized = true;
                if steam_skin {
                    self.section = SYSTEM;
                }
            }
            if steam_skin && super::steam_section(self.section, launcher) != self.section {
                self.reset_for_reopen();
                self.open_at(SYSTEM);
                return true;
            }
            if !steam_skin && self.section > STORE_SETTINGS {
                let fallback = if matches!(self.section, REMOTE_READOUT | VOICE_READOUT) {
                    GENERAL
                } else {
                    STORE_SETTINGS
                };
                self.open_at(fallback);
                return true;
            }
            if !steam_skin && self.section == ACCESSIBILITY {
                // The dedicated category is only in SteamSkin. If the live skin
                // changes here, its original controls are still on Display.
                self.open_at(DISPLAY);
                return true;
            }
            false
        }

        /// Open on this section (previews, Quick Access shortcuts).
        pub fn open_at(&mut self, section: usize) {
            // Explicit new root visit, even when reopening the same section.
            crate::bigpicture::quick_access::steam_offline_switch::retire_settings_draft();
            self.retire_chat_filter_visit();
            self.section_initialized = true;
            self.reset_themes_navigation();
            self.stop_input_test();
            // The active skin resolves invalid or retired deep links before painting.
            self.section = section;
            if self.section != BLUETOOTH {
                self.bt_scan = None;
            }
            self.confirm_until = 0.0;
            self.signout_guard = None;
            self.eject_confirm = None;
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            {
                self.wifi_modal = None;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                if self.section == INTERNET {
                    self.wifi_scanned_once = false;
                }
            }
            self.last_row_index = None;
            self.storage_cache = None;
            self.storage_rx = None;
            self.storage_volume_view = None;
            self.storage_volume_tab_ids.clear();
            self.storage_copy_return = None;
            self.controller_cache = None;
            self.themes = None;
            #[cfg(target_os = "linux")]
            {
                self.proton_cache = None;
            }
        }

        #[cfg(test)]
        pub(in crate::bigpicture) fn opened_section_for_test(&self) -> usize {
            self.section
        }

        /// A new Settings visit starts on the selected rail, not the previous visit's body.
        /// The per-frame skin fallback must not call this visit-boundary reset.
        pub(in crate::bigpicture) fn reset_for_reopen(&mut self) {
            self.recording_hotkey_route = None;
            self.retire_chat_filter_visit();
            self.cancel_bt_pair();
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            {
                self.wifi_modal = None;
            }
            self.reset_themes_navigation();
            self.last_focus = None;
            self.last_row_index = None;
            self.download_cap_editor = None;
            self.download_cap_back_pending = false;
            self.download_cap_fenced_on = None;
            self.download_readout_rows.clear();
            self.root_row_ids.clear();
            self.root_rendered = false;
            self.nav_paused = None;
            self.rows_paused = None;
            self.choice_ids.clear();
            self.choice_can_step_left.clear();
            self.pending_step = None;
        }

        pub(in crate::bigpicture) fn reset_themes_navigation(&mut self) {
            self.retire_hdr_preview();
            self.steam_theme_nav.clear();
            self.osk_position_dropdown.clear();
            self.osk_theme_dropdown.clear();
            self.keyboard_preview.clear();
            self.listed_dropdown = ListedDropdown::default();
            self.network_details.clear();
            self.network_transition_focus = None;
            self.storage_detail_parent = None;
            self.storage_transition_focus = None;
            self.storage_return_expected = None;
            self.storage_other_info = None;
            self.storage_rank_back = None;
            self.storage_volume_view = None;
            self.storage_volume_tab_ids.clear();
            self.storage_copy_return = None;
            self.bluetooth_overview_parent = None;
            self.bluetooth_transition_focus = None;
            self.retire_color_navigation();
            self.controller_hub = None;
            self.gap18_advanced_parent = None;
            self.controller_calibration_parent = None;
            self.controller_calibration_transition = None;
        }
    }

    impl SettingsPageLayout {
        pub(in crate::bigpicture::settings) fn focus_current_section_rail(bp: &mut BigPicture) {
            let rail = nav_id(bp.settings.section);
            bp.focus.redirect_direction(rail);
            bp.settings.last_focus = Some(rail);
            bp.settings.last_row_index = None;
            bp.settings.nav_paused = None;
            bp.settings.rows_paused = None;
            bp.settings.pending_step = None;
        }

        pub(in crate::bigpicture::settings) fn back_from_root_body(bp: &mut BigPicture) -> bool {
            if system::consume_os_check_back(bp) { return true; }
            if !matches!(bp.page(), Page::Settings)
                || !bp.is_steam_skin()
                || bp.settings.eject_confirm.is_some()
                || bp.settings.input_test.is_some()
                || settings_dropdown_open(bp)
                || bp.settings.steam_theme_nav.is_open()
                || bp.settings.network_details.is_open()
                || bp.settings.storage_detail_parent.is_some()
                || bp.settings.bluetooth_overview_parent.is_some()
                || bp.settings.controller_hub.is_some()
                || bp.settings.gap18_advanced_parent.is_some()
                || controller_calibration_active(bp)
            {
                return false;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if bp.settings.wifi_modal.is_some() {
                return false;
            }
            if super::in_game::queue_recording_hotkey_back(bp) { return true; }
            if !bp.settings.root_rendered { return false; }
            if bp.settings.section == STORAGE && !bp.in_game()
                && let Some(info) = bp.settings.storage_other_info.take()
                && info.can_restore(bp.page_focus_epoch, bp.page_since.to_bits(),
                    bp.settings.storage_volume_view.as_ref(), &bp.settings.root_row_ids)
            {
                // Close exactly one read-only disclosure, retaining the same
                // real marker ID and asking the body scroller to reveal it.
                bp.focus.redirect_direction(info.opener);
                bp.settings.last_focus = Some(info.opener);
                bp.settings.pending_step = None;
                return true;
            }
            // The rail/top bar wins even if the cached body id vanished in the previous frame.
            // B on a choice returns to the rail; only Left adjusts a non-minimum choice.
            let Some(id) = bp.focus.current.or(bp.settings.last_focus) else {
                return false;
            };
            if crate::bigpicture::is_bar_id(id) || (0..=VOICE_READOUT).any(|i| id == nav_id(i)) {
                return false;
            }
            Self::focus_current_section_rail(bp);
            true
        }

        /// The settings page: scrollable sections on the left, scrollable rows on the right.
        pub(in crate::bigpicture::settings) fn draw_page(
            bp: &mut BigPicture,
            ui: &mut Ui,
            f: &mut Frame,
        ) -> f32 {
            // This invalidates a previous draw in the same pass as well as
            // any readout bypassed by a modal, detail route or pad fixture.
            super::begin_storage_footer_pass(ui.ctx());
            super::settings_paint::publish_settings_scale_readback(ui.ctx(), None);
            super::settings_paint::publish_settings_text_preview(ui.ctx(), None);
            display::record_settings_page_scale(ui.ctx(), None);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if f.app.demo {
                pad_test::fixture(bp, ui.ctx());
                if bp.settings.input_test.is_some() {
                    return f.view.height();
                }
            }
            let s = f.s;
            let steam_skin = current_active_skin(ui.ctx(), &mut bp.settings).is_steam_game_mode();
            let launcher = !bp.in_game();
            if bp.settings.initialize_section(steam_skin, launcher) {
                display::refresh_scale_preview(ui.ctx(), bp.settings.section, bp.page_focus_epoch, false);
                bp.focus.current = None;
                for key in ["nav", "rows"] {
                    let scroll = bp.scroller(key);
                    scroll.pos = 0.0;
                    scroll.target = 0.0;
                }
            }
            super::in_game::prepare_recording_hotkey_route(bp, f, ui.ctx());
            observe_saver_power_return(bp, f, ui.ctx());
            if bp.settings.section != STORAGE || !launcher {
                bp.settings.storage_rank_back = None;
            }
            if steam_skin {
                downloads::restore_storage_media_visit(bp, f, ui.ctx());
            }
            quick_chat::prepare(bp,f,ui.ctx());
            super::readout::sync_display_color_scope(bp);
            if system::show_bt_pair_modal(bp, ui, f) {
                display::refresh_scale_preview(ui.ctx(), bp.settings.section, bp.page_focus_epoch, false);
                return f.view.height();
            }
            if show_eject_confirm_modal(bp, ui, f, steam_skin) {
                display::refresh_scale_preview(ui.ctx(), bp.settings.section, bp.page_focus_epoch, false);
                return f.view.height();
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if show_wifi_modal(bp, ui, f, steam_skin) {
                display::refresh_scale_preview(ui.ctx(), bp.settings.section, bp.page_focus_epoch, false);
                return f.view.height();
            }
            if system::show_os_check_failure(bp, ui, f) {
                display::refresh_scale_preview(ui.ctx(), bp.settings.section, bp.page_focus_epoch, false);
                return f.view.height();
            }
            if steam_skin && launcher && super::readout::display_color_open(bp) {
                // The independently laid out colors page owns the screen;
                // do not build the overview, its hardware probes or its rows.
                display::draw_color_editor(bp, ui, f);
                return f.view.height();
            }
            apply_storage_transition_focus(bp);
            if steam_skin {
                steam_theme_nav::apply_transition_focus(bp);
                apply_network_transition_focus(bp);
                apply_bluetooth_transition_focus(bp);
                apply_controller_calibration_transition(bp);
                // The published Bluetooth overview must never enter the Bluetooth
                // root builder, which drains its worker and schedules real probes.
                if show_bluetooth_overview(bp, ui, f.view, f.pad, f.s, Instant::now()) {
                    return f.view.height();
                }
                if bp.settings.bluetooth_overview_parent.is_some() {
                    bp.settings.bluetooth_overview_parent = None;
                }
                // Storage root owns scanner/probe, default library and eject. The
                // read-only child must never build those rows or drain that probe.
                if storage_details_open(bp) {
                    downloads::draw_live_storage_details(bp, ui, f);
                    return f.view.height();
                }
                if bp.settings.storage_detail_parent.is_some() {
                    bp.settings.storage_detail_parent = None;
                }
                // Never build the live Internet root while displaying this child:
                // rows(INTERNET) may poll RTC diagnostics and queue a Wi-Fi scan.
                if network_details_open(bp) {
                    draw_network_details_page(bp, ui, f);
                    return f.view.height();
                }
                if bp.settings.network_details.is_open() {
                    bp.settings.network_details.clear();
                }
            } else {
                let compat_detail = storage_details_open(bp)
                    .then(|| bp.settings.storage_detail_parent.take())
                    .flatten();
                let compat_return = (bp.settings.section == STORAGE)
                    .then(|| bp.settings.storage_return_expected.take())
                    .flatten();
                let compat_rank = bp.settings.storage_rank_back.take();
                let compat_anchor = (bp.settings.section == STORAGE)
                    .then(|| bp.settings.storage_copy_return.take())
                    .flatten()
                    .filter(|origin| origin.is_compat_detail_return());
                bp.settings.reset_themes_navigation();
                bp.settings.storage_detail_parent = compat_detail;
                bp.settings.storage_return_expected = compat_return;
                bp.settings.storage_rank_back = compat_rank;
                bp.settings.storage_copy_return = compat_anchor;
                if storage_details_open(bp) {
                    downloads::draw_live_storage_details(bp, ui, f);
                    return f.view.height();
                }
                if bp.settings.storage_detail_parent.is_some() {
                    bp.settings.storage_detail_parent = None;
                }
            }
            if bp.settings.section != BLUETOOTH && bp.settings.bt_scan.is_some() {
                bp.settings.bt_scan = None;
            }
            if let Some(nav)=quick_chat_host::take_keyboard(bp,f,ui.ctx()) {
                let mut background=ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
                background.set_clip_rect(ui.clip_rect());
                background.disable();
                (f.x,f.y,f.lt,f.rt,f.lb,f.rb,f.start)=(false,false,false,false,false,false,false);
                f.stick_scroll=0.0;
                let h=SettingsPageLayout::draw_columns(bp,&mut background,f,steam_skin,s);
                quick_chat_host::finish_editor(bp,ui,f,nav);
                return h;
            }
            if quick_chat_host::fenced(ui.ctx()) {
                // Cancel/retirement can happen before this paint. Never
                // let the same physical release hit the ordinary Settings UI.
                let mut background=ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
                background.set_clip_rect(ui.clip_rect());
                background.disable();
                (f.x,f.y,f.lt,f.rt,f.lb,f.rb,f.start)=(false,false,false,false,false,false,false);
                f.stick_scroll=0.0;
                return SettingsPageLayout::draw_columns(bp,&mut background,f,steam_skin,s);
            }
            let h=SettingsPageLayout::draw_columns(bp,ui,f,steam_skin,s);
            if let Some(nav)=quick_chat_host::take_keyboard(bp,f,ui.ctx()) {
                quick_chat_host::finish_editor(bp,ui,f,nav);
            }
            h
        }
    }
}

#[cfg(test)]
mod m29zm_reveal_tests {
    use super::{host::*, in_game};
    use crate::bigpicture::input::menu_chords;

    fn isolated_child(name: &str, done: &str) -> bool {
        if std::env::var_os(name).is_some() { return true; }
        let thread = std::thread::current();
        let exact = thread.name().expect("named Rust test");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                "--skip", "--no-auto-login"])
            .env(name, "1").env("RUST_MIN_STACK", "8388608").output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains(done), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        false
    }

    #[test]
    fn w53_settings_rail_clipped_confirm_and_right_only_reveal() {
        const DONE: &str = "m29zm-rail-reveal-done";
        if !isolated_child("AURORA_M29ZM_RAIL_PREVIEW", DONE) { return; }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        let mut now = 1.0;
        for instant in [false, true] {
            app.prefs.bigpicture_instant_menus = instant;
            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French, i18n::Lang::Russian] {
                i18n::set_language(lang);
                for scale in [1.42, 2.07] {
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 610.0));
                    let view = Rect::from_min_max(pos2(0.0, 55.0), pos2(1280.0, 550.0));
                    let layout = steam_settings_paint_layout(view, scale, true, None);
                    let h = layout.rail_row_height(1.0);
                    let (slots, _) = steam_theme_nav::layout_launcher_rail_rows(
                        steam_theme_nav::launcher_rail_entries().map(|entry| gap1a::reference_slot(entry, true)),
                        h, layout.rail_scale);
                    for section in [APPEARANCE, slots.iter().rev().find_map(|slot| slot.entry.section()).unwrap()] {
                        let slot = slots.iter().find(|slot| slot.entry.section() == Some(section)).unwrap();
                        let mut bp = BigPicture { active: true, ..Default::default() };
                        bp.skin.set_skin(ActiveSkin::SteamGameMode);
                        bp.open_settings_at(section, now);
                        let id = nav_id(section);
                        let mut frame = |bp: &mut BigPicture, confirm: bool, right: bool| {
                            now += 1.0/120.0;
                            let mut accepted = (false,false);
                            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                                focused: true, time: Some(now), ..Default::default() }, |ui| {
                                let mut actions = Vec::new();
                                let f = Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(),
                                    s: scale, view, pad: 24.0, now, x:false,y:false,lt:false,rt:false,
                                    lb:false,rb:false,start:false,stick_scroll:0.0 };
                                let list = SettingsPageLayout::active_sections(bp, true, true);
                                bp.focus.current = Some(id);
                                bp.focus.begin(ui, right.then_some(Dir::Right), confirm);
                                // The actual host restores the source before drawing on Right.
                                if right { bp.focus.redirect_direction(id); }
                                let (_,_,a,r) = gap1a::rail::draw(bp,ui,&f,Some(layout),layout.list.top(),
                                    &list,true,false,true,false,right.then_some(id));
                                accepted = (a,r);
                                bp.focus.end(&[id],id);
                                assert!(actions.is_empty());
                            });
                            crate::test_textures::finish_frame(&ctx,&mut out);
                            accepted
                        };
                        for (a,right) in [(true,false),(false,true),(true,true)] {
                            // Register the previous focus geometry before positioning the
                            // synthetic wheel. The incoming edge sees a real clipped row.
                            frame(&mut bp,false,false);
                            bp.settings.nav_paused = Some(id);
                            let offset = if section == APPEARANCE { slot.top + h * 0.8 }
                                else { (slot.top - layout.list.height() + h * 0.4).max(0.0) };
                            bp.scroller("nav").pos = offset;
                            bp.scroller("nav").target = offset;
                            let prior = super::settings_paint::rail_row(
                                layout.rail, layout.list.top() + (slot.top - offset), slot.height);
                            assert!(prior.intersects(layout.list) && !layout.list.contains_rect(prior));
                            assert_eq!(frame(&mut bp,a,right),(false,false),
                                "clipped section {section}, instant={instant}, A={a}, Right={right}");
                            assert_eq!(bp.settings.nav_paused,None);
                            // The retarget must place its exact row inside the aperture.
                            let target = bp.scroller("nav").target;
                            bp.scroller("nav").pos = target;
                            assert_eq!(frame(&mut bp,false,false),(false,false));
                            let accepted = frame(&mut bp,a,right);
                            assert!(accepted.0 || accepted.1, "fresh whole row edge: {section}");
                            assert_eq!(bp.focus.current,Some(id));
                        }
                    }
                }
            }
        }
        println!("{DONE}");
    }

    #[test]
    fn w53_recording_settings_reveals_real_hotkey_rows_then_returns() {
        const DONE: &str = "m29zm-recording-reveal-done";
        if !isolated_child("AURORA_M29ZM_RECORDING_PREVIEW", DONE) { return; }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        // Isolated in-memory actor: no login, recording manager or persistence.
        // Only the actual link builder and existing In-Game row builder render.
        app.demo = false;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.account = "m29zm-fixture".into();
        app.state.steam_id = 76561198000000001;
        app.state.launch_epoch = 7;
        app.state.connection_attempt = Some(4);
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0));
        let view = Rect::from_min_max(pos2(0.0,57.0),pos2(1920.0,992.0));
        let opener = Id::unique(("bp-set-row", GAME_RECORDING, in_game::RECORDING_HOTKEY_LINK));
        let [manual,recent] = in_game::recording_hotkey_rows();
        let mut now = 1.0;
        for (lang, factor, mode) in [(i18n::Lang::English,1.0,"Off"),
            (i18n::Lang::SimplifiedChinese,1.5,"Manual")] {
            i18n::set_language(lang);
            // Load a synthetic owner's prior binding through the same
            // serialized Prefs shape, entirely in memory (never commit).
            let mut pair = menu_chords::MenuChords::default();
            if mode == "Manual" {
                let chord = serde_json::from_value(serde_json::json!({
                    "key":"R","shift":true,"ctrl":true,"alt":false
                })).unwrap();
                pair.set(menu_chords::Which::Manual,Some(chord));
                assert!(pair.valid());
            }
            let mut prefs = serde_json::to_value(&app.prefs).unwrap();
            prefs["bp_menu_chords"] = serde_json::json!({"76561198000000001":pair});
            app.prefs = serde_json::from_value(prefs).unwrap();
            let saved = app.prefs.menu_chord_view(crate::app::ScreenshotUiScope::current(&app.state));
            assert_eq!(saved.pair.get(menu_chords::Which::Manual).is_some(), mode=="Manual");
            let s = 1.42 * factor;
            let layout = steam_settings_paint_layout(view,s,true,None);
            let area = Rect::from_min_max(pos2(layout.content_x-12.0*s,layout.rows_top-8.0*s),
                pos2(layout.content_x+layout.content_w+12.0*s,view.bottom()));
            let mut bp = BigPicture { active:true, ..Default::default() };
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.open_settings_at(GAME_RECORDING,now);
            bp.focus.current=Some(opener);
            let mut frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp,
                press: bool, focused: bool, events: Vec<egui::Event>| {
                now += 1.0/60.0;
                let mut result = (Vec::new(),None,false);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused,
                    time:Some(now),events,..Default::default() }, |ui| {
                    let mut actions=Vec::new();
                    let mut f=Frame { app:&mut *app,actions:&mut actions,t:ui::Theme::default(),s,view,pad:24.0,now,
                        x:false,y:false,lt:false,rt:false,lb:false,rb:false,start:false,stick_scroll:0.0 };
                    bp.focus.begin(ui,None,press);
                    in_game::prepare_recording_hotkey_route(bp,&f,ui.ctx());
                    let mut rows=if bp.settings.section==GAME_RECORDING {
                        let mut rows=vec![Row::Info{label:t!("Game Recording").into(),value:mode.into()}];
                        in_game::append_recording_hotkey_link(&mut rows,bp,&f,ui.ctx());
                        rows
                    } else {
                        let mut rows=Vec::new();
                        in_game::append_rows(bp,&mut f,ui.ctx(),&mut rows);
                        rows
                    };
                    let route=in_game::select_recording_hotkey_route(bp,&f,ui.ctx(),&rows);
                    let pass = SettingsRowPass {area,rows_top:layout.rows_top,x:layout.content_x,width:layout.content_w,
                        header_scrolls:false,reduced_motion:true,steam_skin:true,steam_launcher:true,
                        launcher_page_scale:Some(s),reference:None,gap_style:None,gap_group:None,gap2:false,gap2_system:false,
                        gap7_screen:false,gap8_downloads:false,download_unit:None,gap1b_cards:false,gap19_security:false,
                        controller_inventory:false,visible_controller_cards:0,gap18_inventory:false,gap18_advanced:false,
                        security_grouped:false,security_more_open:false,security_more_id:Id::new("m29zm-test-security"),
                        skin_overlay:false,dir:None};
                    let body=dropdowns::W21BodyInput {native:true,active:focused&&route.is_none(),
                        scrolling:false,direction:None,clip:area.intersect(ui.clip_rect()),
                        reveal:std::cell::Cell::new(None)};
                    let rendered=pass.render(bp,ui,&mut f,std::mem::take(&mut rows),&body);
                    bp.settings.root_rendered=true;
                    bp.settings.root_row_ids=rendered.rendered_rows.iter().map(|(id,_,_)|*id).collect();
                    let picked=rendered.picked.is_some();
                    result=(rendered.rendered_rows,route,picked);
                    // Actual action, only through the visible body gate.
                    SettingsPageLayout::dispatch_row_action(rendered.picked,rendered.picked_step,bp,&mut f,ui.ctx().clone());
                    assert!(f.actions.is_empty());
                    let rail=nav_id(bp.settings.section);
                    bp.focus.end(&[rail],rail);
                    assert!(menu_chords::draft(ui.ctx()).is_none());
                });
                crate::test_textures::finish_frame(&ctx,&mut out);
                result
            };
            let (source,_,_)=frame(&mut bp,&mut app,false,true,vec![]);
            assert!(source.iter().any(|(id,_,_)|*id==opener));
            if factor==1.0 {
                assert!(frame(&mut bp,&mut app,true,true,vec![]).2);
            } else {
                let (_,top,bottom)=source.iter().copied().find(|(id,_,_)|*id==opener).unwrap();
                let at=pos2(layout.content_x+layout.content_w-48.0*s,layout.rows_top+(top+bottom)/2.0);
                let button=|pressed|egui::Event::PointerButton{pos:at,button:egui::PointerButton::Primary,
                    pressed,modifiers:Default::default()};
                frame(&mut bp,&mut app,false,true,vec![egui::Event::PointerMoved(at),button(true)]);
                assert!(frame(&mut bp,&mut app,false,true,vec![button(false)]).2);
            }
            assert_eq!(bp.settings.section,OVERLAY);
            let (target,route,picked)=frame(&mut bp,&mut app,true,true,vec![]);
            assert_eq!(route,Some((manual,true)));
            assert!(!picked);
            assert!(target.iter().any(|(id,_,_)|*id==manual) && target.iter().any(|(id,_,_)|*id==recent));
            assert_eq!(bp.focus.current,Some(manual));
            assert!(consume_active_settings_back(&mut bp));
            assert!(consume_active_settings_back(&mut bp)); // duplicate edge before paint
            assert_eq!(frame(&mut bp,&mut app,true,true,vec![]).1,Some((opener,false)));
            assert_eq!(bp.settings.section,GAME_RECORDING);
            assert_eq!(bp.focus.current,Some(opener));
            assert_eq!(app.prefs.menu_chord_view(crate::app::ScreenshotUiScope::current(&app.state)), saved);

            // A fresh visible source edge, then account generation change and focus loss.
            frame(&mut bp,&mut app,false,true,vec![]);
            frame(&mut bp,&mut app,true,true,vec![]);
            assert_eq!(bp.settings.section,OVERLAY);
            app.state.launch_epoch+=1;
            assert_eq!(frame(&mut bp,&mut app,true,false,vec![]).1,None);
            assert!(bp.settings.recording_hotkey_route.is_none());
            assert_eq!(frame(&mut bp,&mut app,false,true,vec![]).1,None);
            assert!(menu_chords::draft(&ctx).is_none());
        }
        println!("{DONE}");
    }
}

#[cfg(test)]
mod wave89_settings_parity_tests {
    use super::{host::*, settings_paint};

    #[test]
    fn system_body_uses_single_142_ruler_and_fits_clock_on_1080p() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1022.0));
        // Even with global bigpicture_scale=1.3 (frame_scale=1.7666), both rail
        // and right-pane body lock to single 1.42x CSS DPR at ui_text_scale_pct==100.
        let m = settings_paint::launcher_shell_metrics(
            screen,
            view,
            1.7665554,
            1.0,
            1.3,
            steam_settings_reference_scale(1.0),
        )
        .unwrap();
        let control = steam_settings_control_scale(m.page_scale, true);
        assert!((m.rail_scale - 1.42).abs() < 0.001);
        assert!((control - 1.42).abs() < 0.001);

        // Rail geometry stays locked to QA113 passing values.
        let layout = steam_settings_paint_layout(view, m.page_scale, true, Some(m.rail_scale));
        assert!((layout.rail.right() - 384.0).abs() < 0.01);
        let row_h = layout.rail_row_height(1.0);
        assert!((row_h - 59.64).abs() < 1.0);

        // System right pane: language dropdown (355x57) + 91px/66px cards + 51px
        // subheaders + 8.5px gaps allow Launcher clock/Time zone to fit inside 1080p.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let dd_layout = dropdowns::settings_dropdown_layout(
            layout.content_w,
            m.page_scale,
            steam_skin_settings::SETTINGS_SELECTOR_WIDTH,
        );
        let lang_row = Rect::from_min_size(
            pos2(layout.content_x, layout.rows_top),
            vec2(layout.content_w, 64.0 * control),
        );
        let dd_box = dropdowns::settings_dropdown_box(lang_row, dd_layout.paint_scale, dd_layout.columns);
        assert!((dd_box.width() - 355.0).abs() < 0.5);
        assert!((dd_box.height() - 56.8).abs() < 0.5);

        let gap = settings_paint::CARD_GAP * control;
        assert!((gap - 8.52).abs() < 0.05);

        let mut y = layout.rows_top;
        // Card 1: Language (64 CSS px = 90.9px)
        y += 64.0 * control + gap;
        // Group 1: Updates heading + 1 tall card (64 CSS) + 1 compact status card (~47 CSS)
        let updates_hdr = SettingsPageLayout::steam_system_group_rect(pos2(layout.content_x, y), layout.content_w, control);
        assert!((updates_hdr.height() - 51.12).abs() < 0.1);
        y = updates_hdr.bottom();
        let mut compact_h = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let status = SettingsPageLayout::layout_steam_system_status(
                ui.painter(),
                "系统与驱动更新",
                "由操作系统单独管理；Aurora 不会安装更新或重启设备",
                layout.content_w,
                control,
            );
            assert!(!status.stacked);
            compact_h = status.height;
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!((compact_h - 66.74).abs() < 4.0, "expected single-line compact status ~66.7px, got {compact_h}");
        y += 64.0 * control + gap; // Updates policy card
        y += compact_h + gap; // System/driver owner compact card
        // Group 2: Client package heading + 2 cards (64 CSS each)
        let pkg_hdr = SettingsPageLayout::steam_system_group_rect(pos2(layout.content_x, y), layout.content_w, control);
        y = pkg_hdr.bottom();
        y += 64.0 * control + gap;
        y += 64.0 * control + gap;
        // Group 3: Clock heading + Time zone card must now appear inside the 1080p viewport!
        let clock_hdr = SettingsPageLayout::steam_system_group_rect(pos2(layout.content_x, y), layout.content_w, control);
        assert!(clock_hdr.bottom() < 870.0, "Clock heading pushed too low: {}", clock_hdr.bottom());
        let clock_card_top = clock_hdr.bottom();
        assert!(clock_card_top + 64.0 * control <= view.bottom(), "Clock control must remain visible on 1080p");
    }

    #[test]
    fn w52_settings_consume_only_current_root_chrome_geometry() {
        use crate::bigpicture::steam_ui::chrome;
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(input(), |ui| {
            assert_eq!(chrome::root_launcher_geometry_scale(ui.ctx()), None);
            chrome::publish_root_launcher_geometry(ui.ctx(), screen, Some(View::Manual(1.5)), 2.07);
            let current = chrome::root_launcher_geometry_scale(ui.ctx());
            assert_eq!(current, Some(2.07));
            assert_eq!(settings_paint::calibrated_launcher_view_for_root(screen, view, 2.07, 1.42, current), view);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut next = ctx.run_ui(input(), |ui| {
            let current = chrome::root_launcher_geometry_scale(ui.ctx());
            assert_eq!(current, None);
            assert_eq!(settings_paint::calibrated_launcher_view_for_root(screen, view, 2.07, 1.42, current),
                settings_paint::calibrated_launcher_view(screen, view, 2.07, 1.42));
        });
        crate::test_textures::finish_frame(&ctx, &mut next);
    }

    #[test]
    fn w52_clock_toggle_notice_protects_only_actual_current_root_paint() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let track = Rect::from_min_max(pos2(1791.0, 877.0), pos2(1845.0, 910.0));
        let row_clip = Rect::from_min_max(pos2(438.0, 885.0), pos2(1866.0, 994.0));
        let visible = track.intersect(row_clip);
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(input(), |ui| {
            assert!(crate::shell::painted_clock_toggle(ui.ctx()).is_none());
            crate::shell::protect_visible_clock_toggle(ui.ctx(), track.intersect(Rect::NOTHING));
            assert!(crate::shell::painted_clock_toggle(ui.ctx()).is_none());
            crate::shell::protect_visible_clock_toggle(ui.ctx(), visible);
            assert_eq!(crate::shell::painted_clock_toggle(ui.ctx()), Some(visible));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut next = ctx.run_ui(input(), |ui| {
            assert!(crate::shell::painted_clock_toggle(ui.ctx()).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut next);
    }

    #[test]
    fn settings_topbar_policy_is_transparent_only_for_uncovered_standard_steam() {
        let standard = settings_paint::SettingsTopBarPolicy::for_surface(true, false, false);
        assert!(standard.transparent_backdrop);
        assert!(!standard.show_wattage);
        assert!(standard.show_gear && standard.show_wifi && standard.show_battery && standard.show_clock);

        let hc = settings_paint::SettingsTopBarPolicy::for_surface(true, true, false);
        assert!(!hc.transparent_backdrop);
        assert!(!hc.show_wattage);

        let dropdown = settings_paint::SettingsTopBarPolicy::for_surface(true, false, true);
        assert!(!dropdown.transparent_backdrop);
        assert!(!dropdown.show_wattage);

        let in_game = settings_paint::SettingsTopBarPolicy::for_surface(false, false, false);
        assert!(!in_game.transparent_backdrop);
        assert!(!in_game.show_wattage);
    }

    #[test]
    fn all_21_settings_categories_align_to_single_142_column_and_zoo_controls() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1022.0));
        let m = settings_paint::launcher_shell_metrics(
            screen,
            view,
            1.7665554,
            1.0,
            1.3,
            steam_settings_reference_scale(1.0),
        )
        .unwrap();
        let control = steam_settings_control_scale(m.page_scale, true);
        assert!((control - 1.42).abs() < 0.001);
        let layout = steam_settings_paint_layout(view, m.page_scale, true, Some(m.rail_scale));
        // Every category (incl. Store, Downloads, Security, Cloud, Family, Library,
        // Compatibility, Remote Play, Game Recording) shares the 2.8vw column (`x≈438..1866`).
        assert!((layout.rail.right() - 384.0).abs() < 0.01);
        assert!((layout.content_x - 437.76).abs() < 0.5);
        assert!((layout.content_x + layout.content_w - 1866.24).abs() < 0.5);
        let gap_u = settings_paint::calibrated_gap_unit(control);
        assert!((122.0 * gap_u - 91.18).abs() < 0.2);
        assert!((87.0 * gap_u - 65.02).abs() < 0.2);
        assert!((76.0 * gap_u - 56.8).abs() < 0.1);
        assert!((304.0 * gap_u - 227.2).abs() < 0.1);
        // Every launcher rail entry resolves a solid SteamOS RailIcon (0 missing).
        for entry in super::launcher_rail_entries() {
            if let Some(sec) = entry.section() {
                let cat = SettingsPageLayout::section_to_steam_category(sec);
                assert!(
                    settings_paint::RailIcon::from_category_key(cat.title_en()).is_some(),
                    "missing solid RailIcon for {:?}",
                    cat
                );
            } else if let Some(name) = entry.unavailable_name() {
                assert!(
                    settings_paint::RailIcon::from_category_key(name).is_some(),
                    "missing solid RailIcon for unavailable {name}"
                );
            }
        }

        // Deep Settings subheaders (Display / Audio / Security / Downloads / System) and
        // Storage bar stay locked to SteamOS 1.42x geometry (`36 CSS px` subheader, `8 CSS px` bar).
        let sub_first = settings_paint::section_subheader_rect(pos2(layout.content_x, layout.rows_top), layout.content_w, control, true);
        let sub_next = settings_paint::section_subheader_rect(pos2(layout.content_x, layout.rows_top + 100.0), layout.content_w, control, false);
        assert!((sub_first.height() - 51.12).abs() < 0.05);
        assert!((sub_next.top() - (layout.rows_top + 100.0 + 25.56)).abs() < 0.05);
        assert!((8.0 * control - 11.36).abs() < 0.05);
        assert!((82.0 * control - 116.44).abs() < 0.05);
    }

    #[test]
    fn calibrated_142_launcher_view_eliminates_17px_rail_and_card_vertical_drift() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        // Real Odin 3 passes f.view derived from frame_scale=1.7666 (`70.66..1009.34`).
        let uncalibrated = Rect::from_min_max(pos2(0.0, 70.66), pos2(1920.0, 1009.34));
        let m = settings_paint::launcher_shell_metrics(
            screen,
            uncalibrated,
            1.7665554,
            1.0,
            1.3,
            steam_settings_reference_scale(1.0),
        )
        .unwrap();
        let body_view = settings_paint::calibrated_launcher_view(screen, uncalibrated, 1.7665554, m.rail_scale);
        let mut layout = steam_settings_paint_layout(body_view, m.page_scale, true, Some(m.rail_scale));
        layout.list = layout.rail;
        layout.header_top = body_view.top() + settings_paint::CALIBRATED_HEADER_TOP_CSS * m.rail_scale;
        layout.rows_top = body_view.top() + settings_paint::CALIBRATED_ROWS_TOP_CSS * m.rail_scale;

        assert!((layout.rail.right() - 384.0).abs() < 0.01);
        assert!((layout.list.top() - 56.8).abs() < 0.01);
        assert!((layout.list.bottom() - 1021.07).abs() < 0.02);
        assert!((layout.header_top - 90.88).abs() < 0.02);
        assert!((layout.rows_top - 144.84).abs() < 0.02);
        // Full 42 CSS px = 59.64px pitch with zero compression; Downloads fits and Cloud peeks cleanly.
        let row_h = layout.rail_row_height(1.0);
        assert!((row_h - 59.64).abs() < 0.01);
        let (slots, _) = super::layout_launcher_rail_rows(super::launcher_rail_entries(), row_h, m.rail_scale);
        let downloads = slots.iter().find(|s| s.entry.section() == Some(DOWNLOADS)).unwrap();
        let cloud = slots.iter().find(|s| s.entry.section() == Some(CLOUD_READOUT)).unwrap();
        assert!((layout.list.top() + downloads.top + downloads.height - 998.97).abs() < 0.1);
        assert!(layout.list.top() + cloud.top < layout.list.bottom());
        assert!(layout.list.top() + cloud.top + cloud.height > layout.list.bottom());
    }

    #[test]
    fn m29x_recording_steam_usage_errors_are_localized_in_every_language() {
        use crate::bigpicture::system::recording::RecordingUsage;
        let reasons = [
            "Unable to read local recording usage",
            "Local recording directory is unavailable",
            "Recording destination volume is full",
            "Recording destination filesystem quota exceeded",
            "Recording destination is read-only",
            "Recording destination is missing or unmounted",
            "Recording destination permission denied",
            "Recording destination I/O error",
        ];
        for reason in reasons {
            assert_eq!(
                SettingsPageLayout::recording_steam_usage_text(Some(Err(reason))),
                i18n::tr(reason),
                "non-Off usage error must localize via i18n::tr for {reason}"
            );
            for lang in i18n::Lang::ALL {
                let translated = i18n::tr_for_language(lang, reason);
                assert!(!translated.trim().is_empty(), "empty translation for {reason} in {lang:?}");
                if lang != i18n::Lang::English {
                    assert_ne!(translated, reason, "untranslated {reason} in {lang:?}");
                }
            }
        }
        let ok_text = SettingsPageLayout::recording_steam_usage_text(Some(Ok(RecordingUsage {
            saved_count: 2,
            saved_bytes: 2 * 1024 * 1024,
            ring_bytes: 0,
        })));
        assert!(ok_text.contains("2.0 MB") && ok_text.contains(": 2"));
        assert_eq!(
            SettingsPageLayout::recording_steam_usage_text(None),
            i18n::t!("Measuring local recording usage")
        );
    }
}

fn nickname_example_geometry(preview: Rect, scale: f32) -> Option<(Rect,Rect)> {
    if !preview.is_positive() || !scale.is_finite() || scale<=0.0 { return None; }
    let side=(36.0*scale).min(preview.height()*0.94).min(preview.width()*0.36);
    let gap=(8.0*scale).min(preview.width()*0.10);
    if side<=0.0 {return None;}
    let avatar=Rect::from_min_size(pos2(preview.left(),preview.center().y-side*0.5),vec2(side,side));
    let text=Rect::from_min_max(pos2(avatar.right()+gap,preview.top()),preview.max);
    (text.is_positive() && preview.contains_rect(avatar) && preview.contains_rect(text)).then_some((avatar,text))
}

#[cfg(test)]
#[test]
fn w52_nickname_example_stays_below_the_switch_in_narrow_scaled_rows() {
    for scale in [1.0,1.25,1.42,1.5] {
        for width in [100.0,240.0,800.0] {
            let toggle=Rect::from_min_size(pos2(0.0,0.0),vec2(width,44.0*scale));
            let preview=Rect::from_min_size(pos2(12.0,toggle.bottom()),vec2(width-24.0,44.0*scale));
            let geom=steam_skin_settings::settings_toggle_geometry(toggle,scale,false);
            let (avatar,text)=nickname_example_geometry(preview,scale).expect("positive native example");
            assert!(preview.contains_rect(avatar) && preview.contains_rect(text));
            assert!(avatar.right()<text.left() && avatar.top()>=geom.track.bottom());
            assert!(text.top()>=geom.track.bottom());
        }
    }
}
