//! Retained-pass arbitration for explicitly offered public focus labels.
//! No screen-text collection, widget traversal, I/O or speech backend.
use egui::{Context, Id, ViewportId};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Layer { Page, Menu, Qam }

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    pub owner: u64,
    pub login: u64,
    pub visit: u64,
    pub layer: Layer,
}

// Detail selection is deliberately separate from logical/visible focus.
// The only possible text is the existing four localized static labels.
#[derive(Clone,Copy,Debug,Hash,PartialEq,Eq)]
pub(crate) enum DetailSelection { Activity, YourStuff, Community, GameInfo }
impl DetailSelection {
    pub(crate) fn label(self) -> String {
        self.label_for(i18n::language())
    }

    fn label_for(self, locale: i18n::Lang) -> String {
        let (token, fallback) = match self {
            Self::Activity => ("#AppDetails_Tab_Activity", "Activity"),
            Self::YourStuff => ("#AppDetails_Tab_YourStuff", "Your stuff"),
            Self::Community => ("#AppDetails_Tab_Community", "Community"),
            Self::GameInfo => ("#AppDetails_Tab_GameInfo", "Game Info"),
        };
        i18n::steam_loc_for_lang(locale, token, i18n::tr_for_language(locale, fallback))
    }
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum DetailPresentation {
    Painted(DetailSelection),
    Switching{from:DetailSelection,to:DetailSelection},
}
#[derive(Clone,Copy,PartialEq,Eq)]
struct DetailPresented {
    scope: Scope,
    visit: Id,
    locale: i18n::Lang,
    presentation: DetailPresentation,
}
#[derive(Clone,Copy)]
struct DetailSeen {presented:DetailPresented,frame:u64,can_announce:bool}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp { frame: u64, pass: u64 }
impl Stamp {
    fn now(ctx: &Context) -> Self {
        Self { frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr() }
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Utterance { scope: Scope, id: Id, label: String, failure_base: Option<String> }

#[derive(Clone, Default)]
struct Offers { rows: Vec<(Id, String, Option<String>)>, ambiguous: bool }
impl Offers {
    fn add(&mut self, id: Id, label: &str) {
        self.add_typed(id, label, None);
    }
    fn add_typed(&mut self, id: Id, label: &str, failure_base: Option<String>) {
        // Callers construct public localized command/value labels. Bound the
        // queue and fail closed on ambiguous duplicate registrations.
        if label.is_empty() || label.len() > 512 || label.chars().any(char::is_control)
            || label.trim().is_empty() { return; }
        if let Some((_, prior, base)) = self.rows.iter().find(|(old, _, _)| *old == id) {
            if prior != label || *base != failure_base { self.ambiguous = true; }
        } else if self.rows.len() < 8 {
            self.rows.push((id, label.to_owned(), failure_base));
        } else {
            self.ambiguous = true;
        }
    }
    fn choose(&self, scope: Scope, id: Id) -> Option<Utterance> {
        if self.ambiguous { return None }
        self.rows.iter().find(|(offered, _, _)| *offered == id)
            .map(|(_, label, base)| Utterance { scope, id, label: label.clone(), failure_base: base.clone() })
    }
}

// This boundary cannot accept a candidate string, query, label, or editable value.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct CandidatePosition {
    semantic: Id,
    ordinal: u8,
    total: u8,
    face: egui::Rect,
    clip: egui::Rect,
}

impl CandidatePosition {
    pub(crate) fn painted(semantic: Id, slot: usize, total: usize, face: egui::Rect, clip: egui::Rect) -> Option<Self> {
        if slot >= total || !(1..=5).contains(&total) || !face.is_finite() || !clip.is_finite()
            || !face.is_positive() || !clip.contains_rect(face) { return None; }
        Some(Self { semantic, ordinal: (slot + 1) as u8, total: total as u8, face, clip })
    }

