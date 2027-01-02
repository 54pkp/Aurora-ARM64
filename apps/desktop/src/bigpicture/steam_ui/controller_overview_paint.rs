//! Passive Controller Layout visuals shared by the live page and diagnostics.
//! Device evidence, commands, pointer actions and focus remain in the host.
use super::{SpMetrics, SpPalette, glyphs, icons, paint, primitives, w};
use egui::{Align2, Color32, CornerRadius, Painter, Rect, pos2, vec2};

#[path = "controller_configurator_paint.rs"]
pub(crate) mod configurator;

const TOP_BACKGROUND: Color32 = Color32::from_rgb(0x0a, 0x0e, 0x13);
const COMMUNITY_STRIP: Color32 = Color32::from_rgb(61, 68, 80);

/// Official SteamOS 1080p Controller captures run at 1353×761 CSS px (DPR 1.42).
pub(crate) const STEAMOS_CONTROLLER_DPR: f32 = 1.42;

/// Apply the launcher cap only when the host explicitly observed Auto.
/// Keep this painter independent of launcher settings and frame construction.
pub(crate) fn launcher_controller_scale_for_mode(
    screen: Rect,
    view: Rect,
    frame_scale: f32,
    pixels_per_point: f32,
    standard: bool,
    observed_auto: bool,
) -> f32 {
    // The host's frame scale already incorporates a manual multiplier or the
    // fallback for an unknown preference. Do not reapply or infer either.
    launcher_controller_scale(
        screen,
        view,
        frame_scale,
        pixels_per_point,
        standard && observed_auto,
    )
}

/// Apply the existing single `1.42×` Steam Game Mode viewport cap when the
/// caller selects it. It does not shrink desktop or compact scales and is
/// invariant across horizontal slides. Compatibility fixtures and the
/// legacy calibration wrapper can still opt in without a frame preference.
pub(crate) fn launcher_controller_scale(
    screen: Rect,
    view: Rect,
    scale: f32,
    pixels_per_point: f32,
    standard: bool,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if !standard
        || !primitives::rect_is_finite(screen)
        || !primitives::rect_is_finite(view)
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return s;
    }
    let visible = screen.intersect(view);
    if !visible.is_positive() {
        return s;
    }
    let unit = (view.width().min(screen.width()) / 1920.0).min(screen.height() / 1080.0);
    if !unit.is_finite() || unit <= 0.0 {
        return s;
    }
    let css_cap = (unit * STEAMOS_CONTROLLER_DPR).max(pixels_per_point.recip());
    primitives::sanitize_scale(s.min(css_cap))
}

/// The measured 800 CSS-px band comes from the full-width 1080p ROOT
/// overview. Do not enlarge a compact panel or classify it by a clipped
/// portion of a sliding page. Logical coordinates already encode system DPI.
pub(super) fn is_reference_overview_viewport(screen: Rect, view: Rect, ppp: f32) -> bool {
    primitives::rect_is_finite(screen)
        && primitives::rect_is_finite(view)
        && screen.intersect(view).is_positive()
        && ppp.is_finite()
        && ppp > 0.0
        && (screen.width() * ppp - 1920.0).abs() <= 1.0
        && (screen.height() * ppp - 1080.0).abs() <= 1.0
        && ((view.width() - screen.width()) * ppp).abs() <= 1.0
}

#[derive(Clone, Copy)]
pub(crate) struct OverviewLayout {
    pub(crate) left: f32,
    pub(crate) width: f32,
    pub(crate) current: Rect,
    pub(crate) edit: Rect,
    pub(crate) inspect: Rect,
    pub(crate) settings: Rect,
    pub(crate) top_h: f32,
}

/// Shared geometry for the four scoped overview axis controls. The same
/// rectangles own painting, hit testing, directional registration and extent.
pub(super) struct OverviewAxisRow {
    pub card: Rect,
    pub label: Rect,
    pub control: Rect,
}
pub(super) fn overview_axis_row(left: f32, width: f32, y: f32, s: f32, _gain: bool) -> OverviewAxisRow {
    let label_h=(32.0*s).max(26.0);
    let input_h=(44.0*s).max(paint::MIN_HIT_TARGET_PX);
    let inset=(12.0*s).min(width*0.25);
    let card=Rect::from_min_size(pos2(left,y),vec2(width,label_h+input_h+4.0*s));
    let label=Rect::from_min_size(pos2(left+inset,y),vec2((width-2.0*inset).max(0.0),label_h));
    let control=Rect::from_min_size(pos2(label.left(),label.bottom()),vec2(label.width(),input_h));
    OverviewAxisRow{card,label,control}
}
pub(super) fn overview_axes_height(s:f32)->f32{
    4.0*(overview_axis_row(0.0,300.0,0.0,s,true).card.height()+6.0*s)
}

