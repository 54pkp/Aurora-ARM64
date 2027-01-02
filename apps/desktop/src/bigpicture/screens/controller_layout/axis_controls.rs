//! Separate saved stick override and native trigger command/axis presentation.
use super::{cfg_paint, paint, w, GameControllerConfig, GameControllerConfigStore, STICK_DEADZONES};
use client::pads::{NativeActivator, NativeCommandProgram, NativeSource, NativeTarget};
use egui::{Align2, Color32, Painter, Rect};
use i18n::t;
use model::AppId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeadzoneReadback {
    Inherited,
    Explicit(u8),
    Unavailable,
}
impl DeadzoneReadback {
    pub(super) fn label(self) -> String {
        match self {
            Self::Inherited => t!("Inherit").into(),
            Self::Explicit(pct) => format!("{pct}%"),
            Self::Unavailable => t!("Unavailable").into(),
        }
    }
    pub(super) fn selected(self) -> usize {
        match self {
            Self::Explicit(pct) => STICK_DEADZONES.iter().position(|v| *v == pct).unwrap_or(usize::MAX),
            _ => usize::MAX,
        }
    }
}

pub(super) fn deadzone_readback(store: &GameControllerConfigStore, app: AppId) -> DeadzoneReadback {
    if app == 0 || store.readback_failed { return DeadzoneReadback::Unavailable; }
    let Some(cfg) = store.games.get(&app) else { return DeadzoneReadback::Inherited; };
    match cfg.stick_deadzone_override_pct {
        Some(pct) if pct <= 50 => DeadzoneReadback::Explicit(pct),
        Some(_) => DeadzoneReadback::Unavailable,
        None if cfg.action_set_only => DeadzoneReadback::Inherited,
        // Legacy full records have always applied their clamped stored value.
        None => DeadzoneReadback::Explicit(cfg.stick_deadzone_pct.min(50)),
    }
}

pub(super) fn stick_deadzone_edit(
    store: &GameControllerConfigStore, app: AppId, expected: &GameControllerConfig,
    shown: DeadzoneReadback, pct: u8,
) -> Option<GameControllerConfigStore> {
    if !STICK_DEADZONES.contains(&pct) || shown == DeadzoneReadback::Unavailable
        || deadzone_readback(store, app) != shown || store.get(app) != *expected
    { return None; }
    let mut cfg = expected.clone();
    if !store.games.contains_key(&app) { cfg.action_set_only = true; }
    // Even selecting 10% against an inherited placeholder must create the
    // independent typed field. Do not clear the sparse record marker.
    cfg.stick_deadzone_override_pct = Some(pct);
    if !cfg.action_set_only { cfg.stick_deadzone_pct = pct; }
    let mut next = store.clone();
    next.set(app, cfg).then_some(next)
}

#[derive(Clone, Copy)]
pub(super) struct TriggerGroup {
    pub axis: &'static str,
    pub right: bool,
    pub full: usize,
    pub soft: usize,
}
// Display order only. NativeSource::ROWS and origin IDs are unchanged.
pub(super) const TRIGGER_GROUPS: [TriggerGroup; 2] = [
    TriggerGroup { axis: "RT", right: true, full: 2, soft: 3 },
    TriggerGroup { axis: "LT", right: false, full: 0, soft: 1 },
];

pub(super) fn command_inherited_label(source: NativeSource) -> &'static str {
    match source {
        NativeSource::RtFull | NativeSource::RtSoft | NativeSource::LtFull | NativeSource::LtSoft => t!("Inherit"),
        _ => source.inherited_label(),
    }
}
pub(super) fn command_label(source: NativeSource, target: Option<NativeTarget>, program: Option<&NativeCommandProgram>) -> String {
    if let Some(program) = program {
        // A valid source has either a direct target or a program, never both.
        if target.is_some() || !program.valid() { return t!("Unavailable").into(); }
        if let [cmd] = program.commands.as_slice()
            && cmd.activator == NativeActivator::Press && cmd.subcommands.is_empty()
        {
            return cmd.target.label().into();
        }
        return format!("{} ({})", t!("Commands"), program.commands.len());
    }
    target.map_or_else(|| command_inherited_label(source), NativeTarget::label).into()
}

pub(super) fn paint_trigger_axis(p: &Painter, card: Rect, s: f32, axis: &str, available: bool, ink: Color32) {
    let controls = cfg_paint::BindingRowControlLayout::compute(card, s);
    let pad = cfg_paint::EDITOR_CARD_PAD_CSS * s;
    let left = Rect::from_min_max(card.left_top() + egui::vec2(pad, 0.0),
        egui::pos2(controls.standalone_dropdown.left() - pad, card.bottom()));
    let right = controls.standalone_dropdown;
    let p = p.with_clip_rect(p.clip_rect().intersect(card));
    p.rect_filled(card, paint::radius(cfg_paint::EDITOR_CARD_RADIUS_CSS*s), cfg_paint::CARD_IDLE_BG);
    if left.is_positive() {
        paint::line(&p.with_clip_rect(p.clip_rect().intersect(left)), left.left_center(), Align2::LEFT_CENTER,
            t!("Analog output trigger"), w::font(16.0*s), ink, left.width());
    }
    let value = if available { format!("{axis} · {}", t!("Read-only")) } else { t!("Unavailable").into() };
    if right.is_positive() {
        paint::line(&p.with_clip_rect(p.clip_rect().intersect(right)), right.right_center(), Align2::RIGHT_CENTER,
            &value, w::font(16.0*s), ink, right.width());
    }
}

/// Keep the familiar whole-percent caption unless rounding hides the span.
fn effective_trigger_range_label(start: f32, end: f32) -> String {
    let rounded_start = format!("{:.0}", start * 100.0);
    let rounded_end = format!("{:.0}", end * 100.0);
    if rounded_start != rounded_end {
        return format!("{rounded_start}–{rounded_end}%");
    }

    // Scale the original readback values in f64, without adding another
    // f32 rounding step or changing the validated range used by input.
    let start = f64::from(start) * 100.0;
    let end = f64::from(end) * 100.0;
    let span = end - start;
    if span >= 0.1 {
        let tenth_start = format!("{start:.1}");
        let tenth_end = format!("{end:.1}");
        if tenth_start != tenth_end {
            return format!("{tenth_start}–{tenth_end}%");
        }
    }
    if span >= 0.01 {
        return format!("{start:.2}–{end:.2}%");
    }

    // Do not invent distinct decimal endpoints for sub-display spans.
    format!("≈{start:.2}% · Δ<0.01%")
}