    fn label(self, locale: i18n::Lang) -> String {
        let (n, total) = (self.ordinal, self.total);
        match locale {
            i18n::Lang::English => format!("Candidate {n} of {total}"),
            i18n::Lang::French => format!("Candidat {n} sur {total}"),
            i18n::Lang::Spanish => format!("Candidato {n} de {total}"),
            i18n::Lang::Russian => format!("Вариант {n} из {total}"),
            i18n::Lang::SimplifiedChinese => format!("第{n}个候选项，共{total}个"),
        }
    }
}

#[derive(Clone)]
struct Pass {
    stamp: Stamp,
    enabled: bool,
    scope: Option<Scope>,
    offers: Offers,
    final_label: Option<Utterance>,
    empty_selection: bool,
    final_revoked: bool,
    detail_scope: Option<(Scope, i18n::Lang)>,
    detail_final:Option<DetailPresented>,
    candidate: Option<(Scope, CandidatePosition)>,
}

#[derive(Clone)]
struct Pickup {
    gap_frame: u64,
    previous: Utterance,
}

#[derive(Clone, Default)]
struct Arbiter {
    pass: Option<Pass>,
    last: Option<Utterance>,
    // This witness only compares the next fully painted public offer;
    // its stored prior label cannot supply a new utterance.
    pickup: Option<Pickup>,
    completed: Option<Stamp>,
    // A real private owner/focus loss belongs to the whole ROOT frame,
    // even if egui discards its first pass and repaints an exposed row.
    revoked_frame: Option<u64>,
    detail_seen:Option<DetailSeen>,
    candidate_seen: Option<(u64, Scope, CandidatePosition)>,
}
#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Effect {
    None,
    Cancel,
    Speak(String),
    CancelClipped,
    RecoverClipped(String),
}

impl Arbiter {
    fn begin(&mut self, stamp: Stamp, enabled: bool) {
        if self.revoked_frame == Some(stamp.frame) { return; }
        self.pass = Some(Pass {
            stamp, enabled, scope: None, offers: Offers::default(), final_label: None,
            empty_selection: false, final_revoked: true, detail_scope:None,detail_final:None, candidate: None,
        });
    }
    fn layer(&mut self, stamp: Stamp, scope: Option<Scope>) {
        if let Some(pass) = self.pass.as_mut().filter(|p| p.stamp == stamp) {
            pass.scope = scope.filter(|_| pass.enabled);
            pass.offers = Offers::default();
            pass.final_label = None;
            pass.empty_selection = false;
            pass.final_revoked = true;
            // A later real Menu/QAM layer retires underlying detail ownership.
            pass.detail_scope=None;
            pass.detail_final=None;
            pass.candidate = None;
        }
    }
    fn detail_layer(&mut self,stamp:Stamp,scope:Option<Scope>){
        if let Some(pass)=self.pass.as_mut().filter(|p|p.stamp==stamp && p.enabled && p.scope.is_none()){
            pass.detail_scope = scope.filter(|s| s.layer == Layer::Page)
                .map(|scope| (scope, i18n::language()));
        }
    }
    fn select_detail(&mut self,stamp:Stamp,scope:Option<Scope>,visit:Id,presentation:DetailPresentation)->Effect{
        if self.revoked_frame==Some(stamp.frame){return Effect::None;}
        // A late underlying Detail candidate cannot even cancel a real
        // foreground focus owner that has already acquired this pass.
        if self.pass.as_ref().is_some_and(|p|p.stamp==stamp && p.scope.is_some()){
            return Effect::None;
        }
        let Some(scope)=scope else{return self.revoke_frame(stamp);};
        let Some(pass)=self.pass.as_mut().filter(|p|p.stamp==stamp && p.enabled
            && p.scope.is_none() && p.offers.rows.is_empty() && !p.offers.ambiguous)
            else{return self.revoke_frame(stamp);};
        let Some((_, locale)) = pass.detail_scope.filter(|(registered, _)| *registered == scope)
            else { return self.revoke_frame(stamp); };
        pass.detail_final = Some(DetailPresented { scope, visit, locale, presentation });
        pass.final_revoked=false;
        Effect::None
    }
    fn finish_detail(&mut self,stamp:Stamp,next:DetailPresented)->Effect{
        use DetailPresentation::*;
        // The retained tab and any pending transition belong to the language
        // in which they were presented, not just the same page and tab ID.
        if next.locale != i18n::language() {
            self.detail_seen = None;
            return if self.last.take().is_some() { Effect::Cancel } else { Effect::None };
        }
        let previous=self.detail_seen.take().filter(|old|
            old.frame.checked_add(1)==Some(stamp.frame) && old.presented.scope==next.scope
                && old.presented.visit==next.visit && old.presented.locale==next.locale);
        let (announce,can_announce)=match next.presentation {
            Switching{from,to}=>{
                // Only a real preceding visible tab can authorize one
                // immediately following painted target. Never speak the
                // intent or late target on the switching frame.
                let armed=from!=to && previous.is_some_and(|p|p.presented.presentation==Painted(from));
                (None,armed)
            }
            Painted(tab)=>{
                let announce=previous.is_some_and(|p|match p.presented.presentation {
                    Painted(before)=>before!=tab,
                    Switching{to,..}=>p.can_announce && to==tab,
                });
                (announce.then_some(tab),false)
            }
        };
        self.detail_seen=Some(DetailSeen{presented:next,frame:stamp.frame,can_announce});
        if let Some(tab)=announce{
            let label = tab.label_for(next.locale);
            if label.is_empty() || label.len()>512 || label.chars().any(char::is_control){
                return if self.last.take().is_some(){Effect::Cancel}else{Effect::None};
            }
            let utterance=Utterance{scope:next.scope,id:Id::new(("w52-detail-static-selection",tab)),label,failure_base:None};
            let effect=if self.last.as_ref()==Some(&utterance){Effect::None}
                else{Effect::Speak(utterance.label.clone())};
            self.last=Some(utterance);
            return effect;
        }
        // After a successful announcement, stable actual paint preserves
        // its managed ticket. Initial paint/reentry seeds silently.
        let keep=match next.presentation {
            Painted(tab)=>previous.is_some_and(|p|p.presented.presentation==Painted(tab))
                && self.last.as_ref().is_some_and(|last|last.scope==next.scope
                    && last.id==Id::new(("w52-detail-static-selection",tab))),
            Switching{..}=>false,
        };
        if !keep && self.last.take().is_some(){Effect::Cancel}else{Effect::None}
    }
    fn offer(&mut self, stamp: Stamp, id: Id, focused: bool, label: &str) {
        if let Some(pass) = self.pass.as_mut().filter(|p| p.stamp == stamp && p.enabled && p.scope.is_some() && focused) {
            pass.offers.add(id, label);
        }
    }
    fn select(&mut self, stamp: Stamp, final_scope: Option<Scope>, actual: Option<Id>) {
        if let Some(pass) = self.pass.as_mut().filter(|p| p.stamp == stamp) {
            // Missing visible focus is not missing authority. Only an actual
            // final owner identical to the painted owner may carry a short
            // dedupe pickup; a late cover/navigation/relogin must retire it.
            let admitted = final_scope.filter(|scope| pass.enabled && pass.scope == Some(*scope));
            pass.detail_final=None;
            pass.final_revoked = admitted.is_none();
            pass.empty_selection = admitted.is_some() && actual.is_none();
            pass.final_label = admitted.zip(actual)
                .and_then(|(scope, id)| pass.offers.choose(scope, id));
        }
    }
    fn select_public(
        &mut self,
        stamp: Stamp,
        scope: Option<Scope>,
        logical: Option<Id>,
        visible: Option<Id>,
        provisional: bool,
    ) -> Effect {
        if self.revoked_frame == Some(stamp.frame) { return Effect::None; }
        let Some((scope, row)) = scope.zip(logical) else {
            return self.revoke_frame(stamp);
        };
        self.select(stamp, Some(scope), visible.filter(|id| *id == row));
        let Some(pass) = self.pass.as_ref().filter(|p| p.stamp == stamp && !p.final_revoked) else {
            return self.revoke_frame(stamp);
        };

        // The existing clipped-layout pickup is not permission to keep an
        // announcement for a disappeared/replaced selection or a visible,
        // unoffered target. It requires the same public logical row; its
        // text can only come from a new, fully visible retained offer.
        // egui's Painter::is_visible is false once this pass will be
        // discarded. Following a retained clipping gap, last has already
        // been canceled and only pickup remains. A provisional pass with
        // the same exact live owner and logical row may wait for its
        // retained repaint, but cannot issue even the pickup's old text.
        // A retained unoffered row, a different logical row/owner, any
        // offered ambiguity, or explicit frame revocation still fails closed.
        let exact_pickup_wait = provisional && self.pickup.as_ref().is_some_and(|pickup|
            pickup.gap_frame.checked_add(1) == Some(stamp.frame)
                && pickup.previous.scope == scope && pickup.previous.id == row);
        if pass.final_label.is_none()
            && !(visible.is_none() && pass.offers.rows.is_empty() && !pass.offers.ambiguous
                && (self.last.as_ref().is_some_and(|last| last.scope == scope && last.id == row)
                    || exact_pickup_wait))
        {
            return self.revoke_frame(stamp);
        }
        Effect::None
    }
    // Only end() can install the previous retained ROOT paint. Never speak from
    // an offered frame alone, including the first frame after a clip or owner change.
    fn select_candidate(&mut self, stamp: Stamp, scope: Scope, position: Option<CandidatePosition>,
        locale: i18n::Lang) -> (Effect, bool) {
        let Some(p) = position else { return (self.revoke_frame(stamp), false); };
        self.layer(stamp, Some(scope));
        let Some(pass) = self.pass.as_mut().filter(|pass| pass.stamp == stamp && pass.scope == Some(scope)
            && pass.enabled && self.revoked_frame != Some(stamp.frame)) else { return (Effect::None, false); };
        let settled = self.candidate_seen.is_some_and(|(frame, previous, old)|
            frame.checked_add(1) == Some(stamp.frame) && previous == scope && old == p);
        pass.candidate = Some((scope, p));
        pass.final_revoked = false;
        pass.final_label = settled.then(|| Utterance { scope, id: p.semantic, label: p.label(locale), failure_base: None });
        (Effect::None, !settled)
    }

    fn select_settings_choice(
        &mut self, stamp: Stamp, scope: Scope, logical: Option<Id>,
        visible: Option<(Id, SettingsChoice)>, locale: i18n::Lang, provisional: bool,
    ) -> Effect {
        self.layer(stamp, Some(scope));
        if let Some((id, choice)) = visible.filter(|(id, _)| Some(*id) == logical) {
            self.offer(stamp, id, true, &choice.label(locale));
        }
        self.select_public(stamp, Some(scope), logical, visible.map(|(id, _)| id), provisional)
    }

    fn select_settings_language(
        &mut self, stamp: Stamp, scope: Scope, logical: Option<Id>,
        visible: Option<(Id, super::super::system::accessibility::ReaderLanguage)>,
        provisional: bool,
    ) -> Effect {
        self.select_settings_choice(stamp, scope, logical,
            visible.map(|(id, language)| (id, SettingsChoice::Language(language))), i18n::language(), provisional)
    }

