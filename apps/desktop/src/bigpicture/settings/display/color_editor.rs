//! Native Display color editor. The Settings visit is navigation only;
//! every edit still crosses the existing confirmed color broker and CAS.
use super::*;

const BACK_KEY: &str = "disp-color-readout-back";
const PRESET_KEY: &str = "disp-color-preset";
const VIBRANCE_KEY: &str = "disp-vibrancy";
const TEMP_KEY: &str = "disp-color-temp";
const RESET_KEY: &str = "disp-color-reset";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Control { Vibrance, Temperature, Preset, Reset, Back }

impl Control {
    const ALL: [Self; 5] = [Self::Vibrance, Self::Temperature, Self::Preset, Self::Reset, Self::Back];
    fn key(self) -> &'static str {
        match self { Self::Vibrance => VIBRANCE_KEY, Self::Temperature => TEMP_KEY,
            Self::Preset => PRESET_KEY, Self::Reset => RESET_KEY, Self::Back => BACK_KEY }
    }
    fn id(self) -> Id { Id::unique(("bp-set-row", DISPLAY, self.key())) }
    fn index(self) -> usize { Self::ALL.iter().position(|&c| c == self).unwrap_or(4) }
    fn rail(self) -> bool { matches!(self, Self::Vibrance | Self::Temperature) }
    fn steppable(self) -> bool { self.rail() || self == Self::Preset }
}

type Visit = DisplayColorVisit;