/// Each choice is a complete immutable scoped CAS proposal. Two physical
/// triggers cannot silently compete for one virtual analog axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TriggerField { Output(bool), Start(bool), End(bool) }
impl TriggerField {
    pub(super) fn fields(right: bool) -> [Self;3] {
        [Self::Output(right),Self::Start(right),Self::End(right)]
    }
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Output(_) => t!("Analog output trigger"),
            Self::Start(_) => t!("Analog deadzone start"),
            Self::End(_) => t!("Analog deadzone end"),
        }
    }
    pub(super) fn right(self)->bool {match self {Self::Output(r)|Self::Start(r)|Self::End(r)=>r}}
    pub(super) fn choice_title(self) -> String {
        // Qualify the physical source even when its output is swapped/off.
        format!("{}: {}", if self.right() { "RT" } else { "LT" }, self.title())
    }
    pub(super) fn supported(self,caps:[bool;2])->bool {caps[usize::from(self.right())]}
    fn output_label(right:bool,mode:client::pads::NativeTriggerOutput)->String {
        use client::pads::NativeTriggerOutput::*;
        match mode {Inherit=>format!("{} ({})",if right{"RT"}else{"LT"},t!("Inherit")),
            Off=>t!("Off").into(),Lt=>"LT".into(),Rt=>"RT".into()}
    }
    pub(super) fn current(self,tuning:ScopedAxisTuning)->String {
        let option=tuning.triggers()[usize::from(self.right())];
        match self {
            Self::Output(right)=>Self::output_label(right,option.output),
            Self::Start(_)=>option.start_pct.map_or_else(||t!("Inherit").into(),|p|format!("{p}%")),
            Self::End(_)=>option.end_pct.map_or_else(||t!("Inherit").into(),|p|format!("{p}%")),
        }
    }
    fn choices(self,tuning:ScopedAxisTuning,caps:[bool;2])->Vec<(String,ScopedAxisTuning)> {
        use client::pads::NativeTriggerOutput::*;
        let right=self.right();
        let mut rows=Vec::new();
        if !self.supported(caps) {return rows;}
        let mut push=|label:String,next:ScopedAxisTuning| {
            let changed=tuning.triggers().into_iter().zip(next.triggers()).zip(caps)
                .all(|((prior,next),proved)|prior==next || proved);
            if next.valid() && changed && (self.range_field() || !rows.iter().any(|(_,prior)|*prior==next)) {rows.push((label,next));}
        };
        match self {
            Self::Output(_)=>{
                for mode in [Inherit,Off,Lt,Rt] {
                    let mut next=tuning;next.trigger_mut(right).output=mode;
                    push(Self::output_label(right,mode),next);
                }
                // Explicit pair proposals are the only way to change the
                // other physical trigger. Keep each side's deadzones.
                let mut swap=tuning;swap.left_trigger.output=Rt;swap.right_trigger.output=Lt;
                push(t!("Swap triggers").into(),swap);
                let mut restore=tuning;restore.left_trigger.output=Inherit;restore.right_trigger.output=Inherit;
                push(t!("Restore both trigger outputs").into(),restore);
            }
            Self::Start(_) | Self::End(_)=>{
                for value in std::iter::once(None).chain((0..=100).map(Some)) {
                    let mut next=tuning;let options=next.trigger_mut(right);
                    if matches!(self,Self::Start(_)) {options.start_pct=value;}else{options.end_pct=value;}
                    push(value.map_or_else(||t!("Inherit").into(),|p|format!("{p}%")),next);
                }
            }
        }
        rows
    }
    pub(super) fn range_field(self)->bool{!matches!(self,Self::Output(_))}
    pub(super) fn pct(self,t:ScopedAxisTuning)->Option<u8>{
        let o=t.triggers()[usize::from(self.right())];
        match self {Self::Start(_)=>o.start_pct,Self::End(_)=>o.end_pct,_=>None}
    }
    /// The track and a one-percent D-pad nudge resolve against exactly the
    /// same reviewed discrete domain. The inherited marker is a separate button.
    pub(super) fn nearest(self,rows:&[(String,ScopedAxisTuning)],pct:u8)->Option<usize>{
        rows.iter().enumerate().filter_map(|(i,(_,t))|Some((i,self.pct(*t)?.abs_diff(pct))))
            .min_by_key(|(_,d)|*d).map(|(i,_)|i)
    }
    /// An outward step on a clamped boundary must not convert an inherited
    /// value to an explicit override or discard an existing proposal.
    pub(super) fn nudge_reviewed(
        self,
        rows: &[(String, ScopedAxisTuning)],
        lo: u8,
        hi: u8,
        current: u8,
        step: i32,
    ) -> Option<usize> {
        if !(lo..=hi).contains(&current) || !matches!(step, -1 | 1) {
            return None;
        }
        let target = (i32::from(current) + step).clamp(i32::from(lo), i32::from(hi)) as u8;
        if target == current {
            return None;
        }
        let index = self.nearest(rows, target)?;
        let value = self.pct(rows[index].1)?;
        ((i32::from(value) - i32::from(current)).signum() == step).then_some(index)
    }

    pub(super) fn at_x(self,rows:&[(String,ScopedAxisTuning)],lo:u8,hi:u8,left:f32,right:f32,x:f32)->Option<usize>{
        if hi<lo || !x.is_finite() || !left.is_finite() || !right.is_finite() || right<=left {return None;}
        let frac=((x-left)/(right-left)).clamp(0.0,1.0);
        self.nearest(rows,lo+(frac*f32::from(hi-lo)).round() as u8)
    }
    /// Preview the same complete proposal as the caption and confirmation.
    /// An inherited draft has no explicit percentage: resolve its calibrated
    /// endpoint using the draft, not the old saved override.
    pub(super) fn marker_pct(self, saved: ScopedAxisTuning, proposed: Option<ScopedAxisTuning>,
        proof: client::pads::NativeTriggerProof) -> Option<u8> {
        proposed.and_then(|v| self.pct(v)).or_else(|| {
            if !self.range_field() { return None; }
            let i = usize::from(self.right());
            let o = proposed.unwrap_or(saved).triggers()[i];
            let (a, b) = proof.ranges[i]?.effective(o)?;
            Some(((if matches!(self, Self::Start(_)) { a } else { b }) * 100.0).round() as u8)
        })
    }
    pub(super) fn checked_choices(self,t:ScopedAxisTuning,proof:client::pads::NativeTriggerProof)->Vec<(String,ScopedAxisTuning)>{
        let i=usize::from(self.right());
        let mut rows=self.choices(t,proof.caps);
        if self.range_field(){
            let Some(range)=proof.ranges[i] else{return vec![];};
            rows.retain(|(_,next)|{
                let opt=next.triggers()[i];
                range.effective(opt).is_some()
                    && (!matches!(self,Self::Start(_)) || opt.start_pct.is_none_or(|p|range.valid_start(p)))
            });
        }
        rows
    }
    pub(super) fn saved_effective(self,t:ScopedAxisTuning,proof:client::pads::NativeTriggerProof)->String{
        let value=self.current(t);
        if !self.range_field(){return value;}
        let i=usize::from(self.right());
        match proof.ranges[i].and_then(|r|r.effective(t.triggers()[i])){
            Some((a,b))=>format!("{value} · {}", effective_trigger_range_label(a, b)),
            None=>format!("{value} · {}",t!("Unavailable")),
        }
    }
    pub(super) fn options(self,tuning:ScopedAxisTuning,caps:[bool;2])->(Vec<String>,usize) {
        let rows=self.choices(tuning,caps);
        let selected=rows.iter().position(|(_,next)|*next==tuning).unwrap_or(usize::MAX);
        (rows.into_iter().map(|(label,_)|label).collect(),selected)
    }
    pub(super) fn next(self,tuning:ScopedAxisTuning,caps:[bool;2],index:usize)->Option<ScopedAxisTuning> {
        self.choices(tuning,caps).get(index).map(|(_,next)|*next)
    }
}

// An unproven saved action set is not the layout-level scope, even if
// layout-level preferences exist. No saved selection keeps legacy inheritance.
pub(super) fn editor_axis_scope<S: Clone>(layout: &S, exact_set: Option<S>, selection_saved: bool) -> Option<S> {
    exact_set.or_else(|| (!selection_saved).then(|| layout.clone()))
}