    fn end(&mut self, stamp: Stamp, retained: bool, focused: bool) -> Effect {
        // Focus loss is an actual window boundary, independent of discard.
        if !focused { return self.revoke_frame(stamp); }
        if self.revoked_frame == Some(stamp.frame) { return Effect::None; }
        if !retained {
            // A speculative layout cannot replace speech. An explicit final
            // authority loss (e.g. sensitive cover) is different: revoke
            // even before the next retained pass, and never keep a pickup.
            if self.pass.as_ref().is_none_or(|p| p.stamp != stamp || p.final_revoked) {
                // An unsealed/early-return pass did not prove public authority.
                return self.revoke_frame(stamp);
            }
            self.pass = None;
            return Effect::None;
        }
        if self.completed == Some(stamp) { return Effect::None }
        let previous = self.completed.replace(stamp);
        let mut pass = self.pass.take().filter(|p| p.stamp == stamp && p.enabled);
        let pickup = self.pickup.take();
        self.candidate_seen = pass.as_ref().and_then(|p| p.candidate).map(|(s, p)| (stamp.frame, s, p));
        if let Some(next)=pass.as_mut().and_then(|p|p.detail_final.take()) {
            return self.finish_detail(stamp,next);
        }
        self.detail_seen=None;
        if let Some(next) = pass.as_mut().and_then(|p| p.final_label.take()) {
            // A single confirmed save-failure label returns to its ordinary
            // control text on the next retained paint. Do not replace or
            // cancel the failure utterance just because its transient reason
            // expired. A different owner, row, base value or gap cannot
            // inherit this equality.
            let expired_feedback = previous.is_some_and(|p| p.frame.checked_add(1) == Some(stamp.frame))
                && next.failure_base.is_none()
                && self.last.as_ref().is_some_and(|last| last.scope == next.scope && last.id == next.id
                    && last.failure_base.as_deref() == Some(next.label.as_str()));
            let effect = if self.last.as_ref() == Some(&next) || expired_feedback {
                Effect::None
            } else if pickup.is_some_and(|p| {
                p.gap_frame.checked_add(1) == Some(stamp.frame) && p.previous == next
            }) {
                // An earlier claim can have been canceled before it reached
                // the synthesizer. The mailbox decides from its handoff
                // state; the only candidate text is this real retained offer.
                Effect::RecoverClipped(next.label.clone())
            } else {
                Effect::Speak(next.label.clone())
            };
            self.last = Some(next);
            return effect;
        }

        let Some(last) = self.last.take() else { return Effect::None };
        // A same-owner retained pass can have no fully visible focus while
        // layout catches up. Cancel speech now, but remember the exact prior
        // public scope/row/text across one such frame. Missing or mismatched
        // ownership, an unselected pass, or any offered target is not proof
        // of this narrow pickup opportunity.
        if previous.is_some_and(|p| p.frame.checked_add(1) == Some(stamp.frame))
            && pass.is_some_and(|p| {
                p.empty_selection && p.scope == Some(last.scope)
                    && p.offers.rows.is_empty() && !p.offers.ambiguous
            })
        {
            self.pickup = Some(Pickup { gap_frame: stamp.frame, previous: last });
            return Effect::CancelClipped;
        }
        Effect::Cancel
    }
    fn revoke_frame(&mut self, stamp: Stamp) -> Effect {
        self.revoked_frame = Some(stamp.frame);
        self.retire()
    }
    fn retire(&mut self) -> Effect {
        self.pass = None;
        self.pickup = None;
        self.detail_seen=None;
        self.candidate_seen = None;
        if self.last.take().is_some() { Effect::Cancel } else { Effect::None }
    }
}

fn key() -> Id { Id::new("w50-reader-focus-arbiter-root") }
fn root(ctx: &Context) -> bool { ctx.viewport_id() == ViewportId::ROOT }

// The ordinary initial configuration loader already fails closed. Once the
// explicit settings reader reports an unknown read, a cached enabled value
// is no longer permission. Only a confirmed read/save can re-admit it.
fn preference_key() -> Id { Id::new("w50-reader-preference-read-known-root") }
pub(crate) fn preference_read_known(ctx: &Context) -> bool {
    root(ctx) && ctx.data(|d| d.get_temp::<bool>(preference_key())).unwrap_or(true)
}
pub(crate) fn set_preference_read_known(ctx: &Context, known: bool) {
    if root(ctx) {
        ctx.data_mut(|d| d.insert_temp(preference_key(), known));
    }
}

pub(crate) fn begin(ctx: &Context, enabled: bool) {
    if !root(ctx) { return }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).begin(stamp, enabled));
}
/// Start a new paint owner. Never fall back to an underlying offer when a
/// foreground drawer closes in the same pass.
pub(crate) fn begin_layer(ctx: &Context, scope: Option<Scope>) {
    if !root(ctx) { return }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).layer(stamp, scope));
}
/// An authenticated Detail page may register a separate static selection
/// owner, never a general focus-label permission. A later begin_layer
/// (Menu/QAM) removes it. No actual focus ID is supplied or moved.
pub(crate) fn begin_detail_selection(ctx:&Context,scope:Option<Scope>){
    if !root(ctx){return;}
    let stamp=Stamp::now(ctx);
    ctx.data_mut(|d|d.get_temp_mut_or_default::<Arbiter>(key()).detail_layer(stamp,scope));
}

pub(crate) fn select_detail_selection(ctx:&Context,scope:Option<Scope>,visit:Id,
    presentation:DetailPresentation)->Effect{
    if !root(ctx){return Effect::None;}
    let stamp=Stamp::now(ctx);
    ctx.data_mut(|d|d.get_temp_mut_or_default::<Arbiter>(key()).select_detail(stamp,scope,visit,presentation))
}

/// Public local labels only. The caller supplies its actual rendered hit;
/// final ownership/visibility is checked separately.
pub(crate) fn offer_reader_label(ctx: &Context, id: Id, focused: bool, label: &str) {
    if !root(ctx) || !focused { return }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).offer(stamp, id, focused, label));
}
// Only the Reader preference panel can attest a fresh confirmed failed write.
// The separate stamped marker carries no text and is limited to the one
// existing Reader toggle. No general row-note or provider-string channel.
fn settings_save_failure_key() -> Id { Id::new("m34e-reader-settings-save-failure") }
pub(in crate::bigpicture) fn set_reader_save_failure(ctx: &Context, has_failure: bool) {
    if !root(ctx) { return; }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| {
        if has_failure { d.insert_temp(settings_save_failure_key(), stamp); }
        else { d.remove::<Stamp>(settings_save_failure_key()); }
    });
}

fn reader_toggle_id() -> Id {
    Id::unique(("bp-set-row", super::super::settings::ACCESSIBILITY, "disp-reader-enabled"))
}

/// PANEL's explicit bounded key-label map. Never derive text from widgets.
pub(crate) fn offer_accessibility(ctx: &Context, id: Id, full_visible_focus: bool) {
    if !root(ctx) || !full_visible_focus { return }
    let stamp = Stamp::now(ctx);
    let map_key = Id::new(("w50-reader-accessibility-labels", ctx.viewport_id()));
    let is_reader_toggle = id == reader_toggle_id();
    let reason = i18n::t!("Could not save accessibility settings.");
    let label = ctx.data_mut(|d| {
        let arb = d.get_temp_mut_or_default::<Arbiter>(key());
        if !arb.pass.as_ref().is_some_and(|p| p.stamp == stamp && p.enabled
            && p.scope.is_some_and(|scope| scope.layer == Layer::Page)) { return None }
        let (frame, pass, rows) = d.get_temp::<(u64,u64,Vec<(Id,String)>)>(map_key)?;
        if frame != stamp.frame || pass != stamp.pass || rows.len() > 24 { return None }
        let mut matches = rows.into_iter().filter(|(row, _)| *row == id);
        let (_, label) = matches.next()?;
        if matches.next().is_some() { return None; }
        let failure = is_reader_toggle && d.get_temp::<Stamp>(settings_save_failure_key()) == Some(stamp);
        Some((label, failure))
    });
    if let Some((label, failure)) = label {
        if failure {
            let feedback = format!("{label}. {reason}");
            ctx.data_mut(|d| {
                let arb = d.get_temp_mut_or_default::<Arbiter>(key());
                if let Some(pass) = arb.pass.as_mut().filter(|p| p.stamp == stamp && p.enabled
                    && p.scope.is_some_and(|scope| scope.layer == Layer::Page)) {
                    pass.offers.add_typed(id, &feedback, Some(label));
                }
            });
        } else {
            offer_reader_label(ctx, id, true, &label);
        }
    }
}
pub(crate) fn select_public(
    ctx: &Context,
    scope: Option<Scope>,
    logical: Option<Id>,
    visible: Option<Id>,
) -> Effect {
    if !root(ctx) { return Effect::None; }
    let stamp = Stamp::now(ctx);
    let provisional = ctx.will_discard();
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).select_public(stamp, scope, logical, visible, provisional))
}

// Explicitly enumerated public foreground choices only: no arbitrary text
// or selection callback crosses this reader boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsChoice {
    Language(super::super::system::accessibility::ReaderLanguage),
    ColorFilter(super::super::system::accessibility::ColorblindFilterMode),
}
impl SettingsChoice {
    fn label(self, locale: i18n::Lang) -> String {
        match self {
            Self::Language(value) => value.settings_caption_for_reader(locale),
            Self::ColorFilter(value) => value.label(locale).into(),
        }
    }
}
pub(crate) fn select_candidate_position(ctx: &Context, scope: Scope, p: Option<CandidatePosition>) -> Effect {
    if !root(ctx) { return Effect::None; }
    let stamp = Stamp::now(ctx);
    if ctx.will_discard() || ctx.current_pass_index() != 0 { return revoke_frame(ctx); }
    let (effect, repaint) = ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key())
        .select_candidate(stamp, scope, p, i18n::language()));
    if repaint { ctx.request_repaint(); }
    effect
}

pub(crate) fn select_settings_choice(
    ctx: &Context, scope: Scope, logical: Option<Id>,
    visible: Option<(Id, SettingsChoice)>,
) -> Effect {
    if !root(ctx) { return Effect::None; }
    let stamp = Stamp::now(ctx);
    let provisional = ctx.will_discard();
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key())
        .select_settings_choice(stamp, scope, logical, visible, i18n::language(), provisional))
}

pub(crate) fn select_settings_language(
    ctx: &Context, scope: Scope, logical: Option<Id>,
    visible: Option<(Id, super::super::system::accessibility::ReaderLanguage)>,
) -> Effect {
    if !root(ctx) { return Effect::None; }
    let stamp = Stamp::now(ctx);
    let provisional = ctx.will_discard();
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key())
        .select_settings_language(stamp, scope, logical, visible, provisional))
}

/// Privacy or real owner loss must outlive any later pass of this frame.
/// retire coalesces Cancel and clears both the offer and pickup witness.
pub(crate) fn revoke_frame(ctx: &Context) -> Effect {
    if !root(ctx) { return Effect::None; }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).revoke_frame(stamp))
}

