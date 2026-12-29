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
    let trigger = matches!(source, NativeSource::RtFull | NativeSource::RtSoft | NativeSource::LtFull | NativeSource::LtSoft);
    if !trigger {
        return program.map(|p| format!("{} ({})", t!("Commands"), p.commands.len()))
            .unwrap_or_else(|| target.map_or_else(|| source.inherited_label(), NativeTarget::label).into());
    }
    if let Some(program) = program {
        if !program.valid() { return t!("Unavailable").into(); }
        if let [cmd] = program.commands.as_slice()
            && cmd.activator == NativeActivator::Press && cmd.subcommands.is_empty()
        {
            return cmd.target.label().into();
        }
        return format!("{} ({})", t!("Commands"), program.commands.len());
    }
    match target {
        Some(NativeTarget::Unbound) => "Unbound".into(),
        Some(target) => target.label().into(),
        None => t!("Inherit").into(),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{read_controller_config_strict, save_controller_config_to_path,
        commit_controller_config_at, native_card, cfg_paint::ConfiguratorNavTab, Picker, View, Visit,
        ConfigReview, ReviewKind, BindingChoice, ReviewOrigin};
    use client::pads::NativeCommand;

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
                let mut picker=Picker{view:View::ConfigChoice,config_review:Some(ConfigReview{
                    kind:ReviewKind::Native(source,gear),origin,scope:visit,saved:BindingChoice::Auto,revision:0,
                    expected:Default::default(),devices:vec![],document:None,sets:None,native_scope:None,endpoint:None,
                    axis_ticket:None,native_epochs:(0,0,0),virtual_pref:None,deadzone:DeadzoneReadback::Unavailable,trigger_committed:false,
                }),..Default::default()};
                assert!(picker.back());
                assert!(picker.config_review.is_none());
                assert_eq!(picker.config_return.unwrap().id(visit,9),origin.id(visit,9));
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
            out.textures_delta.clear();
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.fill == cfg_paint::CARD_IDLE_BG && r.rect == card)));
            assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.rect == controls.standalone_dropdown)));
        }
    }
}