// Each gear expands only its own physical source. All proposals travel
// through the same immutable native-axis CAS ticket as the legacy controls.
use client::pads::{NativeStickMode, NativeStickSide, ScopedAxisTuning};
use client::pads::haptics::StickResponseCurve;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StickField {
    Mode(NativeStickSide), Deadzone(NativeStickSide), Curve(NativeStickSide),
    Gain(NativeStickSide), InvertX(NativeStickSide), InvertY(NativeStickSide),
}
impl StickField {
    pub(super) fn parameters(side: NativeStickSide) -> [Self;5] {
        [Self::Deadzone(side),Self::Curve(side),Self::Gain(side),Self::InvertX(side),Self::InvertY(side)]
    }
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Mode(_) => t!("Behavior"),
            Self::Deadzone(_) => t!("Stick deadzone"),
            Self::Curve(_) => t!("Response curve"),
            Self::Gain(_) => t!("Sensitivity"),
            Self::InvertX(_) => t!("Invert X"),
            Self::InvertY(_) => t!("Invert Y"),
        }
    }
    fn side(self) -> NativeStickSide {
        match self { Self::Mode(s)|Self::Deadzone(s)|Self::Curve(s)|Self::Gain(s)|Self::InvertX(s)|Self::InvertY(s)=>s }
    }
    pub(super) fn choice_title(self) -> String {
        let side = match self.side() {
            NativeStickSide::Left => t!("Left Stick"),
            NativeStickSide::Right => t!("Right Stick"),
        };
        format!("{side}: {}", self.title())
    }
    fn curve_label(curve:StickResponseCurve)->&'static str{
        match curve{
            StickResponseCurve::Linear=>t!("Linear"),StickResponseCurve::Relaxed=>t!("Relaxed"),
            StickResponseCurve::Aggressive=>t!("Aggressive"),StickResponseCurve::Wide=>t!("Wide"),
            StickResponseCurve::ExtraWide=>t!("Extra Wide"),
        }
    }
    pub(super) fn current(self,t:ScopedAxisTuning)->String {
        let side=self.side();let v=t.stick(side);
        match self {
            Self::Mode(_) => match v.mode{
                NativeStickMode::Inherit=>t!("Inherit").into(),NativeStickMode::Disabled=>t!("Off").into(),
                NativeStickMode::OtherStick=>t!("Other stick").into(),
            },
            Self::Deadzone(_) => v.deadzone_pct.map_or_else(||t!("Inherit").into(),|p|format!("{p}%")),
            Self::Curve(_) => v.curve.map_or_else(||t!("Inherit").into(),|c|Self::curve_label(c).into()),
            Self::Gain(_) => format!("{}%",t.stick_gain(side)),
            Self::InvertX(_) => if v.invert_x{t!("On")}else{t!("Off")}.into(),
            Self::InvertY(_) => if t.stick_invert_y(side){t!("On")}else{t!("Off")}.into(),
        }
    }
    fn choices(self,t:ScopedAxisTuning)->Vec<(String,ScopedAxisTuning)> {
        let side=self.side();
        let mut out=Vec::new();
        let mut push=|label:String,change:ScopedAxisTuning|{if change.valid(){out.push((label,change));}};
        match self {
            Self::Mode(_) => {
                for (label,mode) in [(t!("Inherit"),NativeStickMode::Inherit),(t!("Off"),NativeStickMode::Disabled),
                    (t!("Other stick"),NativeStickMode::OtherStick)] {
                    let mut n=t;n.stick_mut(side).mode=mode;push(label.into(),n);
                }
                // A second source may already own that output. Never merge
                // vectors or silently rewrite the other source: the pair swap
                // is an explicitly labelled, atomic two-source proposal.
                let mut n=t;
                n.left_stick.mode=NativeStickMode::OtherStick;n.right_stick.mode=NativeStickMode::OtherStick;
                push(t!("Swap sticks").into(),n);
                let mut n=t;n.left_stick.mode=NativeStickMode::Inherit;n.right_stick.mode=NativeStickMode::Inherit;
                push(t!("Restore default modes for both sticks").into(),n);
            }
            Self::Deadzone(_) => {
                let mut n=t;n.stick_mut(side).deadzone_pct=None;push(t!("Inherit").into(),n);
                for v in 0..=50 {let mut n=t;n.stick_mut(side).deadzone_pct=Some(v);push(format!("{v}%"),n);}
            }
            Self::Curve(_) => {
                let mut n=t;n.stick_mut(side).curve=None;push(t!("Inherit").into(),n);
                for c in StickResponseCurve::ALL{let mut n=t;n.stick_mut(side).curve=Some(c);push(Self::curve_label(c).into(),n);}
            }
            Self::Gain(_) => for v in 25..=200 {let mut n=t;n.set_stick_gain(side,v);push(format!("{v}%"),n);},
            Self::InvertX(_) | Self::InvertY(_) => for inv in [false,true] {
                let mut n=t;
                if matches!(self,Self::InvertX(_)){n.stick_mut(side).invert_x=inv;}else{n.set_stick_invert_y(side,inv);}
                push(if inv{t!("On")}else{t!("Off")}.into(),n);
            },
        }
        out
    }
    pub(super) fn options(self,t:ScopedAxisTuning)->(Vec<String>,usize) {
        let rows=self.choices(t);
        let selected=rows.iter().position(|(_,n)|*n==t).unwrap_or(usize::MAX);
        (rows.into_iter().map(|(label,_)|label).collect(),selected)
    }
    pub(super) fn next(self,t:ScopedAxisTuning,index:usize)->Option<ScopedAxisTuning> {
        self.choices(t).get(index).map(|(_,n)|*n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{read_controller_config_strict, save_controller_config_to_path,
        commit_controller_config_at, native_card, cfg_paint::ConfiguratorNavTab, Picker, View, Visit,
        ConfigReview, ReviewKind, BindingChoice, ReviewOrigin};
    use client::pads::NativeCommand;

    #[test]
    fn w53_trigger_saved_effective_preserves_narrow_physical_spans_on_both_sides() {
        use client::pads::{NativeTriggerProof, NativeTriggerRange};

        let normal = NativeTriggerRange::from_readback(0.1, 0.9);
        for right in [false, true] {
            let side = usize::from(right);
            let field = TriggerField::Start(right);
            let mut saved = ScopedAxisTuning::default();
            saved.trigger_mut(right).start_pct = Some(50);
            let mut proof = NativeTriggerProof { caps: [true; 2], ranges: [normal; 2] };
            proof.ranges[side] = NativeTriggerRange::from_readback(0.1, 0.504);
            assert_eq!(field.saved_effective(saved, proof), "50% · 50.0–50.4%");
            assert_eq!(
                TriggerField::Start(!right).saved_effective(saved, proof),
                format!("{} · 10–90%", t!("Inherit"))
            );

            let rows = field.checked_choices(saved, proof);
            let proposed = rows.iter().find(|(_, next)| field.pct(*next) == Some(49))
                .expect("49% remains a valid one-point edit").1;
            assert_eq!(field.saved_effective(proposed, proof), "49% · 49–50%");
            assert_eq!(proposed.triggers()[1 - side], saved.triggers()[1 - side]);
            assert_eq!(field.pct(saved), Some(50));

            proof.ranges[side] = NativeTriggerRange::from_readback(0.1, 0.5004);
            assert_eq!(field.saved_effective(saved, proof), "50% · 50.00–50.04%");
            proof.ranges[side] = NativeTriggerRange::from_readback(
                0.1, f32::from_bits(0.5_f32.to_bits() + 1),
            );
            assert_eq!(field.saved_effective(saved, proof), "50% · ≈50.00% · Δ<0.01%");

            proof.ranges[side] = NativeTriggerRange::from_readback(0.1, 0.5);
            assert_eq!(field.saved_effective(saved, proof), format!("50% · {}", t!("Unavailable")));
            proof.ranges[side] = None;
            assert_eq!(field.saved_effective(saved, proof), format!("50% · {}", t!("Unavailable")));
        }
    }

    #[test]
    fn w53_trigger_fractional_caption_is_visible_in_native_dropdown() {
        use client::pads::{NativeTriggerProof, NativeTriggerRange};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let field = TriggerField::Start(true);
        let mut saved = ScopedAxisTuning::default();
        saved.right_trigger.start_pct = Some(50);
        let proof = NativeTriggerProof {
            caps: [true; 2],
            ranges: [
                NativeTriggerRange::from_readback(0.1, 0.9),
                NativeTriggerRange::from_readback(0.1, 0.504),
            ],
        };
        let value = field.saved_effective(saved, proof);
        for scale in [1.0, 1.42, 1.5] {
            for title in ["Analog deadzone start", "模拟死区起点"] {
                let card = Rect::from_min_size(
                    egui::pos2(20.0, 20.0),
                    egui::vec2(520.0, cfg_paint::EDITOR_CARD_H_CSS * scale),
                );
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 200.0))),
                    ..Default::default()
                }, |ui| {
                    cfg_paint::paint_standalone_dropdown_row(
                        ui.painter(), card, scale, true, title, &value,
                        cfg_paint::ControlVisualState::Focused,
                    );
                });
                textures.finish(&mut out);
                assert_eq!(value, "50% · 50.0–50.4%");
                let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == value.as_str() => {
                        Some((text, shape.clip_rect))
                    }
                    _ => None,
                }).expect("native dropdown must print the actual range");
                let control = cfg_paint::BindingRowControlLayout::compute(card, scale)
                    .standalone_dropdown;
                assert!(!text.galley.elided, "{title} at {scale}");
                assert!(control.contains_rect(clip), "{title} at {scale}");
                assert!(clip.expand(0.5).contains_rect(text.galley.rect.translate(text.pos.to_vec2())),
                    "{title} at {scale}");
            }
        }
    }

    #[test]
    fn w52_analog_sparse_readback_real_config_cas() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("synthetic-controller-config.json");
        let old=GameControllerConfigStore::default();
        let mut candidate=old.clone();
        let app=42;let mut cfg=candidate.get(app);
        cfg.action_set_only=true;
        let scope=serde_json::json!({"scope_version":2,"owner":76561197960265729u64,"login_epoch":7,
            "account":1,"game":42,"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64),
            "copy_sha256":"b".repeat(64),"device":{"id":"sdl-fixture","backend":"SDL3",
            "vendor":1,"product":2,"generation":7,"epoch":"fixture"}});
        let prior=ScopedAxisTuning::default();
        let next=StickField::Deadzone(NativeStickSide::Left).next(prior,11).unwrap();
        assert!(client::pads::NativeAxisGroup::set(app,&mut cfg.native_axes,&scope,prior,next));
        assert!(candidate.set(app,cfg));
        save_controller_config_to_path(&path,&old).unwrap();
        commit_controller_config_at(&path,&old,&candidate).unwrap();
        let observed=read_controller_config_strict(&path).unwrap();
        assert_eq!(observed,candidate);
        assert_eq!(client::pads::NativeAxisGroup::desired(app,&observed.get(app).native_axes,&scope),Some(next));
        let raw:serde_json::Value=serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let entry=&raw["games"]["42"];
        assert_eq!(entry["native_axes"][0]["tuning"]["left_stick"]["deadzone_pct"],10);
        assert!(entry["native_axes"][0]["tuning"].get("right_stick").is_none());
        for field in ["stick_deadzone_pct","gyro_behavior","trigger_curve","back_paddles"]{assert!(entry.get(field).is_none(),"{field}");}
        assert!(commit_controller_config_at(&path,&old,&old).is_err());
    }

    #[test]
    fn w52_analog_stick_choices_exact_sides_and_distinct_controls() {
        use NativeStickSide::{Left,Right};
        let old=ScopedAxisTuning{right_stick_gain_pct:150,right_stick_invert_y:true,..Default::default()};
        let field=StickField::Mode(Left);
        let (labels,selected)=field.options(old);
        assert_eq!(labels[selected],t!("Inherit"));
        assert!(!labels.iter().any(|v|v==t!("Other stick"))); // occupied
        let swap=field.next(old,labels.iter().position(|v|v==t!("Swap sticks")).unwrap()).unwrap();
        assert_eq!(swap.left_stick.mode,NativeStickMode::OtherStick);
        assert_eq!(swap.right_stick.mode,NativeStickMode::OtherStick);
        assert_eq!(swap.right_stick_gain_pct,150);
        let off=StickField::Mode(Right);
        let (labels,_)=off.options(swap);
        let only_left=off.next(swap,labels.iter().position(|v|v==t!("Off")).unwrap()).unwrap();
        assert_eq!(only_left.left_stick,swap.left_stick);
        assert_eq!(only_left.right_stick.mode,NativeStickMode::Disabled);
        let edited=StickField::Deadzone(Left).next(only_left,11).unwrap();
        assert_eq!(edited.left_stick.deadzone_pct,Some(10));
        assert_eq!(edited.right_stick,only_left.right_stick);
        assert_eq!(edited.right_stick_gain_pct,150);
        assert_eq!(StickField::Deadzone(Left).next(edited,0).unwrap(),only_left);
        assert!(StickField::Gain(Right).next(old,176).is_none());
        for scale in [1.0,1.25,1.42,1.5] {
            let card=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(1007.0*scale,64.0*scale));
            let controls=cfg_paint::BindingRowControlLayout::compute(card,scale);
            assert!(card.contains_rect(controls.primary_btn) && card.contains_rect(controls.gear_btn));
            assert!(controls.primary_btn.right() < controls.gear_btn.left());
        }
    }

    #[test]
    fn m34u_restore_both_stick_modes_keeps_all_other_axis_tuning() {
        use NativeStickSide::{Left, Right};

        let mut saved = ScopedAxisTuning::default();
        saved.left_stick.mode = NativeStickMode::OtherStick;
        saved.right_stick.mode = NativeStickMode::OtherStick;
        saved.left_stick.deadzone_pct = Some(12);
        saved.right_stick.deadzone_pct = Some(28);
        saved.left_stick.curve = Some(StickResponseCurve::Relaxed);
        saved.right_stick.curve = Some(StickResponseCurve::Aggressive);
        saved.set_stick_gain(Left, 75);
        saved.set_stick_gain(Right, 150);
        saved.left_stick.invert_x = true;
        saved.set_stick_invert_y(Right, true);
        saved.left_trigger.start_pct = Some(10);
        saved.right_pad_gain_pct = 125;

        let mut expected = saved;
        expected.left_stick.mode = NativeStickMode::Inherit;
        expected.right_stick.mode = NativeStickMode::Inherit;
        for side in [Left, Right] {
            let field = StickField::Mode(side);
            let (labels, selected) = field.options(saved);
            assert_eq!(field.next(saved, selected), Some(saved));
            let restore = labels.len() - 1;
            assert_eq!(labels[restore - 1], t!("Swap sticks"));
            assert_eq!(labels[restore], t!("Restore default modes for both sticks"));
            assert_eq!(field.next(saved, restore), Some(expected));
        }
    }

    #[test]
    fn m34u_restore_both_stick_modes_label_fits_owned_picker() {
        use crate::bigpicture::{
            focus::{Dir, Focus},
            steam_ui::{
                primitives::{sp_dropdown_overlay_owned, SpDropdownOutcome},
                settings_paint::publish_native_text_scale,
            },
        };
        use egui::{Context, Event, Id, Key, Modifiers, Pos2, RawInput, vec2};

        for (lang, expected_caption) in [
            (i18n::Lang::English, "Restore default modes for both sticks"),
            (i18n::Lang::SimplifiedChinese, "将双摇杆行为恢复为默认"),
        ] {
            crate::builtin::with_language(lang, || {
                let field = StickField::Mode(NativeStickSide::Left);
                let mut saved = ScopedAxisTuning::default();
                saved.left_stick.mode = NativeStickMode::OtherStick;
                saved.right_stick.mode = NativeStickMode::OtherStick;
                let (labels, selected) = field.options(saved);
                let restore = labels.len() - 1;
                assert_eq!(labels[restore], expected_caption);
                let refs: Vec<_> = labels.iter().map(String::as_str).collect();
                let title = field.choice_title();

                for width in [480.0, 1007.0] {
                    for pct in [100, 150] {
                        let ctx = Context::default();
                        ui::install_fonts(&ctx);
                        paint::set_reduced_motion_ctx(&ctx, true);
                        publish_native_text_scale(&ctx, pct);
                        let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 720.0));
                        let mut focus = Focus::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let owner = Id::unique("m34u-stick-modes");
                        let opener = Id::unique("m34u-stick-row");
                        let mut now = 1.0;
                        let mut frame = |dir, confirm, events| {
                            now += 0.05;
                            let mut result = (SpDropdownOutcome::Open, None);
                            let mut output = ctx.run_ui(RawInput {
                                screen_rect: Some(screen),
                                time: Some(now),
                                events,
                                focused: true,
                                ..Default::default()
                            }, |ui| {
                                focus.begin(ui, dir, confirm);
                                let outcome = sp_dropdown_overlay_owned(
                                    ui, &mut focus, screen, &title, &refs,
                                    selected, 1.0, owner, opener, false,
                                );
                                result = (outcome, focus.current);
                            });
                            let caption_painted = textures.with_frame(&mut output, |_, painted| {
                                painted.shapes.iter().any(|clipped| match &clipped.shape {
                                    egui::Shape::Text(text) => {
                                        text.galley.job.text == expected_caption
                                            && !text.galley.elided
                                            && clipped.clip_rect.expand(0.5).contains_rect(
                                                Rect::from_min_size(text.pos, text.galley.size()),
                                            )
                                    }
                                    _ => false,
                                })
                            });
                            (result, caption_painted)
                        };
                        assert_eq!(frame(None, true, vec![]).0.0, SpDropdownOutcome::Open);
                        for _ in selected..restore {
                            assert_eq!(
                                frame(Some(Dir::Down), false, vec![]).0.0,
                                SpDropdownOutcome::Open,
                            );
                        }
                        let (open, painted) = frame(None, false, vec![]);
                        assert_eq!(open.0, SpDropdownOutcome::Open);
                        assert!(painted, "{lang:?} {width}px at {pct}%");
                        let escape = Event::Key {
                            key: Key::Escape, physical_key: None, pressed: true,
                            repeat: false, modifiers: Modifiers::NONE,
                        };
                        assert_eq!(frame(None, false, vec![escape]).0,
                            (SpDropdownOutcome::Cancelled, Some(opener)));

                        assert_eq!(frame(None, false, vec![]).0.0, SpDropdownOutcome::Open);
                        for _ in selected..restore {
                            assert_eq!(
                                frame(Some(Dir::Down), false, vec![]).0.0,
                                SpDropdownOutcome::Open,
                            );
                        }
                        assert_eq!(frame(None, false, vec![]).0.0, SpDropdownOutcome::Open);
                        assert_eq!(
                            frame(None, true, vec![]).0,
                            (SpDropdownOutcome::Selected(restore), Some(opener)),
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn w52_stick_override_same_ten_does_not_materialize_other_inheritance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-controller-config.json");
        let mut store = GameControllerConfigStore::default();
        let mut sparse = store.get(42);
        sparse.action_set_only = true;
        sparse.active_action_set = 2;
        assert!(store.set(42, sparse));
        save_controller_config_to_path(&path, &store).unwrap();
        assert_eq!(deadzone_readback(&store, 41), DeadzoneReadback::Inherited);
        assert_eq!(deadzone_readback(&store, 42), DeadzoneReadback::Inherited);
        assert_eq!(DeadzoneReadback::Inherited.selected(), usize::MAX);
        let original = store.get(42);
        let next = stick_deadzone_edit(&store,42,&original,DeadzoneReadback::Inherited,10).unwrap();
        assert_ne!(next, store);
        assert!(next.get(42).action_set_only);
        assert_eq!(next.get(42).active_action_set,2);
        commit_controller_config_at(&path,&store,&next).unwrap();
        let observed = read_controller_config_strict(&path).unwrap();
        assert_eq!(observed, next);
        assert_eq!(deadzone_readback(&observed,42),DeadzoneReadback::Explicit(10));
        assert_eq!(deadzone_readback(&observed,42).selected(),1);
        assert!(stick_deadzone_edit(&observed,42,&original,DeadzoneReadback::Inherited,10).is_none());
        let raw: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let entry = &raw["games"]["42"];
        assert_eq!(entry["stick_deadzone_override_pct"],10);
        for key in ["stick_deadzone_pct","gyro_behavior","trigger_curve","back_paddles","extended_buttons_enabled","radial_menu"] {
            assert!(entry.get(key).is_none(),"{key}");
        }
        let first = stick_deadzone_edit(&observed,41,&observed.get(41),DeadzoneReadback::Inherited,10).unwrap();
        assert!(first.get(41).action_set_only);
        assert_eq!(deadzone_readback(&first,41),DeadzoneReadback::Explicit(10));
        let mut legacy = first.get(43);
        legacy.stick_deadzone_pct = 20;
        let mut first = first;
        first.set(43,legacy);
        assert_eq!(deadzone_readback(&first,43),DeadzoneReadback::Explicit(20));
        let edited=stick_deadzone_edit(&first,43,&first.get(43),DeadzoneReadback::Explicit(20),10).unwrap();
        assert!(!edited.get(43).action_set_only);
        assert_eq!(deadzone_readback(&edited,43),DeadzoneReadback::Explicit(10));
        let mut unavailable=edited;
        unavailable.readback_failed=true;
        assert_eq!(deadzone_readback(&unavailable,43),DeadzoneReadback::Unavailable);
        assert!(stick_deadzone_edit(&unavailable,43,&unavailable.get(43),DeadzoneReadback::Explicit(10),10).is_none());
    }


    #[test]
    fn m42h_stick_inheritance_reopens_and_keeps_the_other_physical_side() {
        use client::pads::NativeAxisGroup;
        use NativeStickSide::{Left, Right};

        let app = 42;
        let scope = serde_json::json!({
            "scope_version": 2, "owner": 76561197960265729u64, "login_epoch": 7,
            "account": 1, "game": 42, "choice": BindingChoice::Auto,
            "layout_sha256": "a".repeat(64), "copy_sha256": "b".repeat(64),
            "device": {"id": "sdl-fixture", "backend": "SDL3", "vendor": 1,
                "product": 2, "generation": 7, "epoch": "fixture"},
            "set": "on_foot", "index": 0,
        });
        let mut other_set = scope.clone();
        other_set["set"] = "drive".into();
        other_set["index"] = 1.into();
        let inherited = ScopedAxisTuning::default();
        let mut other_saved = inherited;
        other_saved.left_stick.deadzone_pct = Some(17);
        other_saved.right_stick.curve = Some(StickResponseCurve::Aggressive);

        for (side, sibling, edge, edge_caption, curve) in [
            (Left, Right, 0, "0%", StickResponseCurve::Wide),
            (Right, Left, 50, "50%", StickResponseCurve::Relaxed),
        ] {
            let zone = StickField::Deadzone(side);
            let response = StickField::Curve(side);
            let mut groups = Vec::new();
            assert!(NativeAxisGroup::set(app, &mut groups, &other_set, inherited, other_saved));
            let untouched = groups.clone();

            let choose = |field: StickField, tuning, label: &str| {
                let (labels, _) = field.options(tuning);
                let index = labels.iter().position(|v| v == label).expect("actual picker row");
                field.next(tuning, index).expect("valid picker proposal")
            };
            let reopen = |groups: &[NativeAxisGroup]| {
                let bytes = serde_json::to_vec(groups).unwrap();
                let parsed: Vec<NativeAxisGroup> = serde_json::from_slice(&bytes).unwrap();
                NativeAxisGroup::desired(app, &parsed, &scope).unwrap()
            };
            assert_eq!(zone.current(reopen(&groups)), t!("Inherit"));
            assert_eq!(response.current(reopen(&groups)), t!("Inherit"));

            let zone_edit = choose(zone, inherited, edge_caption);
            let custom = choose(response, zone_edit, StickField::curve_label(curve));
            assert_eq!(custom.stick(side).deadzone_pct, Some(edge));
            assert_eq!(custom.stick(side).curve, Some(curve));
            assert_eq!(custom.stick(sibling), inherited.stick(sibling));
            // Cancelling the proposal does not enter the CAS writer.
            assert_eq!(groups, untouched);
            assert_eq!(reopen(&groups), inherited);

            assert!(NativeAxisGroup::set(app, &mut groups, &scope, inherited, custom));
            assert!(!NativeAxisGroup::set(app, &mut groups, &scope, inherited, custom));
            let current = reopen(&groups);
            assert_eq!(current, custom);
            for (field, label) in [(zone, edge_caption), (response, StickField::curve_label(curve))] {
                let (labels, selected) = field.options(current);
                assert_eq!(field.current(current), label);
                assert_eq!(labels[selected], label);
                assert_eq!(field.next(current, selected), Some(current));
            }
            let saved = groups.clone();
            assert!(NativeAxisGroup::set(app, &mut groups, &scope, current, current));
            assert_eq!(groups, saved, "confirming the selected edge must not change stored tuning");

            let curve_only = choose(zone, current, t!("Inherit"));
            assert_eq!(curve_only.stick(side).deadzone_pct, None);
            assert_eq!(curve_only.stick(side).curve, Some(curve));
            assert!(NativeAxisGroup::set(app, &mut groups, &scope, current, curve_only));
            assert_eq!(reopen(&groups), curve_only);
            let restored = choose(response, curve_only, t!("Inherit"));
            assert_eq!(restored, inherited);
            assert!(NativeAxisGroup::set(app, &mut groups, &scope, curve_only, restored));
            assert_eq!(groups, untouched, "last default removes only the exact override");
            let current = reopen(&groups);
            for field in [zone, response] {
                let (labels, selected) = field.options(current);
                assert_eq!(field.current(current), t!("Inherit"));
                assert_eq!(labels[selected], t!("Inherit"));
                assert_eq!(field.next(current, selected), Some(inherited));
            }
            assert_eq!(NativeAxisGroup::desired(app, &groups, &other_set), Some(other_saved));
        }
    }

    #[test]
    fn w52_side_and_action_set_readback_cancels_and_restores_exact_saved_axis() {
        use client::pads::NativeAxisGroup;
        use NativeStickSide::{Left, Right};

        let app = 42;
        let layout = serde_json::json!({"scope_version":2,"owner":76561197960265729u64,"login_epoch":7,
            "account":1,"game":42,"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64),
            "copy_sha256":"b".repeat(64),"device":{"id":"sdl-fixture","backend":"SDL3",
            "vendor":1,"product":2,"generation":7,"epoch":"fixture"}});
        let mut on_foot = layout.clone();
        on_foot["set"] = serde_json::json!("on_foot");
        on_foot["index"] = serde_json::json!(0);
        let mut drive = layout.clone();
        drive["set"] = serde_json::json!("drive");
        drive["index"] = serde_json::json!(1);

        let mut foot_tuning = ScopedAxisTuning::default();
        foot_tuning.left_trigger.start_pct = Some(17);
        foot_tuning.right_trigger.end_pct = Some(88);
        foot_tuning.left_stick.deadzone_pct = Some(13);
        foot_tuning.left_stick.curve = Some(StickResponseCurve::Relaxed);
        let mut drive_tuning = ScopedAxisTuning::default();
        drive_tuning.left_trigger.start_pct = Some(23);
        drive_tuning.right_trigger.end_pct = Some(73);
        drive_tuning.right_stick.deadzone_pct = Some(9);
        drive_tuning.right_stick.curve = Some(StickResponseCurve::Wide);
        drive_tuning.set_stick_gain(Right, 150);
        let default = ScopedAxisTuning::default();
        let mut rows = vec![];
        let mut layout_tuning = default;
        layout_tuning.left_trigger.start_pct = Some(34);
        assert!(NativeAxisGroup::set(app, &mut rows, &layout, default, layout_tuning));
        assert!(NativeAxisGroup::set(app, &mut rows, &on_foot, default, foot_tuning));
        assert!(NativeAxisGroup::set(app, &mut rows, &drive, default, drive_tuning));

        let read = |scope| editor_axis_scope(&layout, scope, true)
            .and_then(|scope| NativeAxisGroup::desired(app, &rows, &scope));
        let foot = read(Some(on_foot.clone())).unwrap();
        let drove = read(Some(drive.clone())).unwrap();
        // Simulate selecting a changed source whose saved action-set identity
        // no longer resolves. The distinct warm layout-level value cannot leak.
        assert_eq!(read(None), None);
        assert_eq!(editor_axis_scope(&layout, None, false)
            .and_then(|scope| NativeAxisGroup::desired(app, &rows, &scope)), Some(layout_tuning));
        for (tuning, left, right) in [(foot, "17%", "88%"), (drove, "23%", "73%")] {
            for (field, value, side) in [(TriggerField::Start(false), left, "LT"), (TriggerField::End(true), right, "RT")] {
                let (labels, selected) = field.options(tuning, [true; 2]);
                assert_eq!(field.choice_title(), format!("{side}: {}", field.title()));
                assert_eq!(field.current(tuning), value);
                assert_eq!(labels[selected], value);
                assert_eq!(field.next(tuning, [true; 2], selected), Some(tuning));
            }
        }
        for (field, tuning, value) in [
            (StickField::Deadzone(Left), foot, "13%"),
            (StickField::Curve(Left), foot, t!("Relaxed")),
            (StickField::Deadzone(Right), drove, "9%"),
            (StickField::Curve(Right), drove, t!("Wide")),
            (StickField::Gain(Right), drove, "150%"),
        ] {
            let (labels, selected) = field.options(tuning);
            assert_eq!(field.current(tuning), value);
            assert_eq!(labels[selected], value);
            assert_eq!(field.next(tuning, selected), Some(tuning));
        }
        assert_eq!(StickField::Gain(Right).choice_title(), format!("{}: {}", t!("Right Stick"), t!("Sensitivity")));
        assert_ne!(StickField::Deadzone(Left).choice_title(), StickField::Deadzone(Right).choice_title());

        let gain = StickField::Gain(Right);
        let (choices, saved) = gain.options(drove);
        let proposed = gain.next(drove, choices.iter().position(|label| label == "175%").unwrap()).unwrap();
        assert_eq!(gain.current(proposed), "175%");
        assert_eq!(NativeAxisGroup::desired(app, &rows, &drive), Some(drove)); // Cancel: proposal only.
        assert_eq!(gain.options(NativeAxisGroup::desired(app, &rows, &drive).unwrap()).1, saved);
        assert!(!NativeAxisGroup::set(app, &mut rows, &on_foot, drove, proposed)); // stale other set.
        assert!(NativeAxisGroup::set(app, &mut rows, &drive, drove, proposed));
        assert!(NativeAxisGroup::set(app, &mut rows, &drive, proposed, drove));
        assert_eq!(NativeAxisGroup::desired(app, &rows, &on_foot), Some(foot));
        assert_eq!(NativeAxisGroup::desired(app, &rows, &drive), Some(drove));
    }

    #[test]
    fn w52_long_gain_choice_scrolls_to_saved_value_at_150_percent_and_cancels() {
        use crate::bigpicture::{focus::Focus, paint, steam_ui::primitives::{sp_dropdown_overlay_owned, SpDropdownOutcome}};
        use egui::{Context, Event, Id, Key, Modifiers, Pos2, RawInput, vec2};

        let ctx = Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 500.0));
        let mut focus = Focus::default();
        let field = StickField::Gain(NativeStickSide::Right);
        let mut tuning = ScopedAxisTuning::default();
        tuning.set_stick_gain(NativeStickSide::Right, 150);
        let (labels, selected) = field.options(tuning);
        assert_eq!(labels.len(), 176);
        assert_eq!(labels[selected], "150%");
        let refs: Vec<_> = labels.iter().map(String::as_str).collect();
        let title = field.choice_title();
        let opener = Id::unique("synthetic-axis-gain-card");
        let mut now = 1.0;
        let mut frame = |owner: Id, events: Vec<Event>, confirm: bool| {
            now += 0.05;
            let mut result = (SpDropdownOutcome::Open, None, None);
            let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(now),
                events, focused: true, ..Default::default() }, |ui| {
                focus.begin(ui, None, confirm);
                let outcome = sp_dropdown_overlay_owned(ui, &mut focus, screen, &title, &refs,
                    selected, 1.5, owner, opener, false);
                let hit = focus.current.and_then(|id| ui.ctx().read_response(id)).map(|r| r.interact_rect);
                result = (outcome, focus.current, hit);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            result
        };
        let owner = Id::unique("fixture-axis-open");
        assert_eq!(frame(owner, vec![], true).0, SpDropdownOutcome::Open);
        assert!(screen.contains_rect(frame(owner, vec![], false).2.expect("visible saved row")));
        let escape = Event::Key { key: Key::Escape, physical_key: None, pressed: true,
            repeat: false, modifiers: Modifiers::NONE };
        let cancelled = frame(owner, vec![escape], false);
        assert_eq!((cancelled.0, cancelled.1), (SpDropdownOutcome::Cancelled, Some(opener)));
        let reopened = Id::unique("fixture-axis-reopen");
        assert_eq!(frame(reopened, vec![], false).0, SpDropdownOutcome::Open);
        assert_eq!(frame(reopened, vec![], true).0, SpDropdownOutcome::Selected(selected));
        assert_eq!(field.next(tuning, selected), Some(tuning));
    }

    #[test]
    fn m25j_saved_axis_endpoints_and_inversion_stay_bound_to_the_physical_side() {
        use NativeStickSide::{Left, Right};
        let mut saved = ScopedAxisTuning::default();
        saved.left_trigger.start_pct = Some(0);
        saved.left_trigger.end_pct = Some(1);
        saved.right_trigger.start_pct = Some(99);
        saved.right_trigger.end_pct = Some(100);
        saved.left_stick.deadzone_pct = Some(0);
        saved.right_stick.deadzone_pct = Some(50);
        saved.set_stick_gain(Left, 25);
        saved.set_stick_gain(Right, 200);
        saved.left_stick.invert_x = true;
        saved.set_stick_invert_y(Right, true);
        assert!(saved.valid());

        for (field, caption, excluded) in [
            (TriggerField::Start(false), "0%", "1%"),
            (TriggerField::End(false), "1%", "0%"),
            (TriggerField::Start(true), "99%", "100%"),
            (TriggerField::End(true), "100%", "99%"),
        ] {
            let (labels, selected) = field.options(saved, [true; 2]);
            assert_eq!(field.current(saved), caption);
            assert_eq!(labels[selected], caption);
            assert!(!labels.iter().any(|label| label == excluded));
            assert_eq!(field.next(saved, [true; 2], selected), Some(saved));
            let side = usize::from(field.right());
            for i in 0..labels.len() {
                let next = field.next(saved, [true; 2], i).unwrap();
                assert_eq!(next.triggers()[1 - side], saved.triggers()[1 - side]);
                assert_eq!(next.left_stick, saved.left_stick);
                assert_eq!(next.right_stick, saved.right_stick);
                assert!(next.valid());
            }
        }

        for (field, caption) in [
            (StickField::Deadzone(Left), "0%"), (StickField::Deadzone(Right), "50%"),
            (StickField::Gain(Left), "25%"), (StickField::Gain(Right), "200%"),
            (StickField::InvertX(Left), t!("On")), (StickField::InvertY(Left), t!("Off")),
            (StickField::InvertX(Right), t!("Off")), (StickField::InvertY(Right), t!("On")),
        ] {
            let (labels, selected) = field.options(saved);
            assert_eq!(field.current(saved), caption);
            assert_eq!(labels[selected], caption);
            assert_eq!(field.next(saved, selected), Some(saved));
            let other = if field.side() == Left { Right } else { Left };
            for i in 0..labels.len() {
                let next = field.next(saved, i).unwrap();
                assert_eq!(next.stick(other), saved.stick(other));
                assert_eq!(next.stick_invert_y(other), saved.stick_invert_y(other));
                assert_eq!(next.stick_gain(other), saved.stick_gain(other));
                assert_eq!(next.triggers(), saved.triggers());
                assert!(next.valid());
            }
        }
        let field = StickField::InvertY(Right);
        let cancelled = field.next(saved, 0).unwrap();
        assert!(!cancelled.stick_invert_y(Right));
        assert!(saved.stick_invert_y(Right)); // Cancel discards the proposal.
        assert!(cancelled.left_stick.invert_x);
        assert_eq!(field.current(saved), t!("On"));
    }

    // The legacy review lacks its opening proof. A later matching-looking row must
    // not inherit its input. The second fixture below models a proven opening.
    fn check_w52_trigger_return(mut picker: Picker, visit: Visit, origin: ReviewOrigin, right: bool) {
        use super::super::{digital_source_current, TriggerReturn, TriggerReturnDecision::{Field, Rail, Wait}};

        let saved = BindingChoice::Auto;
        let session = (4, 6);
        if matches!(picker.config_review.as_ref().map(|review| review.kind),
            Some(ReviewKind::TriggerAnalog(field, _)) if field.range_field())
        {
            // Start with an armed track and a staged draft, as on a held drag.
            picker.trigger_neutral = true;
            picker.trigger_draft = Some(3);
        }
        assert!(picker.back());
        assert!(!picker.trigger_neutral && picker.trigger_draft.is_none(),
            "Back must retire both the draft and held-input admission");
        assert!(picker.view == View::Browse && picker.config_review.is_none());
        assert!(picker.config_return.is_none() && picker.private_return_drain);
        let epoch = picker.epoch;
        assert_eq!(epoch, 9);
        assert!(picker.back(), "consume the duplicate Back before the return is painted");
        assert!(picker.view == View::Browse && picker.epoch == epoch && picker.private_return_drain);
        assert!(picker.config_return.is_none());
        let retired = picker.trigger_return.as_ref().expect("Back captured the scoped return");
        let bank = serde_json::json!({
            "scope_version":2, "owner":visit.owner, "game":visit.game, "login_epoch":session.0,
            "choice":&saved, "layout_sha256":"a".repeat(64), "copy_sha256":"b".repeat(64),
            "device":{"backend":"SDL3", "id":"fixture pad", "generation":7, "epoch":"fixture"},
            "set":"On foot", "index":0,
        });
        assert_eq!(retired.resolve(visit, &saved, session, None, false, Some(&bank), true, epoch), Rail);

        // The production generic resolver accepts a synthetic endpoint token; its
        // label alone is deliberately the same after a simulated reconnection.
        let endpoint = ("fixture pad", 7_u32);
        let next_endpoint = ("fixture pad", 8_u32);
        let witness = TriggerReturn {
            visit: retired.visit, saved: retired.saved.clone(), session: retired.session,
            endpoint: Some(endpoint), identity: Some(bank.clone()), kind: retired.kind, origin: retired.origin,
        };
        let available = |caps: [bool; 2]| match witness.kind {
            ReviewKind::TriggerAnalog(field, proof) =>
                field.supported(caps) && (!field.range_field() || proof.ranges[usize::from(field.right())].is_some()),
            ReviewKind::Native(source, _) => digital_source_current(source, Some(caps)),
            _ => unreachable!("not a trigger review"),
        };
        let current_side = available([true; 2]);
        let opposite_only = available([right, !right]);
        assert!(current_side && available([!right, right]) && !opposite_only);
        let resolve = |checking, current_bank, capable| witness.resolve(
            visit, &saved, session, Some(&endpoint), checking, current_bank, capable, epoch,
        );
        let mut changed_set = bank.clone();
        changed_set["set"] = serde_json::json!("Driving");
        let mut same_label = bank.clone();
        same_label["layout_sha256"] = serde_json::json!("c".repeat(64));
        assert_eq!(resolve(true, None, false), Wait);
        assert_eq!(resolve(false, Some(&bank), current_side), Field(origin.id(visit, 9)));
        assert_eq!(resolve(false, Some(&bank), opposite_only), Rail);
        assert_eq!(resolve(false, None, current_side), Rail);
        assert_eq!(resolve(false, Some(&changed_set), current_side), Rail);
        assert_eq!(resolve(false, Some(&same_label), current_side), Rail);
        assert_eq!(witness.resolve(visit, &saved, session, Some(&next_endpoint), true, Some(&bank), current_side, epoch), Rail);
        assert_eq!(witness.resolve(Visit { opened: visit.opened + 1, ..visit }, &saved, session, Some(&endpoint),
            false, Some(&bank), current_side, epoch), Rail);
        assert_eq!(witness.resolve(visit, &saved, (4, 7), Some(&endpoint), false, Some(&bank), current_side, epoch), Rail);

        let ReviewOrigin::Card(tab, tag, row) = origin else { panic!("expected trigger card") };
        // Corresponding label/role on the opposite side is not the original physical field.
        let other_row = match witness.kind {
            ReviewKind::TriggerAnalog(..) => if right { row + 3 } else { row - 3 },
            ReviewKind::Native(..) => row ^ 2,
            _ => unreachable!(),
        };
        let wrong_row = TriggerReturn { origin: ReviewOrigin::Card(tab, tag, other_row), ..witness };
        assert_eq!(wrong_row.resolve(visit, &saved, session, Some(&endpoint), false, Some(&bank), current_side, epoch), Rail);
    }

    #[test]
    fn w52_trigger_analog_choices_keep_exact_side_ranges_and_explicit_pair_edits() {
        use client::pads::NativeTriggerOutput::*;
        let mut prior=ScopedAxisTuning::default();prior.left_trigger.start_pct=Some(10);
        prior.right_trigger.end_pct=Some(85);
        let output=TriggerField::Output(false);
        let (labels,selected)=output.options(prior,[true;2]);
        assert_eq!(output.next(prior,[true;2],selected),Some(prior));
        assert!(!labels.iter().any(|l|l=="RT")); // right owns RT
        let swap=output.next(prior,[true;2],labels.iter().position(|l|l==t!("Swap triggers")).unwrap()).unwrap();
        assert_eq!((swap.left_trigger.output,swap.right_trigger.output),(Rt,Lt));
        assert_eq!((swap.left_trigger.start_pct,swap.right_trigger.end_pct),(Some(10),Some(85)));
        let start=TriggerField::Start(true);
        let (labels,_)=start.options(swap,[true;2]);
        assert!(!labels.iter().any(|l|l=="85%"||l=="100%"));
        let next=start.next(swap,[true;2],labels.iter().position(|l|l=="20%").unwrap()).unwrap();
        assert_eq!(next.right_trigger.start_pct,Some(20));
        assert_eq!(next.left_trigger,swap.left_trigger);
        assert!(start.next(swap,[true;2],usize::MAX).is_none());
        let output=TriggerField::Output(true);
        let (labels,_)=output.options(next,[true;2]);
        let off=output.next(next,[true;2],labels.iter().position(|l|l==t!("Off")).unwrap()).unwrap();
        assert_eq!(off.right_trigger.output,Off);
        assert_eq!(off.left_trigger,next.left_trigger);
        assert!(TriggerField::Output(true).options(prior,[true,false]).0.is_empty());
        let one=TriggerField::Output(false).options(prior,[true,false]).0;
        assert!(!one.iter().any(|l|l==t!("Swap triggers")));
        let tab=ConfiguratorNavTab::ALL.iter().position(|&tab|tab==ConfiguratorNavTab::Triggers).unwrap();let visit=Visit{owner:7,game:42,opened:3};
        let mut ids=std::collections::HashSet::new();
        for side in 0..2 {for field in 0..3{
            let origin=ReviewOrigin::Card(tab,"drop",20+side*3+field);
            assert!(ids.insert(origin.id(visit,9)));
            let kind=ReviewKind::TriggerAnalog(TriggerField::fields(side==0)[field],client::pads::NativeTriggerProof{caps:[true;2],ranges:[client::pads::NativeTriggerRange::from_readback(0.0,0.90);2]});
            let picker=Picker{epoch:8,view:View::ConfigChoice,config_review:Some(ConfigReview{
                kind,origin,scope:visit,saved:BindingChoice::Auto,revision:0,expected:Default::default(),
                devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,
                axis_ticket:None,native_epochs:(4,6,0),virtual_pref:None,deadzone:DeadzoneReadback::Unavailable,trigger_committed:false,
                gyro_activation: Default::default(),
            }),..Default::default()};
            check_w52_trigger_return(picker, visit, origin, side == 0);
        }}
    }

    #[test]
    fn m26h_card_reports_the_current_source_target_after_clear_or_set_switch() {
        let source = NativeSource::LeftStickClick;
        let mut p = NativeCommandProgram { commands: vec![NativeCommand { id: 7,
            target: NativeTarget::Y, activator: NativeActivator::Press, subcommands: vec![] }] };
        assert_eq!(command_label(source,None,Some(&p)), "Y");
        assert_eq!(command_label(source,Some(NativeTarget::Unbound),None), "Unbound");
        assert_eq!(command_label(source,None,None), "L3");
        p.commands[0].target = NativeTarget::Rt;
        assert_eq!(command_label(source,None,Some(&p)), "RT");
        p.commands[0].subcommands.push(NativeTarget::B);
        assert_eq!(command_label(source,None,Some(&p)), format!("{} (1)", t!("Commands")));
        assert_eq!(command_label(source,Some(NativeTarget::X),Some(&p)), t!("Unavailable"));
        p.commands.clear();
        assert_eq!(command_label(source,None,Some(&p)), t!("Unavailable"));
    }

    #[test]
    fn w52_trigger_groups_keep_sources_ordinary_commands_and_axis_geometry() {
        let [rt,lt]=TRIGGER_GROUPS;
        assert_eq!((rt.axis,rt.full,rt.soft),("RT",2,3));
        assert_eq!((lt.axis,lt.full,lt.soft),("LT",0,1));
        let tab=ConfiguratorNavTab::Triggers;
        let visit=Visit{owner:7,game:42,opened:3};
        let mut ids=std::collections::HashSet::new();
        for (idx,source) in [(rt.full,NativeSource::RtFull),(rt.soft,NativeSource::RtSoft),
            (lt.full,NativeSource::LtFull),(lt.soft,NativeSource::LtSoft)] {
            for gear in [false,true] {
                let (actual,origin)=native_card(tab,idx,gear).unwrap();
                assert_eq!(actual,source);
                assert!(ids.insert(origin.id(visit,9)));
                let picker=Picker{epoch:8,view:View::ConfigChoice,config_review:Some(ConfigReview{
                    kind:ReviewKind::Native(source,gear),origin,scope:visit,saved:BindingChoice::Auto,revision:0,
                    expected:Default::default(),devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,
                    axis_ticket:None,native_epochs:(4,6,0),virtual_pref:None,deadzone:DeadzoneReadback::Unavailable,trigger_committed:false,
                    gyro_activation: Default::default(),
                }),..Default::default()};
                check_w52_trigger_return(picker, visit, origin, idx == rt.full || idx == rt.soft);
            }
        }
        let single = |target| NativeCommandProgram{commands:vec![NativeCommand{id:1,target,
            activator:NativeActivator::Press,subcommands:vec![]}]};
        assert_eq!(command_label(NativeSource::RtFull,None,Some(&single(NativeTarget::A))),"A");
        assert_eq!(command_label(NativeSource::RtSoft,Some(NativeTarget::X),None),"X");
        assert_eq!(command_label(NativeSource::RtFull,Some(NativeTarget::Unbound),None),"Unbound");
        assert_eq!(command_label(NativeSource::RtFull,None,None),t!("Inherit"));
        assert_eq!(TRIGGER_GROUPS[0].axis,"RT"); // clearing click command cannot change the fixed analog projection
        let origin=ReviewOrigin::Card(3,"drop",0);
        let mut picker=Picker{view:View::ConfigChoice,config_review:Some(ConfigReview{
            kind:ReviewKind::Deadzone,origin,scope:visit,saved:BindingChoice::Auto,revision:0,
            expected:Default::default(),devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,
            axis_ticket:None,native_epochs:(0,0,0),virtual_pref:None,deadzone:DeadzoneReadback::Inherited,trigger_committed:false,
            gyro_activation: Default::default(),
        }),..Default::default()};
        assert!(picker.back()); assert!(picker.config_review.is_none());
        assert_eq!(picker.config_return.unwrap().id(visit,9),origin.id(visit,9));
        for s in [1.0,1.42,1.5] {
            let card=Rect::from_min_size(egui::pos2(438.0,200.0),egui::vec2(1007.0*s,64.0*s));
            let controls=cfg_paint::BindingRowControlLayout::compute(card,s);
            assert!(card.contains_rect(controls.primary_btn));
            assert!(card.contains_rect(controls.gear_btn));
            assert!(controls.primary_btn.right() <= controls.gear_btn.left());
            assert!(card.contains_rect(controls.standalone_dropdown));
            // Render the actual read-only continuous axis card. No synthetic
            // dropdown face, hit target or arrow is registered by this path.
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(2500.0,1000.0))),
                ..Default::default()
            }, |ui| paint_trigger_axis(ui.painter(),card,s,rt.axis,true,Color32::WHITE));
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.fill == cfg_paint::CARD_IDLE_BG && r.rect == card)));
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.rect == controls.standalone_dropdown)));
        }
    }
}