fn scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Visit> {
    (bp.page() == Page::Settings && bp.is_steam_skin() && !bp.in_game()
        && bp.settings.section == DISPLAY && ctx.viewport_id() == egui::ViewportId::ROOT)
        .then(|| Visit { owner: f.app.state.steam_id, launch: f.app.state.launch_epoch,
            connection: f.app.state.connection_attempt, epochs: f.app.qam_identity_epochs(),
            page: bp.page_focus_epoch, page_since: bp.page_since.to_bits(), viewport: ctx.viewport_id() })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Witness {
    prefs: ColorEditWitness,
    feedback: RuntimeOutputFeedback,
    wake: u64,
    // Existing authenticated SDR output/context revision; distinct from the
    // coarse HDR/mapping flags and the global preference CAS revision.
    output_identity: Option<(u64, u64)>,
    editable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Geometry {
    area: Rect,
    pixels_per_point: f32,
    unit: f32,
    text_scale: f32,
    cards: [Rect; 5],
    targets: [Rect; 5],
}

impl Geometry {
    fn reflow_anchor(self, prior: Option<Self>, focus: Option<Control>, manual_scroll: bool) -> Option<Rect> {
        if manual_scroll || prior.is_none_or(|prior| self == prior) { return None; }
        let card = self.cards[focus?.index()];
        card.is_positive().then_some(card)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Presentation {
    frame: u64,
    geometry: Geometry,
    witness: Witness,
    targets: [Rect; 5],
    visible: [bool; 5],
    focus: Option<Control>,
    active: bool,
}

#[derive(Clone, Copy, Debug)]
struct Contact {
    control: Control,
    target: Rect,
}

impl Contact {
    fn ratio(self, shown: Presentation, pointer: PointerInput) -> Option<f32> {
        let i = self.control.index();
        if self.target != shown.targets[i] || !shown.visible[i]
            || (self.control != Control::Back && !shown.witness.editable)
        {
            return None;
        }
        let position = pointer.position?;
        if !position.x.is_finite() || !position.y.is_finite() { return None; }
        if self.control.rail() {
            // A press must start in the registered hit target. Once seized,
            // retain only its vertical drag lane; x may overshoot either end.
            let dy = self.target.top() - shown.geometry.targets[i].top();
            let lane = shown.geometry.cards[i].translate(vec2(0.0, dy));
            if position.y < lane.top() || position.y > lane.bottom() {
                return None;
            }
            let (start, end, _) = rail_segment(self.target, shown.geometry.unit);
            (end.x > start.x).then(|| ((position.x - start.x) / (end.x - start.x)).clamp(0.0, 1.0))
        } else {
            self.target.contains(position).then(||
                ((position.x - self.target.left()) / self.target.width().max(1.0)).clamp(0.0, 1.0))
        }
    }
}

// Same exact presentation across frames, including the committed preference
// and actual output/wake protection. Intermediate observations retire the
// original gesture even when the next visible value is identical.
#[derive(Clone, Debug, Default)]
struct InputGate {
    prior: Option<Presentation>,
    contact: Option<Contact>,
    neutral: bool,
}

#[derive(Clone, Copy)]
struct PointerInput { down: bool, pressed: bool, released: bool, position: Option<egui::Pos2> }

impl InputGate {
    fn begin(&mut self, shown: Presentation, pointer: PointerInput) -> bool {
        let stable = self.prior.is_some_and(|prior|
            prior.frame.checked_add(1) == Some(shown.frame) && prior.active && shown.active
            && prior.witness == shown.witness && prior.geometry == shown.geometry
            && prior.targets == shown.targets
            && prior.visible == shown.visible);
        if !stable { self.contact = None; self.neutral = false; }
        let ready = stable && self.neutral;
        if !pointer.pressed && !pointer.down && !pointer.released { self.neutral = shown.active; }
        ready
    }
    fn pointer(&mut self, shown: Presentation, ready: bool, pointer: PointerInput,
        hit: Option<Control>) -> Option<(Control, f32)>
    {
        if !ready { self.contact = None; return None; }
        if pointer.pressed {
            self.contact = hit.filter(|c| shown.visible[c.index()]
                && (*c == Control::Back || shown.witness.editable)
                && pointer.position.is_some_and(|position| shown.targets[c.index()].contains(position)))
                .map(|control| Contact { control, target: shown.targets[control.index()] });
        }
        let ratio = self.contact.and_then(|contact| contact.ratio(shown, pointer));
        if ratio.is_none() { self.contact = None; }
        if pointer.released {
            return Some((self.contact.take()?.control, ratio?));
        }
        if !pointer.down && !pointer.pressed { self.contact = None; }
        None
    }
    fn preview(&self, shown: Presentation, pointer: PointerInput) -> Option<Intent> {
        if !shown.active || !pointer.down || pointer.released { return None; }
        let contact = self.contact.filter(|contact| contact.control.rail())?;
        let ratio = contact.ratio(shown, pointer)?;
        Some(rail_pick(contact.control, ratio, shown.witness.prefs.settings))
    }
    fn finish(&mut self, shown: Presentation) { self.prior = Some(shown); }
}

#[derive(Clone)]
struct Editor { visit: Visit, gate: InputGate, layout_geometry: Option<Geometry> }

fn editor_id(ctx: &egui::Context) -> Id { Id::unique(("display-color-editor", ctx.viewport_id())) }

fn recovery_focus(last_focus: Option<Id>, editable: bool) -> Control {
    if !editable {
        return Control::Back;
    }
    Control::ALL
        .into_iter()
        .find(|c| last_focus == Some(c.id()))
        .unwrap_or(Control::Vibrance)
}

fn retire_input(bp: &mut BigPicture) {
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.settings.pending_step = None;
    bp.settings.choice_ids.clear();
    bp.settings.choice_can_step_left.clear();
    bp.settings.root_row_ids.clear();
    bp.settings.root_rendered = false;
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
}

pub(super) fn open(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    let Some(visit) = scope(bp, f, ctx) else { return; };
    if bp.settings.display_color_readout_parent.is_some() || settings_dropdown_open(bp)
        || settings_dropdown_closed_this_frame(bp, ctx) || ctx.current_pass_index() != 0
        || !display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx)) { return; }
    let sc = bp.scroller("rows");
    let parent = (sc.pos, sc.target);
    sc.pos = 0.0;
    sc.target = 0.0;
    bp.settings.display_color_readout_parent = Some(parent);
    bp.settings.display_color_readout_focus_pending = false;
    // Preserve access to the diagnostic detail that the old color entry
    // disclosed, but the launcher projection now removes duplicate editors.
    bp.settings.display_color_expanded = true;
    retire_input(bp);
    bp.focus.redirect_direction(Control::Vibrance.id());
    bp.settings.last_focus = Some(Control::Vibrance.id());
    let key = editor_id(ctx);
    ctx.data_mut(|d| d.insert_temp(key, Editor { visit, gate: InputGate::default(), layout_geometry: None }));
    ctx.request_repaint();
}

fn close(bp: &mut BigPicture, ctx: &egui::Context) {
    let id = editor_id(ctx);
    ctx.data_mut(|d| d.remove::<Editor>(id));
    retire_input(bp);
    if SettingsPageLayout::close_display_color_readout(bp) { ctx.request_repaint(); }
}

fn current_sdr_identity(wake: u64) -> Option<(u64, u64)> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { crate::odin_sway::feedback::live_night_sdr_identity(wake) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = wake; None }
}

fn stable_output_identity(
    feedback: RuntimeOutputFeedback, wake: u64, current_wake: u64,
    before: Option<(u64, u64)>, after: Option<(u64, u64)>,
) -> bool {
    // The existing unmanaged fallback stays available; managed SDR needs a
    // current matching observation on both sides of the preference read.
    wake == current_wake && (!feedback.managed || (before.is_some() && before == after))
}

fn witness(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) -> (Witness, Option<&'static str>) {
    let wake = current_wake_epoch();
    let before = current_sdr_identity(wake);
    let (prefs, reason) = if f.app.demo || f.app.exiting {
        (bp.settings.color_edit_witness(), Some(t!("Unavailable")))
    } else { bp.settings.qam_color_preference(ctx) };
    let reason = if !bp.settings.color_loaded { Some(t!("Unavailable")) } else {
        reason.or_else(|| bp.settings.display_hdr_protected().then_some(t!("Display color adjustment is paused to preserve HDR color.")))
    };
    let feedback = scoped_output_feedback_for_wake(wake);
    let after = current_sdr_identity(wake);
    let stable = stable_output_identity(feedback, wake, current_wake_epoch(), before, after);
    let reason = reason.or_else(|| (!stable).then_some(t!("Unavailable")));
    (Witness { prefs, feedback, wake, output_identity: after,
        editable: reason.is_none() }, reason)
}

fn index(control: Control, colors: color_pass::DisplayColorSettings) -> (usize, usize) {
    match control {
        Control::Vibrance => (colors.vibrancy_index(), DISPLAY_VIBRANCY_STEPS.len()),
        Control::Temperature => (color_pass::DISPLAY_TEMP_STEPS_K.iter().enumerate()
            .min_by_key(|&(_, &v)| v.abs_diff(colors.temperature_k)).map_or(0, |(i, _)| i),
            color_pass::DISPLAY_TEMP_STEPS_K.len()),
        Control::Preset => (color_pass::ColorPreset::ALL.iter().position(|&p| p == colors.preset).unwrap_or(0),
            color_pass::ColorPreset::ALL.len()),
        _ => (0, 1),
    }
}

#[derive(Clone, Copy, Debug)]
enum Intent { Step(Control, i32), Pick(Control, usize), Reset, Back }

fn edit(colors: &mut color_pass::DisplayColorSettings, intent: Intent) {
    let shown = colors.for_controls();
    let (control, next) = match intent {
        Intent::Reset => { colors.reset_to_default(); return; }
        Intent::Back => return,
        Intent::Step(control, delta) => {
            let (i, count) = index(control, shown);
            (control, (i as i32 + delta).clamp(0, count.saturating_sub(1) as i32) as usize)
        }
        Intent::Pick(control, i) => {
            let (_, count) = index(control, shown);
            (control, i.min(count.saturating_sub(1)))
        }
    };
    if index(control, shown).0 == next { return; }
    match control {
        Control::Vibrance => colors.set_vibrancy(DISPLAY_VIBRANCY_STEPS[next]),
        Control::Temperature => colors.set_temperature_k(color_pass::DISPLAY_TEMP_STEPS_K[next]),
        Control::Preset => colors.apply_preset(color_pass::ColorPreset::ALL[next]),
        Control::Back | Control::Reset => {}
    }
}

fn rail_segment(target: Rect, unit: f32) -> (egui::Pos2, egui::Pos2, f32) {
    let r = (8.0 * unit).min(target.width() * 0.12).min(target.height() * 0.25).max(0.5);
    let y = target.center().y;
    (pos2(target.left() + r, y), pos2(target.right() - r, y), r)
}

fn paint_rail(painter: &egui::Painter, control: Control, target: Rect, unit: f32,
    colors: color_pass::DisplayColorSettings, enabled: bool)
{
    let (idx, count) = index(control, colors);
    let ratio = idx as f32 / (count - 1) as f32;
    let (start, end, r) = rail_segment(target, unit);
    if end.x > start.x {
        let thumb = start.lerp(end, ratio);
        painter.line_segment([start, end], egui::Stroke::new(4.0 * unit, Color32::from_gray(75)));
        painter.line_segment([start, thumb], egui::Stroke::new(4.0 * unit,
            if enabled { Color32::from_rgb(29, 161, 242) } else { Color32::from_gray(118) }));
        painter.circle_filled(thumb, r, if enabled { Color32::WHITE } else { Color32::from_gray(138) });
    }
}

fn rail_pick(control: Control, fraction: f32, colors: color_pass::DisplayColorSettings) -> Intent {
    let (_, count) = index(control, colors);
    Intent::Pick(control, (fraction * count.saturating_sub(1) as f32).round() as usize)
}

fn preview_settings(
    committed: color_pass::DisplayColorSettings, preview: Option<Intent>,
) -> color_pass::DisplayColorSettings {
    let mut visual = committed;
    if let Some(intent) = preview { edit(&mut visual, intent); }
    visual
}

fn caption(control: Control, colors: color_pass::DisplayColorSettings) -> (&'static str, String) {
    match control {
        Control::Vibrance => (t!("Color vibrancy"), format!("{:.2}×", colors.vibrancy)),
        Control::Temperature => (t!("Color temperature"), format!("{}K", colors.temperature_k)),
        Control::Preset => (t!("Color Gamut Preset"), format!("‹ {} ›", color_preset_label(colors.preset))),
        Control::Reset => (t!("Reset Display Colors to Default"), String::new()),
        Control::Back => (t!("Back"), String::new()),
    }
}

#[derive(Clone, Copy)]
struct CaptionLayout {
    label: Rect,
    value: Rect,
    height: f32,
}

fn caption_layout(p: &egui::Painter, font: &egui::FontId, label: &str, value: &str,
    width: f32, gap: f32) -> CaptionLayout
{
    let measure = |text: &str, w: f32| p.layout(text.into(), font.clone(), Color32::WHITE, w).size();
    let label_size = measure(label, width);
    // Keep the existing value/arrows together whenever they fit on their own.
    // The small spare point avoids wrapping on an exact fractional glyph edge.
    let value_w = if value.is_empty() { 0.0 } else {
        p.layout_no_wrap(value.into(), font.clone(), Color32::WHITE).size().x + 1.0
    };
    let inline = !value.is_empty() && value_w + gap + label_size.x <= width
        && label_size.y <= p.layout_no_wrap(label.into(), font.clone(), Color32::WHITE).size().y;
    let label_rect = Rect::from_min_size(pos2(0.0, 0.0),
        vec2(if inline { (width - value_w - gap).max(1.0) } else { width }, label_size.y));
    let value_rect = if value.is_empty() { Rect::NOTHING } else {
        let w = value_w.min(width).max(1.0);
        let y = if inline { 0.0 } else { label_size.y + gap };
        Rect::from_min_size(pos2(width - w, y), vec2(w, measure(value, w).y))
    };
    CaptionLayout { label: label_rect, value: value_rect, height: label_rect.bottom().max(value_rect.bottom()) }
}

#[derive(Clone)]
struct Layout {
    chart: Rect, cards: [Rect; 5], targets: [Rect; 5], labels: [Rect; 5], values: [Rect; 5],
    reason: Rect, title: Rect, total: f32,
}

fn layout(p: &egui::Painter, area: Rect, unit: f32, font: &egui::FontId,
    captions: &[(&str, String); 5], reason: Option<&str>) -> Layout
{
    let margin = (24.0 * unit).min(area.width() * 0.06);
    let width = (area.width() - 2.0 * margin).max(1.0);
    let left = area.left() + margin;
    let gap = (12.0 * unit).min(width * 0.04);
    let pad = (12.0 * unit).min(width * 0.07);
    let measure_caption = |c: Control, w: f32| {
        let (title, value) = &captions[c.index()];
        caption_layout(p, font, title, value, (w - 2.0 * pad).max(1.0), gap)
    };
    let title_h = p.layout(t!("Display colors").into(), font.clone(), Color32::WHITE, width).size().y + gap;
    let title = Rect::from_min_size(pos2(left, area.top() + gap), vec2(width, title_h));
    let chart = Rect::from_min_size(pos2(left, title.bottom() + gap), vec2(width,
        (area.height() * 0.48).max(86.0 * unit)));
    let reason_h = reason.map_or(0.0, |text| p.layout(text.into(), font.clone(), Color32::WHITE, width).size().y + gap);
    let reason = Rect::from_min_size(pos2(left, chart.bottom() + gap), vec2(width, reason_h));
    let mut y = reason.bottom() + gap;
    let mut cards = [Rect::NOTHING; 5];
    let mut targets = [Rect::NOTHING; 5];
    let mut labels = [Rect::NOTHING; 5];
    let mut values = [Rect::NOTHING; 5];
    let paired = width >= 460.0 * unit;
    let rail_w = if paired { (width - gap) * 0.5 } else { width };
    let rail_captions = [Control::Vibrance, Control::Temperature].map(|c| measure_caption(c, rail_w));
    let rail_label_h = rail_captions[0].height.max(rail_captions[1].height);
    let rail_h = (rail_label_h + (52.0 * unit) + 2.0 * pad).max(80.0 * unit);
    for (i, c) in [Control::Vibrance, Control::Temperature].into_iter().enumerate() {
        let x = if paired && i == 1 { left + rail_w + gap } else { left };
        let card = Rect::from_min_size(pos2(x, y), vec2(rail_w, rail_h));
        cards[c.index()] = card;
        let caption_offset = (card.min + vec2(pad, pad)).to_vec2();
        labels[c.index()] = rail_captions[i].label.translate(caption_offset);
        values[c.index()] = rail_captions[i].value.translate(caption_offset);
        targets[c.index()] = Rect::from_min_max(pos2(card.left() + pad, card.top() + pad + rail_label_h + gap),
            pos2(card.right() - pad, card.bottom() - pad));
        if !paired || i == 1 { y += rail_h + gap; }
    }
    for c in [Control::Preset, Control::Reset, Control::Back] {
        let caption = measure_caption(c, width);
        let h = (caption.height + 2.0 * pad).max(46.0 * unit);
        let card = Rect::from_min_size(pos2(left, y), vec2(width, h));
        cards[c.index()] = card;
        targets[c.index()] = card;
        let caption_offset = (card.min + vec2(pad, pad)).to_vec2();
        labels[c.index()] = caption.label.translate(caption_offset);
        values[c.index()] = caption.value.translate(caption_offset);
        y += h + gap;
    }
    Layout { chart, cards, targets, labels, values, reason, title, total: y - area.top() }
}

fn chart_params(
    mut engine: color_pass::DisplayColorEngine, colors: color_pass::DisplayColorSettings,
    appearance: &accessibility::AccessibilityConfig,
) -> color_pass::DisplayColorParams {
    engine.settings = colors;
    engine.to_pass_params(false, 0.0)
        .with_colorblind(appearance.colorblind_mode, appearance.colorblind_strength)
}

fn paint_chart(ui: &mut Ui, rect: Rect, params: &color_pass::DisplayColorParams, editable: bool) {
    let p = ui.painter();
    p.rect_filled(rect, paint::radius(4.0), Color32::from_gray(38));
    let inset = (rect.width().min(rect.height()) * 0.08).max(1.0);
    let inner = rect.shrink(inset);
    if !inner.is_positive() { return; }
    // Independently drawn grayscale blocks plus existing verified CTM
    // swatches; no borrowed photo, imported artwork or claim of measured output.
    let gray = Rect::from_min_size(inner.min, vec2(inner.width(), inner.height() * 0.20));
    for i in 0..8 {
        let cell = Rect::from_min_max(pos2(gray.left() + gray.width()*i as f32/8., gray.top()),
            pos2(gray.left() + gray.width()*(i+1) as f32/8., gray.bottom()));
        p.rect_filled(cell, 0.0, Color32::from_gray((i*255/7) as u8));
    }
    let colors = Rect::from_min_max(pos2(inner.left(), gray.bottom() + inset * 0.5), inner.max);
    color_pass::paint_color_preview_swatches(ui, colors, params, !editable);
}

pub(super) fn draw(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) {
    let ctx = ui.ctx().clone();
    let key = editor_id(&ctx);
    let Some(mut editor) = ctx.data(|d| d.get_temp::<Editor>(key)) else { close(bp, &ctx); return; };
    if scope(bp, f, &ctx) != Some(editor.visit) { close(bp, &ctx); return; }
    let (shown_witness, reason) = witness(bp, f, &ctx);
    let colors = shown_witness.prefs.settings.for_controls();
    let area = f.view.intersect(ui.clip_rect());
    if !area.is_positive() || !area.is_finite() { retire_input(bp); editor.gate = InputGate::default(); ctx.data_mut(|d| d.insert_temp(key, editor)); return; }
    let unit = if f.s.is_finite() { f.s.clamp(0.5, 3.0) } else { 1.0 };
    let text_scale = bp.settings.accessibility_cfg.ui_text_scale_factor();
    let font = w::font((18.0 * unit * text_scale).max(12.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    child.set_clip_rect(area);
    let painter = child.painter().clone();
    painter.rect_filled(area, 0.0, Color32::from_rgb(21, 24, 29));
    let captions = Control::ALL.map(|control| caption(control, colors));
    // The saved preset below is not a current applied HDR mapping. Display
    // both existing broker readouts together, including honest unknowns.
    let mut readouts = format!("{}\n{}", shown_witness.feedback.signaling_readout(),
        shown_witness.feedback.mapping_readout());
    if let Some(reason) = reason { readouts.push('\n'); readouts.push_str(reason); }
    let unscrolled = layout(&painter, area, unit, &font, &captions, Some(&readouts));
    let wheel = if ui.rect_contains_pointer(area) { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
    let primary = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let focused_control = Control::ALL.into_iter().find(|c| bp.focus.current == Some(c.id()));
    let geometry = Geometry { area, pixels_per_point: ctx.pixels_per_point(), unit, text_scale,
        cards: unscrolled.cards, targets: unscrolled.targets };
    let manual_scroll = wheel != 0.0 || f.stick_scroll != 0.0;
    let (scroll_pos, scrolling) = {
        let sc = bp.scroller("rows");
        sc.target -= wheel;
        sc.target += f.stick_scroll;
        if primary && let Some(card) = geometry.reflow_anchor(
            editor.layout_geometry, focused_control, manual_scroll)
        {
            // Follow the same logical control across resize/text reflow, never a
            // stale hit rectangle or a wheel/stick gesture on this frame.
            sc.reveal(card.top() - area.top(), card.bottom() - area.top(), area.height(), 12.0 * unit);
        }
        sc.clamp(unscrolled.total, area.height());
        let moving = sc.step(ui);
        (sc.pos, moving || manual_scroll || (sc.pos-sc.target).abs() > 0.5)
    };
    let offset = vec2(0.0, -scroll_pos);
    let visit = editor.visit;
    let mut shown = Presentation { frame: ctx.cumulative_frame_nr(), geometry, witness: shown_witness,
        targets: unscrolled.targets.map(|r| r.translate(offset)),
        visible: std::array::from_fn(|i| area.contains_rect(unscrolled.cards[i].translate(offset))
            && child.clip_rect().contains_rect(unscrolled.targets[i].translate(offset))),
        focus: focused_control,
        active: ui.is_visible() && ui.is_enabled() && crate::bigpicture::handoff::focused(&ctx) && !f.app.exiting
        && !f.app.demo && !ctx.will_discard() && listed_dropdown_root(bp)
        && !settings_dropdown_open(bp) && !settings_dropdown_closed_this_frame(bp, &ctx) && !scrolling };
    let held_rail = editor.gate.contact.is_some_and(|contact| contact.control.rail());
    let (pointer, retired) = ui.input(|i| (
        PointerInput { down: i.pointer.primary_down(), pressed: i.pointer.primary_pressed(),
            released: i.pointer.primary_released(), position: i.pointer.interact_pos() },
        crate::bigpicture::input::primary_projection(&i.raw.events, held_rail).retired.is_some(),
    ));
    let focused_before = editor.gate.prior.and_then(|p| p.focus);
    if primary && held_rail && !bp.focus.by_pointer && shown.focus != focused_before {
        editor.gate.contact = None;
    }
    let ready = if primary && retired {
        // A native cancellation can be followed by an apparent primary-up in
        // the same egui frame. Require an unambiguous neutral frame instead.
        editor.gate.contact = None;
        editor.gate.neutral = false;
        false
    } else { primary && editor.gate.begin(shown, pointer) };
    let allowed = |c: Control| c == Control::Back || shown_witness.editable;
    let source = bp.focus.direction_source().map(|(id, _)| id);
    let dir = bp.focus.last_dir;
    let mut intent = None;
    if primary && (!ready || shown.focus.is_none_or(|c| !allowed(c))) {
        retire_input(bp);
        if shown.focus.is_none_or(|c| !allowed(c)) {
            let fallback = recovery_focus(bp.settings.last_focus, shown_witness.editable);
            bp.focus.redirect_direction(fallback.id());
            shown.focus = Some(fallback);
        }
    } else if primary && ready && let (Some(dir), Some(source), Some(control)) = (dir, source, focused_before)
        && source == control.id() && allowed(control)
    {
        if shown.visible[control.index()] && control.steppable() && matches!(dir, Dir::Left | Dir::Right) && !pointer.down && !pointer.released {
            bp.focus.redirect_direction(control.id());
            bp.focus.take_press();
            if shown_witness.editable { intent = Some(Intent::Step(control, if dir == Dir::Right { 1 } else { -1 })); }
        } else if matches!(dir, Dir::Up | Dir::Down) {
            if editor.gate.contact.is_some_and(|contact| contact.control.rail()) {
                editor.gate.contact = None;
            }
            let candidates: Vec<_> = Control::ALL.into_iter().filter(|c| allowed(*c)).collect();
            if let Some(i) = candidates.iter().position(|&c| c == control) {
                let next = (i as i32 + if dir == Dir::Down { 1 } else { -1 }).clamp(0, candidates.len() as i32 - 1) as usize;
                bp.focus.redirect_direction(candidates[next].id());
                bp.focus.take_press();
            }
        }
    }
    let mut pointer_control = None;
    let mut actual_focus = None;
    let mut focus_ink = [false; 5];
    for control in Control::ALL {
        let i = control.index();
        let card = unscrolled.cards[i].translate(offset);
        let target = shown.targets[i];
        focus_ink[i] = allowed(control) && bp.focus.current == Some(control.id());
        let full = shown.visible[i];
        if !allowed(control) { continue; }
        if control.steppable() { bp.focus.mark_steppable(control.id()); }
        let hit = bp.focus.item(&child, control.id(), card, area, Place::Page);
        if hit.focused { actual_focus = Some(control); }
        if ready && shown.active && full && pointer.pressed && pointer.position.is_some_and(|p| target.contains(p))
            && hit.response.as_ref().is_some_and(|response| response.contains_pointer()) {
            pointer_control = Some(control);
        }
        let clicked = hit.activated && !bp.focus.by_pointer && focused_before == Some(control)
            && ready && shown.active && full && !pointer.down && !pointer.released && dir.is_none();
        if clicked && intent.is_none() {
            intent = match control {
                Control::Back => Some(Intent::Back),
                Control::Reset => Some(Intent::Reset),
                Control::Preset => Some(Intent::Pick(Control::Preset,
                    (index(Control::Preset, colors).0+1) % color_pass::ColorPreset::ALL.len())),
                _ => None, // Rails use the original discrete Left/Right and actual track.
            };
        }
    }
    if primary && let Some((control, ratio)) = editor.gate.pointer(shown, ready, pointer, pointer_control) && intent.is_none() {
        intent = Some(match control {
            Control::Back => Intent::Back,
            Control::Reset => Intent::Reset,
            Control::Preset => Intent::Step(control, if ratio < 0.5 { -1 } else { 1 }),
            _ => rail_pick(control, ratio, colors),
        });
    }
    // A sizing pass can repaint a preview from the same certified frame, but
    // cannot acquire or complete a gesture. The committed layout is also the
    // hit-test layout; speculative numbers and swatches do not move its rail.
    let visual_pass = primary || editor.gate.prior.is_some_and(|prior|
        prior.frame == shown.frame && prior.witness == shown.witness && prior.geometry == shown.geometry
        && prior.targets == shown.targets && prior.visible == shown.visible && prior.active == shown.active);
    let preview = if visual_pass && !retired && intent.is_none() { editor.gate.preview(shown, pointer) } else { None };
    let visual = preview_settings(shown_witness.prefs.settings, preview);
    let visual_colors = visual.for_controls();
    let put_text = |rect: Rect, s: &str, col: Color32| {
        let galley = painter.layout(s.to_owned(), font.clone(), col, rect.width().max(1.0));
        painter.galley(rect.min, galley, col);
    };
    put_text(unscrolled.title.translate(offset), t!("Display colors"), Color32::WHITE);
    paint_chart(&mut child, unscrolled.chart.translate(offset),
        &chart_params(bp.settings.color_engine, visual, &bp.settings.accessibility_cfg), shown_witness.editable);
    put_text(unscrolled.reason.translate(offset), &readouts, Color32::from_gray(190));
    for control in Control::ALL {
        let i = control.index();
        let card = unscrolled.cards[i].translate(offset);
        let target = shown.targets[i];
        let focus = focus_ink[i];
        let enabled = allowed(control);
        let ink = if !enabled { Color32::from_gray(140) } else if focus { Color32::WHITE } else { Color32::from_gray(215) };
        painter.rect_filled(card, paint::radius(3.0 * unit),
            if focus { Color32::from_rgb(53, 64, 78) } else { Color32::from_rgb(38, 43, 52) });
        if focus { painter.rect_stroke(card, paint::radius(3.0 * unit), egui::Stroke::new(2.0 * unit, Color32::WHITE), egui::StrokeKind::Inside); }
        put_text(unscrolled.labels[i].translate(offset), captions[i].0, ink);
        if unscrolled.values[i].is_positive() {
            // Rail parameters and their swatches are speculative. Keep the
            // saved preset label committed, and do not move the hit layout.
            if preview.is_some() && control.rail() {
                let (_, value) = caption(control, visual_colors);
                put_text(unscrolled.values[i].translate(offset), &value, ink);
            } else {
                put_text(unscrolled.values[i].translate(offset), &captions[i].1, ink);
            }
        }
        if control.rail() {
            paint_rail(&painter, control, target, unit, visual_colors, enabled);
        }
    }
    shown.focus = actual_focus.or_else(|| Control::ALL.into_iter().find(|c| bp.focus.current == Some(c.id())));
    if let Some(c) = shown.focus {
        bp.settings.last_focus = Some(c.id());
        if primary && !pointer.down && (dir.is_some() || editor.gate.prior.is_none()) && !scrolling
            && !shown.visible[c.index()] {
            let rect = unscrolled.cards[c.index()];
            let sc = bp.scroller("rows");
            sc.reveal(rect.top()-area.top(), rect.bottom()-area.top(), area.height(), 12.0*unit);
            ctx.request_repaint();
        }
    }
    if primary {
        editor.layout_geometry = Some(geometry);
        editor.gate.finish(shown);
    }
    else if !ctx.will_discard() {
        // A retained sizing pass can certify the geometry for the next
        // frame, but never consume the same-frame gesture again.
        if editor.gate.prior.is_none_or(|p| p.frame != shown.frame || p.witness != shown.witness
            || p.geometry != shown.geometry || p.targets != shown.targets
            || p.visible != shown.visible || p.active != shown.active) {
            editor.gate.contact = None;
            editor.gate.neutral = shown.active && !pointer.pressed && !pointer.down && !pointer.released;
        }
        editor.gate.finish(shown);
    }
    ctx.data_mut(|d| d.insert_temp(key, editor));
    if matches!(intent, Some(Intent::Back)) { close(bp, &ctx); return; }
    if let Some(intent) = intent && ready && shown.active && shown_witness.editable
        && scope(bp, f, &ctx) == Some(visit)
        && display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(&ctx))
    {
        let (now, _) = witness(bp, f, &ctx);
        if now == shown_witness && now.editable {
            bp.settings.edit_confirmed_color(&ctx, f.actions, shown_witness.prefs, |colors| edit(colors, intent));
        }
        // Repaint the confirmed result and require a newly presented gesture.
        let mut editor = ctx.data(|d| d.get_temp::<Editor>(key));
        if let Some(e) = editor.as_mut() { e.gate = InputGate::default(); }
        ctx.data_mut(|d| { if let Some(e) = editor { d.insert_temp(key, e); } });
        ctx.request_repaint();
    }
}


// The native G22 mapper is pure math on every target. This module deliberately
// does not import the Linux exporter, SDR broker or device control surface.
#[allow(dead_code)]
#[path="../../../odin_sway/color/tuning.rs"]
mod hdr_math;

const HDR_STD: [usize; 4] = [8, 2, 4, 0];
const HDR_SOFT: [usize; 4] = [6, 2, 4, 7];
const HDR_COUNTS: [usize; 4] = [17, 7, 7, 21];
const HDR_KNOTS: [[u8; 3]; 8] = [
    [0,0,0], [4,4,4], [8,8,8], [12,12,12], [16,16,16], [16,3,1], [2,14,5], [7,4,16],
];

#[derive(Clone, Copy, Debug)]
enum HdrAction { Toggle, Preset(usize), Parameter(usize, usize), Reset }

impl HdrDraft {
    fn initial(visit: Visit, wake: u64) -> Self {
        Self {visit, wake, generation: 0, revision: 0, open: false, steps: HDR_STD}
    }
    fn next(self, action: HdrAction) -> Option<Self> {
        let mut n = self;
        match action {
            HdrAction::Toggle => {
                n.open = !self.open;
                // Closing or leaving discards this visit's complete draft.
                n.steps = HDR_STD;
            }
            HdrAction::Preset(i) if self.open => n.steps = *[HDR_STD, HDR_SOFT].get(i)?,
            HdrAction::Parameter(i, value) if self.open && value < *HDR_COUNTS.get(i)? => {
                n.steps[i] = value;
            }
            HdrAction::Reset if self.open => n.steps = HDR_STD,
            _ => return None,
        }
        if n == self { return None; }
        n.revision = self.revision.checked_add(1)?;
        Some(n)
    }
}

fn hdr_draft(settings: &mut SettingsState, visit: Visit, wake: u64) -> HdrDraft {
    if let Some(draft) = settings.hdr_preview_draft {
        if draft.visit == visit && draft.wake == wake
            && draft.generation == settings.hdr_preview_generation
        {
            return draft;
        }
        // Identity or wake loss retires the prior gesture, even on an ABA.
        settings.retire_hdr_preview();
    }
    let initial = HdrDraft {
        generation: settings.hdr_preview_generation,
        ..HdrDraft::initial(visit, wake)
    };
    settings.hdr_preview_draft = Some(initial);
    initial
}

// Real local action sink: no Frame, broker, Action queue or persisted setting
// is available here. The caller separately authenticates the painted scope.
fn apply_hdr_preview(bp: &mut BigPicture, painted: HdrDraft, action: HdrAction) -> bool {
    if painted.generation == u64::MAX
        || painted.generation != bp.settings.hdr_preview_generation
        || bp.settings.hdr_preview_draft != Some(painted)
    {
        return false;
    }
    let Some(next) = painted.next(action) else { return false; };
    bp.settings.hdr_preview_draft = Some(next);
    if matches!(action, HdrAction::Toggle) { focus_night_action(bp, HDR_DISCLOSURE); }
    true
}
fn hdr_change(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, painted: HdrDraft, action: HdrAction) {
    if Some(painted.visit) != scope(bp, f, ctx) || current_wake_epoch() != painted.wake
        || !listed_dropdown_root(bp) || settings_dropdown_open(bp)
        || settings_dropdown_closed_this_frame(bp, ctx) || ctx.current_pass_index() != 0
        || !display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx))
        || hdr_draft(&mut bp.settings, painted.visit, painted.wake) != painted { return; }
    if apply_hdr_preview(bp, painted, action) { ctx.request_repaint(); }
}

fn hdr_bar(label: &str, note: &str, tuning: hdr_math::Tuning) -> Row {
    // This existing read-only segmented card draws the supplied colours. No
    // storage lookup or interaction runs in the Display section.
    let segments = HDR_KNOTS.into_iter().map(|k| {
        let [r, g, b] = tuning.swatch(k);
        (1.0 / HDR_KNOTS.len() as f32, Color32::from_rgb(r, g, b))
    }).collect();
    Row::StorageBar { label: label.into(), detail: note.into(), segments }
}

pub(super) fn add_hdr_preview(rows: &mut Vec<Row>, bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
    let Some(visit) = scope(bp, f, ctx) else { return; };
    let wake = current_wake_epoch();
    let shown = hdr_draft(&mut bp.settings, visit, wake);
    let controls_enabled = !f.app.demo && !f.app.exiting && shown.generation != u64::MAX;
    let start = rows.len();
    hdr_rows(rows, shown, controls_enabled);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    managed_hdr_runtime::decorate_rows(rows, start, bp, f, ctx, visit, wake, shown, controls_enabled);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = start;
}

/// Output capability gate for Phase-1 managed native G22 HDR mapping.
/// Only the managed internal Odin `DSI-1` `AUTO_SDR` path is admitted;
/// PQ outputs, external displays, and unknown capabilities are strict no-ops.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagedHdrCapability {
    OdinInternalAutoSdr,
    Unsupported,
}