pub(crate) fn overview_layout(view: Rect, top: f32, s: f32) -> OverviewLayout {
    // The public reference is an 800 CSS-px content band, not a
    // percentage of the current viewport. Respect the selected scale and
    // clamp only when the actual viewport cannot accommodate the band.
    let width = (800.0 * s).min((view.width() - 32.0 * s).max(1.0));
    let left = view.center().x - width * 0.5;
    // A 100% overview help target needs 44 points even when the reference
    // 30 CSS face is smaller. Reserve its space before the chooser.
    let current_top=(50.0*s).max(14.0*s+(30.0*s).max(paint::MIN_HIT_TARGET_PX));
    let current = Rect::from_min_size(pos2(left, top + current_top), vec2(width, 56.0 * s));
    // sp_button expands the painted rectangle to the input floor on both axes.
    // Leave one point between hits if that expansion is larger than the normal gap.
    let hit_growth = |length: f32| (paint::MIN_HIT_TARGET_PX - length).max(0.0) * 0.5;
    // View Layout registers the painted rectangle directly, while Edit
    // and gear go through sp_button's minimum hit-target expansion.
    let button_h = (40.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let gear_w = 40.0 * s;
    // The standard gap contains the optional 24 CSS px catalog cue,
    // with 2 px above it and 10 px below it. It shares the old chooser ID.
    let extra_cue = 26.0 * s;
    let toolbar_gap = (36.0 * s).max(
        extra_cue + hit_growth(current.height() + extra_cue) + hit_growth(button_h) + 1.0,
    );
    let toolbar_top = current.bottom() + toolbar_gap;
    let gap = 10.0 * s;
    let gear_gap = gap.max(hit_growth(gear_w) + 1.0);
    let inline_w = (width - gear_w - gap - gear_gap) * 0.5;
    let (inspect, edit, settings, last_toolbar_top) =
        if width >= 280.0 * s && inline_w >= paint::MIN_HIT_TARGET_PX {
            let row = |x: f32, w: f32| Rect::from_min_size(pos2(x, toolbar_top), vec2(w, button_h));
            (
                row(left, inline_w),
                row(left + inline_w + gap, inline_w),
                row(left + width - gear_w, gear_w),
                toolbar_top,
            )
        } else {
            let pitch = (48.0 * s).max(button_h.max(paint::MIN_HIT_TARGET_PX) + 1.0);
            let row = |y: f32, w: f32| Rect::from_min_size(pos2(left, y), vec2(w, button_h));
            let tail = toolbar_top + 2.0 * pitch;
            (
                row(toolbar_top, width),
                row(toolbar_top + pitch, width),
                row(tail, width.min(gear_w)),
                tail,
            )
        };
    // At the standard scale this is 236 CSS px; compact layouts keep the
    // same trailing geometry below the last button of their stacked toolbar.
    let top_h = last_toolbar_top - top + button_h + 54.0 * s;
    OverviewLayout {
        left,
        width,
        current,
        edit,
        inspect,
        settings,
        top_h,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_overview_shell(
    p: &Painter,
    view: Rect,
    top: f32,
    layout: &OverviewLayout,
    bottom_layout_h: f32,
    s: f32,
    heading: &str,
) {
    let OverviewLayout {
        left,
        width: section_w,
        ..
    } = *layout;
    p.rect_filled(
        Rect::from_min_max(
            pos2(view.left(), top),
            pos2(view.right(), top + layout.top_h),
        ),
        CornerRadius::ZERO,
        TOP_BACKGROUND,
    );
    p.rect_filled(
        Rect::from_min_max(
            pos2(view.left(), top + layout.top_h),
            pos2(
                view.right(),
                (top + layout.top_h + bottom_layout_h).max(view.bottom()),
            ),
        ),
        CornerRadius::ZERO,
        SpPalette::GREYNEUTRAL_2,
    );
    // Only the content heading belongs here; global chrome owns the
    // page title. Keep the long localized line outside the help target.
    let heading_w = (section_w - (40.0 * s).max(paint::MIN_HIT_TARGET_PX) - 8.0 * s).max(0.0);
    if heading_w > 0.0 {
        let bounds = Rect::from_min_size(pos2(left, top), vec2(heading_w, 48.0 * s));
        paint::line(
            &p.with_clip_rect(p.clip_rect().intersect(bounds)),
            pos2(left, top + 25.0 * s),
            Align2::LEFT_CENTER,
            heading,
            w::font(18.0 * s),
            SpPalette::HIGH_EMPHASIS,
            heading_w,
        );
    }
}

/// Controller-specific compact icons drawn from geometry, not an icon font
/// or copied artwork. The 24 CSS-px face is independent of the hit target.
#[derive(Clone, Copy)]
pub(super) enum OverviewIcon { Gear, Help }

pub(super) fn paint_overview_icon(
    p: &Painter, rect: Rect, s: f32, icon: OverviewIcon, ink: Color32, face: Color32,
) {
    let size=(24.0*s).min(rect.width()*0.82).min(rect.height()*0.92);
    if !size.is_finite() || size<=0.0 || !rect.is_positive(){return;}
    let p=p.with_clip_rect(p.clip_rect().intersect(rect));
    let c=rect.center();
    let r=size*0.43;
    match icon {
        OverviewIcon::Gear => {
            // Eight teeth, with a genuine transparent center. Construct a
            // single indexed ring so its concave outline never becomes a
            // filled polygon and no background-colored hole is needed.
            let mut mesh=egui::Mesh::default();
            const N: usize=32;
            for i in 0..N {
                let angle=std::f32::consts::TAU*(i as f32+0.5)/N as f32;
                let dir=vec2(angle.cos(),angle.sin());
                let outer=if i%4==1 || i%4==2 {r} else {r*0.75};
                mesh.colored_vertex(c+dir*outer,ink);
                mesh.colored_vertex(c+dir*r*0.40,ink);
            }
            for i in 0..N {
                let a=(2*i) as u32;
                let b=(2*((i+1)%N)) as u32;
                mesh.add_triangle(a,b,a+1);
                mesh.add_triangle(a+1,b,b+1);
            }
            p.add(egui::Shape::mesh(mesh));
        }
        OverviewIcon::Help => {
            p.circle_filled(c,r,ink);
            let points=[(-0.25,-0.22),(-0.20,-0.45),(0.0,-0.52),
                (0.24,-0.44),(0.31,-0.23),(0.20,-0.07),(0.0,0.06),(0.0,0.22)];
            p.add(egui::Shape::line(points.into_iter()
                .map(|(x,y)|c+vec2(x*r,y*r)).collect(),
                egui::Stroke::new((0.26*r).max(1.0),face)));
            p.circle_filled(c+vec2(0.0,0.52*r),0.14*r,face);
        }
    }
}

pub(super) const QUICK_CARD_SURFACE: Color32 = Color32::from_rgb(35, 38, 46);
pub(super) const QUICK_CARD_INK: Color32 = Color32::from_rgb(220, 222, 223);

pub(super) struct ExtendedCardLayout {
    pub card: Rect,
    pub label: Rect,
    pub note: Option<Rect>,
    pub track: Rect,
}

struct OverviewTextBlock {
    title_h: f32,
    note: Option<(f32, f32)>,
}

impl OverviewTextBlock {
    fn measure(p: &Painter, width: f32, s: f32, title: &str, note: Option<&str>) -> Self {
        let height = |text, size| controller_label_galley(p, text, w::font(size * s),
            QUICK_CARD_INK, width.max(1.0), Align2::LEFT_CENTER).size().y;
        Self { title_h: height(title, 16.0), note: note.map(|text| (2.0 * s, height(text, 13.0))) }
    }

    fn height(&self) -> f32 {
        self.title_h + self.note.map_or(0.0, |(gap, height)| gap + height)
    }

    fn rects(&self, lane: Rect) -> (Rect, Option<Rect>) {
        let top = lane.center().y - self.height() / 2.0;
        let title = Rect::from_min_size(pos2(lane.left(), top), vec2(lane.width(), self.title_h));
        let note = self.note.map(|(gap, height)|
            Rect::from_min_size(pos2(lane.left(), title.bottom() + gap), vec2(lane.width(), height)));
        (title, note)
    }
}

/// Both the content extent and actual paint/hit path use this geometry:
/// 46-css card, 38x22 switch, 12/16 insets. Narrow labels wrap, and at
/// extreme widths the switch gets its own line instead of overlapping.
pub(super) fn extended_card_layout(
    p: &Painter, left:f32, y:f32, width:f32, s:f32, title:&str, note:Option<&str>,
) -> ExtendedCardLayout {
    let l=(12.0*s).min(width*0.12);
    let r=(16.0*s).min(width*0.16);
    let inner=(width-l-r).max(0.0);
    let track_w=(SpMetrics::TOGGLE_WIDTH*s).min(inner);
    let track_h=SpMetrics::TOGGLE_HEIGHT*s;
    let stacked=inner-track_w-12.0*s<40.0*s;
    let label_w=if stacked{inner}else{(inner-track_w-12.0*s).max(0.0)};
    let text=OverviewTextBlock::measure(p,label_w,s,title,note);
    let text_h=text.height()+8.0*s;
    let base=(46.0*s).max(paint::MIN_HIT_TARGET_PX);
    let h=if stacked{base.max(text_h+track_h+12.0*s)}else{base.max(text_h)};
    let card=Rect::from_min_size(pos2(left,y),vec2(width,h));
    let center_y=if stacked{card.bottom()-6.0*s-track_h/2.0}else{card.center().y};
    let track=Rect::from_center_size(pos2(card.right()-r-track_w/2.0,center_y),vec2(track_w,track_h));
    let lane=Rect::from_min_size(pos2(left+l,y),vec2(label_w,
        if stacked{(track.top()-y-4.0*s).max(0.0)}else{h}));
    let (label,note)=text.rects(lane);
    ExtendedCardLayout{card,label,note,track}
}

/// Same shared production toggle motion sample (thumb/rail independently
/// eased by ToggleMotion), rendered on the controller's full card rather
/// than the unrelated flat properties-list row. Passive host stays settled.
pub(super) fn paint_extended_card(
    p:&Painter, layout:&ExtendedCardLayout, title:&str, note:Option<&str>, enabled:bool,
    actionable:bool, focused:bool, glow:f32, high_contrast:bool,
    thumb:f32, rail:f32, s:f32,
) {
    let p=p.with_clip_rect(p.clip_rect().intersect(layout.card));
    let radius=primitives::corner_radius(2.0*s);
    p.rect_filled(layout.card,radius,QUICK_CARD_SURFACE);
    if focused{
        p.rect_filled(layout.card,radius,SpPalette::GREYNEUTRAL_8);
        if high_contrast{
            p.rect_stroke(layout.card,radius,egui::Stroke::new((2.0*s).max(1.5),SpPalette::FOCUS_BG),egui::StrokeKind::Inside);
        }
    }else if glow.is_finite() && glow>0.01{
        p.rect_filled(layout.card,radius,SpPalette::GREYNEUTRAL_8.gamma_multiply(glow.clamp(0.0,1.0)*0.45));
    }
    let ink=if !actionable{SpPalette::GREYNEUTRAL_11}
        else if focused{SpPalette::HIGH_EMPHASIS}else{QUICK_CARD_INK};
    paint_controller_label(&p,layout.label,title,w::font(16.0*s),ink,Align2::LEFT_CENTER);
    if let Some((rect,note))=layout.note.zip(note){
        paint_controller_label(&p,rect,note,w::font(13.0*s),SpPalette::GREYNEUTRAL_11,Align2::LEFT_CENTER);
    }
    let track=layout.track;
    if !track.is_positive(){return;}
    let settled=if enabled{1.0}else{0.0};
    let thumb=if thumb.is_finite(){thumb.clamp(-0.25,1.25)}else{settled};
    let rail=if rail.is_finite(){rail.clamp(0.0,1.0)}else{settled};
    let off=if focused{SpPalette::GREYNEUTRAL_6}else{SpPalette::SURFACE_TRANSLUCENT_15};
    super::settings_paint::paint_switch_track(&p,track,if rail>=1.0{SpPalette::BLUE_8}else{off});
    if rail>0.0 && rail<1.0{
        let edge=track.left()+track.width()*(11.0+16.0*rail)/38.0;
        let reveal=Rect::from_min_max(track.min,pos2(edge,track.bottom()));
        super::settings_paint::paint_switch_track(&p.with_clip_rect(p.clip_rect().intersect(reveal)),track,SpPalette::BLUE_8);
    }
    if focused && high_contrast{
        let outline=track.expand(1.5*s);
        p.rect_stroke(outline,primitives::corner_radius(outline.height()/2.0),
            egui::Stroke::new((2.0*s).max(1.5),SpPalette::BLUE_8),egui::StrokeKind::Outside);
    }
    let d=(SpMetrics::TOGGLE_THUMB_DIAMETER*s).min(track.height()).min(track.width());
    let travel=(SpMetrics::TOGGLE_TRAVEL_PX*s).min((track.width()-d).max(0.0));
    if d>0.0{
        let c=pos2(track.left()+d/2.0+travel*thumb,track.center().y);
        let local=p.with_clip_rect(p.clip_rect().intersect(track.expand(5.0*s)));
        super::settings_paint::paint_switch_thumb(&local,Some((c,d/2.0)),SpPalette::FOCUS_BG);
        let rim=if high_contrast&&focused{SpPalette::FOCUS_INK}else{SpPalette::SHADOW_SUBTLE};
        local.circle_stroke(c,d/2.0,egui::Stroke::new((1.0*s).max(1.0),rim));
    }
}

/// Measured gyro choice: the text and caret never share ink. Reuse this
/// geometry for both the page extent and actual painted/interactive row.
pub(super) struct OverviewGyroLayout {
    pub card: Rect,
    pub label: Rect,
    pub note: Option<Rect>,
    pub choice: Rect,
    pub value: Rect,
    pub caret: Rect,
}

pub(super) fn overview_gyro_layout(
    p: &Painter, left: f32, y: f32, width: f32, s: f32,
    card_h: f32, title: &str, note: Option<&str>, mode: &str, has_caret: bool,
) -> OverviewGyroLayout {
    let inset = (12.0 * s).min(width * 0.10);
    let inner = (width - 2.0 * inset).max(1.0);
    let inline_w = (250.0 * s).min(width * 0.52);
    let stacked = inline_w < paint::MIN_HIT_TARGET_PX
        || inner - inline_w - inset < 64.0 * s;
    let choice_w = if stacked { inner } else { inline_w };
    let label_w = if stacked { inner } else { (inner - choice_w - inset).max(1.0) };
    let pad = (16.0 * s).min(choice_w * 0.12);
    let caret_w = if has_caret && choice_w >= paint::MIN_HIT_TARGET_PX {
        (16.0 * s).min(choice_w * 0.24)
    } else { 0.0 };
    let value_w = (choice_w - 2.0 * pad - caret_w).max(1.0);
    let measure = |text: &str, width: f32| {
        controller_label_galley(p, text, w::font(16.0 * s), Color32::WHITE,
            width, Align2::LEFT_CENTER).size().y
    };
    let text = OverviewTextBlock::measure(p, label_w, s, title, note);
    let label_h = text.height() + 8.0 * s;
    let choice_h = (40.0 * s).max(paint::MIN_HIT_TARGET_PX)
        .max(measure(mode, value_w) + 8.0 * s);
    let h = card_h.max(if stacked { label_h + choice_h + 2.0 * inset }
        else { label_h.max(choice_h) + 2.0 * inset });
    let card = Rect::from_min_size(pos2(left,y),vec2(width,h));
    let title_lane = Rect::from_min_size(pos2(left+inset,y+inset),
        vec2(label_w,if stacked {label_h}else{h-2.0*inset}));
    let (label, note) = text.rects(title_lane);
    let choice = Rect::from_min_size(pos2(card.right()-inset-choice_w,
        if stacked { title_lane.bottom() } else {card.center().y-choice_h/2.0}),
        vec2(choice_w,choice_h));
    let value = Rect::from_min_size(pos2(choice.left()+pad,choice.top()),vec2(value_w,choice_h));
    let caret = Rect::from_center_size(pos2(choice.right()-pad-caret_w/2.0,choice.center().y),
        vec2(caret_w,(12.0*s).min(choice_h)));
    OverviewGyroLayout { card, label, note, choice, value, caret }
}

pub(super) fn community_hint_rect(layout: &OverviewLayout, s: f32) -> Rect {
    Rect::from_min_size(
        pos2(layout.left, layout.current.bottom() + 2.0 * s),
        vec2(layout.width, 24.0 * s),
    )
}

fn overview_note_rects(layout: &OverviewLayout, s: f32) -> (Rect, Rect) {
    let community = community_hint_rect(layout, s);
    let toolbar_bottom = layout
        .inspect
        .bottom()
        .max(layout.edit.bottom())
        .max(layout.settings.bottom());
    let note = Rect::from_min_size(
        pos2(layout.left, toolbar_bottom + 10.0 * s),
        vec2(layout.width, 24.0 * s),
    );
    (community, note)
}

/// Paint the optional catalog cue inside the parent layout chooser target.
/// The host supplies the existing catalog capability, never a guessed origin.
pub(crate) fn paint_overview_notes(
    p: &Painter,
    layout: &OverviewLayout,
    s: f32,
    community_hint: Option<&str>,
    controller_note: Option<&str>,
) {
    let (community, note) = overview_note_rects(layout, s);
    paint_overview_notes_measured(p,community,note,s,community_hint,controller_note);
}

pub(super) fn paint_overview_notes_measured(
    p:&Painter, community:Rect, note:Rect, s:f32,
    community_hint:Option<&str>, controller_note:Option<&str>,
) {
    if let Some(hint) = community_hint.filter(|text| !text.trim().is_empty()) {
        let p = p.with_clip_rect(p.clip_rect().intersect(community));
        p.rect_filled(community, CornerRadius::ZERO, COMMUNITY_STRIP);
        let pad = (11.0 * s).min(community.width() * 0.12);
        paint_controller_label(&p,community.shrink2(vec2(pad,0.0)),hint,
            w::font(12.0*s),SpPalette::GREYNEUTRAL_12,Align2::LEFT_CENTER);
    }
    if let Some(text) = controller_note.filter(|text| !text.trim().is_empty()) {
        let p = p.with_clip_rect(p.clip_rect().intersect(note));
        paint_controller_label(&p,note,text,w::font(16.0*s),
            SpPalette::HIGH_EMPHASIS,Align2::LEFT_CENTER);
    }
}

// One measured wrapped label serves both the layout extent and its painted
// cell. No truncation or invented suffix may distinguish two real sets.
pub(super) fn controller_label_galley(
    p:&Painter, label:&str, font:egui::FontId, ink:Color32, width:f32, align:Align2,
) -> std::sync::Arc<egui::Galley> {
    let mut job=egui::text::LayoutJob::simple(label.to_owned(),font,ink,width.max(1.0));
    job.halign=align.x();
    job.wrap.break_anywhere=true;
    p.layout_job(job)
}

pub(super) fn paint_controller_label(
    p:&Painter, rect:Rect, label:&str, font:egui::FontId, ink:Color32, align:Align2,
) {
    if !rect.is_finite() || !rect.is_positive(){return;}
    let p=p.with_clip_rect(p.clip_rect().intersect(rect));
    let galley=controller_label_galley(&p,label,font.clone(),ink,rect.width(),align);
    let anchor=match align.x(){
        egui::Align::Min=>rect.left_center(),
        egui::Align::Max=>rect.right_center(),
        egui::Align::Center=>rect.center(),
    };
    if galley.size().y<=rect.height()+0.05 {
        paint::line_galley(&p,anchor,align,label,galley,ink);
    } else {
        // Fixed-size controls not participating in a measured row still keep
        // their ink inside the owned rectangle rather than painting a neighbor.
        paint::line(&p,anchor,align,label,font,ink,rect.width());
    }
}

fn current_text_span(rect:Rect,s:f32,caret:bool)->(f32,f32) {
    let pad=(24.0*s).min(rect.width()*0.1);
    let mut left=rect.left()+pad;
    let mut right=rect.right()-pad;
    if rect.width()>=160.0*s{
        left+=44.0*s;
        if caret{right-=24.0*s;}
    }
    (left,right.max(left+1.0))
}

/// Use the actual measured layout name before publishing its chooser hit
/// and toolbar/quick-settings offsets. Ordinary reference rows stay fixed.
pub(super) fn overview_layout_named(
    p:&Painter,view:Rect,top:f32,s:f32,caption:&str,name:&str,caret:bool,
)->OverviewLayout {
    let mut layout=overview_layout(view,top,s);
    let (left,right)=current_text_span(layout.current,s,caret);
    let caption_g=controller_label_galley(p,caption,w::font(12.0*s),Color32::WHITE,right-left,Align2::LEFT_CENTER);
    let name_g=controller_label_galley(p,name,w::font(16.0*s),Color32::WHITE,right-left,Align2::LEFT_CENTER);
    if caption_g.rows.len()>1 || name_g.rows.len()>1{
        let height=(caption_g.size().y+name_g.size().y+14.0*s).max(layout.current.height());
        let delta=height-layout.current.height();
        layout.current.max.y+=delta;
        for rect in [&mut layout.edit,&mut layout.inspect,&mut layout.settings]{
            *rect=rect.translate(vec2(0.0,delta));
        }
        layout.top_h+=delta;
    }
    layout
}

/// A measured, centered row of action-set pills. Extra rows, if required
/// by long labels or a narrow viewport, advance the same content extent.
pub(super) struct ActionSetLayout {
    pub(super) cells: Vec<Rect>,
    pub(super) height: f32,
}

pub(super) fn action_set_layout(
    p: &Painter, labels: &[&str], left: f32, width: f32, s: f32, height: f32,
) -> ActionSetLayout {
    let floor = paint::MIN_HIT_TARGET_PX.min(width);
    let cap = (220.0 * s).max(floor).min(width);
    let gap = (4.0 * s).max(2.0);
    let widths: Vec<_> = labels.iter().map(|label| {
        let text = p.layout_no_wrap((*label).to_owned(), w::font_bold(12.0 * s), Color32::WHITE);
        (text.size().x + 32.0 * s).clamp(floor, cap)
    }).collect();
    let heights:Vec<_>=labels.iter().zip(&widths).map(|(label,&w)|{
        let measured=controller_label_galley(p,label,w::font_bold(12.0*s),Color32::WHITE,
            (w-12.0*s).max(1.0),Align2::CENTER_CENTER);
        height.max(measured.size().y+8.0*s)
    }).collect();
    let mut cells = Vec::with_capacity(widths.len());
    let mut first = 0;
    let mut y = 0.0;
    while first < widths.len() {
        let mut end = first + 1;
        let mut row_w = widths[first];
        while let Some(&next) = widths.get(end) {
            if row_w + gap + next > width { break; }
            row_w += gap + next;
            end += 1;
        }
        let row_h=heights[first..end].iter().copied().fold(height,f32::max);
        let mut x = left + ((width - row_w) / 2.0).max(0.0);
        for &w in &widths[first..end] {
            cells.push(Rect::from_min_size(pos2(x, y), vec2(w, row_h)));
            x += w + gap;
        }
        first = end;
        y += row_h + gap;
    }
    // Use the actual last laid-out rectangle. Reversing the floating-point
    // row increment by subtracting the gap can round below its bottom and
    // overlap the next section by a fraction of a pixel.
    let height = cells.last().map_or(0.0, |cell| cell.bottom());
    ActionSetLayout { cells, height }
}

pub(crate) fn paint_passive_layout_plate(p: &Painter, rect: Rect, s: f32) {
    p.rect_filled(
        rect,
        primitives::corner_radius(SpMetrics::RADIUS_SM * s),
        SpPalette::GREYNEUTRAL_5,
    );
}

#[allow(clippy::too_many_arguments)]
// Preserve the shared headless paint API; only the live controller caller
// needs the already-emitted caret footprint and fully visible caption.
pub(crate) fn paint_current_layout_labels(
    p:&Painter,rect:Rect,s:f32,caption:&str,layout_name:&str,caret_right:Option<&str>,
    primary:Color32,secondary:Color32,
) {
    let _=paint_current_layout_labels_with_arrow(p,rect,s,caption,layout_name,caret_right,primary,secondary);
}

pub(crate) fn paint_current_layout_labels_with_arrow(
    p: &Painter,
    rect: Rect,
    s: f32,
    caption: &str,
    layout_name: &str,
    caret_right: Option<&str>,
    primary: Color32,
    secondary: Color32,
) -> (Option<Rect>, bool) {
    let mut arrow = None;
    let pad = (24.0 * s).min(rect.width() * 0.1);
    let mut left = rect.left() + pad;
    let mut right = rect.right() - pad;
    if rect.width() >= 160.0 * s {
        p.text(
            pos2(left, rect.center().y),
            Align2::LEFT_CENTER,
            icons::CONTROLLER,
            w::font(32.0 * s),
            primary,
        );
        left += 44.0 * s;
        if let Some(caret_right) = caret_right {
            let painted = p.text(
                pos2(right, rect.center().y),
                Align2::RIGHT_CENTER,
                caret_right,
                w::font(16.0 * s),
                primary,
            ).intersect(rect).intersect(p.clip_rect());
            arrow = (painted.is_finite() && painted.is_positive()).then_some(painted);
            right -= 24.0 * s;
        }
    }
    let width = (right - left).max(1.0);
    let caption_g=controller_label_galley(p,caption,w::font(12.0*s),secondary,width,Align2::LEFT_CENTER);
    let name_g=controller_label_galley(p,layout_name,w::font(16.0*s),primary,width,Align2::LEFT_CENTER);
    if caption_g.rows.len()>1 || name_g.rows.len()>1 {
        let total=caption_g.size().y+name_g.size().y+3.0*s;
        let y=rect.center().y-total*0.5;
        let caption_rect=Rect::from_min_size(pos2(left,y),vec2(width,caption_g.size().y));
        let name_rect=Rect::from_min_size(pos2(left,caption_rect.bottom()+3.0*s),vec2(width,name_g.size().y));
        paint_controller_label(p,caption_rect.intersect(rect),caption,w::font(12.0*s),secondary,Align2::LEFT_CENTER);
        paint_controller_label(p,name_rect.intersect(rect),layout_name,w::font(16.0*s),primary,Align2::LEFT_CENTER);
        let ink = Rect::from_min_size(caption_rect.min, caption_g.size());
        return (arrow, ink.is_positive() && rect.intersect(p.clip_rect()).contains_rect(ink));
    }
    let ink = paint::line(
        p,
        pos2(left, rect.center().y - 10.0 * s),
        Align2::LEFT_CENTER,
        caption,
        w::font(12.0 * s),
        secondary,
        width,
    );
    paint::line(
        p,
        pos2(left, rect.center().y + 8.0 * s),
        Align2::LEFT_CENTER,
        layout_name,
        w::font(16.0 * s),
        primary,
        width,
    );
    (arrow, ink.is_positive() && rect.intersect(p.clip_rect()).contains_rect(ink))
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;


    #[test]
    fn w53_controller_overview_view_layout_touch_owns_the_reduced_scale_hit_floor() {
        use egui::{Event, Id, Modifiers, PointerButton, RawInput, Sense};
        for (width, scale, top) in [(800.0, 0.55, 17.0), (150.0, 0.55, -34.0), (240.0, 0.85, -57.0)] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 520.0));
            let layout = overview_layout(view, top, scale);
            // The live enabled View path registers this rectangle directly.
            // The adjacent Edit and gear sp_buttons can expand to 44pt.
            let min_hit = |r: Rect| r.expand2(vec2(
                (paint::MIN_HIT_TARGET_PX - r.width()).max(0.0) * 0.5,
                (paint::MIN_HIT_TARGET_PX - r.height()).max(0.0) * 0.5,
            ));
            let targets = [layout.inspect, min_hit(layout.edit), min_hit(layout.settings)];
            let at = layout.inspect.center() - vec2(0.0, 21.0);
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let click = |pressed| Event::PointerButton {
                pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            for (time, edge) in [(1.0, None), (1.1, Some(true)), (1.2, Some(false))] {
                let events = edge.map_or_else(Vec::new, |pressed| vec![Event::PointerMoved(at), click(pressed)]);
                let mut clicked = [false; 3];
                let mut output = ctx.run_ui(RawInput {
                    events, screen_rect: Some(view), focused: true, time: Some(time), ..Default::default()
                }, |ui| {
                    for (i, target) in targets.into_iter().enumerate() {
                        let visible = target.intersect(view).intersect(ui.clip_rect());
                        let response = ui.interact(visible, Id::unique(("overview-toolbar", i)), Sense::click());
                        clicked[i] = visible.contains_rect(target) && response.clicked_by(PointerButton::Primary);
                    }
                });
                textures.finish(&mut output);
                assert_eq!(clicked, [edge == Some(false), false, false],
                    "width={width}, scale={scale}, top={top}, direct View target={:?}", layout.inspect);
            }
            assert!(layout.inspect.height() >= paint::MIN_HIT_TARGET_PX);
            assert!(!targets[0].intersect(targets[1]).is_positive());
            assert!(!targets[0].intersect(targets[2]).is_positive());
            let (_, note) = overview_note_rects(&layout, scale);
            assert!(note.top() > layout.settings.bottom());
            assert!(note.bottom() < top + layout.top_h);
        }
    }

    #[test]
    fn controller_toolbar_hit_targets_do_not_overlap_at_reduced_scale() {
        let min = paint::MIN_HIT_TARGET_PX;
        // These are the actual focus/tap extents used by sp_button.
        let hit = |rect: Rect| Rect::from_center_size(
            rect.center(),
            vec2(rect.width().max(min), rect.height().max(min)),
        );
        for (width, s) in [(800.0, 0.55), (150.0, 0.55), (240.0, 1.0), (1280.0, 1.0)] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 520.0));
            let layout = overview_layout(view, -34.0, s);
            let buttons = [layout.current, layout.edit, layout.inspect, layout.settings];
            for (i, a) in buttons.iter().enumerate() {
                for (j, b) in buttons.iter().enumerate().skip(i + 1) {
                    let overlap = hit(*a).intersect(hit(*b));
                    assert!(!overlap.is_positive(),
                        "viewport {width}, scale {s}, target {i} overlaps {j}: {overlap:?}");
                }
            }
        }
    }

    #[test]
    fn qa109_controller_scale_uses_single_142_css_scale_without_130_double_inflation() {
        for ppp in [1.0_f32, 1.25, 1.42, 2.0] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0) / ppp);
            let view = Rect::from_min_max(pos2(0.0, 70.7 / ppp), pos2(1920.0, 1009.3) / ppp);
            let inflated = 1.7665554 / ppp;
            for dx in [136.9_f32, 5.8, 0.0] {
                let moved = view.translate(vec2(dx / ppp, 0.0));
                let s = launcher_controller_scale(screen, moved, inflated, ppp, true);
                assert!((s * ppp - 1.42).abs() < 0.001, "ppp={ppp} dx={dx} s={s}");
                let layout = overview_layout(moved, moved.top(), s);
                assert!((layout.current.width() * ppp - 1136.0).abs() < 0.1);
                if ppp <= 1.42 {
                    assert!((layout.edit.width() * ppp - 525.4).abs() < 0.1);
                    assert!((layout.inspect.width() * ppp - 525.4).abs() < 0.1);
                    assert!((layout.settings.width() * ppp - 56.8).abs() < 0.1);
                }
            }
            // Accessibility / AuroraDefault opt-out retains the caller's full scale.
            assert!((launcher_controller_scale(screen, view, inflated, ppp, false) - inflated).abs() < 0.001);
        }
        // Desktop 1280x720, reduced 800x520, and 4K 3840x2160 are never shrunk.
        let desktop = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        assert_eq!(launcher_controller_scale(desktop, desktop, 1.0, 1.0, true), 1.0);
        let compact = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 520.0));
        assert_eq!(launcher_controller_scale(compact, compact, 0.55, 1.0, true), 0.55);
        let uhd = Rect::from_min_size(pos2(0.0, 0.0), vec2(3840.0, 2160.0));
        assert_eq!(launcher_controller_scale(uhd, uhd, 2.0, 1.0, true), 2.0);
    }

    #[test]
    fn w32_shared_controller_scale_treats_auto_as_explicit_host_evidence() {
        // These are frame-scale inputs supplied by a host, not a second
        // implementation of picture_scale or a simulated preferences store.
        for ppp in [1.0_f32, 1.25, 1.42, 2.0] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0) / ppp);
            for native_frame in [1.173_f32, 1.242, 1.380, 1.518, 1.656, 1.725, 1.794, 1.932, 2.070] {
                let frame = native_frame / ppp;
                // Manual and unknown both arrive as no Auto evidence.
                assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, ppp, true, false), frame);
                // A non-standard surface retains its frame scale even with Auto.
                assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, ppp, false, true), frame);
                let auto = launcher_controller_scale_for_mode(screen, screen, frame, ppp, true, true);
                assert!((auto * ppp - native_frame.min(STEAMOS_CONTROLLER_DPR)).abs() < 0.001);
            }
            let frame = 2.07 / ppp;
            assert_eq!(launcher_controller_scale_for_mode(screen, Rect::NOTHING, frame, ppp, true, true), frame);
            assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, 0.0, true, true), frame);
            assert_eq!(launcher_controller_scale_for_mode(screen, screen, frame, f32::NAN, true, true), frame);
        }
    }

    #[test]
    fn tb1d3_overview_shell_matches_56_card_and_236_header_metrics() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = STEAMOS_CONTROLLER_DPR;
        let layout = overview_layout(view, 40.0 * s, s);
        assert!((layout.current.width() - 800.0 * s).abs() < 0.1);
        assert!((layout.current.height() - 56.0 * s).abs() < 0.1);
        assert!((layout.edit.width() - 370.0 * s).abs() < 0.1);
        assert!((layout.inspect.width() - 370.0 * s).abs() < 0.1);
        assert!((layout.settings.width() - 40.0 * s).abs() < 0.1);
        assert!((layout.top_h - 236.0 * s).abs() < 0.1);
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected * s).abs() < 0.1, "{actual} != {expected} CSS px");
        };
        let (community, note) = overview_note_rects(&layout, s);
        close(layout.current.top(), 90.0);
        close(community.top(), 148.0);
        close(community.height(), 24.0);
        close(layout.inspect.top(), 182.0);
        close(note.top(), 232.0);
        // Gold has a centred 800 CSS px band, with View on the left.
        assert!((layout.current.center().x - view.center().x).abs() < 0.1);
        close(layout.inspect.center().x - layout.current.left(), 185.0);
        close(layout.edit.center().x - layout.current.left(), 565.0);
        close(layout.settings.center().x - layout.current.left(), 780.0);
        for button in [layout.inspect, layout.edit, layout.settings] {
            close(button.center().y, 202.0);
        }
        close(layout.edit.left() - layout.inspect.right(), 10.0);
        close(layout.settings.left() - layout.edit.right(), 10.0);
        assert_eq!(layout.inspect.left(), layout.current.left());
        assert!(layout.inspect.right() < layout.edit.left());
        assert!(layout.edit.right() < layout.settings.left());
        assert_eq!(layout.settings.right(), layout.current.right());
    }

    #[test]
    fn w06_controller_overview_compact_order_keeps_view_before_edit_and_gear() {
        for (width, s, pitch) in [(150.0, 0.55, 45.0), (240.0, 1.0, 48.0), (300.0, 1.0, 48.0)] {
            let view = Rect::from_min_size(pos2(13.0, 17.0), vec2(width, 520.0));
            let layout = overview_layout(view, view.top(), s);
            let (community, note) = overview_note_rects(&layout, s);
            let chooser = layout.current.union(community);
            let min_hit = |r: Rect| r.expand2(vec2(
                (paint::MIN_HIT_TARGET_PX - r.width()).max(0.0) * 0.5,
                (paint::MIN_HIT_TARGET_PX - r.height()).max(0.0) * 0.5,
            ));
            assert!(min_hit(chooser).bottom() < min_hit(layout.inspect).top());
            assert!(layout.inspect.bottom() < layout.edit.top());
            assert!(layout.edit.bottom() < layout.settings.top());
            assert!(layout.settings.bottom() < note.top());
            assert!(note.bottom() < view.top() + layout.top_h);
            assert!((layout.inspect.center().x - view.center().x).abs() < 0.01);
            assert!((layout.edit.center().x - view.center().x).abs() < 0.01);
            assert!((layout.edit.center().y - layout.inspect.center().y - pitch).abs() < 0.01);
            assert!((layout.settings.center().y - layout.edit.center().y - pitch).abs() < 0.01);
            for rect in [layout.current, layout.inspect, layout.edit, layout.settings] {
                assert_eq!(rect.left(), layout.current.left());
                assert!(view.contains_rect(rect), "width={width}, scale={s}: {rect:?}");
            }
        }
    }

    #[test]
    fn w40_action_sets_measure_and_wrap_without_moving_later_content_under_them() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // The live pill measures and paints the named bold family. Install a
        // bundled app face, not a host-dependent fallback for an unbound family.
        let mut fonts = egui::FontDefinitions::default();
        let name = "w40-action-sets-inter-bold";
        fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(
            include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Bold.ttf"),
        )));
        fonts.families.insert(w::font_bold(12.0).family, vec![name.into()]);
        ctx.set_fonts(fonts);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let labels = ["Combat", "Menu", "A long translated action set title", "Aim"];
            for (width, s) in [(780.0, 1.42), (780.0, 1.775), (168.0, 1.775)] {
                let h = (34.0_f32 * s).max(paint::MIN_HIT_TARGET_PX);
                let l = action_set_layout(ui.painter(), &labels, 7.0, width, s, h);
                assert_eq!(l.cells.len(), labels.len());
                assert_eq!(l.height, l.cells.last().unwrap().bottom());
                for (i, cell) in l.cells.iter().enumerate() {
                    assert!(cell.left() >= 7.0 && cell.right() <= 7.0 + width + 0.001);
                    assert!(cell.width() >= paint::MIN_HIT_TARGET_PX);
                    assert!(cell.bottom() <= l.height);
                    for other in l.cells.iter().skip(i + 1) {
                        assert!(!cell.intersects(*other));
                    }
                }
                if width > 300.0 {
                    assert_eq!(l.height, h);
                    assert!(l.cells[0].width() < width / 3.0);
                } else {
                    assert!(l.height > h);
                }
            }
            let s = 1.42;
            let label = "Browse Action Sets";
            let empty = action_set_layout(ui.painter(), &[label], 0.0, 780.0, s, 48.28);
            let text_width = ui.painter().layout_no_wrap(label.to_owned(), w::font_bold(12.0 * s),
                Color32::WHITE).size().x;
            assert_eq!(empty.cells.len(), 1);
            assert!((empty.cells[0].width() - (text_width + 32.0 * s)).abs() < 0.01);
            assert!(empty.cells[0].width() < 250.0);
            assert!((empty.cells[0].center().x - 390.0).abs() < 0.01);
        });
        textures.finish(&mut output);
    }


    #[test]
    fn w53_action_set_chinese_pills_reflow_and_paint_full_text_on_switch() {
        let ctx = egui::Context::default();
        crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
        let a = ["默认", "瞄准"];
        let b = ["精确瞄准时长按右摇杆切换高灵敏度控制方案并显示完整按键说明以保留当前游戏的操作布局", "菜单", "载具"];
        let mut extents = Vec::new();

        // Same context across A→B→A, including a layout that forces a second pill row.
        for (labels, other, expected_wrap) in [
            (a.as_slice(), b[0], false), (b.as_slice(), a[0], true),
            (a.as_slice(), b[0], false),
        ] {
            let mut cells = Vec::new();
            let mut measured_height = 0.0;
            let mut measured_pill_h = 0.0;
            let mut measured_bottom = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let s = 1.5;
                let p = ui.painter();
                let pill_h = (34.0_f32 * s).max(paint::MIN_HIT_TARGET_PX);
                let sets = action_set_layout(p, labels, 40.0, 280.0, s, pill_h);
                measured_height = sets.height;
                measured_bottom = sets.cells.last().map(|r| r.bottom());
                measured_pill_h = pill_h;
                cells = sets.cells.iter().map(|r| r.translate(vec2(0.0, 50.0))).collect();
                for (cell, label) in cells.iter().zip(labels) {
                    paint_controller_label(p, cell.shrink2(vec2(6.0 * s, 0.0)), label,
                        w::font_bold(12.0 * s), Color32::WHITE, Align2::CENTER_CENTER);
                }
            });
            textures.finish(&mut output);
            assert_eq!(cells.len(), labels.len());
            assert_eq!(Some(measured_height), measured_bottom);
            extents.push(measured_height);
            for (i, cell) in cells.iter().enumerate() {
                assert!(cell.left() >= 40.0 && cell.right() <= 320.01);
                assert!(cell.width() >= paint::MIN_HIT_TARGET_PX && cell.height() >= measured_pill_h);
                assert!(cells[i + 1..].iter().all(|other| !cell.intersects(*other)));
            }
            assert!(!output.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.text() == other)));
            for (i, (label, cell)) in labels.iter().zip(&cells).enumerate() {
                let texts: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == *label => Some((t, shape.clip_rect)),
                    _ => None,
                }).collect();
                assert_eq!(texts.len(), 1, "exactly one paint for {label}");
                let (t, clip) = texts[0];
                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                assert!(!t.galley.elided && !t.galley.is_empty());
                assert!(cell.expand(0.05).contains_rect(bounds));
                assert!(clip.expand(0.05).contains_rect(bounds));
                assert_eq!(t.galley.rows.len() > 1, expected_wrap && i == 0);
            }
        }
        assert!(extents[1] > extents[0], "the long set must grow the published extent");
        assert_eq!(extents[0], extents[2], "return to A must retire B's larger extent");
    }


    #[test]
    fn w50_controller_full_card_mesh_matches_reference_and_narrow_clamp() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0));
        let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui|{
            let p=ui.painter();
            for scale in [1.0,1.25,1.42,1.5] {
                let wide=overview_layout(view,0.0,scale);
                assert!((wide.width-800.0*scale).abs()<0.01);
                let full=extended_card_layout(p,wide.left+10.0*scale,120.0,780.0*scale,scale,"Enable Extended Buttons",None);
                assert!((full.card.height()-46.0*scale).abs()<0.05);
                assert!((full.track.width()-38.0*scale).abs()<0.05);
                assert!((full.track.height()-22.0*scale).abs()<0.05);
                assert!(full.card.contains_rect(full.track)&&full.card.contains_rect(full.label));
                assert!(!full.label.intersect(full.track).is_positive());
                let narrow=extended_card_layout(p,0.0,220.0,110.0*scale,scale,
                    "Activer les boutons additionnels du contrôleur",None);
                assert!(narrow.card.height()>full.card.height());
                assert!(narrow.card.contains_rect(narrow.track)&&narrow.card.contains_rect(narrow.label));
                assert!(!narrow.label.intersect(narrow.track).is_positive());
                for (i,enabled) in [false,true].into_iter().enumerate(){
                    let mut row=extended_card_layout(p,400.0,320.0+i as f32*100.0,500.0,scale,"Enable Extended Buttons",None);
                    row.card=row.card.translate(vec2((scale-1.0)*200.0,0.0));
                    row.label=row.label.translate(vec2((scale-1.0)*200.0,0.0));
                    row.track=row.track.translate(vec2((scale-1.0)*200.0,0.0));
                    paint_extended_card(p,&row,"Enable Extended Buttons",None,enabled,i==0,false,0.0,false,
                        if enabled{1.0}else{0.0},if enabled{1.0}else{0.0},scale);
                }
                let rect=Rect::from_min_size(pos2(100.0+200.0*scale,600.0),vec2(40.0*scale,40.0*scale));
                paint_overview_icon(p,rect,scale,OverviewIcon::Gear,QUICK_CARD_INK,QUICK_CARD_SURFACE);
                paint_overview_icon(p,rect.translate(vec2(70.0*scale,0.0)),scale,OverviewIcon::Help,
                    QUICK_CARD_INK,QUICK_CARD_SURFACE);
            }
        });
        textures.finish(&mut output);
        let cards=output.shapes.iter().filter(|c|matches!(&c.shape,
            egui::Shape::Rect(r) if r.fill==QUICK_CARD_SURFACE)).count();
        let gears=output.shapes.iter().filter(|c|matches!(&c.shape,
            egui::Shape::Mesh(m) if m.vertices.len()==64 && m.indices.len()==192)).count();
        assert_eq!(cards,8,"Both editable and passive on/off rows have actual opaque surfaces");
        assert_eq!(gears,4,"Eight-tooth vector with independent center opening at every legal scale");
        assert!(!output.shapes.iter().any(|c|matches!(&c.shape,
            egui::Shape::LineSegment{stroke,..} if stroke.color==SpPalette::FIELD_SEPARATOR)));
    }

    #[test]
    fn m27i_extended_title_note_and_switch_keep_distinct_ink_even_when_stacked() {
        let title="Enable the extra controller buttons for a long configuration title";
        let note="Not saved. A long separate permission and activation status.";
        for s in [1.0,1.42,1.5] {
            let ctx=egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput::default(),|ui|{
                for width in [90.0*s,240.0*s,780.0*s] {
                    let layout=extended_card_layout(ui.painter(),0.0,0.0,width,s,title,Some(note));
                    let note=layout.note.expect("separate status lane");
                    assert!(layout.card.contains_rect(layout.label));
                    assert!(layout.card.contains_rect(note));
                    assert!(layout.card.contains_rect(layout.track));
                    assert!(!layout.label.intersect(note).is_positive());
                    assert!(!layout.label.intersect(layout.track).is_positive());
                    assert!(!note.intersect(layout.track).is_positive());
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w06_controller_overview_only_paints_proven_notes() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = STEAMOS_CONTROLLER_DPR;
        let layout = overview_layout(view, 40.0 * s, s);
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let raw = || egui::RawInput { screen_rect: Some(view), ..Default::default() };
        let output = ctx.run_ui(raw(), |ui| {
            paint_overview_notes(ui.painter(), &layout, s, Some(" "), None);
        });
        let mut count_strip = |mut output: egui::FullOutput| {
            textures.finish(&mut output);
            output.shapes.iter().filter(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == COMMUNITY_STRIP)
            }).count()
        };
        assert_eq!(count_strip(output), 0);
        let output = ctx.run_ui(raw(), |ui| {
            paint_overview_notes(ui.painter(), &layout, s, Some("Community fixture"), None);
        });
        assert_eq!(count_strip(output), 1);
    }
}