#[cfg(test)]
#[test]
fn m29ye_trigger_range_touch_and_pad_share_current_calibrated_domain(){
    use client::pads::{NativeTriggerProof,NativeTriggerRange};
    let range=NativeTriggerRange::from_readback(0.35,0.90).unwrap();
    let proof=NativeTriggerProof {caps:[true;2],ranges:[Some(range);2]};
    let prior=ScopedAxisTuning::default();
    let right=TriggerField::End(true);
    let rows=right.checked_choices(prior,proof);
    let value=|pct| right.pct(rows[right.nearest(&rows,pct).unwrap()].1);
    assert_eq!(value(20),Some(36));assert_eq!(value(35),Some(36));
    for scale in [1.0,1.42,1.5] {
        let (x0,x1)=(28.0*scale,508.0*scale);
        assert_eq!(right.at_x(&rows,36,100,x0,x1,x0),right.nearest(&rows,36));
        assert_eq!(right.at_x(&rows,36,100,x0,x1,x1),right.nearest(&rows,100));
        assert_eq!(right.at_x(&rows,36,100,x0,x1,x0+(x1-x0)/64.0),right.nearest(&rows,37));
        assert_eq!(right.at_x(&rows,36,100,x0,x0,x1),None);
    }
    let (_,v)=&rows[right.nearest(&rows,36).unwrap()];
    assert_eq!(v.right_trigger.end_pct,Some(36));
    assert_eq!(v.left_trigger,prior.left_trigger);
    assert_eq!(range.effective(v.right_trigger),Some((0.35,0.36)));
    let start=TriggerField::Start(true);
    assert!(start.checked_choices(*v,proof).iter().all(|(_,v)|v.right_trigger.start_pct.is_none_or(|p|p==35)));
    let mut inverted=prior;inverted.right_trigger.start_pct=Some(95);
    assert!(range.effective(inverted.right_trigger).is_none());
    let repairs=right.checked_choices(inverted,proof);
    assert_eq!(right.pct(repairs[right.nearest(&repairs,20).unwrap()].1),Some(96));
    let changed=NativeTriggerProof{ranges:[Some(range),NativeTriggerRange::from_readback(0.40,0.90)],..proof};
    assert_ne!(proof,changed);
    assert!(!right.checked_choices(prior,changed).iter().any(|(_,v)|right.pct(*v)==Some(36)));
    assert!(right.checked_choices(prior,NativeTriggerProof{caps:[true,false],..proof}).is_empty());
    assert_eq!(prior.right_trigger.end_pct,None);
}