#[allow(dead_code)]
fn managed_hdr_capability(
    feedback: RuntimeOutputFeedback,
    launcher_scope: LauncherOutputScope,
    has_live_receipt: bool,
) -> ManagedHdrCapability {
    use color_pass::OutputColorMapping;
    if !feedback.managed
        || feedback.hdr == Some(true)
        || matches!(feedback.mapping, OutputColorMapping::StandardPq | OutputColorMapping::NativePq)
        || launcher_scope == LauncherOutputScope::External
    {
        return ManagedHdrCapability::Unsupported;
    }
    if launcher_scope == LauncherOutputScope::InternalOnly || has_live_receipt {
        ManagedHdrCapability::OdinInternalAutoSdr
    } else {
        ManagedHdrCapability::Unsupported
    }
}

/// Compositor G22 receipt pinned to exact socket connection key, output node,
/// activation epoch, game binding, and selection revision.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManagedHdrReceipt {
    connection_key: (u64, u64, i64, i64),
    output: u64,
    activation: u64,
    binding: u64,
    revision: u64,
    selected: display_ergonomics::ManagedHdrMappingId,
    /// Confirmed on the current physical flip ONLY (never from a SET ACK).
    applied: Option<display_ergonomics::ManagedHdrMappingId>,
    /// Confirmed on the last eligible game frame in this same binding/revision.
    confirmed: Option<display_ergonomics::ManagedHdrMappingId>,
}

#[allow(dead_code)]
impl ManagedHdrReceipt {
    fn valid(self) -> bool {
        self.output != 0
            && self.activation != 0
            && self.binding != 0
            && self.revision >= self.binding
            && self.applied.is_none_or(|applied| applied == self.selected && self.confirmed == Some(applied))
            && self.confirmed.is_none_or(|confirmed| confirmed == self.selected)
    }

    fn scope_tuple(self) -> ((u64, u64, i64, i64), u64, u64, u64) {
        (self.connection_key, self.output, self.activation, self.binding)
    }

    fn same_scope(self, other: Self) -> bool {
        self.scope_tuple() == other.scope_tuple()
    }

    fn unconfirmed(mut self) -> Self {
        self.applied = None;
        self.confirmed = None;
        self
    }

    fn applied_matches(self, expected: display_ergonomics::ManagedHdrMappingId) -> bool {
        self.valid() && self.selected == expected && self.applied == Some(expected)
    }

    fn confirmed_matches(self, expected: display_ergonomics::ManagedHdrMappingId) -> bool {
        self.valid() && self.selected == expected && self.confirmed == Some(expected)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn from_scoped(raw: crate::odin_sway::feedback::ScopedManagedHdrReceipt) -> Option<Self> {
        use display_ergonomics::ManagedHdrMappingId;
        if !raw.profile.valid() {
            return None;
        }
        let selected = ManagedHdrMappingId::from_wire_id(raw.profile.selected)?;
        let applied = match raw.profile.applied {
            Some(v) => Some(ManagedHdrMappingId::from_wire_id(v)?),
            None => None,
        };
        let confirmed = match raw.profile.confirmed {
            Some(v) => Some(ManagedHdrMappingId::from_wire_id(v)?),
            None => None,
        };
        let receipt = Self {
            connection_key: raw.connection_key,
            output: raw.profile.output,
            activation: raw.profile.activation,
            binding: raw.profile.binding,
            revision: raw.profile.revision,
            selected,
            applied,
            confirmed,
        };
        receipt.valid().then_some(receipt)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn to_wire_profile(self) -> crate::odin_sway::feedback::ManagedHdrProfile {
        crate::odin_sway::feedback::ManagedHdrProfile {
            version: 1,
            output: self.output,
            activation: self.activation,
            binding: self.binding,
            revision: self.revision,
            selected: self.selected.wire_id(),
            applied: self.applied.map(display_ergonomics::ManagedHdrMappingId::wire_id),
            confirmed: self.confirmed.map(display_ergonomics::ManagedHdrMappingId::wire_id),
        }
    }
}

/// Separate presentation confirmation state (distinct from saved preference).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagedHdrPresentationState {
    Unavailable,
    Unconfirmed,
    Pending {
        expected: display_ergonomics::ManagedHdrMappingId,
        target_revision: Option<u64>,
    },
    Applied {
        mapping: display_ergonomics::ManagedHdrMappingId,
        current_frame: bool,
    },
}

#[allow(dead_code)]
type ManagedHdrScopeTuple = ((u64, u64, i64, i64), u64, u64, u64);

/// Pure state machine reconciling persisted per-output HDR mapping preference
/// with live compositor receipts across reopens, SET ACKs, physical flips,
/// disconnects, wake edges, and output/game changes.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct HdrMappingReconciler {
    identity: display_ergonomics::HdrOutputIdentity,
    wake: u64,
    capability: ManagedHdrCapability,
    saved: Option<display_ergonomics::ManagedHdrMappingId>,
    saved_error: bool,
    save_failed: bool,
    live: Option<ManagedHdrReceipt>,
    pending_target: Option<(ManagedHdrScopeTuple, u64, display_ergonomics::ManagedHdrMappingId)>,
    last_scope: Option<ManagedHdrScopeTuple>,
    last_revision: u64,
}

#[allow(dead_code)]
impl HdrMappingReconciler {
    fn new(
        identity: display_ergonomics::HdrOutputIdentity,
        wake: u64,
        capability: ManagedHdrCapability,
    ) -> Self {
        Self {
            identity,
            wake,
            capability,
            saved: None,
            saved_error: false,
            save_failed: false,
            live: None,
            pending_target: None,
            last_scope: None,
            last_revision: 0,
        }
    }

    fn retire_live(&mut self) {
        self.live = None;
        self.pending_target = None;
        self.last_scope = None;
        self.last_revision = 0;
    }

    fn observe_wake(&mut self, wake: u64) {
        if wake != self.wake {
            self.wake = wake;
            self.retire_live();
        }
    }

    fn observe_capability(&mut self, capability: ManagedHdrCapability) {
        if capability != self.capability {
            self.capability = capability;
            if capability != ManagedHdrCapability::OdinInternalAutoSdr {
                self.retire_live();
            }
        }
    }

    fn eligible(&self) -> bool {
        self.capability == ManagedHdrCapability::OdinInternalAutoSdr
            && self.identity.is_managed_odin_internal_auto_sdr()
    }

    fn load_saved(
        &mut self,
        read: impl FnOnce(&display_ergonomics::HdrOutputIdentity) -> std::io::Result<display_ergonomics::ManagedHdrMappingId>,
    ) -> bool {
        if !self.eligible() {
            return false;
        }
        match read(&self.identity) {
            Ok(mapping) => {
                self.saved = Some(mapping);
                self.saved_error = false;
                true
            }
            Err(_) => {
                self.saved = None;
                self.saved_error = true;
                self.retire_live();
                false
            }
        }
    }