#[cfg(test)]
mod m54i_assignment_handoff {
    use super::*;
    use super::super::controller::*;
    use crate::bigpicture::{focus::{Dir,Focus},system::display_ergonomics::ViewScalePreference};
    use client::{ControllerFamily,DetectedController,DetectionSnapshot};
    use egui::{Event,Id,Modifiers,PointerButton,RawInput,TouchDeviceId,TouchId,TouchPhase,ViewportId};

    #[test]
    fn live_overview_keeps_distinct_controls_through_set_device_and_scale_handoff() {
        use ControllerOverviewAction as Action;
        let pad = |id:&str| DetectedController {
            id:id.into(),name:"Synthetic same name".into(),family:ControllerFamily::Xbox,
            vendor_id:0,product_id:0,connection:client::ConnectionKind::Unknown,slot:None,battery_percent:None,
            backend:"fixture",has_rumble:false,has_gyro:false,live:client::LiveInput::default(),
        };
        let a=DetectionSnapshot{backend:"fixture",controllers:vec![pad("A")],note:None};
        let b=DetectionSnapshot{backend:"fixture",controllers:vec![pad("B")],note:None};
        let proofs=[Id::unique("m54i-combat"),Id::unique("m54i-menu")];
        let device=[Id::unique("m54i-device-a"),Id::unique("m54i-device-b")];
        let mk=|after:bool| ControllerOverviewModel{
            app_id:42,game_title:"Synthetic game",steam_input_preference:ControllerInputPreference::Enabled,
            virtual_target_label:None,virtual_face_label:None,virtual_target_hint:None,device_preset_label:None,
            observed:Some(if after{&b}else{&a}),layout_name:"Synthetic Layout",
            can_edit:true,can_view:true,can_open_input:false,can_open_calibration:false,rumble_enabled:false,
            quick:Some(ControllerQuickSummary{
                extended_buttons_enabled:true,rear_origin:RearBindingOrigin::EndpointProven,
                rear_scope_proof:Some(Id::unique(("m54i-rear-source",after))),rear_input_missing:false,
                rear_bindings:if after{["B Menu","X Menu","A Menu","Y Menu"]}else{["A Combat","B Combat","X Combat","Y Combat"]}.map(str::to_owned),
                r5_subcommand:None,r5_sub_proof:None,action_set_reason:None,gyro_mode:"Off".into(),
                gyro_note:None,gyro_proof:None,odin_test:None,odin_overview:None,
                action_sets:["Combat","Menu"].into_iter().zip(proofs).map(|(label,proof)|ActionSetPill{proof:Some(proof),label:label.into()}).collect(),
                active_action_set:Some(usize::from(after)),saved_layout:None,axes:None,
            }),
        };
        let view_id=view_layout_id(42);let edit_id=edit_layout_id(42);let gear_id=settings_id(42);
        let set_id=overview_action_set_id(42,Some(proofs[1]));
        let rear_id=overview_paddle_id(42,1,false);
        let rear_gear=overview_paddle_id(42,1,true);
        for ppp in [1.0_f32,1.42,2.0] {
        for (pref,physical) in [
            (ViewScalePreference::Manual(1.00),1.38_f32),
            (ViewScalePreference::Auto{restore:1.30},1.42),
            (ViewScalePreference::Manual(1.50),2.07),
        ] {
            let screen=Rect::from_min_size(pos2(0.,0.),vec2(1920.,1080.)/ppp);
            let view=Rect::from_min_max(pos2(0.,58./ppp),pos2(screen.right(),screen.bottom()-59./ppp));
            let frame_scale=if pref.is_auto(){1.38/ppp}else{physical/ppp};
            let ctx=egui::Context::default();
            crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let mut tick=0_u32;
            let mut render=|after:bool,scroll:f32,entry:Option<Id>,dir:Option<Dir>,confirm:bool,events:Vec<Event>| {
                tick+=1;
                let model=mk(after);
                let q=model.quick.as_ref().unwrap();
                let mut raw=RawInput{screen_rect:Some(screen),time:Some(1.+f64::from(tick)*0.1),focused:true,events,..Default::default()};
                raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                let mut seen=None;
                let mut out=ctx.run_ui(raw,|ui|{
                    super::super::chrome::publish_root_launcher_geometry(ui.ctx(),screen,Some(pref),frame_scale);
                    if let Some(id)=entry{focus.current=Some(id);}
                    focus.begin(ui,dir,confirm);
                    let (extent,action,view_rect)=draw_controller_overview_mode_with_device_gear(
                        ui,&mut focus,view,view.top()-scroll,frame_scale,&model,Some(pref),
                        Some(OverviewDeviceGear::Settings(device[usize::from(after)])));
                    let review=match action{
                        Some(Action::OpenPaddle(1,source))=>{
                            let id=source.opener(42,1).unwrap();
                            let r=ui.ctx().read_response(id).unwrap().rect;
                            let positive=take_overview_paddle_witness(ui,42,id,r,model.observed.unwrap(),q);
                            let duplicate=take_overview_paddle_witness(ui,42,id,r,model.observed.unwrap(),q);
                            assert!(positive&&!duplicate,"only exact current one-shot opener");
                            true
                        }
                        _=>false,
                    };
                    focus.end(&[view_id],view_id);
                    seen=Some((extent,action,[None;6],focus.current,review,view_rect));
                });
                textures.finish(&mut out);
                let painted_view=out.shapes.iter().find_map(|sh|match &sh.shape{
                    egui::Shape::Rect(r) if r.fill==Color32::from_rgb(26,159,255)=>Some(r.rect.intersect(sh.clip_rect)),
                    _=>None
                });
                let mut result=seen.unwrap();
                let hit=|id|crate::test_textures::last_pass_widget(&ctx,id)
                    .filter(|r|r.interact_rect==r.rect&&view.contains_rect(r.rect)&&r.rect.is_positive())
                    .map(|r|r.interact_rect);
                result.2=[view_id,edit_id,gear_id,set_id,rear_id,rear_gear].map(hit);
                if let Some(r)=result.2[0]{assert_eq!(result.5,r);assert_eq!(painted_view,Some(r));}
                for (i,r) in result.2.iter().enumerate(){if let Some(r)=r{
                    assert!(result.2[i+1..].iter().flatten().all(|other|!r.intersect(*other).is_positive()));
                }}
                (result,out.shapes.iter().filter_map(|sh|match &sh.shape{
                    egui::Shape::Text(t)=>Some(t.galley.text().to_owned()), _=>None
                }).collect::<Vec<_>>())
            };
            let touch=|id,down,pos|vec![
                Event::PointerMoved(pos),
                Event::Touch{device_id:TouchDeviceId(3),id:TouchId(id),phase:if down{TouchPhase::Start}else{TouchPhase::End},pos,force:None},
                Event::PointerButton{pos,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE}
            ];
            let start=render(false,0.,Some(view_id),None,false,vec![]).0;
            let v=start.2[0].unwrap();let e=start.2[1].unwrap();let g=start.2[2].unwrap();
            assert!(v.right()<e.left()&&e.right()<g.left());
            assert!(v.height()>=paint::MIN_HIT_TARGET_PX);
            assert!((g.width()*ppp-(40.*physical).max(44.*ppp)).abs()<0.3);
            // Real left-to-right direction and a later A produce Edit, not View or gear.
            assert_eq!(render(false,0.,Some(view_id),Some(Dir::Right),false,vec![]).0.3,Some(edit_id));
            assert_eq!(render(false,0.,None,None,true,vec![]).0.1,Some(Action::EditLayout));
            let _=render(false,0.,Some(view_id),None,false,vec![]);
            assert!(render(false,0.,None,None,false,touch(1,true,v.center())).0.1.is_none());
            assert_eq!(render(false,0.,None,None,false,touch(1,false,v.center())).0.1,Some(Action::ViewLayout));
            // Swap the selected device while a real gear contact is held.
            assert!(render(false,0.,Some(gear_id),None,false,touch(2,true,g.center())).0.1.is_none());
            assert!(render(true,0.,Some(gear_id),None,true,touch(2,false,g.center())).0.1.is_none());
            let _=render(true,0.,Some(gear_id),None,false,vec![]);
            assert_eq!(render(true,0.,None,None,true,vec![]).0.1,Some(Action::OpenControllerDeviceGear(Some(device[1]))));
            // Scroll to the actual row; each set and rear binding still owns a separate registered control.
            let scroll=260.*physical/ppp;
            let x=render(false,scroll,Some(set_id),None,false,vec![]);
            let set=x.0.2[3].unwrap();
            let rear=x.0.2[4].unwrap();
            let rg=x.0.2[5].unwrap();
            assert!(x.1.iter().any(|t|t=="B Combat"));
            assert!(render(false,scroll,None,None,false,touch(3,true,set.center())).0.1.is_none());
            assert_eq!(render(false,scroll,None,None,false,touch(3,false,set.center())).0.1,Some(Action::SelectActionSet(Some(proofs[1]))));
            let _=render(false,scroll,Some(rear_id),None,false,vec![]);
            assert!(render(false,scroll,None,None,false,touch(4,true,rear.center())).0.1.is_none());
            let rebound=render(true,scroll,Some(rear_id),None,true,touch(4,false,rear.center()));
            assert_eq!(rebound.0.1,None,"old rear release and same-batch A cannot authorize new set/device");
            assert!(rebound.1.iter().any(|t|t=="X Menu"));
            assert!(!rebound.1.iter().any(|t|t=="B Combat"));
            let _=render(true,scroll,Some(rear_id),None,false,vec![]);
            let fresh=render(true,scroll,None,None,true,vec![]);
            assert_eq!((fresh.0.1,fresh.0.4),(Some(Action::OpenPaddle(1,PaddleSource::Binding)),true));
            let gear=render(true,scroll,Some(rear_gear),None,false,vec![]).0.2[5].unwrap();
            assert_eq!(gear,rg,"synthetic same-width binding change preserves gear target");
            assert!(render(true,scroll,None,None,false,touch(5,true,gear.center())).0.1.is_none());
            let fresh_gear=render(true,scroll,None,None,false,touch(5,false,gear.center()));
            assert_eq!((fresh_gear.0.1,fresh_gear.0.4),(Some(Action::OpenPaddle(1,PaddleSource::Gear)),true));
        }}
    }
}