#[cfg(test)]
#[test]
fn m42h_range_edge_nudge_leaves_inheritance_unchanged() {
    use client::pads::{NativeTriggerProof, NativeTriggerRange};
    for right in [false, true] {
        let field = TriggerField::Start(right);
        let proof = NativeTriggerProof {
            caps: [true; 2],
            ranges: [NativeTriggerRange::from_readback(0.25, 0.90); 2],
        };
        let mut saved = ScopedAxisTuning::default();
        saved.trigger_mut(!right).end_pct = Some(80);
        let rows = field.checked_choices(saved, proof);
        let (lo, hi) = (25, 89);
        let inherited = rows.iter().position(|(_, t)| field.pct(*t).is_none()).unwrap();
        assert_eq!(rows[inherited].1, saved);
        let mut draft = None;
        for _ in 0..3 {
            if let Some(next) = field.nudge_reviewed(&rows, lo, hi, lo, -1) {
                draft = Some(next);
            }
            assert_eq!(draft, None, "outward repeat must not stage explicit inherited 25%");
        }
        assert_eq!(field.nudge_reviewed(&rows, lo, hi, hi, 1), None);
        let inward = field.nudge_reviewed(&rows, lo, hi, lo, 1).unwrap();
        assert_eq!(field.pct(rows[inward].1), Some(26));
        assert_eq!(rows[inward].1.triggers()[usize::from(!right)], saved.triggers()[usize::from(!right)]);

        // Direct touch deliberately choosing the boundary is still allowed.
        let edge = field.at_x(&rows, lo, hi, 10.0, 50.0, 10.0).unwrap();
        assert_eq!(field.pct(rows[edge].1), Some(25));
        draft = Some(edge);
        if let Some(next) = field.nudge_reviewed(&rows, lo, hi, lo, -1) {
            draft = Some(next);
        }
        assert_eq!(draft, Some(edge), "an outward repeat must retain a prior explicit draft");

        // A 26% end leaves a single legal explicit start. Both directions
        // are no-ops; 26% start would meet the end and is not selectable.
        let mut narrow = saved;
        narrow.trigger_mut(right).end_pct = Some(26);
        let rows = field.checked_choices(narrow, proof);
        assert_eq!(rows.iter().filter_map(|(_, t)| field.pct(*t)).collect::<Vec<_>>(), [25]);
        assert_eq!(field.nudge_reviewed(&rows, 25, 25, 25, -1), None);
        assert_eq!(field.nudge_reviewed(&rows, 25, 25, 25, 1), None);
    }
}