    fn save_preference(
        &mut self,
        desired: display_ergonomics::ManagedHdrMappingId,
        commit: impl FnOnce(
            &display_ergonomics::HdrOutputIdentity,
            display_ergonomics::ManagedHdrMappingId,
            display_ergonomics::ManagedHdrMappingId,
        ) -> std::io::Result<display_ergonomics::ManagedHdrMappingId>,
    ) -> std::io::Result<display_ergonomics::ManagedHdrMappingId> {
        use std::io::{Error, ErrorKind};
        if !self.eligible() {
            return Err(Error::new(ErrorKind::InvalidInput, "managed HDR output unavailable"));
        }
        let Some(expected) = self.saved else {
            return Err(Error::new(ErrorKind::WouldBlock, "saved HDR mapping not loaded"));
        };
        let observed = commit(&self.identity, expected, desired)?;
        if observed != desired {
            return Err(Error::new(ErrorKind::WouldBlock, "HDR mapping readback differed"));
        }
        self.saved = Some(observed);
        self.saved_error = false;
        self.save_failed = false;
        if observed != expected {
            if let Some(live) = self.live.as_mut() {
                *live = live.unconfirmed();
            }
            self.pending_target = None;
        }
        Ok(observed)
    }

    fn next_compositor_edit(&self) -> Option<(ManagedHdrReceipt, display_ergonomics::ManagedHdrMappingId)> {
        if !self.eligible() {
            return None;
        }
        let saved = self.saved?;
        let live = self.live.filter(|receipt| receipt.valid())?;
        if live.selected == saved {
            return None;
        }
        if self.pending_target.is_some_and(|(scope, _, target)| {
            scope == live.scope_tuple() && target == saved
        }) {
            return None;
        }
        Some((live, saved))
    }

    fn observe_set_ack(
        &mut self,
        expected_wake: u64,
        base: ManagedHdrReceipt,
        requested: display_ergonomics::ManagedHdrMappingId,
        ack: Option<ManagedHdrReceipt>,
    ) {
        if expected_wake != self.wake || !self.eligible() {
            self.retire_live();
            return;
        }
        let Some(ack) = ack.filter(|receipt| {
            receipt.valid()
                && receipt.same_scope(base)
                && receipt.revision > base.revision
                && receipt.selected == requested
        }) else {
            self.retire_live();
            return;
        };
        // A G22_SET1 ACK proves selection only; strip any applied/confirmed flags
        // until a separate fresh G22_PROFILE1 GET verifies a real physical flip.
        let pending = ack.unconfirmed();
        let scope = pending.scope_tuple();
        self.live = Some(pending);
        self.last_scope = Some(scope);
        self.last_revision = pending.revision;
        self.pending_target = Some((scope, pending.revision, requested));
    }

    fn observe_get(&mut self, expected_wake: u64, receipt: Option<ManagedHdrReceipt>) {
        if expected_wake != self.wake || !self.eligible() {
            self.retire_live();
            return;
        }
        let Some(receipt) = receipt.filter(|r| r.valid()) else {
            self.retire_live();
            return;
        };
        let scope = receipt.scope_tuple();
        if let Some((pending_scope, target_rev, target_map)) = self.pending_target {
            if scope != pending_scope || receipt.revision < target_rev {
                // Scope changed or stale revision while waiting on an acknowledged SET:
                // refuse to confirm from a different connection/output/activation/binding.
                self.retire_live();
                return;
            }
            if receipt.revision == target_rev && receipt.selected == target_map {
                if receipt.applied == Some(target_map) || receipt.confirmed == Some(target_map) {
                    self.pending_target = None;
                }
            } else {
                self.pending_target = None;
            }
        }
        if self.last_scope == Some(scope) {
            if receipt.revision < self.last_revision {
                self.retire_live();
                return;
            }
        } else {
            // Output, activation, game binding, or socket connection changed:
            // never carry forward a pending target or prior revision watermark.
            self.pending_target = None;
            self.last_scope = Some(scope);
        }
        self.last_revision = receipt.revision;
        self.live = Some(receipt);
    }

    fn presentation_state(&self) -> ManagedHdrPresentationState {
        if !self.eligible() {
            return ManagedHdrPresentationState::Unavailable;
        }
        let Some(saved) = self.saved else {
            return ManagedHdrPresentationState::Unconfirmed;
        };
        let Some(live) = self.live.filter(|r| r.valid()) else {
            return ManagedHdrPresentationState::Unconfirmed;
        };
        if let Some((pending_scope, target_rev, target_map)) = self.pending_target {
            if live.scope_tuple() != pending_scope || live.revision < target_rev || target_map != saved {
                return ManagedHdrPresentationState::Unconfirmed;
            }
            if live.revision == target_rev && live.applied_matches(saved) {
                return ManagedHdrPresentationState::Applied { mapping: saved, current_frame: true };
            }
            if live.revision == target_rev && live.confirmed_matches(saved) {
                return ManagedHdrPresentationState::Applied { mapping: saved, current_frame: false };
            }
            return ManagedHdrPresentationState::Pending {
                expected: saved,
                target_revision: Some(target_rev),
            };
        }
        if live.selected != saved {
            return ManagedHdrPresentationState::Pending { expected: saved, target_revision: None };
        }
        if live.applied_matches(saved) {
            ManagedHdrPresentationState::Applied { mapping: saved, current_frame: true }
        } else if live.confirmed_matches(saved) {
            ManagedHdrPresentationState::Applied { mapping: saved, current_frame: false }
        } else {
            ManagedHdrPresentationState::Pending {
                expected: saved,
                target_revision: Some(live.revision),
            }
        }
    }
}

#[allow(dead_code)]
fn hdr_mapping_label(id: display_ergonomics::ManagedHdrMappingId) -> &'static str {
    match id {
        display_ergonomics::ManagedHdrMappingId::Stock => t!("Standard"),
        display_ergonomics::ManagedHdrMappingId::SoftHighlights => t!("Soft highlights"),
    }
}

#[allow(dead_code)]
fn hdr_saved_preference_readout(
    reconciler: &HdrMappingReconciler,
    draft_reviewed: Option<display_ergonomics::ManagedHdrMappingId>,
) -> String {
    if reconciler.saved_error {
        return t!("Unavailable").to_owned();
    }
    let Some(saved) = reconciler.saved else {
        return t!("Pending").to_owned();
    };
    let label = hdr_mapping_label(saved);
    if reconciler.save_failed {
        format!("{label} · {}", t!("Could not save display settings."))
    } else if draft_reviewed.is_none() {
        format!("{label} · {}", t!("Preview: not saved yet"))
    } else {
        format!("{label} · {}", t!("Saved"))
    }
}

#[allow(dead_code)]
fn hdr_presentation_readout(state: ManagedHdrPresentationState, has_saved: bool) -> String {
    match state {
        ManagedHdrPresentationState::Unavailable => {
            t!("Preview only: managed HDR tuning and readback are unavailable.").to_owned()
        }
        ManagedHdrPresentationState::Unconfirmed => {
            if has_saved {
                t!("Display readback not confirmed").to_owned()
            } else {
                t!("Not confirmed").to_owned()
            }
        }
        ManagedHdrPresentationState::Pending { .. } => {
            format!("{} · {}", t!("Pending"), t!("Waiting for hardware confirmation"))
        }
        ManagedHdrPresentationState::Applied { mapping, current_frame } => {
            let status = if current_frame {
                t!("Applied to this game")
            } else {
                t!("Last confirmed")
            };
            format!("{} · {status}", hdr_mapping_label(mapping))
        }
    }
}

/// Separate "Saved preference" and "Confirmed on this presentation" rows for
/// the managed Odin internal `DSI-1` `AUTO_SDR` path. Phase 1 only offers Save
/// for reviewed built-in IDs (`Standard` / `Soft highlights`); custom EV vectors
/// stay explicitly preview-only and PQ/external/unknown paths remain no-ops.
#[allow(dead_code)]
fn hdr_managed_rows(
    rows: &mut Vec<Row>,
    section_start: usize,
    shown: HdrDraft,
    reconciler: &HdrMappingReconciler,
    controls_enabled: bool,
    busy: bool,
    mut make_save_action: impl FnMut(display_ergonomics::ManagedHdrMappingId) -> Act,
) {
    if !shown.open || !reconciler.eligible() {
        return;
    }
    if let Some(rel) = rows[section_start..].iter().position(|row| {
        matches!(row, Row::Info { label, .. } if label.as_str() == t!("Output status"))
    }) {
        rows.remove(section_start + rel);
    }
    let draft_reviewed = display_ergonomics::ManagedHdrMappingId::from_steps(shown.steps);
    let mut additions = Vec::with_capacity(4);
    additions.push(Row::Info {
        label: t!("Saved settings").into(),
        value: hdr_saved_preference_readout(reconciler, draft_reviewed),
    });
    additions.push(Row::Info {
        label: t!("Applied color mapping").into(),
        value: hdr_presentation_readout(reconciler.presentation_state(), reconciler.saved.is_some()),
    });
    if draft_reviewed.is_none() {
        additions.push(Row::Info {
            label: t!("Output status").into(),
            value: t!("Preview only. No settings will be written.").into(),
        });
    } else if controls_enabled && !busy && let Some(saved) = reconciler.saved {
        if let Some(reviewed) = draft_reviewed && reviewed != saved {
            additions.push(action_row(
                "disp-hdr-mapping-save",
                icons::CHECK,
                &format!("{} · {}", t!("Save"), hdr_mapping_label(reviewed)),
                make_save_action(reviewed),
            ));
        }
        if saved != display_ergonomics::ManagedHdrMappingId::Stock {
            additions.push(action_row(
                "disp-hdr-mapping-restore-stock",
                icons::RESTORE,
                t!("Reset to default"),
                make_save_action(display_ergonomics::ManagedHdrMappingId::Stock),
            ));
        }
    }
    let insert_at = rows[section_start..]
        .iter()
        .position(|row| matches!(row, Row::Button { key, .. } if key == "disp-hdr-preview-reset"))
        .map_or(rows.len(), |rel| section_start + rel);
    rows.splice(insert_at..insert_at, additions);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod managed_hdr_runtime {
    use super::*;
    use crate::odin_sway::feedback::read_or_select_managed_hdr;
    use display_ergonomics::{
        HdrOutputIdentity, ManagedHdrMappingId, commit_hdr_mapping_preference, read_hdr_mapping_preference,
    };
    use std::time::{Duration, Instant};

    const REFRESH: Duration = Duration::from_millis(550);
    const TTL: Duration = Duration::from_millis(1300);

    #[derive(Clone)]
    struct Slot {
        visit: Visit,
        reconciler: HdrMappingReconciler,
        saved_loaded: bool,
        busy: bool,
        next_poll: Instant,
        last_receipt_at: Option<Instant>,
    }

    fn slot_id(ctx: &egui::Context) -> Id {
        Id::unique(("managed-g22-mapping-v1", ctx.viewport_id()))
    }

    fn schedule_poll(
        f: &Frame,
        ctx: &egui::Context,
        visit: Visit,
        wake: u64,
        capability: ManagedHdrCapability,
    ) {
        let id = slot_id(ctx);
        let now = Instant::now();
        let job = ctx.data_mut(|d| {
            let mut slot = d
                .get_temp::<Slot>(id)
                .filter(|s| s.visit == visit && s.reconciler.wake == wake)
                .unwrap_or_else(|| Slot {
                    visit,
                    reconciler: HdrMappingReconciler::new(
                        HdrOutputIdentity::odin_internal_auto_sdr(),
                        wake,
                        capability,
                    ),
                    saved_loaded: false,
                    busy: false,
                    next_poll: now,
                    last_receipt_at: None,
                });
            slot.reconciler.observe_wake(wake);
            slot.reconciler.observe_capability(capability);
            if slot.last_receipt_at.is_some_and(|at| now.saturating_duration_since(at) >= TTL) {
                slot.reconciler.retire_live();
                slot.last_receipt_at = None;
            }
            if slot.busy || now < slot.next_poll || !slot.reconciler.eligible() {
                d.insert_temp(id, slot);
                return None;
            }
            let need_load = !slot.saved_loaded;
            let edit = if need_load { None } else { slot.reconciler.next_compositor_edit() };
            slot.busy = true;
            slot.next_poll = now + REFRESH;
            let identity = slot.reconciler.identity.clone();
            d.insert_temp(id, slot);
            Some((need_load, identity, edit))
        });
        let Some((need_load, identity, edit)) = job else { return; };
        let ctx = ctx.clone();
        f.app._rt.spawn(async move {
            let loaded = if need_load {
                let id_clone = identity.clone();
                Some(tokio::task::spawn_blocking(move || read_hdr_mapping_preference(&id_clone)).await.ok())
            } else {
                None
            };
            let wire_edit = edit.map(|(base, desired)| (base.to_wire_profile(), desired.wire_id()));
            let raw_receipt = read_or_select_managed_hdr(wake, wire_edit).await;
            let receipt = raw_receipt.and_then(ManagedHdrReceipt::from_scoped);
            let done_at = Instant::now();
            ctx.data_mut(|d| {
                let Some(mut slot) = d.get_temp::<Slot>(id)
                    .filter(|s| s.visit == visit && s.reconciler.wake == wake) else { return; };
                slot.busy = false;
                if let Some(load_result) = loaded {
                    slot.saved_loaded = true;
                    slot.reconciler.load_saved(|_| {
                        load_result.unwrap_or_else(|| Err(std::io::Error::other("HDR preference worker stopped")))
                    });
                }
                if let Some((base, desired)) = edit {
                    slot.reconciler.observe_set_ack(wake, base, desired, receipt);
                } else {
                    slot.reconciler.observe_get(wake, receipt);
                }
                slot.last_receipt_at = slot.reconciler.live.is_some().then_some(done_at);
                d.insert_temp(id, slot);
            });
            ctx.request_repaint();
        });
    }

    fn schedule_save(
        f: &Frame,
        ctx: &egui::Context,
        visit: Visit,
        wake: u64,
        desired: ManagedHdrMappingId,
    ) {
        let id = slot_id(ctx);
        let now = Instant::now();
        let job = ctx.data_mut(|d| {
            let Some(mut slot) = d.get_temp::<Slot>(id)
                .filter(|s| s.visit == visit && s.reconciler.wake == wake) else { return None; };
            if slot.busy || !slot.reconciler.eligible() {
                return None;
            }
            let expected = slot.reconciler.saved?;
            let identity = slot.reconciler.identity.clone();
            slot.busy = true;
            slot.next_poll = now + REFRESH;
            d.insert_temp(id, slot);
            Some((identity, expected))
        });
        let Some((identity, expected)) = job else { return; };
        let ctx = ctx.clone();
        f.app._rt.spawn(async move {
            let id_clone = identity.clone();
            let saved = tokio::task::spawn_blocking(move || {
                commit_hdr_mapping_preference(&id_clone, expected, desired)
            })
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("HDR preference save worker stopped")));
            let mut next_edit = None;
            ctx.data_mut(|d| {
                let Some(mut slot) = d.get_temp::<Slot>(id)
                    .filter(|s| s.visit == visit && s.reconciler.wake == wake) else { return; };
                match saved {
                    Ok(confirmed) => {
                        let _ = slot.reconciler.save_preference(confirmed, |_, _, _| Ok(confirmed));
                        next_edit = slot.reconciler.next_compositor_edit();
                        if next_edit.is_none() {
                            slot.busy = false;
                        }
                    }
                    Err(_) => {
                        slot.busy = false;
                        slot.reconciler.save_failed = true;
                    }
                }
                d.insert_temp(id, slot);
            });
            if let Some((base, target)) = next_edit {
                let ack = read_or_select_managed_hdr(
                    wake,
                    Some((base.to_wire_profile(), target.wire_id())),
                )
                .await
                .and_then(ManagedHdrReceipt::from_scoped);
                let done_at = Instant::now();
                ctx.data_mut(|d| {
                    let Some(mut slot) = d.get_temp::<Slot>(id)
                        .filter(|s| s.visit == visit && s.reconciler.wake == wake) else { return; };
                    slot.busy = false;
                    slot.reconciler.observe_set_ack(wake, base, target, ack);
                    slot.last_receipt_at = slot.reconciler.live.is_some().then_some(done_at);
                    d.insert_temp(id, slot);
                });
            }
            ctx.request_repaint();
        });
    }

    pub(super) fn decorate_rows(
        rows: &mut Vec<Row>,
        section_start: usize,
        bp: &mut BigPicture,
        f: &Frame,
        ctx: &egui::Context,
        visit: Visit,
        wake: u64,
        shown: HdrDraft,
        controls_enabled: bool,
    ) {
        if !shown.open || f.app.demo || f.app.exiting {
            return;
        }
        let feedback = scoped_output_feedback_for_wake(wake);
        let launcher_scope = launcher_output_scope(ctx);
        let existing_live = ctx.data(|d| {
            d.get_temp::<Slot>(slot_id(ctx))
                .filter(|s| s.visit == visit && s.reconciler.wake == wake)
                .and_then(|s| s.last_receipt_at.filter(|at| at.elapsed() < TTL).and(s.reconciler.live))
                .is_some()
        });
        let capability = managed_hdr_capability(feedback, launcher_scope, existing_live);
        if capability != ManagedHdrCapability::OdinInternalAutoSdr {
            return;
        }
        schedule_poll(f, ctx, visit, wake, capability);
        ctx.request_repaint_after(REFRESH);
        let slot = ctx.data_mut(|d| {
            let mut slot = d.get_temp::<Slot>(slot_id(ctx))
                .filter(|s| s.visit == visit && s.reconciler.wake == wake)?;
            if slot.last_receipt_at.is_some_and(|at| at.elapsed() >= TTL) {
                slot.reconciler.retire_live();
                slot.last_receipt_at = None;
                d.insert_temp(slot_id(ctx), slot.clone());
            }
            Some(slot)
        });
        let Some(slot) = slot else { return; };
        let _ = bp;
        hdr_managed_rows(
            rows,
            section_start,
            shown,
            &slot.reconciler,
            controls_enabled,
            slot.busy,
            |desired| {
                act(move |bp, f, ctx| {
                    if scope(bp, f, ctx) != Some(visit)
                        || current_wake_epoch() != wake
                        || !listed_dropdown_root(bp)
                        || settings_dropdown_open(bp)
                        || settings_dropdown_closed_this_frame(bp, ctx)
                        || ctx.current_pass_index() != 0
                        || !display_inputs_admitted(
                            f.app.demo,
                            f.app.exiting,
                            ctx.will_discard(),
                            crate::bigpicture::handoff::focused(ctx),
                        )
                    {
                        return;
                    }
                    let live_feedback = scoped_output_feedback_for_wake(wake);
                    let live_scope = launcher_output_scope(ctx);
                    let has_live = ctx.data(|d| {
                        d.get_temp::<Slot>(slot_id(ctx))
                            .filter(|s| s.visit == visit && s.reconciler.wake == wake)
                            .and_then(|s| s.last_receipt_at.filter(|at| at.elapsed() < TTL).and(s.reconciler.live))
                            .is_some()
                    });
                    if managed_hdr_capability(live_feedback, live_scope, has_live)
                        != ManagedHdrCapability::OdinInternalAutoSdr
                    {
                        return;
                    }
                    schedule_save(f, ctx, visit, wake, desired);
                    ctx.request_repaint();
                })
            },
        );
    }
}

