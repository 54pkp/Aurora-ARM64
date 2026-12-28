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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp { frame: u64, pass: u64 }
impl Stamp {
    fn now(ctx: &Context) -> Self {
        Self { frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr() }
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Utterance { scope: Scope, id: Id, label: String }

#[derive(Clone, Default)]
struct Offers { rows: Vec<(Id, String)>, ambiguous: bool }
impl Offers {
    fn add(&mut self, id: Id, label: &str) {
        // Callers construct public localized command/value labels. Bound the
        // queue and fail closed on ambiguous duplicate registrations.
        if label.is_empty() || label.len() > 512 || label.chars().any(char::is_control)
            || label.trim().is_empty() { return; }
        if let Some((_, prior)) = self.rows.iter().find(|(old, _)| *old == id) {
            if prior != label { self.ambiguous = true; }
        } else if self.rows.len() < 8 {
            self.rows.push((id, label.to_owned()));
        } else {
            self.ambiguous = true;
        }
    }
    fn choose(&self, scope: Scope, id: Id) -> Option<Utterance> {
        if self.ambiguous { return None }
        self.rows.iter().find(|(offered, _)| *offered == id)
            .map(|(_, label)| Utterance { scope, id, label: label.clone() })
    }
}

#[derive(Clone)]
struct Pass { stamp: Stamp, enabled: bool, scope: Option<Scope>, offers: Offers, final_label: Option<Utterance> }
#[derive(Clone, Default)]
struct Arbiter { pass: Option<Pass>, last: Option<Utterance>, completed: Option<Stamp> }
#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Effect { None, Cancel, Speak(String) }

impl Arbiter {
    fn begin(&mut self, stamp: Stamp, enabled: bool) {
        self.pass = Some(Pass { stamp, enabled, scope: None, offers: Offers::default(), final_label: None });
    }
    fn layer(&mut self, stamp: Stamp, scope: Option<Scope>) {
        if let Some(pass) = self.pass.as_mut().filter(|p| p.stamp == stamp) {
            pass.scope = scope.filter(|_| pass.enabled);
            pass.offers = Offers::default();
            pass.final_label = None;
        }
    }
    fn offer(&mut self, stamp: Stamp, id: Id, focused: bool, label: &str) {
        if let Some(pass) = self.pass.as_mut().filter(|p| p.stamp == stamp && p.enabled && p.scope.is_some() && focused) {
            pass.offers.add(id, label);
        }
    }
    fn select(&mut self, stamp: Stamp, actual: Option<(Scope, Id)>) {
        if let Some(pass) = self.pass.as_mut().filter(|p| p.stamp == stamp) {
            pass.final_label = actual.filter(|(scope, _)| pass.enabled && pass.scope == Some(*scope))
                .and_then(|(scope, id)| pass.offers.choose(scope, id));
        }
    }
    fn end(&mut self, stamp: Stamp, retained: bool, focused: bool) -> Effect {
        // Focus loss is an actual window boundary, independent of discard.
        if !focused { return self.retire() }
        if !retained {
            // Only a retained pass can replace or retire the utterance.
            self.pass = None;
            return Effect::None;
        }
        if self.completed == Some(stamp) { return Effect::None }
        self.completed = Some(stamp);
        let next = self.pass.take().filter(|p| p.stamp == stamp && p.enabled && focused)
            .and_then(|p| p.final_label);
        if self.last == next { return Effect::None }
        self.last = next;
        match self.last.as_ref() {
            Some(label) => Effect::Speak(label.label.clone()),
            None => Effect::Cancel,
        }
    }
    fn retire(&mut self) -> Effect {
        self.pass = None;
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
/// Public local labels only. The caller supplies its actual rendered hit;
/// final ownership/visibility is checked separately.
pub(crate) fn offer_reader_label(ctx: &Context, id: Id, focused: bool, label: &str) {
    if !root(ctx) || !focused { return }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).offer(stamp, id, focused, label));
}
/// PANEL's explicit bounded key-label map. Never derive text from widgets.
pub(crate) fn offer_accessibility(ctx: &Context, id: Id, full_visible_focus: bool) {
    if !root(ctx) || !full_visible_focus { return }
    let stamp = Stamp::now(ctx);
    let map_key = Id::new(("w50-reader-accessibility-labels", ctx.viewport_id()));
    let label = ctx.data_mut(|d| {
        let arb = d.get_temp_mut_or_default::<Arbiter>(key());
        if !arb.pass.as_ref().is_some_and(|p| p.stamp == stamp && p.enabled
            && p.scope.is_some_and(|scope| scope.layer == Layer::Page)) { return None }
        let (frame, pass, rows) = d.get_temp::<(u64,u64,Vec<(Id,String)>)>(map_key)?;
        if frame != stamp.frame || pass != stamp.pass || rows.len() > 24 { return None }
        let mut matches = rows.into_iter().filter(|(row, _)| *row == id);
        let (_, label) = matches.next()?;
        matches.next().is_none().then_some(label)
    });
    if let Some(label) = label { offer_reader_label(ctx, id, true, &label); }
}
pub(crate) fn select(ctx: &Context, current: Option<(Scope, Id)>) {
    if !root(ctx) { return }
    let stamp = Stamp::now(ctx);
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arbiter>(key()).select(stamp, current));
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
    use super::*;
    fn stamp(frame: u64, pass: u64) -> Stamp { Stamp { frame, pass } }
    fn scope(layer: Layer) -> Scope { Scope { owner: 1, login: 2, visit: 3, layer } }
    fn paint(a: &mut Arbiter, t: Stamp, s: Scope, id: Id, text: &str, enabled: bool) {
        a.begin(t, enabled); a.layer(t, Some(s)); a.offer(t, id, true, text); a.select(t, Some((s,id)));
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
        a.select(stamp(1,1), Some((page,id)));
        assert_eq!(a.end(stamp(1,1), true, true), Effect::None);
        paint(&mut a, stamp(2,2), menu, id, "menu", true);
        a.select(stamp(2,2), Some((menu,other)));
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
        a.select(t,Some((s,id)));
        assert_eq!(a.end(t,true,true),Effect::None);
        let t = stamp(2,2); a.begin(t,true);a.layer(t,Some(s));
        a.offer(t,id,true,"one");a.offer(t,id,true,"other");a.select(t,Some((s,id)));
        assert_eq!(a.end(t,true,true),Effect::None);
        paint(&mut a,stamp(3,3),s,id,"actual",true);
        assert_eq!(a.end(stamp(3,3),true,true),Effect::Speak("actual".into()));
        assert_eq!(a.retire(),Effect::Cancel); assert_eq!(a.retire(),Effect::None);
    }
}