#[cfg(test)]
#[test]
fn w53_m44i_trigger_track_and_repeated_steps_roundtrip_each_calibrated_side() {
    use client::pads::{NativeStickSide, NativeTriggerProof, NativeTriggerRange};

    let ranges = [
        NativeTriggerRange::from_readback(0.343, 0.91).unwrap(),
        NativeTriggerRange::from_readback(0.417, 0.94).unwrap(),
    ];
    let proof = NativeTriggerProof { caps: [true; 2], ranges: ranges.map(Some) };

    for (right, minimum, other_start, other_end) in
        [(false, 35, 43, 84), (true, 42, 36, 82)]
    {
        let side = usize::from(right);
        let mut saved = ScopedAxisTuning::default();
        saved.trigger_mut(!right).start_pct = Some(other_start);
        saved.trigger_mut(!right).end_pct = Some(other_end);
        saved.left_stick.deadzone_pct = Some(17);
        saved.right_stick.invert_x = true;
        saved.set_stick_invert_y(NativeStickSide::Left, true);

        for (field, sibling_value, lo, hi) in [
            (TriggerField::Start(right), 75, minimum, 74),
            (TriggerField::End(right), minimum + 2, minimum + 3, 100),
        ] {
            let mut shown = saved;
            if matches!(field, TriggerField::Start(_)) {
                shown.trigger_mut(right).end_pct = Some(sibling_value);
            } else {
                shown.trigger_mut(right).start_pct = Some(sibling_value);
            }
            let rows = field.checked_choices(shown, proof);
            assert_eq!(rows.iter().filter_map(|(_, row)| field.pct(*row)).collect::<Vec<_>>(),
                (lo..=hi).collect::<Vec<_>>());

            // A nonzero-origin rail at each actual UI scale must reach the
            // exact same proposal after a held direction is reversed.
            for scale in [1.0, 1.42, 1.5] {
                let left = 27.25 + 39.0 * scale;
                let right_x = left + 311.5 * scale;
                let at = |pct: u8| {
                    let ratio = f32::from(pct - lo) / f32::from(hi - lo);
                    field.at_x(&rows, lo, hi, left, right_x, left + ratio * (right_x - left))
                };
                for (begin, end, step) in [(lo, hi, 1), (hi, lo, -1)] {
                    let mut current = begin;
                    let mut proposal = at(begin).unwrap();
                    while current != end {
                        let next = field.nudge_reviewed(&rows, lo, hi, current, step).unwrap();
                        current = field.pct(rows[next].1).unwrap();
                        assert_eq!(at(current), Some(next));
                        let mut expected = shown;
                        match field {
                            TriggerField::Start(_) => expected.trigger_mut(right).start_pct = Some(current),
                            TriggerField::End(_) => expected.trigger_mut(right).end_pct = Some(current),
                            TriggerField::Output(_) => unreachable!(),
                        }
                        assert_eq!(rows[next].1, expected);
                        assert!(ranges[side].effective(expected.triggers()[side]).is_some());
                        proposal = next;
                    }
                    assert_eq!(field.nudge_reviewed(&rows, lo, hi, end, step), None);
                    assert_eq!(field.pct(rows[proposal].1), Some(end));
                }
                for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                    assert_eq!(field.at_x(&rows, lo, hi, left, right_x, invalid), None);
                    assert_eq!(field.at_x(&rows, lo, hi, invalid, right_x, left), None);
                    assert_eq!(field.at_x(&rows, lo, hi, left, invalid, left), None);
                }
                assert_eq!(field.at_x(&rows, lo, hi, right_x, left, left), None);
            }
            let reset = rows.iter().find(|(_, v)| field.pct(*v).is_none()).unwrap().1;
            assert_eq!(reset, shown, "reset inherits only this bound, not its pair or opposing side");
            let mut no_cap = proof;
            no_cap.caps[side] = false;
            assert!(field.checked_choices(shown, no_cap).is_empty());
            let mut no_range = proof;
            no_range.ranges[side] = NativeTriggerRange::from_readback(f32::NAN, 0.9);
            assert!(field.checked_choices(shown, no_range).is_empty());
        }
    }
}