fn hdr_rows(rows: &mut Vec<Row>, shown: HdrDraft, controls_enabled: bool) {
    rows.push(toggle_enabled(HDR_DISCLOSURE, t!("Advanced HDR tuning preview"),
        t!("Preview only. Display settings and the original color table are unchanged."),
        shown.open, controls_enabled,
        act(move |bp, f, ctx| hdr_change(bp,f,ctx,shown,HdrAction::Toggle))));
    if !shown.open { return; }
    let is_standard = shown.steps == HDR_STD;
    let is_soft = shown.steps == HDR_SOFT;
    let value = if is_standard { t!("Standard") } else if is_soft { t!("Soft highlights") } else { t!("Custom") };
    rows.push(choice("disp-hdr-preview-preset", t!("HDR preview preset"), "", value.into(),
        !controls_enabled || is_standard, !controls_enabled || is_soft,
        StepAct { menu: None, run: Box::new(move |bp, f, ctx, change| {
            let i = match change {
                ChoiceChange::Step(n) if n < 0 => 0,
                ChoiceChange::Step(n) if n > 0 => if is_soft && n > 1 {0} else {1},
                ChoiceChange::Pick(i @ 0..=1) => i,
                _ => return,
            };
            hdr_change(bp,f,ctx,shown,HdrAction::Preset(i));
        }) }));
    for (index,(key,title)) in [
        ("disp-hdr-preview-ev", t!("Exposure (EV)")),
        ("disp-hdr-preview-mid", t!("Midtones")),
        ("disp-hdr-preview-sat", t!("Saturation")),
        ("disp-hdr-preview-shoulder", t!("Highlight shoulder")),
    ].into_iter().enumerate() {
        let v = shown.steps[index];
        let count = HDR_COUNTS[index];
        let label = match index {
            0 => format!("{:+.2} EV", v as f64/4. - 2.),
            1 => format!("{:.2}×", 0.5 + v as f64/4.),
            2 => format!("{}%", v*25),
            _ => format!("{}%", v*5),
        };
        let note = if index == 3 { t!("Compresses near-gamut highlights; neutral white is unchanged.") } else { "" };
        rows.push(choice(key, title, note, label, !controls_enabled || v == 0,
            !controls_enabled || v + 1 == count, StepAct { menu: None, run: Box::new(move |bp,f,ctx,change| {
                if change == ChoiceChange::Step(0) { return; }
                let next = change.index(count, v);
                hdr_change(bp, f, ctx, shown, HdrAction::Parameter(index,next));
            }) }));
    }

    let Some(model) = hdr_math::Tuning::from_steps(shown.steps) else { return; };
    rows.push(hdr_bar(t!("Reference mapping"), t!("Standard native G22 model"), hdr_math::Tuning::NEUTRAL));
    rows.push(hdr_bar(t!("Adjusted mapping"), t!("Modeled RGB swatches, not a display measurement"), model));
    rows.push(Row::Info { label: t!("Output status").into(),
        value: t!("Preview only: managed HDR tuning and readback are unavailable.").into() });
    rows.push(action_row("disp-hdr-preview-reset", icons::RESTORE, t!("Reset HDR preview to standard"),
        act(move |bp,f,ctx| hdr_change(bp,f,ctx,shown,HdrAction::Reset))));
}

#[cfg(test)]
mod hdr_preview_tests {
    use super::*;
    fn visit() -> Visit {
        Visit { owner: Default::default(), launch: 3, connection: None, epochs: (1,2),
            page: 4, page_since: 5, viewport: egui::ViewportId::ROOT }
    }
    #[test]
    fn display_hdr_rows_render_real_mapped_swatches_without_an_apply_action() {
        let closed = HdrDraft::initial(visit(), 8);
        let draw = |d| { let mut r = Vec::new(); hdr_rows(&mut r, d, true); r };
        let closed_rows = draw(closed);
        assert!(matches!(&closed_rows[..], [Row::Toggle {key, on:false, ..}] if key == HDR_DISCLOSURE));
        let opened = closed.next(HdrAction::Toggle).unwrap();
        let manual = opened.next(HdrAction::Parameter(2,0)).unwrap();
        for d in [opened, manual, manual.next(HdrAction::Reset).unwrap()] {
            let rows = draw(d);
            assert_eq!(rows.iter().filter(|r| matches!(r, Row::Choice {..})).count(), 5);
            let actions: Vec<_> = rows.iter().filter_map(|r| match r {
                Row::Button {key,..} => Some(key.as_str()), _ => None,
            }).collect();
            assert_eq!(actions, vec!["disp-hdr-preview-reset"]);
            let bands: Vec<_> = rows.iter().filter_map(|r| match r {
                Row::StorageBar {segments,..} => Some(segments), _ => None,
            }).collect();
            assert_eq!(bands.len(), 2);
            assert_eq!(bands[0].len(), HDR_KNOTS.len());
            assert_eq!(bands[1].len(), HDR_KNOTS.len());
            assert_eq!(bands[0] == bands[1], d.steps == HDR_STD);
            let t = hdr_math::Tuning::from_steps(d.steps).unwrap();
            for ((fraction,actual),knot) in bands[1].iter().zip(HDR_KNOTS) {
                let [r,g,b] = t.swatch(knot);
                assert_eq!(*fraction, 1.0 / HDR_KNOTS.len() as f32);
                assert_eq!(*actual, Color32::from_rgb(r,g,b));
            }
        }
    }

    #[test]
    fn hdr_preview_edits_reset_and_discard_match_the_original_swatches() {
        let closed = HdrDraft::initial(visit(), 8);
        assert!(closed.next(HdrAction::Preset(1)).is_none());
        let standard = closed.next(HdrAction::Toggle).unwrap();
        let soft = standard.next(HdrAction::Preset(1)).unwrap();
        assert_eq!(hdr_math::Tuning::from_steps(soft.steps), Some(hdr_math::Tuning::SOFT));
        for (i, v) in [(0,12), (1,5), (2,0), (3,19)] {
            let n = standard.next(HdrAction::Parameter(i,v)).unwrap();
            let changed = hdr_math::Tuning::from_steps(n.steps).unwrap();
            assert!(HDR_KNOTS.iter().any(|&k| changed.swatch(k) != hdr_math::Tuning::NEUTRAL.swatch(k)));
            let reset = n.next(HdrAction::Reset).unwrap();
            assert_eq!(reset.steps, HDR_STD);
            assert_ne!(reset.revision, standard.revision);
            assert_eq!(reset.next(HdrAction::Toggle).unwrap().open, false);
        }
        assert_eq!(soft.next(HdrAction::Toggle).unwrap().steps, HDR_STD);
        assert!(soft.next(HdrAction::Parameter(4, 0)).is_none());
        assert!(soft.next(HdrAction::Parameter(3, 21)).is_none());
        assert!(soft.next(HdrAction::Preset(2)).is_none());
        assert!(HdrDraft {revision:u64::MAX, ..soft}.next(HdrAction::Reset).is_none());
    }

    #[test]
    fn hdr_preview_drafts_do_not_cross_visits_or_wakes() {
        let a = HdrDraft::initial(visit(), 22).next(HdrAction::Toggle).unwrap()
            .next(HdrAction::Preset(1)).unwrap().next(HdrAction::Parameter(0, 12)).unwrap();
        for (next, wake) in [
            (Visit {page:99,..a.visit}, 22), (Visit {page_since:99,..a.visit}, 22),
            (Visit {launch:99,..a.visit}, 22), (Visit {epochs:(99,99),..a.visit}, 22),
            (Visit {connection:Some(99),..a.visit}, 22), (a.visit, 23),
        ] {
            let mut bp = BigPicture::default();
            bp.settings.hdr_preview_draft = Some(a);
            assert_eq!(hdr_draft(&mut bp.settings, a.visit, a.wake), a);
            let changed = hdr_draft(&mut bp.settings, next, wake);
            assert!(!changed.open);
            assert_eq!(changed.steps, HDR_STD);
            let returned = hdr_draft(&mut bp.settings, a.visit, 22);
            assert!(!returned.open);
            assert_eq!(returned.steps, HDR_STD);
            assert_ne!(returned.generation, a.generation);
            assert!(!apply_hdr_preview(&mut bp, a, HdrAction::Reset));
        }
    }

    #[test]
    fn hdr_preview_back_section_roundtrip_discards_custom() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp.open_settings_at(DISPLAY, 1.0);
        bp.settings.root_rendered = true;
        let fixed = Visit { page: bp.page_focus_epoch, page_since: bp.page_since.to_bits(), ..visit() };
        let wake = current_wake_epoch();
        let opener = Id::unique(("bp-set-row", DISPLAY, HDR_DISCLOSURE));
        let custom_row = Id::unique(("bp-set-row", DISPLAY, "disp-hdr-preview-ev"));
        // Non-default in-memory SDR settings are independent of the preview.
        bp.settings.color_engine.settings.apply_preset(color_pass::ColorPreset::Custom);
        bp.settings.color_engine.settings.vibrancy = 1.2;
        bp.settings.color_engine.settings.temperature_k = 5700;
        let sdr = bp.settings.color_engine.settings;
        let confirmed = bp.settings.color_edit_witness();