#[cfg(test)]
pub(crate) fn select_with_scope(ctx: &Context, final_scope: Option<Scope>, visible: Option<Id>) {
    if !root(ctx) { return }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).select(stamp, final_scope, visible));
}
pub(crate) fn end(ctx: &Context, focused: bool) -> Effect {
    if !root(ctx) { return Effect::None }
    let stamp = Stamp::now(ctx);
    let retained = !ctx.will_discard();
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).end(stamp, retained, focused))
}
pub(crate) fn retire(ctx: &Context) -> Effect {
    if !root(ctx) { return Effect::None }
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).retire())
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;
    fn stamp(frame: u64, pass: u64) -> Stamp { Stamp { frame, pass } }
    fn scope(layer: Layer) -> Scope { Scope { owner: 1, login: 2, visit: 3, layer } }
    fn paint(a: &mut Arbiter, t: Stamp, s: Scope, id: Id, text: &str, enabled: bool) {
        a.begin(t, enabled); a.layer(t, Some(s)); a.offer(t, id, true, text); a.select(t, Some(s), Some(id));
    }
    #[test]
    fn m34e_reader_failure_offer_expires_without_interrupting_and_never_replays() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let id = reader_toggle_id();
        let scope = scope(Layer::Page);
        let base = "Reader On";
        let reason = i18n::t!("Could not save accessibility settings.");
        let mut frame = |scope: Option<Scope>, failure: bool, visible: bool, final_focus: bool, cover: bool| {
            let mut effect = Effect::None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                begin(ctx, true);
                begin_layer(ctx, scope);
                let frame = ctx.cumulative_frame_nr();
                let pass = ctx.cumulative_pass_nr();
                let map = Id::new(("w50-reader-accessibility-labels", ctx.viewport_id()));
                ctx.data_mut(|d| d.insert_temp(map, (frame, pass, vec![(id, base.to_owned())])));
                set_reader_save_failure(ctx, failure);
                offer_accessibility(ctx, id, visible);
                if cover {
                    effect = revoke_frame(ctx);
                } else {
                    effect = select_public(ctx, scope, final_focus.then_some(id),
                        (visible && final_focus).then_some(id));
                }
                let end_effect = end(ctx, true);
                if end_effect != Effect::None { effect = end_effect; }
            });
            textures.finish(&mut out);
            effect
        };
        assert_eq!(frame(Some(scope), true, true, true, false), Effect::Speak(format!("{base}. {reason}")));
        assert_eq!(frame(Some(scope), false, true, true, false), Effect::None);
        assert_eq!(frame(Some(scope), false, true, true, false), Effect::None);
        assert_eq!(frame(Some(scope), false, true, false, false), Effect::Cancel);
        assert_eq!(frame(Some(scope), false, true, true, false), Effect::Speak(base.into()));
        // A failure marker never grants visibility, and the next frame
        // cannot recover the expired reason after a clip or a real cover.
        assert_eq!(frame(Some(scope), true, false, true, false), Effect::CancelClipped);
        let recovered = frame(Some(scope), false, true, true, false);
        assert_eq!(recovered, Effect::RecoverClipped(base.into()));
        assert_eq!(frame(Some(scope), true, true, true, true), Effect::Cancel);
        assert_eq!(frame(Some(scope), false, true, true, false), Effect::Speak(base.into()));
        let new_scope = Scope { login: scope.login + 1, ..scope };
        assert_eq!(frame(Some(new_scope), false, true, true, false), Effect::Speak(base.into()));
    }

    #[test]
    fn w52_reader_language_retained_paint_is_static_once_and_revocable() {
        use super::super::super::system::accessibility::ReaderLanguage;
        let mut a = Arbiter::default();
        let s = scope(Layer::Page);
        let id = Id::new("actual-language-sheet-fr");
        let parent = Id::new("language-parent");
        let settle = |a: &mut Arbiter, frame, visible: bool, retained: bool| {
            let t = stamp(frame, frame);
            a.begin(t, true);
            a.layer(t, Some(s));
            a.offer(t, parent, true, "Underlying");
            assert_eq!(a.select_settings_language(
                t, s, Some(id), visible.then_some((id, ReaderLanguage::French)), !retained), Effect::None);
            a.end(t, retained, true)
        };
        assert_eq!(settle(&mut a, 1, true, false), Effect::None);
        assert_eq!(settle(&mut a, 2, true, true),
            Effect::Speak(ReaderLanguage::French.settings_caption_for_reader(i18n::language())));
        assert_eq!(settle(&mut a, 3, true, true), Effect::None);
        // The same logical option is offscreen, not revoked. The gap must
        // stop output; only the next fully painted French label may recover
        // an unhanded offer. Recovery is not a second Speak.
        assert_eq!(settle(&mut a, 4, false, true), Effect::CancelClipped);
        assert_eq!(settle(&mut a, 5, true, true),
            Effect::RecoverClipped(ReaderLanguage::French.settings_caption_for_reader(i18n::language())));
        assert_eq!(a.end(stamp(5, 5), true, true), Effect::None);
        let t = stamp(6, 6);
        a.begin(t, true);
        assert_eq!(a.revoke_frame(t), Effect::Cancel);
        assert_eq!(a.select_settings_language(t, s, Some(id), Some((id, ReaderLanguage::French)), false),
            Effect::None);
        assert_eq!(a.end(t, true, true), Effect::None);
        // The next clear base paint alone may announce the restored row.
        paint(&mut a, stamp(7, 7), s, parent, "Reader Language", true);
        assert_eq!(a.end(stamp(7, 7), true, true), Effect::Speak("Reader Language".into()));
        paint(&mut a, stamp(8, 8), s, parent, "Reader Language", true);
        assert_eq!(a.end(stamp(8, 8), true, true), Effect::None);
    }

    #[test]
    fn m29v_reader_speaks_only_painted_color_filter_option_if_uncovered() {
        use super::super::super::system::accessibility::ColorblindFilterMode as Mode;
        for locale in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            let mut a = Arbiter::default();
            let s = scope(Layer::Page);
            let row = Id::new("public-color-sheet");
            let id = row.with(1);
            let next = row.with(2);
            let mut sink = Vec::<String>::new();
            for (frame, logical, visible, cover, retained) in [
                (1, Some(id), Some((id, Mode::Protanopia)), false, false),
                (2, Some(id), Some((id, Mode::Protanopia)), false, true),
                (3, Some(next), None, false, true), // moving or clipped: never speak
                (4, Some(next), Some((next, Mode::Deuteranopia)), false, true),
                (5, Some(next), Some((next, Mode::Deuteranopia)), true, true),
                (6, Some(next), Some((next, Mode::Deuteranopia)), true, true),
                (7, None, None, false, true), // uncommitted return
            ] {
                let t = stamp(frame, frame);
                a.begin(t, true);
                a.layer(t, Some(s));
                a.offer(t, row, true, "underlying/private label");
                if cover {
                    assert_eq!(a.revoke_frame(t), if frame == 5 { Effect::Cancel } else { Effect::None });
                }
                // A change to another logical row without a visible proof is
                // an immediate revocation, not a deferred layout pickup.
                // Production dispatches this select effect before end().
                assert_eq!(a.select_settings_choice(t, s, logical,
                    visible.map(|(id, mode)| (id, SettingsChoice::ColorFilter(mode))), locale, !retained),
                    if frame == 3 { Effect::Cancel } else { Effect::None });
                let effect = a.end(t,retained,true);
                match frame {
                    2 => assert_eq!(effect, Effect::Speak(Mode::Protanopia.label(locale).to_owned())),
                    4 => assert_eq!(effect, Effect::Speak(Mode::Deuteranopia.label(locale).to_owned())),
                    _ => assert_eq!(effect, Effect::None),
                }
                if let Effect::Speak(label) = effect {
                    assert!(!cover && retained);
                    sink.push(label);
                }
            }
            assert_eq!(sink, vec![Mode::Protanopia.label(locale).to_owned(),
                Mode::Deuteranopia.label(locale).to_owned()]);
        }
    }

    #[test]
    fn w53_m34y_clipped_pickup_waits_only_for_exact_provisional_repaint() {
        let page = scope(Layer::Page);
        let row = Id::new("public-settings-row");
        let other = row.with("different-row");
        let label = "Current public row";
        // Every case starts with a genuine spoken paint followed by a
        // retained exact-row clipping gap. No text source except final paint.
        for fault in [None, Some("fresh-label"), Some("owner"), Some("login"), Some("visit"),
            Some("layer"), Some("other-row"), Some("no-scope"), Some("no-row"),
            Some("visible-unoffered"), Some("ambiguous"), Some("explicit-cover"),
            Some("lost-window"), Some("disabled"), Some("expired"), Some("retained-gap")]
        {
            let mut a = Arbiter::default();
            paint(&mut a, stamp(1,1), page, row, label, true);
            assert_eq!(a.end(stamp(1,1), true, true), Effect::Speak(label.into()));
            let gap = stamp(2,2);
            a.begin(gap, true);
            a.layer(gap, Some(page));
            assert_eq!(a.select_public(gap, Some(page), Some(row), None, false), Effect::None);
            assert_eq!(a.end(gap, true, true), Effect::CancelClipped);
            assert!(a.last.is_none() && a.pickup.is_some());
            let frame = if fault == Some("expired") { 4 } else { 3 };
            let provisional = fault != Some("retained-gap");
            let p = stamp(frame,3);
            a.begin(p, fault != Some("disabled"));
            a.layer(p, Some(page));
            if fault == Some("ambiguous") {
                a.offer(p, row, true, label);
                a.offer(p, row, true, "replacement");
            }
            if fault == Some("explicit-cover") {
                assert_eq!(a.revoke_frame(p), Effect::None);
            }
            let final_scope = match fault {
                Some("owner") => Some(Scope { owner: page.owner + 1, ..page }),
                Some("login") => Some(Scope { login: page.login + 1, ..page }),
                Some("visit") => Some(Scope { visit: page.visit + 1, ..page }),
                Some("layer") => Some(Scope { layer: Layer::Menu, ..page }),
                Some("no-scope") => None,
                _ => Some(page),
            };
            let logical = match fault {
                Some("other-row") => Some(other),
                Some("no-row") => None,
                _ => Some(row),
            };
            let visible = (fault == Some("visible-unoffered")).then_some(row);
            // No immediate output from empty provisional geometry.
            assert_eq!(a.select_public(p, final_scope, logical, visible, provisional), Effect::None);
            assert_eq!(a.end(p, !provisional, fault != Some("lost-window")), Effect::None);
            let allowed = fault.is_none() || fault == Some("fresh-label");
            assert_eq!(a.pickup.is_some(), allowed, "{fault:?}");

            // A later pass of the same frame must freshly prove the exact
            // localized public label, and cannot reopen any revoked frame.
            let retained = stamp(frame,4);
            a.begin(retained, true);
            a.layer(retained, Some(page));
            let painted_label = if fault == Some("fresh-label") { "New public value" } else { label };
            a.offer(retained, row, true, painted_label);
            assert_eq!(a.select_public(retained, Some(page), Some(row), Some(row), false), Effect::None);
            let expected = match fault {
                None => Effect::RecoverClipped(label.into()),
                Some("fresh-label") => Effect::Speak(painted_label.into()),
                _ => Effect::None,
            };
            assert_eq!(a.end(retained, true, true), expected, "{fault:?}");
            assert_eq!(a.end(retained, true, true), Effect::None);
        }
    }

    // Pure reducer: no speech backend or actual device. Exact same
    // retained owner/visit, not an invented logical focus.
    fn detail_frame(a:&mut Arbiter,frame:u64,visit:Id,presentation:DetailPresentation,
        retained:bool)->Effect{
        let t=stamp(frame,frame);
        a.begin(t,true);
        a.layer(t,None);
        let s=scope(Layer::Page);
        a.detail_layer(t,Some(s));
        assert_eq!(a.select_detail(t,Some(s),visit,presentation),Effect::None);
        a.end(t,retained,true)
    }

    #[test]
    fn w52_detail_selection_silent_initial_then_actual_painted_switch_once(){
        use DetailPresentation as P;
        use DetailSelection as T;
        let mut a=Arbiter::default();
        let visit=Id::new("detail-visit");
        assert_eq!(detail_frame(&mut a,1,visit,P::Painted(T::Activity),true),Effect::None);
        assert_eq!(detail_frame(&mut a,2,visit,P::Painted(T::Activity),true),Effect::None);
        assert_eq!(detail_frame(&mut a,3,visit,P::Switching{from:T::Activity,to:T::YourStuff},true),Effect::None);
        assert_eq!(detail_frame(&mut a,4,visit,P::Painted(T::YourStuff),true),Effect::Speak(T::YourStuff.label()));
        assert_eq!(detail_frame(&mut a,5,visit,P::Painted(T::YourStuff),true),Effect::None);
        assert_eq!(detail_frame(&mut a,6,visit,P::Switching{from:T::YourStuff,to:T::Community},true),Effect::Cancel);
        assert_eq!(detail_frame(&mut a,7,visit,P::Painted(T::Community),true),Effect::Speak(T::Community.label()));
        assert_eq!(detail_frame(&mut a,8,visit,P::Painted(T::Community),true),Effect::None);
        // Directly presented change is also valid only on a consecutive
        // fully visible same-visit retained frame, never a stale intent.
        assert_eq!(detail_frame(&mut a,9,visit,P::Painted(T::GameInfo),true),Effect::Speak(T::GameInfo.label()));
        assert_eq!(detail_frame(&mut a,10,visit,P::Painted(T::GameInfo),true),Effect::None);
        assert_eq!(detail_frame(&mut a,11,Id::new("new-visit"),P::Painted(T::GameInfo),true),Effect::Cancel);
        assert_eq!(detail_frame(&mut a,12,Id::new("new-visit"),P::Painted(T::GameInfo),true),Effect::None);
    }

    #[test]
    fn w52_detail_selection_lost_paint_private_cover_and_higher_focus_never_late_speak(){
        use DetailPresentation as P;
        use DetailSelection as T;
        let mut a=Arbiter::default();
        let visit=Id::new("same-visit");
        let page=scope(Layer::Page);
        assert_eq!(detail_frame(&mut a,1,visit,P::Painted(T::Activity),true),Effect::None);
        // Dropped retained frame: no delayed speech for the subsequent paint.
        assert_eq!(detail_frame(&mut a,2,visit,P::Switching{from:T::Activity,to:T::Community},false),Effect::None);
        assert_eq!(detail_frame(&mut a,3,visit,P::Painted(T::Community),true),Effect::None);
        assert_eq!(detail_frame(&mut a,4,visit,P::Switching{from:T::Community,to:T::GameInfo},true),Effect::None);
        let t=stamp(5,5);
        a.begin(t,true);a.layer(t,None);a.detail_layer(t,Some(page));
        assert_eq!(a.revoke_frame(t),Effect::None);
        let later=stamp(5,6);
        a.begin(later,true);a.layer(later,None);a.detail_layer(later,Some(page));
        assert_eq!(a.select_detail(later,Some(page),visit,P::Painted(T::GameInfo)),Effect::None);
        assert_eq!(a.end(later,true,true),Effect::None);
        assert_eq!(detail_frame(&mut a,6,visit,P::Painted(T::GameInfo),true),Effect::None);
        // A later foreground layer resets detail scope, retains its own
        // actual offered focus and is never overwritten by Detail.
        let t=stamp(7,7);let menu=scope(Layer::Menu);let row=Id::new("actual-menu-row");
        a.begin(t,true);a.layer(t,None);a.detail_layer(t,Some(page));
        a.layer(t,Some(menu));a.offer(t,row,true,"Public menu");
        assert_eq!(a.select_public(t,Some(menu),Some(row),Some(row),false),Effect::None);
        assert_eq!(a.select_detail(t,Some(page),visit,P::Painted(T::Activity)),Effect::None);
        assert_eq!(a.end(t,true,true),Effect::Speak("Public menu".into()));
        assert_eq!(detail_frame(&mut a,8,visit,P::Painted(T::Activity),true),Effect::Cancel);
        assert_eq!(detail_frame(&mut a,9,visit,P::Painted(T::Activity),true),Effect::None);
        // Disabled and actual focus loss revoke the transition, no speech.
        let t=stamp(10,10);a.begin(t,false);a.layer(t,None);a.detail_layer(t,Some(page));
        assert_eq!(a.select_detail(t,Some(page),visit,P::Switching{from:T::Activity,to:T::YourStuff}),Effect::None);
        assert_eq!(a.end(t,true,false),Effect::None);
        assert_eq!(detail_frame(&mut a,11,visit,P::Painted(T::YourStuff),true),Effect::None);
    }


    // Isolate the process-global UI locale from the other parallel tests.
    fn reader_locale_fixture(test: &str) -> bool {
        const CHILD: &str = "AURORA_READER_LOCALE_TEST";
        if std::env::var(CHILD).as_deref() == Ok(test) {
            return true;
        }
        let module = module_path!().split_once("::").unwrap().1;
        let name = format!("{module}::{test}");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(CHILD, test)
            .output()
            .unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{name}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        false
    }

    fn m48v_detail_egui_frame(
        ctx: &Context,
        textures: &mut FrameTextures,
        presentation: DetailPresentation,
        cover: bool,
        locale_after_selection: Option<i18n::Lang>,
    ) -> Effect {
        let page = scope(Layer::Page);
        let mut effect = Effect::None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            begin(ctx, true);
            begin_layer(ctx, None);
            begin_detail_selection(ctx, Some(page));
            assert_eq!(
                select_detail_selection(ctx, Some(page), Id::unique("m48v-detail"), presentation),
                Effect::None
            );
            if cover {
                // A later foreground layer closes without a visible row.
                begin_layer(ctx, Some(scope(Layer::Menu)));
                select_with_scope(ctx, None, None);
            }
            if let Some(locale) = locale_after_selection {
                i18n::set_language(locale);
            }
            effect = end(ctx, true);
        });
        textures.finish(&mut out);
        effect
    }

    #[test]
    fn w53_m48v_detail_stable_tab_locale_retires_ticket() {
        if !reader_locale_fixture("w53_m48v_detail_stable_tab_locale_retires_ticket") {
            return;
        }
        use DetailPresentation::Painted;
        use DetailSelection as T;
        use i18n::Lang::{English, SimplifiedChinese};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut frame = |tab, cover| m48v_detail_egui_frame(&ctx, &mut textures, Painted(tab), cover, None);

        i18n::set_language(English);
        assert_eq!(frame(T::Activity, false), Effect::None);
        assert_eq!(frame(T::GameInfo, false), Effect::Speak(T::GameInfo.label()));
        assert_eq!(frame(T::GameInfo, false), Effect::None);
        i18n::set_language(SimplifiedChinese);
        assert_eq!(frame(T::GameInfo, false), Effect::Cancel, "retire the old-locale ticket");
        assert_eq!(frame(T::GameInfo, false), Effect::None, "do not read stable focus again");
        assert_eq!(frame(T::Community, false), Effect::Speak(T::Community.label()));
        assert_eq!(frame(T::Activity, true), Effect::Cancel);
        assert_eq!(frame(T::Activity, false), Effect::None, "empty foreground never replays Detail");
        assert_eq!(frame(T::YourStuff, false), Effect::Speak(T::YourStuff.label()));
        assert_eq!(frame(T::YourStuff, false), Effect::None);
    }

    #[test]
    fn w53_m48v_detail_switching_locale_cannot_replay() {
        if !reader_locale_fixture("w53_m48v_detail_switching_locale_cannot_replay") {
            return;
        }
        use DetailPresentation::{Painted, Switching};
        use DetailSelection as T;
        use i18n::Lang::{English, SimplifiedChinese};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let mut frame = |presented, switch| m48v_detail_egui_frame(&ctx, &mut textures, presented, false, switch);

        i18n::set_language(English);
        assert_eq!(frame(Painted(T::Activity), None), Effect::None);
        assert_eq!(frame(Switching { from: T::Activity, to: T::YourStuff }, None), Effect::None);
        i18n::set_language(SimplifiedChinese);
        assert_eq!(frame(Painted(T::YourStuff), None), Effect::None, "old-locale intent is not paint proof");
        assert_eq!(frame(Painted(T::Community), None), Effect::Speak(T::Community.label()));
        assert_eq!(
            frame(Painted(T::GameInfo), Some(English)), Effect::Cancel,
            "a locale change inside the pass also retires the last utterance"
        );
        assert_eq!(frame(Painted(T::GameInfo), None), Effect::None, "first verified new-locale paint seeds silently");
        assert_eq!(frame(Painted(T::Activity), None), Effect::Speak(T::Activity.label()));
    }

    #[test]
    fn w53_m49w_settings_reader_checks_retained_locale_and_closed_sheet() {
        // Use the same child isolation as the Detail tests: changing the
        // application locale must not race the rest of the test binary.
        if !reader_locale_fixture("w53_m49w_settings_reader_checks_retained_locale_and_closed_sheet") {
            return;
        }
        use crate::bigpicture::system::accessibility::ReaderLanguage as Language;
        use i18n::Lang::{English, French};

        #[derive(Clone, Copy)]
        enum Frame<'a> {
            Page(&'a str),
            Sheet { discard_first: bool, change_locale: bool },
            CloseSheet,
        }

        let ctx = Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let mut textures = FrameTextures::default();
        let page = scope(Layer::Page);
        let sheet = Scope { visit: page.visit + 1, ..page };
        // Deliberately reuse a raw ID across both owners: it cannot turn a
        // dismissed sheet into an authorized offer for the underlying page.
        let row = Id::new("m49w-reader-settings-automatic");
        let transient_row = row.with("transient");
        let auto_en = "Automatic (English)";
        let auto_fr = "Automatique (Français)";
        let page_off = "Public reader toggle: off";
        let page_on = "Public reader toggle: on";
        i18n::set_language(English);
        let mut frame = |event: Frame<'_>| {
            let mut passes = 0;
            let mut effects = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                passes += 1;
                let ctx = ui.ctx().clone();
                let first = ctx.current_pass_index() == 0;
                begin(&ctx, true);
                begin_layer(&ctx, Some(page));
                let (_, rect) = ui.allocate_space(egui::vec2(220.0, 30.0));
                let paint = |id, label: &str| {
                    ctx.memory_mut(|m| m.request_focus(id));
                    let response = ui.interact(rect, id, egui::Sense::click());
                    ui.painter().text(
                        rect.left_center(), egui::Align2::LEFT_CENTER, label,
                        egui::FontId::proportional(14.0), egui::Color32::WHITE,
                    );
                    response.has_focus() && ui.clip_rect().contains_rect(response.rect)
                };
                let select = match event {
                    Frame::Page(label) => {
                        let visible = paint(row, label);
                        offer_reader_label(&ctx, row, visible, label);
                        select_public(&ctx, Some(page), Some(row), visible.then_some(row))
                    }
                    Frame::Sheet { discard_first, .. } => {
                        let discard = first && discard_first;
                        let (id, language) = if discard { (transient_row, Language::Spanish) }
                                             else { (row, Language::Auto) };
                        let visible = paint(id, &language.settings_caption_for_reader(i18n::language()));
                        if discard {
                            ctx.request_discard("replace provisional reader-language focus");
                        }
                        select_settings_choice(&ctx, sheet, Some(id),
                            visible.then_some((id, SettingsChoice::Language(language))))
                    }
                    Frame::CloseSheet => {
                        // Both the underlay and the departing sheet can
                        // prove visible focus during the first layout pass.
                        let visible = paint(row, page_off);
                        offer_reader_label(&ctx, row, visible, page_off);
                        if first {
                            let visible = paint(row, auto_fr);
                            let offer = visible.then_some((row, SettingsChoice::Language(Language::Auto)));
                            let intermediate = select_settings_choice(&ctx, sheet, Some(row), offer);
                            if intermediate != Effect::None { effects.push(intermediate); }
                            ctx.request_discard("sheet closed before retained ROOT paint");
                        }
                        // The final owner is the underlay, not the sheet.
                        select_public(&ctx, Some(page), Some(row), visible.then_some(row))
                    }
                };
                if select != Effect::None { effects.push(select); }
                if matches!(event, Frame::Sheet { change_locale: true, .. }) {
                    // Model the host observing a locale change after paint:
                    // retire existing and newly selected old-language text.
                    i18n::set_language(French);
                    let retire = retire(&ctx);
                    if retire != Effect::None { effects.push(retire); }
                }
                let retained = end(&ctx, true);
                if retained != Effect::None { effects.push(retained); }
            });
            textures.finish(&mut out);
            assert_eq!(passes, if matches!(event, Frame::Sheet { discard_first: true, .. }
                                                 | Frame::CloseSheet) { 2 } else { 1 });
            effects
        };
        let stable = Frame::Sheet { discard_first: false, change_locale: false };
        assert_eq!(frame(Frame::Page(page_off)), [Effect::Speak(page_off.into())]);
        assert_eq!(frame(Frame::Sheet { discard_first: true, change_locale: false }),
            [Effect::Speak(auto_en.into())], "only the final, painted language row can speak");
        assert!(frame(stable).is_empty(), "stable typed row must not repeat");
        assert_eq!(frame(Frame::Sheet { discard_first: false, change_locale: true }),
            [Effect::Cancel], "retire old pending text, not replay it in the new locale");
        assert_eq!(frame(stable), [Effect::Speak(auto_fr.into())], "same row, freshly painted French text");
        assert!(frame(stable).is_empty(), "stable localized caption must not repeat");
        assert_eq!(frame(Frame::CloseSheet), [Effect::Cancel],
            "neither the closed sheet nor the underlay may speak in the revoked frame");
        assert_eq!(frame(Frame::Page(page_off)), [Effect::Speak(page_off.into())],
            "fresh underlay paint can speak again");
        assert_eq!(frame(Frame::Page(page_on)), [Effect::Speak(page_on.into())],
            "changed public text must replace a prior utterance even with the same focus ID");
        assert!(frame(Frame::Page(page_on)).is_empty());
    }

    fn ui_frame(
        ctx: &Context, textures: &mut FrameTextures, owner: Option<Scope>, offered: Option<(Id, &str)>,
        current: Option<(Scope, Id)>,
    ) -> Effect {
        let mut effect = Effect::None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            begin(ctx, true);
            begin_layer(ctx, owner);
            if let Some((id, label)) = offered {
                offer_reader_label(ctx, id, true, label);
            }
            select_with_scope(ctx, current.map(|(scope, _)| scope).or(owner), current.map(|(_, id)| id));
            effect = end(ctx, true);
        });
        textures.finish(&mut out);
        effect
    }


    #[test]
    fn w53_m46r_reader_keeps_only_retained_focus_across_same_names_and_return() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let page = scope(Layer::Page);
        let returned = Scope { visit: page.visit + 1, ..page };
        let first = Id::unique("m46r-public-first");
        let second = Id::unique("m46r-public-second");
        let latest = Id::unique("m46r-public-latest");
        let same_name = "Public control";
        let latest_name = "Current public value";

        let mut frame = |owner, target, label: &str, reflow, cover| {
            let mut passes = 0;
            let mut effects = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                passes += 1;
                let ctx = ui.ctx().clone();
                let provisional = reflow && ctx.current_pass_index() == 0;
                begin(&ctx, true);
                begin_layer(&ctx, Some(owner));
                let chosen = if provisional { first } else { target };
                let text = if provisional { "Discarded intermediate value" } else { label };
                let (_, rect) = ui.allocate_space(egui::vec2(120.0, 24.0));
                ctx.memory_mut(|m| m.request_focus(chosen));
                let hit = ui.interact(rect, chosen, egui::Sense::click());
                let visible = hit.has_focus() && ui.clip_rect().contains_rect(hit.rect);
                assert!(visible, "fixture must paint and focus its row");
                ui.painter().rect_filled(hit.rect, 0.0, egui::Color32::WHITE);
                offer_reader_label(&ctx, hit.id, visible, text);
                if provisional {
                    ctx.request_discard("M46R: replace speculative layout");
                }
                let selection = if cover && provisional {
                    revoke_frame(&ctx)
                } else {
                    select_public(&ctx, Some(owner), Some(hit.id), Some(hit.id))
                };
                for effect in [selection, end(&ctx, true)] {
                    if effect != Effect::None {
                        effects.push(effect);
                    }
                }
            });
            textures.finish(&mut out);
            assert_eq!(passes, if reflow { 2 } else { 1 });
            effects
        };

        assert_eq!(frame(page, first, same_name, false, false), [Effect::Speak(same_name.into())]);
        assert!(frame(page, first, same_name, false, false).is_empty());
        assert_eq!(frame(page, second, same_name, false, false), [Effect::Speak(same_name.into())]);
        assert!(frame(page, second, same_name, false, false).is_empty());
        assert_eq!(frame(page, latest, latest_name, true, false), [Effect::Speak(latest_name.into())]);
        assert!(frame(page, latest, latest_name, false, false).is_empty());
        assert_eq!(frame(page, latest, latest_name, true, true), [Effect::Cancel]);
        assert_eq!(frame(returned, latest, latest_name, false, false), [Effect::Speak(latest_name.into())]);
        assert!(frame(returned, latest, latest_name, false, false).is_empty());

        // Even without a no-focus frame, a new visit is not the prior ticket.
        let returned_again = Scope { visit: returned.visit + 1, ..returned };
        assert_eq!(frame(returned_again, latest, latest_name, false, false), [Effect::Speak(latest_name.into())]);
    }


    #[test]
    fn w52_reader_pickup_reoffers_only_one_fresh_matching_visible_target() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let page = scope(Layer::Page);
        let row = Id::new("w52-public-text-size-fixture");
        let first = "UI Text Scale 120%";
        let changed = "UI Text Scale 130%";
        let visible = |textures: &mut FrameTextures, scope, id, label| {
            ui_frame(&ctx, textures, Some(scope), Some((id, label)), Some((scope, id)))
        };
        let clipped = |textures: &mut FrameTextures, scope| {
            ui_frame(&ctx, textures, Some(scope), None, None)
        };

        assert_eq!(visible(&mut textures, page, row, first), Effect::Speak(first.into()));
        assert_eq!(clipped(&mut textures, page), Effect::CancelClipped);
        assert_eq!(visible(&mut textures, page, row, first), Effect::RecoverClipped(first.into()));
        assert_eq!(visible(&mut textures, page, row, first), Effect::None);

        assert_eq!(clipped(&mut textures, page), Effect::CancelClipped);
        assert_eq!(visible(&mut textures, page, row, changed), Effect::Speak(changed.into()));

        let other_row = Id::new("w52-public-other-row");
        assert_eq!(clipped(&mut textures, page), Effect::CancelClipped);
        assert_eq!(visible(&mut textures, page, other_row, changed), Effect::Speak(changed.into()));

        let revisit = Scope { visit: page.visit + 1, ..page };
        assert_eq!(clipped(&mut textures, page), Effect::CancelClipped);
        assert_eq!(visible(&mut textures, revisit, other_row, changed), Effect::Speak(changed.into()));

        let menu = Scope { layer: Layer::Menu, ..revisit };
        assert_eq!(clipped(&mut textures, menu), Effect::Cancel);
        assert_eq!(visible(&mut textures, revisit, other_row, changed), Effect::Speak(changed.into()));
        assert_eq!(visible(&mut textures, menu, other_row, changed), Effect::Speak(changed.into()));
        assert_eq!(visible(&mut textures, menu, other_row, changed), Effect::None);
    }

    #[test]
    fn w52_reader_pickup_is_bounded_and_never_supplies_stale_speech() {
        let page = scope(Layer::Page);
        let id = Id::new("w52-public-scale-fixture");
        let label = "Public scale";

        // A late cover that masks a visible offer, a known different focus,
        // duplicate ambiguity, and a pass with no final selection all keep
        // cancellation fail-closed and cannot carry a pickup witness.
        for fenced in ["covered", "different", "ambiguous", "unselected", "no-scope", "disabled"] {
            let mut a = Arbiter::default();
            paint(&mut a, stamp(1,1), page, id, label, true);
            assert_eq!(a.end(stamp(1,1), true, true), Effect::Speak(label.into()));
            let gap = stamp(2,2);
            a.begin(gap, fenced != "disabled");
            a.layer(gap, (fenced != "no-scope").then_some(page));
            match fenced {
                "covered" | "ambiguous" => {
                    a.offer(gap, id, true, label);
                    if fenced == "ambiguous" { a.offer(gap, id, true, "Different public label"); }
                    a.select(gap, Some(page), None);
                }
                "different" => a.select(gap, Some(page), Some(Id::new("different target"))),
                "unselected" => {}
                "no-scope" => a.select(gap, None, None),
                _ => a.select(gap, Some(page), None),
            }
            assert_eq!(a.end(gap, true, true), Effect::Cancel, "{fenced}");
            assert!(a.pickup.is_none(), "{fenced}");
            paint(&mut a, stamp(3,3), page, id, label, true);
            assert_eq!(a.end(stamp(3,3), true, true), Effect::Speak(label.into()), "{fenced}");
        }

        for lost in ["second-gap", "skipped-frame", "retire", "lost-window", "changed-login", "changed-owner"] {
            let mut a = Arbiter::default();
            paint(&mut a, stamp(1,1), page, id, label, true);
            assert_eq!(a.end(stamp(1,1), true, true), Effect::Speak(label.into()));
            let gap = stamp(2,2);
            a.begin(gap, true);
            a.layer(gap, Some(page));
            a.select(gap, Some(page), None);
            assert_eq!(a.end(gap, true, true), Effect::CancelClipped);
            let mut next = stamp(3,3);
            let mut owner = page;
            match lost {
                "second-gap" => {
                    a.begin(next, true);
                    a.layer(next, Some(page));
                    a.select(next, Some(page), None);
                    assert_eq!(a.end(next, true, true), Effect::None);
                    next = stamp(4,4);
                }
                "skipped-frame" => next = stamp(4,4),
                "retire" => assert_eq!(a.retire(), Effect::None),
                "lost-window" => {
                    assert_eq!(a.end(next, false, false), Effect::None);
                    paint(&mut a, stamp(3,4), page, id, label, true);
                    assert_eq!(a.end(stamp(3,4), true, true), Effect::None);
                    next = stamp(4,5);
                }
                "changed-login" => owner.login += 1,
                "changed-owner" => owner.owner += 1,
                _ => unreachable!(),
            }
            paint(&mut a, next, owner, id, label, true);
            assert_eq!(a.end(next, true, true), Effect::Speak(label.into()), "{lost}");
        }
    }

    #[test]
    fn w52_reader_late_final_authority_loss_cannot_keep_a_reflow_pickup() {
        let page = scope(Layer::Page);
        let id = Id::new("public scale");
        let label = "UI Text Scale 125%";
        for final_scope in [None, Some(Scope { login: page.login + 1, ..page }),
            Some(Scope { owner: page.owner + 1, ..page }),
            Some(Scope { visit: page.visit + 1, ..page }),
            Some(Scope { layer: Layer::Menu, ..page })]
        {
            let mut a = Arbiter::default();
            paint(&mut a, stamp(1,1), page, id, label, true);
            assert_eq!(a.end(stamp(1,1), true, true), Effect::Speak(label.into()));
            // The earlier painted owner survives until the final late
            // boundary, but no fully visible row was offered.
            let gap = stamp(2,2);
            a.begin(gap, true);
            a.layer(gap, Some(page));
            a.select(gap, final_scope, None);
            assert_eq!(a.end(gap, true, true), Effect::Cancel);
            assert!(a.pickup.is_none());
            paint(&mut a, stamp(3,3), page, id, label, true);
            assert_eq!(a.end(stamp(3,3), true, true), Effect::Speak(label.into()));
        }
        // Even an earlier actual visible offer cannot survive a final cover.
        let mut a = Arbiter::default();
        paint(&mut a, stamp(1,1), page, id, label, true);
        assert_eq!(a.end(stamp(1,1), true, true), Effect::Speak(label.into()));
        paint(&mut a, stamp(2,2), page, id, label, true);
        a.select(stamp(2,2), None, Some(id));
        assert_eq!(a.end(stamp(2,2), true, true), Effect::Cancel);
        assert!(a.pickup.is_none());

        let mut a = Arbiter::default();
        paint(&mut a, stamp(1,1), page, id, label, true);
        assert_eq!(a.end(stamp(1,1), true, true), Effect::Speak(label.into()));
        paint(&mut a, stamp(2,2), page, id, label, true);
        a.select(stamp(2,2), None, None);
        assert_eq!(a.end(stamp(2,2), false, true), Effect::Cancel);
        assert!(a.pickup.is_none());
        paint(&mut a, stamp(2,3), page, id, label, true);
        assert_eq!(a.end(stamp(2,3), true, true), Effect::None);
        paint(&mut a, stamp(3,4), page, id, label, true);
        assert_eq!(a.end(stamp(3,4), true, true), Effect::Speak(label.into()));
    }

    #[test]
    fn w50_reader_retained_dedupe_layout_discard_and_value_change() {
        let mut a = Arbiter::default(); let id = Id::new("fixture"); let s = scope(Layer::Page);
        paint(&mut a, stamp(1,1), s, id, "first", true);
        assert_eq!(a.end(stamp(1,1), true, true), Effect::Speak("first".into()));
        assert_eq!(a.end(stamp(1,1), true, true), Effect::None);
        paint(&mut a, stamp(2,2), s, id, "discarded", true);
        assert_eq!(a.end(stamp(2,2), false, true), Effect::None);
        paint(&mut a, stamp(2,3), s, id, "first", true);
        assert_eq!(a.end(stamp(2,3), true, true), Effect::None);
        paint(&mut a, stamp(3,4), s, id, "changed", true);
        assert_eq!(a.end(stamp(3,4), true, true), Effect::Speak("changed".into()));
        assert_eq!(a.end(stamp(4,5), true, true), Effect::Cancel);
        assert_eq!(a.end(stamp(5,6), true, true), Effect::None);
    }
    #[test]
    fn w50_reader_final_layer_focus_sensitive_and_generation_are_fenced() {
        let mut a = Arbiter::default(); let id = Id::new("shared"); let other = Id::new("other");
        let page = scope(Layer::Page); let menu = scope(Layer::Menu);
        paint(&mut a, stamp(1,1), page, id, "page", true);
        a.layer(stamp(1,1), Some(menu)); a.offer(stamp(1,1), id, true, "menu");
        a.select(stamp(1,1), Some(page), Some(id));
        assert_eq!(a.end(stamp(1,1), true, true), Effect::None);
        paint(&mut a, stamp(2,2), menu, id, "menu", true);
        a.select(stamp(2,2), Some(menu), Some(other));
        assert_eq!(a.end(stamp(2,2), true, true), Effect::None);
        paint(&mut a, stamp(3,3), menu, id, "menu", true);
        assert_eq!(a.end(stamp(3,3), true, true), Effect::Speak("menu".into()));
        paint(&mut a, stamp(4,4), menu, id, "menu", true);
        assert_eq!(a.end(stamp(4,4), false, false), Effect::Cancel);
        paint(&mut a, stamp(5,5), menu, id, "menu", true);
        assert_eq!(a.end(stamp(5,5), true, true), Effect::Speak("menu".into()));
        let generation = Scope { login: 5, ..menu };
        paint(&mut a, stamp(6,6), generation, id, "menu", true);
        assert_eq!(a.end(stamp(6,6), true, true), Effect::Speak("menu".into()));
        paint(&mut a, stamp(7,7), generation, id, "menu", false);
        assert_eq!(a.end(stamp(7,7), true, true), Effect::Cancel);
    }
    #[test]
    fn w50_reader_ambiguous_and_unfocused_offers_never_speak() {
        let mut a = Arbiter::default(); let id = Id::new("row"); let s = scope(Layer::Qam);
        let t = stamp(1,1); a.begin(t,true); a.layer(t,Some(s));
        a.offer(t,id,false,"not focused"); a.offer(t,id,true,"\n");
        a.select(t,Some(s),Some(id));
        assert_eq!(a.end(t,true,true),Effect::None);
        let t = stamp(2,2); a.begin(t,true);a.layer(t,Some(s));
        a.offer(t,id,true,"one");a.offer(t,id,true,"other");a.select(t,Some(s),Some(id));
        assert_eq!(a.end(t,true,true),Effect::None);
        paint(&mut a,stamp(3,3),s,id,"actual",true);
        assert_eq!(a.end(stamp(3,3),true,true),Effect::Speak("actual".into()));
        assert_eq!(a.retire(),Effect::Cancel); assert_eq!(a.retire(),Effect::None);
    }

    #[test]
    fn m54i_stale_public_map_after_drawer_modal_and_locale_cutover_never_replays() {
        if !reader_locale_fixture("m54i_stale_public_map_after_drawer_modal_and_locale_cutover_never_replays") {
            return;
        }
        use crate::bigpicture::system::accessibility::ReaderLanguage;
        use i18n::Lang::{English, French};
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        let page = scope(Layer::Page);
        let drawer = scope(Layer::Qam);
        let row = Id::unique("m54i-reader-language-row");
        let caption = || {
            let title = i18n::steam_loc_or("#Settings_ScreenReader_Locale", i18n::t!("Reader Language"));
            let value = ReaderLanguage::Auto.settings_caption_for_reader(i18n::language());
            format!("{title}: {value}")
        };
        // Only synthetic, already public labels. No speech worker or secret
        // input is constructed. The effect stream is the in-memory queue seam.
        let mut frame = |owner, publish: bool, paint: &str, private_cover: bool| {
            let mut effects = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx().clone();
                begin(&ctx, true);
                begin_layer(&ctx, Some(page));
                let (_, rect) = ui.allocate_space(egui::vec2(320.0, 26.0));
                ctx.memory_mut(|m| m.request_focus(row));
                let hit = ui.interact(rect, row, egui::Sense::click());
                assert!(hit.has_focus() && ui.clip_rect().contains_rect(hit.rect));
                ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, paint,
                    egui::FontId::proportional(14.0), egui::Color32::WHITE);
                if publish {
                    let map = Id::new(("w50-reader-accessibility-labels", ctx.viewport_id()));
                    let stamp = Stamp::now(&ctx);
                    ctx.data_mut(|d| d.insert_temp(map,
                        (stamp.frame, stamp.pass,
                        vec![(row, paint.to_owned())])));
                }
                offer_accessibility(&ctx, row, true);
                if owner == drawer {
                    // The drawer owns the same synthetic raw row ID. Only its
                    // own fresh public offer may replace the underlay.
                    begin_layer(&ctx, Some(drawer));
                    offer_reader_label(&ctx, row, true, paint);
                }
                let selected = if private_cover {
                    revoke_frame(&ctx)
                } else {
                    select_public(&ctx, Some(owner), Some(row), Some(row))
                };
                for effect in [selected, end(&ctx, true)] {
                    if effect != Effect::None { effects.push(effect); }
                }
            });
            textures.finish(&mut out);
            effects
        };
        i18n::set_language(English);
        let en = caption();
        assert_eq!(frame(page, true, &en, false), [Effect::Speak(en.clone())]);
        assert!(frame(page, true, &en, false).is_empty());
        assert_eq!(frame(drawer, false, "Public drawer control", false),
            [Effect::Speak("Public drawer control".into())]);
        assert!(frame(drawer, false, "Public drawer control", false).is_empty());
        assert_eq!(frame(drawer, false, "Public drawer control", true), [Effect::Cancel]);
        assert!(frame(drawer, false, "Public drawer control", true).is_empty());
        i18n::set_language(French);
        let fr = caption();
        assert_ne!(fr, en);
        // Repaint of the same focused row is not a publication. The map
        // still holds the old English value; it cannot authorize speech.
        assert!(frame(page, false, &fr, false).is_empty(), "old map survived a modal/locale cutover");
        assert_eq!(frame(page, true, &fr, false), [Effect::Speak(fr.clone())]);
        assert!(frame(page, true, &fr, false).is_empty());
    }

}