#[cfg(test)]
#[test]
fn w53_m46r_inherit_track_marker_follows_reviewed_draft_not_saved_override() {
    use client::pads::{NativeTriggerProof, NativeTriggerRange};
    let proof = NativeTriggerProof {
        caps: [true; 2],
        ranges: [NativeTriggerRange::from_readback(0.0, 0.90),
                 NativeTriggerRange::from_readback(0.25, 0.94)],
    };
    for (right, floor, ceiling) in [(false, 0u8, 90u8), (true, 25, 94)] {
        for (field, old, inherited) in [
            (TriggerField::Start(right), 40u8, floor),
            (TriggerField::End(right), 70u8, ceiling),
        ] {
            let mut saved = ScopedAxisTuning::default();
            if matches!(field, TriggerField::Start(_)) {
                saved.trigger_mut(right).start_pct = Some(old);
            } else {
                saved.trigger_mut(right).end_pct = Some(old);
            }
            saved.trigger_mut(!right).end_pct = Some(72);
            let rows = field.checked_choices(saved, proof);
            let proposal = rows.iter().find(|(_, v)| field.pct(*v).is_none()).unwrap().1;
            assert_eq!(field.marker_pct(saved, Some(proposal), proof), Some(inherited));
            assert_eq!(field.pct(proposal), None);
            assert_eq!(proposal.triggers()[usize::from(!right)],
                saved.triggers()[usize::from(!right)]);
            assert_eq!(field.marker_pct(saved, None, proof), Some(old), "discard/reopen saved");
            let next = rows.iter().find(|(_, v)| field.pct(*v) == Some(old + 1)).unwrap().1;
            assert_eq!(field.marker_pct(saved, Some(next), proof), Some(old + 1));
        }
    }

    #[test]
    fn m54j_stick_editor_cancel_and_same_name_device_retarget_keep_exact_saved_pair() {
        use client::pads::NativeAxisGroup;
        use NativeStickSide::{Left,Right};
        let app=42;
        let scope=serde_json::json!({"scope_version":2,"owner":76561197960265729u64,"login_epoch":7,
            "account":1,"game":42,"choice":BindingChoice::Auto,"layout_sha256":"a".repeat(64),
            "copy_sha256":"b".repeat(64),"device":{"id":"fixture-A","backend":"SDL3","vendor":1,"product":2,
            "generation":7,"epoch":"fixture"},"set":"combat","index":0});
        let mut replaced=scope.clone();
        replaced["device"]["id"]="fixture-B".into();replaced["device"]["generation"]=8.into();
        let mut other_set=scope.clone();other_set["set"]="menu".into();other_set["index"]=1.into();
        let choose=|field:StickField,t:ScopedAxisTuning,label:&str|{
            let (labels,_)=field.options(t);
            let n=field.next(t,labels.iter().position(|l|l==label).unwrap()).unwrap();
            assert!(n.valid());n
        };
        let base=ScopedAxisTuning::default();
        for lc in StickResponseCurve::ALL {
        for rc in StickResponseCurve::ALL {
            let mut current=base;
            for (field,label) in [
                (StickField::InvertX(Left),t!("On")),(StickField::InvertY(Left),t!("On")),
                (StickField::Deadzone(Left),"12%"),(StickField::Curve(Left),StickField::curve_label(lc)),
                (StickField::Gain(Left),"135%"),(StickField::InvertX(Right),t!("Off")),
                (StickField::InvertY(Right),t!("On")),(StickField::Deadzone(Right),"22%"),
                (StickField::Curve(Right),StickField::curve_label(rc)),(StickField::Gain(Right),"75%")
            ] {
                current=choose(field,current,label);
            }
            let swapped=choose(StickField::Mode(Left),current,t!("Swap sticks"));
            assert_eq!(swapped.left_stick.mode,NativeStickMode::OtherStick);
            assert_eq!(swapped.right_stick.mode,NativeStickMode::OtherStick);
            assert_eq!((swapped.left_stick.curve,swapped.right_stick.curve),(Some(lc),Some(rc)));
            assert_eq!((swapped.left_stick.deadzone_pct,swapped.right_stick.deadzone_pct),(Some(12),Some(22)));
            assert!(swapped.left_stick.invert_x && swapped.stick_invert_y(Left) && swapped.stick_invert_y(Right));
            assert!(!swapped.right_stick.invert_x);
            assert_eq!((swapped.stick_gain(Left),swapped.stick_gain(Right)),(135,75));
            let mut rows=vec![];
            assert!(NativeAxisGroup::set(app,&mut rows,&scope,base,swapped));
            let keep=choose(StickField::Gain(Right),base,"125%");
            assert!(NativeAxisGroup::set(app,&mut rows,&other_set,base,keep));
            let original=rows.clone();
            let wire=serde_json::to_vec(&rows).unwrap();
            let mut rows:Vec<NativeAxisGroup>=serde_json::from_slice(&wire).unwrap();
            assert_eq!(rows,original);
            // Cancel a complete alternate proposal. No CAS means no runtime configuration update.
            let draft=choose(StickField::InvertX(Left),swapped,t!("Off"));
            let draft=choose(StickField::Curve(Right),draft,t!("Inherit"));
            let draft=choose(StickField::Deadzone(Right),draft,t!("Inherit"));
            assert_ne!(draft,swapped);
            assert_eq!(NativeAxisGroup::desired(app,&rows,&scope),Some(swapped));
            assert_eq!(serde_json::to_vec(&rows).unwrap(),wire);
            // Reopen checks the actual selected UI indices, not the abandoned draft.
            for (field,label) in [(StickField::InvertX(Left),t!("On")),
                (StickField::Deadzone(Right),"22%"),(StickField::Curve(Right),StickField::curve_label(rc))] {
                let (labels,selected)=field.options(NativeAxisGroup::desired(app,&rows,&scope).unwrap());
                assert_eq!(labels[selected],label);assert_eq!(field.next(swapped,selected),Some(swapped));
            }
            assert_eq!(editor_axis_scope(&scope,None,true),None);
            assert_eq!(NativeAxisGroup::desired(app,&rows,&replaced),Some(base));
            // Neither same-label new device nor another set can accept the stale proposal's expected value.
            assert!(!NativeAxisGroup::set(app,&mut rows,&replaced,swapped,draft));
            assert!(!NativeAxisGroup::set(app,&mut rows,&other_set,swapped,draft));
            assert_eq!(rows,original);
            // The exact previously saved device and set can be reread independently.
            assert_eq!(NativeAxisGroup::desired(app,&rows,&scope),Some(swapped));
            assert_eq!(NativeAxisGroup::desired(app,&rows,&other_set),Some(keep));
        }}
    }
}