        // Exercise the real local sink, all three actions and actual Back owner.
        let open_custom = |bp: &mut BigPicture| {
            let closed = hdr_draft(&mut bp.settings, fixed, wake);
            assert!(!closed.open);
            assert_eq!(closed.steps, HDR_STD);
            let mut rows = Vec::new();
            hdr_rows(&mut rows, closed, true);
            assert!(matches!(&rows[..], [Row::Toggle {key, on:false, ..}] if key == HDR_DISCLOSURE));
            assert!(apply_hdr_preview(bp, closed, HdrAction::Toggle));
            let opened = hdr_draft(&mut bp.settings, fixed, wake);
            assert!(apply_hdr_preview(bp, opened, HdrAction::Preset(1)));
            let soft = hdr_draft(&mut bp.settings, fixed, wake);
            assert_eq!(soft.steps, HDR_SOFT);
            assert!(apply_hdr_preview(bp, soft, HdrAction::Parameter(0, 12)));
            let custom = hdr_draft(&mut bp.settings, fixed, wake);
            assert!(custom.open && custom.steps != HDR_STD && custom.steps != HDR_SOFT);
            bp.focus.current = Some(custom_row);
            bp.settings.last_focus = Some(custom_row);
            custom
        };
        let prior = open_custom(&mut bp);
        bp.settings.pending_step = Some((custom_row, 1));
        assert!(consume_active_settings_back(&mut bp));
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.settings.section, DISPLAY);
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.settings.last_focus, Some(opener));
        assert!(bp.settings.pending_step.is_none());
        assert!(bp.settings.hdr_preview_draft.is_none());

        let closed = hdr_draft(&mut bp.settings, fixed, wake);
        assert!(!apply_hdr_preview(&mut bp, prior, HdrAction::Reset));
        assert!(!closed.open && closed.steps == HDR_STD);
        let second = open_custom(&mut bp);
        // This is the actual rail's section-change boundary (the rail calls
        // reset_themes_navigation on every focused section transition).
        for section in [INTERFACE, DISPLAY] {
            bp.settings.section = section;
            bp.settings.reset_themes_navigation();
        }
        assert_eq!(bp.page_focus_epoch, fixed.page);
        assert_eq!(bp.page_since.to_bits(), fixed.page_since);
        assert_eq!(current_wake_epoch(), wake);
        assert!(bp.settings.hdr_preview_draft.is_none());
        let returned = hdr_draft(&mut bp.settings, fixed, wake);
        assert!(!returned.open && returned.steps == HDR_STD);
        assert!(!apply_hdr_preview(&mut bp, second, HdrAction::Reset));
        assert!(!apply_hdr_preview(&mut bp, closed, HdrAction::Toggle));

        // The closed return is the real entry row; selecting it alone can
        // reopen Standard. It does not alter the confirmed CAS/write receipt.
        assert!(apply_hdr_preview(&mut bp, returned, HdrAction::Toggle));
        let reopened = hdr_draft(&mut bp.settings, fixed, wake);
        assert_eq!(reopened.steps, HDR_STD);
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.settings.color_engine.settings, sdr);
        let after = bp.settings.color_edit_witness();
        assert_eq!(after, confirmed);
        assert_eq!(after.revision() - confirmed.revision(), 0, "zero confirmed color writes");
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn sample_witness() -> Witness {
        Witness { prefs: SettingsState::default().color_edit_witness(),
            feedback: RuntimeOutputFeedback { managed: true, hdr: Some(false), direct_scanout: Some(false),
                mapping: color_pass::OutputColorMapping::Legacy },
            wake: 7, output_identity: Some((12, 3)), editable: true }
    }
    fn screen_targets() -> [Rect; 5] {
        std::array::from_fn(|i| Rect::from_min_size(pos2(10.0, 10.0+50.0*i as f32), vec2(160.0, 40.0)))
    }
    fn shot(frame: u64, witness: Witness) -> Presentation {
        Presentation { frame, witness, targets: screen_targets(), visible: [true; 5],
            geometry: Geometry { area: Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 600.0)),
                pixels_per_point: 1.0, unit: 1.0, text_scale: 1.0,
                cards: screen_targets(), targets: screen_targets() },
            focus: Some(Control::Vibrance), active: true }
    }
    fn idle() -> PointerInput {
        PointerInput { down: false, pressed: false, released: false, position: None }
    }

    #[test]
    fn w52_color_editor_never_reuses_a_pressed_track_across_hdr_unknown_or_wake() {
        let editable = sample_witness();
        let target = screen_targets()[0].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let hold = PointerInput { pressed: false, ..press };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        assert!(!editable.feedback.hdr_protected(false, false));
        for changed in [
            Witness { feedback: RuntimeOutputFeedback { hdr: Some(true), ..editable.feedback }, editable: false, ..editable },
            // SDR signaling alone must not authorize edits during an applied HDR or unconfirmed mapping.
            Witness { feedback: RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::Auto, ..editable.feedback }, editable: false, ..editable },
            Witness { feedback: RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::Unconfirmed, ..editable.feedback }, editable: false, ..editable },
            Witness { feedback: RuntimeOutputFeedback { hdr: None, ..editable.feedback }, editable: false, ..editable },
            Witness { editable: false, ..editable }, // independent Auto-HDR/guard
            Witness { wake: 8, ..editable },
        ] {
            if changed.feedback != editable.feedback {
                assert!(changed.feedback.hdr_protected(false, false));
            }
            let mut gate = InputGate::default();
            assert!(!gate.begin(shot(1, editable), idle()));
            gate.finish(shot(1, editable));
            assert!(gate.begin(shot(2, editable), press));
            assert_eq!(gate.pointer(shot(2, editable), true, press, Some(Control::Vibrance)), None);
            gate.finish(shot(2, editable));
            assert!(!gate.begin(shot(3, changed), hold));
            gate.finish(shot(3, changed));
            assert!(!gate.begin(shot(4, editable), hold));
            gate.finish(shot(4, editable));
            assert!(!gate.begin(shot(5, editable), release));
            assert_eq!(gate.pointer(shot(5, editable), false, release, None), None);
            gate.finish(shot(5, editable));
            let _ = gate.begin(shot(6, editable), idle());
            gate.finish(shot(6, editable));
            assert!(gate.begin(shot(7, editable), press));
            assert_eq!(gate.pointer(shot(7, editable), true, press, Some(Control::Vibrance)), None);
            gate.finish(shot(7, editable));
            assert!(gate.begin(shot(8, editable), release));
            assert_eq!(gate.pointer(shot(8, editable), true, release, None), Some((Control::Vibrance, 0.5)));
            assert_eq!(gate.pointer(shot(8, editable), true, release, None), None);
        }
        // A locked presentation cannot seize preset/reset/rail contacts.
        let locked = Witness { editable: false, ..editable };
        for control in [Control::Preset, Control::Reset, Control::Vibrance, Control::Temperature] {
            let mut g = InputGate::default();
            g.begin(shot(10, locked), idle()); g.finish(shot(10, locked));
            let at = screen_targets()[control.index()].center();
            let p = PointerInput { position: Some(at), ..press };
            assert!(g.begin(shot(11, locked), p));
            assert!(g.pointer(shot(11, locked), true, p, Some(control)).is_none());
            assert!(g.contact.is_none());
        }
    }

    #[test]
    fn w52_color_editor_stale_same_sdr_output_or_preset_cannot_complete_old_press() {
        let old = sample_witness();
        assert!(stable_output_identity(old.feedback, 7, 7, Some((12, 3)), Some((12, 3))));
        assert!(!stable_output_identity(old.feedback, 7, 7, Some((12, 3)), Some((13, 3))));
        assert!(!stable_output_identity(old.feedback, 7, 7, Some((12, 3)), None));
        assert!(!stable_output_identity(old.feedback, 7, 8, Some((12, 3)), Some((12, 3))));
        assert!(stable_output_identity(RuntimeOutputFeedback::default(), 7, 7, None, None));

        let target = screen_targets()[0].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let hold = PointerInput { pressed: false, ..press };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        let mut changed_preset = old;
        let preset = if old.prefs.settings.preset == color_pass::ColorPreset::Srgb {
            color_pass::ColorPreset::Native
        } else { color_pass::ColorPreset::Srgb };
        changed_preset.prefs.settings.apply_preset(preset);
        for changed in [
            shot(3, Witness { output_identity: Some((13, 3)), ..old }),
            shot(3, Witness { output_identity: Some((12, 4)), ..old }),
            shot(3, changed_preset),
            // Old track happens to have the same rectangle after a DPI change.
            Presentation { geometry: Geometry { pixels_per_point: 1.42, ..shot(3, old).geometry }, ..shot(3, old) },
            shot(3, Witness { output_identity: None, editable: false, ..old }),
            // Clipping changes even if the old track geometry remains.
            Presentation { visible: [false, true, true, true, true], ..shot(3, old) },
            Presentation { active: false, ..shot(3, old) },
        ] {
            let mut g = InputGate::default();
            g.begin(shot(1, old), idle()); g.finish(shot(1, old));
            assert!(g.begin(shot(2, old), press));
            assert!(g.pointer(shot(2, old), true, press, Some(Control::Vibrance)).is_none());
            g.finish(shot(2, old));
            assert!(!g.begin(changed, hold)); g.finish(changed);
            // A→B→A cannot re-arm a finger that never went neutral.
            assert!(!g.begin(shot(4, old), hold)); g.finish(shot(4, old));
            assert!(!g.begin(shot(5, old), release));
            assert!(g.pointer(shot(5, old), false, release, None).is_none());
            g.finish(shot(5, old));
            g.begin(shot(6, old), idle()); g.finish(shot(6, old));
            assert!(g.begin(shot(7, old), press));
            g.pointer(shot(7, old), true, press, Some(Control::Vibrance));
            g.finish(shot(7, old));
            assert!(g.begin(shot(8, old), release));
            assert_eq!(g.pointer(shot(8, old), true, release, None), Some((Control::Vibrance, 0.5)));
        }
    }

    #[test]
    fn w52_color_editor_close_reopen_drops_unconfirmed_contact_and_retains_actual_preset() {
        let old = sample_witness();
        let target = screen_targets()[Control::Preset.index()].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        let mut gate = InputGate::default();
        gate.begin(shot(1, old), idle()); gate.finish(shot(1, old));
        assert!(gate.begin(shot(2, old), press));
        assert!(gate.pointer(shot(2, old), true, press, Some(Control::Preset)).is_none());
        // Same route close/reopen creates a new gate. Neither rolling back
        // the old preview nor committing its unconfirmed touch is allowed.
        let mut fresh = old;
        let preset = if old.prefs.settings.preset == color_pass::ColorPreset::Srgb {
            color_pass::ColorPreset::Native
        } else { color_pass::ColorPreset::Srgb };
        fresh.prefs.settings.apply_preset(preset);
        let mut confirmed = fresh.prefs.settings;
        let mut reopened = InputGate::default();
        assert!(!reopened.begin(shot(3, fresh), release));
        assert!(reopened.pointer(shot(3, fresh), false, release, None).is_none());
        edit(&mut confirmed, Intent::Back);
        assert_eq!(confirmed, fresh.prefs.settings);
        assert_eq!(confirmed.preset, preset);
        reopened.finish(shot(3, fresh));
        reopened.begin(shot(4, fresh), idle()); reopened.finish(shot(4, fresh));
        assert!(reopened.begin(shot(5, fresh), press));
        assert!(reopened.pointer(shot(5, fresh), true, press, Some(Control::Preset)).is_none());
        reopened.finish(shot(5, fresh));
        assert!(reopened.begin(shot(6, fresh), release));
        assert_eq!(reopened.pointer(shot(6, fresh), true, release, None), Some((Control::Preset, 0.5)));
    }

    #[test]
    fn w52_color_editor_presets_and_real_rails_preserve_custom_and_back_never_reverts_confirmed() {
        use color_pass::ColorPreset;
        let mut confirmed = color_pass::DisplayColorSettings::default();
        edit(&mut confirmed, Intent::Pick(Control::Vibrance, DISPLAY_VIBRANCY_STEPS.len()-1));
        edit(&mut confirmed, Intent::Pick(Control::Temperature, 2));
        let custom = confirmed;
        assert_eq!(custom.preset, ColorPreset::Custom);
        assert_eq!(custom.vibrancy, *DISPLAY_VIBRANCY_STEPS.last().unwrap());
        assert_eq!(custom.temperature_k, color_pass::DISPLAY_TEMP_STEPS_K[2]);
        let i = ColorPreset::ALL.iter().position(|&p| p == ColorPreset::Srgb).unwrap();
        edit(&mut confirmed, Intent::Pick(Control::Preset, i));
        assert_eq!(confirmed.preset, ColorPreset::Srgb);
        let i = ColorPreset::ALL.iter().position(|&p| p == ColorPreset::Custom).unwrap();
        edit(&mut confirmed, Intent::Pick(Control::Preset, i));
        assert_eq!(confirmed.for_controls().vibrancy, custom.vibrancy);
        assert_eq!(confirmed.temperature_k, custom.temperature_k);
        let saved = confirmed;
        edit(&mut confirmed, Intent::Back);
        assert_eq!(confirmed, saved);
        edit(&mut confirmed, Intent::Reset);
        assert_eq!(confirmed, color_pass::DisplayColorSettings::default());
    }

    #[test]
    fn w52_color_editor_long_captions_pair_or_stack_without_inverted_tracks() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let labels = [("Очень длинная подпись яркости и насыщенности", "1.25×".into()),
            ("Настройка цветовой температуры дисплея", "9300K".into()),
            ("Ajustar una configuración de gama de colores muy larga", "‹ sRGB ›".into()),
            ("Réinitialiser les couleurs de cet écran aux valeurs par défaut", String::new()),
            ("Back", String::new())];
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for unit in [1.0, 1.15, 1.42, 1.5] {
                for width in [320.0, 620.0, 1040.0, 1920.0] {
                    let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 900.0));
                    let laid = layout(ui.painter(), area, unit, &w::font(25.0*unit), &labels,
                        Some("Le réglage des couleurs est suspendu; la sortie réelle n'est pas confirmée."));
                    for i in 0..5 {
                        assert!(laid.cards[i].is_positive() && laid.cards[i].contains_rect(laid.targets[i]));
                        assert!(laid.targets[i].is_positive() && laid.cards[i].contains_rect(laid.labels[i]));
                        assert!(laid.cards[i].left() >= area.left() && laid.cards[i].right() <= area.right());
                        if i < 3 {
                            assert!(laid.values[i].is_positive() && laid.cards[i].contains_rect(laid.values[i]));
                            assert!(!laid.labels[i].intersect(laid.values[i]).is_positive());
                            if i < 2 {
                                assert!(laid.targets[i].top() >= laid.labels[i].bottom());
                                assert!(laid.targets[i].top() >= laid.values[i].bottom());
                            }
                        } else {
                            assert!(!laid.values[i].is_positive());
                        }
                        for j in (i+1)..5 { assert!(!laid.cards[i].intersect(laid.cards[j]).is_positive()); }
                    }
                    assert!(laid.reason.is_positive() && laid.cards[0].top() >= laid.reason.bottom());
                    assert!(laid.total >= laid.cards[4].bottom() - area.top());
                    if width >= 1040.0 { assert_eq!(laid.cards[0].top(), laid.cards[1].top()); }
                    if width == 320.0 {
                        assert!(laid.cards[1].top() > laid.cards[0].bottom());
                        assert!(laid.values[1].top() > laid.labels[1].bottom());
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_color_editor_short_view_reflow_reveals_same_back_without_eating_manual_scroll() {
        use crate::bigpicture::focus::Scroller;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let captions = [("Развернутое описание насыщенности цветов дисплея", "1.25×".into()),
            ("Настройка цветовой температуры дисплея", "9300K".into()),
            ("Réglage de la gamme des couleurs de l’écran", "‹ sRGB ›".into()),
            ("Restaurar los colores predeterminados de la pantalla", String::new()),
            ("Volver", String::new())];
        let readout = "HDR signal: unknown\nLa sortie réelle n'est pas confirmée. L'ajustement des couleurs de cet écran est suspendu.";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let geo = |area: Rect, ppp, unit, text_scale: f32| {
                let font = w::font(18.0 * unit * text_scale);
                let laid = layout(ui.painter(), area, unit, &font, &captions, Some(readout));
                (Geometry { area, pixels_per_point: ppp, unit, text_scale,
                    cards: laid.cards, targets: laid.targets }, laid)
            };
            let old_area = Rect::from_min_size(pos2(25.0, 16.0), vec2(1040.0, 640.0));
            let (old, old_layout) = geo(old_area, 1.0, 1.0, 1.0);
            let old_back = old.cards[Control::Back.index()];
            let mut old_sc = Scroller::default();
            old_sc.reveal(old_back.top() - old_area.top(), old_back.bottom() - old_area.top(), old_area.height(), 12.0);
            old_sc.clamp(old_layout.total, old_area.height());
            for (ppp, unit) in [(1.42, 1.0), (1.0, 1.42), (1.0, 1.5)] {
                for text_scale in [1.0, 1.25, 1.5] {
                    for width in [320.0, 620.0, 1040.0] {
                        let area = Rect::from_min_size(pos2(25.0, 16.0), vec2(width, 240.0));
                        let (new, laid) = geo(area, ppp, unit, text_scale);
                        assert!(!laid.reason.intersect(laid.cards[0]).is_positive());
                        assert_eq!(new.reflow_anchor(Some(old), Some(Control::Back), true), None);
                        assert_eq!(new.reflow_anchor(Some(new), Some(Control::Back), false), None);
                        assert_eq!(new.reflow_anchor(Some(old), None, false), None);
                        for control in [Control::Temperature, Control::Preset, Control::Back] {
                            let card = new.reflow_anchor(Some(old), Some(control), false).unwrap();
                            assert_eq!(card, new.cards[control.index()]);
                            let mut sc = Scroller::default();
                            sc.pos = old_sc.target;
                            sc.target = old_sc.target;
                            sc.reveal(card.top() - area.top(), card.bottom() - area.top(), area.height(), 12.0 * unit);
                            sc.clamp(laid.total, area.height());
                            let shown = card.translate(vec2(0.0, -sc.target));
                            if control == Control::Back || card.height() <= area.height() {
                                assert!(area.expand(0.01).contains_rect(shown));
                            } else {
                                // A maximally wrapped tall card is readable by scrolling;
                                // it is not converted into an actionable clipped card.
                                assert!(!area.contains_rect(shown));
                                assert!((shown.top() - area.top()).abs() < 0.01);
                            }
                        }
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w53_color_editor_focus_recovery_respects_open_unfocus_hdr_lock_and_reopen() {
        let overview_entry = Id::unique(("bp-set-row", DISPLAY, DISPLAY_COLOR_DISCLOSURE));
        assert_eq!(recovery_focus(None, true), Control::Vibrance);
        assert_eq!(recovery_focus(Some(overview_entry), true), Control::Vibrance);
        for control in Control::ALL {
            assert_eq!(recovery_focus(Some(control.id()), true), control);
            assert_eq!(recovery_focus(Some(control.id()), false), Control::Back);
        }
        assert_eq!(recovery_focus(None, false), Control::Back);
        assert_eq!(recovery_focus(Some(overview_entry), false), Control::Back);
    }

    #[test]
    fn w53_color_editor_unfocus_and_scale_change_require_fresh_neutral_frame() {
        let editable = sample_witness();
        let target = screen_targets()[Control::Temperature.index()].center();
        let press = PointerInput { down: true, pressed: true, released: false, position: Some(target) };
        let hold = PointerInput { pressed: false, ..press };
        let release = PointerInput { down: false, pressed: false, released: true, ..press };
        let base = shot(3, editable);
        for disrupted in [
            Presentation { active: false, ..base },
            Presentation { geometry: Geometry { unit: 1.42, ..base.geometry }, ..base },
            Presentation { geometry: Geometry { text_scale: 1.25, ..base.geometry }, ..base },
        ] {
            let mut gate = InputGate::default();
            assert!(!gate.begin(shot(1, editable), idle()));
            gate.finish(shot(1, editable));
            assert!(gate.begin(shot(2, editable), press));
            assert_eq!(gate.pointer(shot(2, editable), true, press, Some(Control::Temperature)), None);
            gate.finish(shot(2, editable));
            assert!(!gate.begin(disrupted, hold));
            gate.finish(disrupted);
            // Returning to the original presentation while still holding cannot commit.
            assert!(!gate.begin(shot(4, editable), hold));
            gate.finish(shot(4, editable));
            assert!(!gate.begin(shot(5, editable), release));
            assert_eq!(gate.pointer(shot(5, editable), false, release, None), None);
            gate.finish(shot(5, editable));
            // A neutral frame re-arms the gate for a fresh press+release.
            let _ = gate.begin(shot(6, editable), idle());
            gate.finish(shot(6, editable));
            assert!(gate.begin(shot(7, editable), press));
            assert_eq!(gate.pointer(shot(7, editable), true, press, Some(Control::Temperature)), None);
            gate.finish(shot(7, editable));
            assert!(gate.begin(shot(8, editable), release));
            assert_eq!(gate.pointer(shot(8, editable), true, release, None), Some((Control::Temperature, 0.5)));
        }
    }

    #[test]
    fn w53_color_editor_rail_drag_previews_live_clamps_overshoot_and_discards_on_cancel_or_hdr() {
        use std::cell::Cell;
        COLOR_PREFERENCE_RECEIPT.set(None);
        COLOR_READ_RETRY_AT.set(None);
        let mut settings = SettingsState::default();
        let appearance = accessibility::AccessibilityConfig {
            colorblind_mode: accessibility::ColorblindFilterMode::Tritanopia,
            colorblind_strength: 0.65,
            ..Default::default()
        };
        for unit in [1.0, 1.5] {
            for control in [Control::Vibrance, Control::Temperature] {
                COLOR_PREFERENCE_RECEIPT.set(None);
                settings.color_engine.settings = color_pass::DisplayColorSettings::default();
                let mut witness = sample_witness();
                witness.prefs = settings.color_edit_witness();
                let original = witness.prefs.settings;
                let engine = settings.color_engine;
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 600.0));
                let chart = Rect::from_min_size(pos2(200.0, 300.0), vec2(360.0, 150.0));
                let i = control.index();
                let mut base = shot(1, witness);
                base.geometry.unit = unit;
                base.targets = screen_targets().map(|r| Rect::from_min_size(
                    pos2(r.left() * unit, r.top() * unit), r.size() * unit));
                base.geometry.targets = base.targets;
                base.geometry.cards = base.targets.map(|target| target.expand2(vec2(0.0, 12.0 * unit)));
                let target = base.targets[i];
                let (left, right, _) = rail_segment(target, unit);
                let down = PointerInput { down: true, pressed: true, released: false,
                    position: Some(target.center()) };
                let held = |p| PointerInput { pressed: false, position: Some(p), ..down };
                let release = PointerInput { down: false, released: true, ..held(right + vec2(40.0, 0.0)) };

                let mut frame = |gate: &mut InputGate, shown: Presentation, pointer, hit| {
                    let mut release = None;
                    let mut visual = original;
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let ready = gate.begin(shown, pointer);
                        release = gate.pointer(shown, ready, pointer, hit);
                        visual = preview_settings(original, gate.preview(shown, pointer));
                        gate.finish(shown);
                        paint_chart(ui, chart, &chart_params(engine, visual, &appearance), shown.witness.editable);
                        paint_rail(ui.painter(), control, target, unit, visual, shown.witness.editable);
                    });
                    textures.finish(&mut output);
                    let thumb = output.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Circle(circle) => Some(circle.center),
                        _ => None,
                    }).expect("real painted rail thumb");
                    let swatches = output.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Rect(rect)
                            if chart.contains_rect(rect.rect) && rect.rect != chart
                                && rect.fill != Color32::TRANSPARENT => Some(rect.fill),
                        _ => None,
                    }).collect::<Vec<_>>();
                    (release, visual, thumb, swatches)
                };
                let show = |frame| Presentation { frame, ..base };
                let mut gate = InputGate::default();
                frame(&mut gate, show(1), idle(), None);
                assert!(frame(&mut gate, show(2), down, Some(control)).0.is_none());
                let a = frame(&mut gate, show(3),
                    held(pos2(left.x - 40.0, target.top() - 1.0)), None);
                let b = frame(&mut gate, show(4), held(right + vec2(40.0, 0.0)), None);
                assert!(a.0.is_none() && b.0.is_none());
                assert_eq!((a.2, b.2), (left, right));
                assert_ne!(caption(control, a.1.for_controls()).1, caption(control, b.1.for_controls()).1);
                assert!(!a.3.is_empty() && !b.3.is_empty());
                assert_ne!(a.3, b.3, "live swatches respond to the rail");
                let filtered = chart_params(engine, b.1, &appearance);
                assert_eq!(filtered.colorblind_mode, appearance.colorblind_mode);
                assert_eq!(filtered.colorblind_strength, appearance.colorblind_strength);
                assert!(!filtered.night_mode_enabled);
                assert_ne!(color_pass::compute_ctm_3x3(&filtered), color_pass::compute_ctm_3x3(
                    &chart_params(engine, b.1, &accessibility::AccessibilityConfig::default())));
                assert_eq!(settings.color_edit_witness(), witness.prefs, "preview has no write");

                let (picked, ratio) = frame(&mut gate, show(5), release, None).0.unwrap();
                assert_eq!((picked, ratio), (control, 1.0));
                assert!(gate.preview(show(5), release).is_none());
                let writes = Cell::new(0);
                assert!(commit_confirmed_color(&mut settings, &ctx, witness.prefs,
                    |colors| edit(colors, rail_pick(picked, ratio, original)),
                    |_, desired| { writes.set(writes.get() + 1); Ok(*desired) }).unwrap());
                assert_eq!(writes.get(), 1);
                assert_eq!(settings.color_edit_witness().settings, b.1);
                assert!(frame(&mut gate, show(6), release, None).0.is_none());

                for (broken, move_at) in [
                    (show(3), held(pos2(target.center().x, base.geometry.cards[i].bottom() + 1.0))),
                    (Presentation { witness: Witness { wake: 8, ..witness }, ..show(3) }, held(right)),
                    (Presentation { witness: Witness { feedback: RuntimeOutputFeedback {
                        hdr: Some(true), ..witness.feedback }, editable: false, ..witness }, ..show(3) }, held(right)),
                    (Presentation { active: false, ..show(3) }, held(right)),
                    (Presentation { geometry: Geometry { unit: unit + 0.1, ..base.geometry }, ..show(3) }, held(right)),
                ] {
                    let mut gate = InputGate::default();
                    frame(&mut gate, show(1), idle(), None);
                    frame(&mut gate, show(2), down, Some(control));
                    let canceled = frame(&mut gate, broken, move_at, None);
                    assert!(canceled.0.is_none() && gate.contact.is_none());
                    assert_eq!(canceled.1, original);
                    assert!(frame(&mut gate, show(4), release, None).0.is_none());
                    assert_eq!(writes.get(), 1, "cancel cannot reach the CAS writer");
                }

                // Back/reopen uses the same real editor retirement and a
                // fresh gate, not a transactional rollback of a saved value.
                let mut bp = BigPicture::default();
                let visit = Visit { owner: Default::default(), launch: 3, connection: None,
                    epochs: (1, 2), page: 4, page_since: 5, viewport: egui::ViewportId::ROOT };
                gate = InputGate::default();
                frame(&mut gate, show(1), idle(), None);
                frame(&mut gate, show(2), down, Some(control));
                assert!(gate.contact.is_some());
                let id = editor_id(&ctx);
                ctx.data_mut(|d| d.insert_temp(id, Editor { visit, gate, layout_geometry: None }));
                close(&mut bp, &ctx);
                assert!(ctx.data(|d| d.get_temp::<Editor>(id)).is_none());
                let mut reopened = InputGate::default();
                assert!(frame(&mut reopened, show(3), release, None).0.is_none());
                assert_eq!(writes.get(), 1);
            }
        }
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn w53_hdr_preview_preset_and_reset_consistency_across_reopen() {
        let visit = Visit { owner: Default::default(), launch: 9, connection: None, epochs: (2, 3),
            page: 5, page_since: 6, viewport: egui::ViewportId::ROOT };
        let closed = HdrDraft::initial(visit, 14);
        let opened = closed.next(HdrAction::Toggle).unwrap();
        let soft = opened.next(HdrAction::Preset(1)).unwrap();
        let custom = soft.next(HdrAction::Parameter(0, 12)).unwrap();
        let preset_row = |draft: HdrDraft, enabled: bool| {
            let mut rows = Vec::new();
            hdr_rows(&mut rows, draft, enabled);
            rows.into_iter().find_map(|r| match r {
                Row::Choice { key, value, at_start, at_end, .. } if key == "disp-hdr-preview-preset" => {
                    Some((value, at_start, at_end))
                }
                _ => None,
            }).unwrap()
        };
        assert_eq!(preset_row(opened, true), (t!("Standard").into(), true, false));
        assert_eq!(preset_row(soft, true), (t!("Soft highlights").into(), false, true));
        assert_eq!(preset_row(custom, true), (t!("Custom").into(), false, false));
        assert_eq!(preset_row(custom, false), (t!("Custom").into(), true, true));
        let reset = custom.next(HdrAction::Reset).unwrap();
        assert_eq!(reset.steps, HDR_STD);
        assert_eq!(preset_row(reset, true), (t!("Standard").into(), true, false));
        let reopened = custom.next(HdrAction::Toggle).unwrap().next(HdrAction::Toggle).unwrap();
        assert_eq!(reopened.steps, HDR_STD);
        assert_eq!(preset_row(reopened, true), (t!("Standard").into(), true, false));
    }

    #[test]
    fn hdr_saved_mapping_waits_for_match_and_present() {
        use display_ergonomics::{
            DISPLAY_HDR_MAPPING_FILENAME, HdrOutputIdentity, ManagedHdrMappingId,
            commit_hdr_mapping_preference_at, read_hdr_mapping_preference_at, save_json_atomic_private,
        };

        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join(DISPLAY_HDR_MAPPING_FILENAME);
        let odin = HdrOutputIdentity::odin_internal_auto_sdr();

        // Seed non-default SDR DisplayColorSettings, NightModeConfig, and HDR guard.
        let mut sdr_settings = color_pass::DisplayColorSettings::default();
        sdr_settings.set_vibrancy(1.30);
        sdr_settings.set_temperature_k(5600);
        let night = display_ergonomics::NightModeConfig {
            enabled: true,
            use_schedule: true,
            schedule: display_ergonomics::NightModeSchedule::from_hm(22, 0, 7, 0),
            color_temp_kelvin: 3600,
            advanced: None,
        };
        let hdr_guard = color_pass::HdrColorGuard::AUTO_HDR_ACTIVE;
        let seeded_doc = serde_json::json!({
            "color_settings": sdr_settings,
            "night_mode": night,
        });
        save_json_atomic_private(&store_path, &serde_json::to_string_pretty(&seeded_doc).unwrap()).unwrap();

        // Fake compositor tracking exact (connection_key, output, activation, binding, revision)
        // and distinguishing SET ACK (selection only) from physical flip confirmation.
        struct FakeCompositor {
            connection_key: (u64, u64, i64, i64),
            output: u64,
            activation: u64,
            binding: u64,
            revision: u64,
            selected: ManagedHdrMappingId,
            applied: Option<ManagedHdrMappingId>,
            confirmed: Option<ManagedHdrMappingId>,
            disconnected: bool,
        }
        impl FakeCompositor {
            fn get(&self) -> Option<ManagedHdrReceipt> {
                if self.disconnected {
                    return None;
                }
                Some(ManagedHdrReceipt {
                    connection_key: self.connection_key,
                    output: self.output,
                    activation: self.activation,
                    binding: self.binding,
                    revision: self.revision,
                    selected: self.selected,
                    applied: self.applied,
                    confirmed: self.confirmed,
                })
            }
            fn set(&mut self, base: ManagedHdrReceipt, desired: ManagedHdrMappingId) -> Option<ManagedHdrReceipt> {
                if self.disconnected
                    || base.connection_key != self.connection_key
                    || base.output != self.output
                    || base.activation != self.activation
                    || base.binding != self.binding
                    || base.revision != self.revision
                    || desired == self.selected
                {
                    return None;
                }
                self.revision += 1;
                self.selected = desired;
                self.applied = None;
                self.confirmed = None;
                // Deliberately return an optimistic ACK with applied=Some(desired)
                // to prove the client strips SET ACK claims and waits for a separate GET.
                Some(ManagedHdrReceipt {
                    connection_key: self.connection_key,
                    output: self.output,
                    activation: self.activation,
                    binding: self.binding,
                    revision: self.revision,
                    selected: desired,
                    applied: Some(desired),
                    confirmed: Some(desired),
                })
            }
            fn present_flip(&mut self) {
                self.applied = Some(self.selected);
                self.confirmed = Some(self.selected);
            }
            fn overlay_obscures_game(&mut self) {
                self.applied = None;
            }
            fn drop_sample(&mut self) {
                self.applied = None;
                self.confirmed = None;
            }
        }

        // Session 1: Save SoftHighlights for managed Odin internal AUTO_SDR identity.
        let mut session1 = HdrMappingReconciler::new(odin.clone(), 10, ManagedHdrCapability::OdinInternalAutoSdr);
        assert!(session1.load_saved(|id| read_hdr_mapping_preference_at(&store_path, id)));
        assert_eq!(session1.saved, Some(ManagedHdrMappingId::Stock));
        assert_eq!(session1.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        assert_eq!(
            session1
                .save_preference(ManagedHdrMappingId::SoftHighlights, |id, exp, des| {
                    commit_hdr_mapping_preference_at(&store_path, id, exp, des)
                })
                .unwrap(),
            ManagedHdrMappingId::SoftHighlights
        );

        // Session 2 (reopen): Saved preference survives reopen; presentation stays Unconfirmed until real flip.
        let mut reopened = HdrMappingReconciler::new(odin.clone(), 10, ManagedHdrCapability::OdinInternalAutoSdr);
        assert!(reopened.load_saved(|id| read_hdr_mapping_preference_at(&store_path, id)));
        assert_eq!(reopened.saved, Some(ManagedHdrMappingId::SoftHighlights));
        assert_eq!(reopened.presentation_state(), ManagedHdrPresentationState::Unconfirmed);

        let mut comp = FakeCompositor {
            connection_key: (1, 100, 1700, 50),
            output: 7,
            activation: 9,
            binding: 11,
            revision: 13,
            selected: ManagedHdrMappingId::Stock,
            applied: Some(ManagedHdrMappingId::Stock),
            confirmed: Some(ManagedHdrMappingId::Stock),
            disconnected: false,
        };

        // Initial GET shows Stock applied -> reconciler stays Pending and requests G22_SET1 to SoftHighlights.
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: None,
            }
        );
        let (base, req_map) = reopened.next_compositor_edit().unwrap();
        assert_eq!(req_map, ManagedHdrMappingId::SoftHighlights);
        let ack = comp.set(base, req_map);
        reopened.observe_set_ack(10, base, req_map, ack);
        // Even an optimistic SET ACK must remain Pending, never Applied.
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: Some(14),
            }
        );

        // Separate GET before physical flip stays Pending.
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: Some(14),
            }
        );

        // Mismatched receipts (wrong connection, output, activation, binding, stale revision,
        // wrong selected, or disconnect/error) must never transition to Applied.
        let valid_flip = ManagedHdrReceipt {
            connection_key: comp.connection_key,
            output: comp.output,
            activation: comp.activation,
            binding: comp.binding,
            revision: 14,
            selected: ManagedHdrMappingId::SoftHighlights,
            applied: Some(ManagedHdrMappingId::SoftHighlights),
            confirmed: Some(ManagedHdrMappingId::SoftHighlights),
        };
        for bad in [
            Some(ManagedHdrReceipt { revision: 13, ..valid_flip }),
            Some(ManagedHdrReceipt {
                selected: ManagedHdrMappingId::Stock,
                applied: Some(ManagedHdrMappingId::Stock),
                confirmed: Some(ManagedHdrMappingId::Stock),
                ..valid_flip
            }),
            Some(ManagedHdrReceipt { applied: Some(ManagedHdrMappingId::Stock), ..valid_flip }),
            Some(ManagedHdrReceipt { confirmed: None, ..valid_flip }),
            None,
        ] {
            let mut probe = reopened.clone();
            probe.observe_get(10, bad);
            assert!(
                !matches!(probe.presentation_state(), ManagedHdrPresentationState::Applied { .. }),
                "bad receipt must stay unconfirmed/pending: {bad:?}"
            );
        }
        // Wrong scope (different connection_key / output / activation / binding) retires old pending
        // target and stays Unconfirmed even if the mismatched receipt claims Applied.
        for shifted in [
            ManagedHdrReceipt { connection_key: (2, 100, 1700, 50), ..valid_flip },
            ManagedHdrReceipt { output: 8, ..valid_flip },
            ManagedHdrReceipt { activation: 10, ..valid_flip },
            ManagedHdrReceipt { binding: 12, ..valid_flip },
        ] {
            let mut probe = reopened.clone();
            probe.observe_get(10, Some(shifted));
            assert_eq!(probe.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        }

        // Physical flip occurs on exact same scope + revision 14 -> separate fresh GET confirms Applied.
        comp.present_flip();
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Applied {
                mapping: ManagedHdrMappingId::SoftHighlights,
                current_frame: true,
            }
        );

        // Overlay obscures game on same scope -> confirmed on last eligible game frame (current_frame = false).
        comp.overlay_obscures_game();
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Applied {
                mapping: ManagedHdrMappingId::SoftHighlights,
                current_frame: false,
            }
        );

        // Dropped sample loses confirmation immediately.
        comp.drop_sample();
        reopened.observe_get(10, comp.get());
        assert!(matches!(reopened.presentation_state(), ManagedHdrPresentationState::Pending { .. }));

        // Re-confirm flip, then verify wake change, disconnect, and game switch retire Applied.
        comp.present_flip();
        reopened.observe_get(10, comp.get());
        assert!(matches!(reopened.presentation_state(), ManagedHdrPresentationState::Applied { .. }));

        let mut woke = reopened.clone();
        woke.observe_wake(11);
        assert_eq!(woke.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        woke.observe_get(10, comp.get()); // stale pre-wake receipt ignored
        assert_eq!(woke.presentation_state(), ManagedHdrPresentationState::Unconfirmed);

        let mut disconnected = reopened.clone();
        comp.disconnected = true;
        disconnected.observe_get(10, comp.get());
        assert_eq!(disconnected.presentation_state(), ManagedHdrPresentationState::Unconfirmed);
        comp.disconnected = false;

        let mut switched_game = reopened.clone();
        switched_game.observe_get(
            10,
            Some(ManagedHdrReceipt {
                binding: 12,
                revision: 20,
                selected: ManagedHdrMappingId::Stock,
                applied: Some(ManagedHdrMappingId::Stock),
                confirmed: Some(ManagedHdrMappingId::Stock),
                ..valid_flip
            }),
        );
        assert_eq!(
            switched_game.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::SoftHighlights,
                target_revision: None,
            }
        );

        // Revert to Stock: persists Stock, waits for SET + separate exact same-scope flip GET,
        // and leaves SDR DisplayColorSettings, NightModeConfig, and HDR guard untouched.
        assert_eq!(
            reopened
                .save_preference(ManagedHdrMappingId::Stock, |id, exp, des| {
                    commit_hdr_mapping_preference_at(&store_path, id, exp, des)
                })
                .unwrap(),
            ManagedHdrMappingId::Stock
        );
        assert!(!matches!(reopened.presentation_state(), ManagedHdrPresentationState::Applied { .. }));
        let (stock_base, stock_req) = reopened.next_compositor_edit().unwrap();
        assert_eq!(stock_req, ManagedHdrMappingId::Stock);
        let stock_ack = comp.set(stock_base, stock_req);
        reopened.observe_set_ack(10, stock_base, stock_req, stock_ack);
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Pending {
                expected: ManagedHdrMappingId::Stock,
                target_revision: Some(15),
            }
        );
        comp.present_flip();
        reopened.observe_get(10, comp.get());
        assert_eq!(
            reopened.presentation_state(),
            ManagedHdrPresentationState::Applied {
                mapping: ManagedHdrMappingId::Stock,
                current_frame: true,
            }
        );

        // Disk readback confirms SDR, Night Mode, and HDR guard/switch were never altered.
        let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&store_path).unwrap()).unwrap();
        assert_eq!(disk["color_settings"], seeded_doc["color_settings"]);
        assert_eq!(disk["night_mode"], seeded_doc["night_mode"]);
        assert!(disk.get("hdr_mappings").is_none());
        assert_eq!(hdr_guard, color_pass::HdrColorGuard::AUTO_HDR_ACTIVE);

        // PQ, external display, and unknown capability paths are strictly no-op.
        for (feedback, scope, live) in [
            (
                RuntimeOutputFeedback {
                    managed: true,
                    hdr: Some(true),
                    direct_scanout: Some(true),
                    mapping: color_pass::OutputColorMapping::StandardPq,
                },
                LauncherOutputScope::InternalOnly,
                true,
            ),
            (
                RuntimeOutputFeedback {
                    managed: true,
                    hdr: Some(false),
                    direct_scanout: Some(true),
                    mapping: color_pass::OutputColorMapping::NativePq,
                },
                LauncherOutputScope::InternalOnly,
                true,
            ),
            (
                RuntimeOutputFeedback {
                    managed: true,
                    hdr: Some(false),
                    direct_scanout: Some(false),
                    mapping: color_pass::OutputColorMapping::Legacy,
                },
                LauncherOutputScope::External,
                true,
            ),
            (
                RuntimeOutputFeedback::default(),
                LauncherOutputScope::Unknown,
                false,
            ),
        ] {
            assert_eq!(managed_hdr_capability(feedback, scope, live), ManagedHdrCapability::Unsupported);
            let mut noop = HdrMappingReconciler::new(odin.clone(), 10, ManagedHdrCapability::Unsupported);
            assert!(!noop.load_saved(|_| panic!("unsupported path must not read store")));
            assert!(noop.save_preference(ManagedHdrMappingId::SoftHighlights, |_, _, _| {
                panic!("unsupported path must not write store")
            }).is_err());
            assert_eq!(noop.next_compositor_edit(), None);
            assert_eq!(noop.presentation_state(), ManagedHdrPresentationState::Unavailable);
        }
    }

    #[test]
    fn w53_hdr_mapping_split_columns_and_custom_preview_only_across_scales() {
        use display_ergonomics::{HdrOutputIdentity, ManagedHdrMappingId};

        let visit = Visit {
            owner: Default::default(),
            launch: 12,
            connection: None,
            epochs: (3, 4),
            page: 6,
            page_since: 7,
            viewport: egui::ViewportId::ROOT,
        };
        let opened = HdrDraft::initial(visit, 20).next(HdrAction::Toggle).unwrap();
        let soft_draft = opened.next(HdrAction::Preset(1)).unwrap();
        let custom_draft = soft_draft.next(HdrAction::Parameter(0, 12)).unwrap();

        let mut reconciler = HdrMappingReconciler::new(
            HdrOutputIdentity::odin_internal_auto_sdr(),
            20,
            ManagedHdrCapability::OdinInternalAutoSdr,
        );
        assert!(reconciler.load_saved(|_| Ok(ManagedHdrMappingId::Stock)));

        // Reviewed Soft draft on managed internal path exposes Save + split Saved/Applied rows.
        let mut soft_rows = Vec::new();
        hdr_rows(&mut soft_rows, soft_draft, true);
        hdr_managed_rows(&mut soft_rows, 0, soft_draft, &reconciler, true, false, |_| act(|_, _, _| {}));
        assert!(soft_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Saved settings") && value.contains(t!("Standard")))));
        assert!(soft_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Applied color mapping") && value.as_str() == t!("Display readback not confirmed"))));
        assert!(soft_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-save")));
        assert!(!soft_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-restore-stock")));

        // Custom EV draft NEVER exposes Save and keeps explicit preview-only status.
        let mut custom_rows = Vec::new();
        hdr_rows(&mut custom_rows, custom_draft, true);
        hdr_managed_rows(&mut custom_rows, 0, custom_draft, &reconciler, true, false, |_| act(|_, _, _| {}));
        assert!(!custom_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-save")));
        assert!(custom_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Output status") && value.as_str() == t!("Preview only. No settings will be written."))));

        // Saved Soft + verified physical flip shows Restore Stock button and Applied readout.
        reconciler.save_preference(ManagedHdrMappingId::SoftHighlights, |_, _, d| Ok(d)).unwrap();
        reconciler.observe_get(
            20,
            Some(ManagedHdrReceipt {
                connection_key: (1, 2, 3, 4),
                output: 7,
                activation: 9,
                binding: 11,
                revision: 14,
                selected: ManagedHdrMappingId::SoftHighlights,
                applied: Some(ManagedHdrMappingId::SoftHighlights),
                confirmed: Some(ManagedHdrMappingId::SoftHighlights),
            }),
        );
        let mut applied_rows = Vec::new();
        hdr_rows(&mut applied_rows, soft_draft, true);
        hdr_managed_rows(&mut applied_rows, 0, soft_draft, &reconciler, true, false, |_| act(|_, _, _| {}));
        assert!(applied_rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label.as_str() == t!("Applied color mapping")
                && value.contains(t!("Soft highlights"))
                && value.contains(t!("Applied to this game")))));
        assert!(applied_rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key.as_str() == "disp-hdr-mapping-restore-stock")));

        // Verify multi-scale / narrow-width / localized wrapping with a real headless texture consumer.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let saved_text = hdr_saved_preference_readout(&reconciler, Some(ManagedHdrMappingId::SoftHighlights));
            let applied_text = hdr_presentation_readout(reconciler.presentation_state(), true);
            for scale in [1.0_f32, 1.25, 1.42, 1.5] {
                let font = w::font(16.0 * scale);
                for width in [260.0_f32, 480.0, 960.0] {
                    for text in [&saved_text, &applied_text] {
                        let galley = ui.painter().layout(text.clone(), font.clone(), Color32::WHITE, width);
                        assert!(galley.size().x <= width + 1.0 && galley.size().y > 0.0);
                    }
                }
            }
        });
        textures.finish(&mut out);
    }

}
