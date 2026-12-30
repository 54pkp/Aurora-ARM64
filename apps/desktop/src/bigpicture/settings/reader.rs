//! Reader preference controls and public, same-pass focus label data.
//! This panel never speaks directly or consumes private/raw UI strings.
use super::*;
use crate::bigpicture::system::accessibility::{AccessibilityConfig, ReaderLanguage, ReaderSettings, reader};

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum Slider { Volume, Rate, Pitch }
impl Slider {
    const ALL:[Self;3]=[Self::Volume,Self::Rate,Self::Pitch];
    fn key(self)->&'static str { match self {
        Self::Volume=>"disp-reader-volume",Self::Rate=>"disp-reader-rate",Self::Pitch=>"disp-reader-pitch"
    }}
    fn label(self)->String {
        let (token,fallback)=match self {
            Self::Volume=>("#Settings_ScreenReader_Volume","Reader Volume"),
            Self::Rate=>("#Settings_ScreenReader_Rate","Reader Rate"),
            Self::Pitch=>("#Settings_ScreenReader_Pitch","Reader Pitch"),
        };
        i18n::steam_loc_or(token,fallback)
    }
    fn get(self,p:ReaderSettings)->u8 {
        (match self{Self::Volume=>p.volume,Self::Rate=>p.rate,Self::Pitch=>p.pitch}).min(100)
    }
    fn next(self,mut p:ReaderSettings,change:ChoiceChange)->Option<ReaderSettings>{
        if !p.enabled{return None;}
        let next=match change {
            ChoiceChange::Step(delta)=>i32::from(self.get(p)).saturating_add(delta).clamp(0,100) as u8,
            ChoiceChange::Pick(index) if index<=100=>index as u8,
            ChoiceChange::Pick(_)=>return None,
        };
        match self{Self::Volume=>p.volume=next,Self::Rate=>p.rate=next,Self::Pitch=>p.pitch=next}
        Some(p)
    }
}
fn enable_label()->String{i18n::steam_loc_or("#Settings_ScreenReader_Enabled","Enable Screen Reader")}
fn heading()->String{i18n::steam_loc_or("#Settings_ScreenReader_Section","Screen Reader")}
fn on_off(value:bool)->&'static str{if value{t!("On")}else{t!("Off")}}

const LANGUAGE_ROW: &str = "disp-reader-language";

fn language_label()->String {
    i18n::steam_loc_or("#Settings_ScreenReader_Locale",t!("Reader Language"))
}

// Auto names the actual current interface language. Manual entries are the
// five fixed language autonyms, never arbitrary persisted/provider strings.
fn language_caption(language:ReaderLanguage, interface:i18n::Lang)->String {
    let name=language.resolve(interface).native_name();
    if language==ReaderLanguage::Auto {
        format!("{} ({name})",t!("Automatic"))
    }else{
        name.into()
    }
}

fn choose_language(mut current:ReaderSettings,change:ChoiceChange)->Option<ReaderSettings>{
    // This is a standard dropdown; movement, dismissal and an invalid
    // index cannot change the preference before a distinct selection.
    let ChoiceChange::Pick(index)=change else{return None;};
    current.language=*ReaderLanguage::ALL.get(index)?;
    Some(current)
}

fn revoke_reader_frame(ctx: &egui::Context, cancel: impl FnOnce()) {
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return;
    }
    // A preference/readback boundary owns the whole paint frame. A discarded
    // pass must not replace the revoked ticket using pre-edit labels, even
    // when the new settings happen to resolve to the same language.
    let _ = crate::bigpicture::focus::reader::revoke_frame(ctx);
    cancel();
}

fn revoke_reader(ctx: &egui::Context) {
    revoke_reader_frame(ctx, reader::cancel);
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Scope {viewport:egui::ViewportId,visit:u64,since:u64,in_game:bool,wake:u64}
impl Scope {
    fn capture(bp:&BigPicture,ctx:&egui::Context)->Option<Self>{
        (ctx.viewport_id()==egui::ViewportId::ROOT
            &&bp.active&&bp.is_steam_skin()&&bp.page()==Page::Settings
            &&bp.settings.section==ACCESSIBILITY&&listed_dropdown_root(bp)
            &&!bp.is_lock_screen_active()&&!bp.launch_modal_owns_input()
            &&!bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings))
            .then_some(Self{viewport:ctx.viewport_id(),visit:bp.page_focus_epoch,
                since:bp.page_since.to_bits(),in_game:bp.in_game(),wake:reader::live_wake_epoch()})
    }
    fn current(self,bp:&BigPicture,f:&Frame,ctx:&egui::Context)->bool{
        Self::capture(bp,ctx)==Some(self)&&!ctx.will_discard()
            &&ctx.current_pass_index()==0&&!settings_dropdown_open(bp)
            &&!f.app.exiting&&!f.app.demo&&!f.app.overlay.is_visible()&&f.app.launch_popup.is_none()
            &&crate::bigpicture::handoff::focused(ctx)
    }
}
#[derive(Clone,Copy)]
struct ReadStatus{scope:Scope,known:bool,frame:u64}
fn status_id(ctx:&egui::Context)->Id{Id::new(("w50-reader-panel-status",ctx.viewport_id()))}
fn set_status(ctx:&egui::Context,scope:Scope,known:bool){
    // Viewport and frame getters also lock the egui Context. Capture before
    // borrowing its data so the actual panel cannot deadlock itself.
    let id=status_id(ctx);
    let frame=ctx.cumulative_frame_nr();
    ctx.data_mut(|d|d.insert_temp(id,ReadStatus{scope,known,frame}));
    crate::bigpicture::focus::reader::set_preference_read_known(ctx,known);
}
fn read_known(ctx:&egui::Context,scope:Scope)->bool{
    let id=status_id(ctx);
    let frame=ctx.cumulative_frame_nr();
    ctx.data(|d|d.get_temp::<ReadStatus>(id)).is_some_and(|v|v.scope==scope&&v.known
        &&frame.checked_sub(v.frame).is_some_and(|gap|gap<=1))
}
// A failed read cannot manufacture a known default for an invalid file.
// Refresh only for an actual new settings visit or explicit Retry.
fn refresh(bp:&mut BigPicture,ctx:&egui::Context,scope:Scope)->bool{
    match display_ergonomics::read_scale_preferences(){
        Ok(confirmed)=>{
            let current=confirmed.reader_settings();
            if !current.enabled || current!=bp.settings.accessibility_cfg.reader_settings(){
                revoke_reader(ctx);
            }
            bp.settings.accessibility_cfg=confirmed;
            // Only the authenticated/root presentation wrapper publishes the
            // effective setting. A panel construction is not permission.
            set_status(ctx,scope,true);true
        }
        Err(_)=>{
            revoke_reader(ctx);set_status(ctx,scope,false);false
        }
    }
}
pub(super) fn prepare(bp:&mut BigPicture,ctx:&egui::Context){
    let Some(scope)=Scope::capture(bp,ctx) else {return;};
    let id=status_id(ctx);
    let prior=ctx.data(|d|d.get_temp::<ReadStatus>(id));
    let frame=ctx.cumulative_frame_nr();
    if let Some(previous)=prior.filter(|v|v.scope==scope&&
        frame.checked_sub(v.frame).is_some_and(|gap|gap<=1)) {
        // A live contiguous paint does not hit storage. Re-entering after
        // another category/cover missed a frame must read the file again.
        set_status(ctx,scope,previous.known);
    }else{
        refresh(bp,ctx,scope);
    }
}

fn save_with(
    live:&mut AccessibilityConfig,before:ReaderSettings,next:ReaderSettings,
    persist:impl FnOnce(&AccessibilityConfig,&AccessibilityConfig)->std::io::Result<AccessibilityConfig>,
)->std::io::Result<ReaderSettings>{
    use std::io::{Error,ErrorKind};
    if live.reader_settings()!=before{
        return Err(Error::new(ErrorKind::WouldBlock,"reader preferences changed"));
    }
    if next==before{return Ok(before);}
    let expected=live.clone().sanitized();
    let mut desired=expected.clone();
    desired.set_reader_settings(next);
    let actual=persist(&expected,&desired)?;
    if actual.reader_settings()!=next{
        return Err(Error::new(ErrorKind::InvalidData,"reader preference readback differed"));
    }
    *live=actual;
    Ok(next)
}
fn apply(scope:Scope,before:ReaderSettings,next:ReaderSettings,bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context){
    if !scope.current(bp,f,ctx)||!read_known(ctx,scope)||next==before{return;}
    // Every real change to a playing voice retires its old ticket before
    // the persistence/CAS call can stall, including muting by volume=0,
    // pitch or rate. Re-read still decides the saved value; no optimistic
    // setting or speech can escape a failed commit.
    if before.enabled { revoke_reader(ctx); }
    let outcome=(||{
        let cached=&bp.settings.accessibility_cfg;
        let mut current=display_ergonomics::read_scale_preferences()?;
        if current.reader_settings()!=before || cached.reader_settings()!=before
            || current.ui_view_scale!=cached.ui_view_scale || current.ui_text_scale_pct!=cached.ui_text_scale_pct{
            return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock,"reader surface changed"));
        }
        let verified=save_with(&mut current,before,next,display_ergonomics::commit_accessibility_appearance)?;
        bp.settings.accessibility_cfg=current;
        Ok(verified)
    })();
    match outcome{
        Ok(_verified)=>{
            // Revoke the old voice/selection immediately. The retained ROOT
            // wrapper publishes the confirmed new setting after this draw.
            revoke_reader(ctx);
            set_status(ctx,scope,true);
        }
        Err(error)=>{
            // Reconcile real persisted values; never publish an optimistic
            // preference or forward the raw failure as speech.
            refresh(bp,ctx,scope);
            revoke_reader(ctx);
            display_save_error(f.actions,t!("Could not save accessibility settings."),error);
        }
    }
    ctx.request_repaint();
}
fn slider_row(which:Slider,current:ReaderSettings,scope:Scope)->Row{
    let shown=which.get(current);
    // Dedicated 48 CSS Reader geometry shares the real pointer Pick and
    // direction Step path; the disabled rail keeps its confirmed value.
    let step=StepAct{menu:None,run:Box::new(move|bp,f,ctx,change|{
        if let Some(next)=which.next(current,change){apply(scope,current,next,bp,f,ctx);}
    })};
    use_wide_slider(choice(which.key(),&which.label(),"",format!("{shown}%"),shown==0,shown==100,step),
        WideSlider{kind:WideSliderKind::Reader,steps:101,enabled:current.enabled},
        f32::from(shown)/100.0)
}
fn language_row(current:ReaderSettings,scope:Scope)->Row{
    let interface=i18n::language();
    let selected=ReaderLanguage::ALL.iter().position(|v|*v==current.language).unwrap_or(0);
    let options=ReaderLanguage::ALL.into_iter().map(|v|(
        v.wire().to_owned(),language_caption(v,interface)
    ));
    choice(LANGUAGE_ROW,&language_label(),"",language_caption(current.language,interface),
        selected==0,selected+1==ReaderLanguage::ALL.len(),
        keyed_menu_step(options,Some(selected),move|bp,f,ctx,change|{
            if let Some(next)=choose_language(current,change){
                apply(scope,current,next,bp,f,ctx);
            }
        }))
}

pub(super) fn rows(bp:&BigPicture,ctx:&egui::Context)->Vec<Row>{
    let Some(scope)=Scope::capture(bp,ctx) else {return Vec::new();};
    if !read_known(ctx,scope){
        // Unknown is not an off toggle or an artificial zero thumb.
        let mut out=vec![Row::Info{label:heading(),value:t!("Screen reader settings unavailable.").into()},
            Row::Info{label:enable_label(),value:t!("Unknown").into()}];
        out.extend(Slider::ALL.into_iter().map(|which|Row::Info{label:which.label(),value:t!("Unknown").into()}));
        out.push(Row::Info{label:language_label(),value:t!("Unknown").into()});
        out.push(action_row("disp-reader-retry",icons::REFRESH,t!("Retry"),act(move|bp,f,ctx|{
            if scope.current(bp,f,ctx){refresh(bp,ctx,scope);ctx.request_repaint();}
        })));
        return out;
    }
    let current=bp.settings.accessibility_cfg.reader_settings();
    // Same settings + locale publish is idempotent; engine owns dispatch.
    // Reading/painting a row never starts the speech worker itself.
    let failed=current.enabled&&reader::failed();
    let note=if failed{t!("Screen reader unavailable. Change a setting or disable it to retry.")}
        else{t!("Read public focused controls aloud.")};
    let mut out=vec![Row::Info{label:heading(),value:String::new()},
        toggle("disp-reader-enabled",&enable_label(),note,current.enabled,act(move|bp,f,ctx|{
            let mut next=current;next.enabled=!next.enabled;apply(scope,current,next,bp,f,ctx);
        }))];
    out.extend(Slider::ALL.into_iter().map(|which|slider_row(which,current,scope)));
    // Unlike the three disabled rails, language remains selectable while
    // speech is off. Selection alone never grants permission or starts audio.
    out.push(language_row(current,scope));
    out
}

// Explicit public-only mapping. Never derive speech from arbitrary Row labels,
// account names, chat, game titles, input or provider errors.
fn label_for_key(key:&str,cfg:&AccessibilityConfig,reduced_motion:bool,shown_text_pct:u8)->Option<String>{
    let prefs=cfg.reader_settings();
    Some(match key {
        "disp-acc-text-scale"=>format!("{} {}%",t!("UI Text Scale"),shown_text_pct),
        "disp-acc-high-contrast"=>format!("{} {}",t!("High Contrast"),on_off(cfg.high_contrast)),
        "disp-acc-reduced-motion"=>format!("{} {}",t!("Reduce Motion"),on_off(reduced_motion)),
        "disp-acc-colorblind"=>format!("{} {}",t!("Colorblind Filter"),cfg.colorblind_mode.label(i18n::language())),
        "disp-scale-save"=>t!("Save scale").into(),
        "disp-scale-cancel"=>t!("Cancel preview").into(),
        "disp-reader-enabled"=>format!("{} {}",enable_label(),on_off(prefs.enabled)),
        "disp-reader-retry"=>t!("Retry").into(),
        LANGUAGE_ROW=>format!("{} {}",language_label(),language_caption(prefs.language,i18n::language())),
        key=>{let which=Slider::ALL.into_iter().find(|which|which.key()==key)?;
            format!("{} {}%",which.label(),which.get(prefs))}
    })
}
fn public_row_label(
    row: &Row, cfg: &AccessibilityConfig, reduced_motion: bool, shown_text_pct: u8,
    text_preview: Option<(u8, u8)>, filter_feedback: Option<FilterOutputFeedback>,
) -> Option<(Id, String)> {
    let key = match row {
        Row::Toggle { key, .. } | Row::Choice { key, .. } | Row::Button { key, .. } => key.as_str(),
        _ => return None,
    };
    // Accessibility uses the same typed text-scale preview contract as
    // Display. A retained row from an old visit or retired preview must not
    // announce an uncommitted number as the persisted preference.
    let draft = text_preview.filter(|(expected, next)| {
        *expected == cfg.ui_text_scale_pct && (100..=150).contains(next)
    });
    let label = if key == "disp-acc-text-scale" {
        let Row::Choice { value, wide_slider: Some(slider), .. } = row else { return None };
        let shown = draft.map_or(cfg.ui_text_scale_pct, |(_, next)| next);
        if !slider.enabled || slider.kind != WideSliderKind::TextScale
            || !(100..=150).contains(&shown) || shown != shown_text_pct
            || *value != format!("{shown}%") {
            return None;
        }
        let mut label = label_for_key(key, cfg, reduced_motion, shown)?;
        if draft.is_some() { label.push_str(&format!(" · {}", t!("Not saved"))); }
        label
    } else if matches!(key, "disp-scale-save" | "disp-scale-cancel") {
        if draft.is_none() || !matches!(row, Row::Button { .. }) { return None; }
        label_for_key(key, cfg, reduced_motion, shown_text_pct)?
    } else if key == "disp-acc-colorblind" {
        // Never speak an arbitrary Row note. Reconstruct the same typed
        // public feedback that generated the current choice's short note.
        let Row::Choice { value, note, wide_slider: None, step, .. } = row else { return None };
        let menu = step.menu.as_ref()?;
        let selected = menu.selected.and_then(|index| menu.entries.get(index))
            .map(|(_, caption)| caption.as_str());
        let mode = cfg.colorblind_mode.label(i18n::language());
        if selected != Some(mode) || value.as_str() != mode
            || note.as_str() != filter_row_note(filter_feedback)
            || (cfg.colorblind_mode == accessibility::ColorblindFilterMode::None && filter_feedback.is_some()) {
            return None;
        }
        let mut label = label_for_key(key, cfg, reduced_motion, shown_text_pct)?;
        if let Some(feedback) = filter_feedback {
            label.push_str(&format!(" · {}", feedback.reason()));
        }
        label
    } else if key == "disp-acc-mono-audio" {
        // Mono Audio is owned by the live mixer. Its painted toggle carries
        // the routing readback. A locked row can be pending or unsupported,
        // so only name the control there. Never copy the provider's note.
        let Row::Toggle { on, enabled, .. } = row else { return None };
        let name = t!("Mono Audio");
        if *enabled { format!("{name} {}", on_off(*on)) } else { name.to_owned() }
    } else {
        label_for_key(key, cfg, reduced_motion, shown_text_pct)?
    };
    Some((Id::unique(("bp-set-row", ACCESSIBILITY, key)), label))
}

// Construction is not actual visible focus. READER-FOCUS alone can offer a
// same-pass public entry after a genuine fully visible final focus witness.
pub(super) fn publish_public_labels(bp:&BigPicture,ctx:&egui::Context,rows:&[Row],reduced_motion:bool,
    shown_text_pct:u8,filter_feedback:Option<FilterOutputFeedback>){
    let cfg=&bp.settings.accessibility_cfg;
    let allowed=Scope::capture(bp,ctx).is_some_and(|scope|read_known(ctx,scope))
        &&cfg.reader_settings().enabled&&!reader::failed();
    let text_preview = scale_preview(ctx, ACCESSIBILITY)
        .filter(|p| p.visit == bp.page_focus_epoch)
        .and_then(|p| p.text());
    let labels:Vec<(Id,String)>=if allowed{
        rows.iter().filter_map(|row| public_row_label(row, cfg, reduced_motion, shown_text_pct,
            text_preview, filter_feedback)).collect()
    }else{Vec::new()};
    publish_label_map(ctx,labels);
}
// Display uses the same retained-pass focus witness as Accessibility, but
// only these five public controls may contribute. Reconstruct numbers from
// the typed draft and match the painted percentage; never speak a Row string.
fn display_scale_label(
    row: &Row, shown_view: Option<ViewScalePreference>, text: u8, effective: Option<f32>,
    preview: Option<SettingsScalePreview>,
) -> Option<(Id, String)> {
    let (key, mut label, edited) = match row {
        Row::Toggle { key, on, enabled: true, .. } if key == "disp-auto-ui-scale" => {
            let view = shown_view?;
            if *on != view.is_auto() { return None; }
            let name = t!("Automatically Scale User Interface");
            let status = if *on { auto_view_scale_status(effective, view.manual_restore_value()) }
                else { on_off(false).to_owned() };
            (key, format!("{name} {status}"), preview.and_then(|p| p.view()).is_some())
        }
        Row::Choice { key, value, wide_slider: Some(slider), .. } if slider.enabled => {
            let (name, pct, edited) = match (key.as_str(), slider.kind) {
                ("disp-acc-text-scale", WideSliderKind::TextScale) if (100..=150).contains(&text) =>
                    (t!("UI Text Scale"), text, preview.and_then(|p| p.text()).is_some()),
                ("gen-scale", WideSliderKind::ViewScale) => {
                    let ViewScalePreference::Manual(size) = shown_view? else { return None; };
                    if !(0.85..=1.5).contains(&size) { return None; }
                    (t!("Interface size"), (size * 100.0).round() as u8, preview.and_then(|p| p.view()).is_some())
                }
                _ => return None,
            };
            if *value != format!("{pct}%") { return None; }
            (key, format!("{name} {pct}%"), edited)
        }
        Row::Button { key, .. } if preview.is_some() => {
            let name = match key.as_str() {
                "disp-scale-save" => t!("Save scale"),
                "disp-scale-cancel" => t!("Cancel preview"),
                _ => return None,
            };
            (key, name.to_owned(), false)
        }
        _ => return None,
    };
    if edited { label.push_str(&format!(" · {}", t!("Not saved"))); }
    Some((Id::unique(("bp-set-row", DISPLAY, key.as_str())), label))
}

pub(super) fn publish_display_scale_labels(bp: &BigPicture, ctx: &egui::Context, rows: &[Row], legacy: f32) {
    let cfg = &bp.settings.accessibility_cfg;
    if bp.settings.section != DISPLAY || !bp.active || bp.in_game() || !listed_dropdown_root(bp)
        || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        || recorded_settings_page_scale(ctx).is_none()
        || !crate::bigpicture::focus::reader::preference_read_known(ctx)
        || !cfg.reader_settings().enabled || reader::failed()
    {
        publish_label_map(ctx, Vec::new());
        return;
    }
    let saved = bp.settings.cached_view_scale_preference(legacy);
    let preview = scale_preview(ctx, DISPLAY)
        .filter(|p| p.visit == bp.page_focus_epoch && p.matches_saved(cfg.ui_text_scale_pct, saved));
    let shown = preview.and_then(|p| p.view()).map(|(_, next)| next).or(saved);
    let text = preview.and_then(|p| p.text()).map_or(cfg.ui_text_scale_pct, |(_, next)| next);
    let effective = rendered_settings_scale(ctx);
    publish_label_map(ctx, rows.iter().filter_map(|row|
        display_scale_label(row, shown, text, effective, preview)).collect());
}

fn publish_label_map(ctx:&egui::Context,labels:Vec<(Id,String)>){
    let key=Id::new(("w50-reader-accessibility-labels",ctx.viewport_id()));
    let frame=ctx.cumulative_frame_nr();
    let pass=ctx.cumulative_pass_nr();
    ctx.data_mut(|d|d.insert_temp(key,(frame,pass,labels)));
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn w50_reader_sliders_bound_and_disable_without_modifying_other_fields(){
        let mut p=ReaderSettings::default();
        assert_eq!((p.enabled,p.volume,p.rate,p.pitch),(false,100,50,50));
        assert_eq!(p.language,ReaderLanguage::Auto);
        assert!(Slider::Rate.next(p,ChoiceChange::Pick(70)).is_none());
        p.enabled=true;
        let next=Slider::Volume.next(p,ChoiceChange::Step(999)).unwrap();
        assert_eq!((next.volume,next.rate,next.pitch),(100,50,50));
        let next=Slider::Pitch.next(next,ChoiceChange::Pick(17)).unwrap();
        assert_eq!((next.volume,next.rate,next.pitch),(100,50,17));
        assert!(Slider::Rate.next(next,ChoiceChange::Pick(101)).is_none());
        assert_eq!(Slider::Rate.next(next,ChoiceChange::Step(i32::MIN)).unwrap().rate,0);
    }
    #[test]
    fn w50_reader_language_dropdown_is_separate_and_selectable_when_off(){
        let ctx=egui::Context::default();
        let scope=Scope{viewport:ctx.viewport_id(),visit:1,since:2,in_game:false,wake:0};
        let mut current=ReaderSettings::default();current.volume=80;
        let old_locale=i18n::language();
        for (index,expected) in ReaderLanguage::ALL.into_iter().enumerate(){
            let next=choose_language(current,ChoiceChange::Pick(index)).unwrap();
            assert_eq!(next.language,expected);
            assert!(!next.enabled);
            assert_eq!((next.volume,next.rate,next.pitch),(80,50,50));
            let Row::Choice{key,step,wide_slider,..}=language_row(next,scope) else{panic!("language dropdown")};
            assert_eq!(key,LANGUAGE_ROW);
            assert!(wide_slider.is_none());
            let menu=step.menu.unwrap();
            assert_eq!(menu.selected,Some(index));
            assert_eq!(menu.entries.iter().map(|(key,_)|key.as_str()).collect::<Vec<_>>(),
                ReaderLanguage::ALL.map(ReaderLanguage::wire).to_vec());
        }
        assert!(choose_language(current,ChoiceChange::Step(1)).is_none());
        assert!(choose_language(current,ChoiceChange::Pick(6)).is_none());
        assert_eq!(i18n::language(),old_locale);
        let mut cfg=AccessibilityConfig::default();
        let before=cfg.reader_settings();
        let desired=choose_language(before,ChoiceChange::Pick(3)).unwrap();
        let original=cfg.clone();
        assert!(save_with(&mut cfg,before,desired,|old,_|Ok(old.clone())).is_err());
        assert_eq!(cfg,original);
        assert!(save_with(&mut cfg,before,desired,|_,_|Err(std::io::Error::other("synthetic"))).is_err());
        assert_eq!(cfg,original);
        assert_eq!(save_with(&mut cfg,before,desired,|_,wanted|Ok(wanted.clone())).unwrap(),desired);
        assert_eq!(cfg.reader_settings().language,ReaderLanguage::French);
        assert!(!cfg.reader_settings().enabled);
        assert_eq!(i18n::language(),old_locale);
    }
    #[test]
    fn w50_reader_save_receipt_preserves_appearance_and_rolls_back_on_failure(){
        let mut cfg=AccessibilityConfig::default();cfg.high_contrast=true;cfg.ui_text_scale_pct=125;
        let before=cfg.reader_settings();let mut next=before;next.enabled=true;next.pitch=71;
        let original=cfg.clone();
        assert!(save_with(&mut cfg,before,next,|_,_|Err(std::io::Error::other("synthetic failure"))).is_err());
        assert_eq!(cfg,original);
        assert!(save_with(&mut cfg,before,next,|old,_|Ok(old.clone())).is_err());
        assert_eq!(cfg,original);
        assert_eq!(save_with(&mut cfg,before,next,|_,desired|Ok(desired.clone())).unwrap(),next);
        assert!(cfg.high_contrast);assert_eq!(cfg.ui_text_scale_pct,125);
        assert!(save_with(&mut cfg,before,next,|_,_|panic!("stale edit must not persist")).is_err());
    }
    #[test]
    fn w50_reader_save_preserves_unknown_legacy_json(){
        let mut cfg=AccessibilityConfig::from_json(r#"{"high_contrast":true,"ui_text_scale_pct":125,"future_reader_sibling":{"sentinel":7}}"#).unwrap();
        let before=cfg.reader_settings();let mut next=before;next.enabled=true;next.rate=24;
        assert_eq!(save_with(&mut cfg,before,next,|_,desired|Ok(desired.clone())).unwrap(),next);
        let raw:serde_json::Value=serde_json::from_str(&cfg.to_json_pretty().unwrap()).unwrap();
        assert_eq!(raw["future_reader_sibling"]["sentinel"],serde_json::json!(7));
        assert_eq!(raw["high_contrast"],serde_json::json!(true));
        assert_eq!(raw["ui_text_scale_pct"],serde_json::json!(125));
    }
    #[test]
    fn w52_reader_preference_boundary_retires_old_output_and_all_same_frame_offers() {
        use crate::bigpicture::focus::reader as arb;
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(2).unwrap());
        let scope = arb::Scope { owner: 1, login: 2, visit: 3, layer: arb::Layer::Page };
        let id = Id::new("reader-public-control-fixture");
        let stage = |ctx: &egui::Context| {
            arb::begin(ctx, true);
            arb::begin_layer(ctx, Some(scope));
            arb::offer_reader_label(ctx, id, true, "Public control");
            arb::select_with_scope(ctx, Some(scope), Some(id));
        };
        let mut pending = None;
        let current = || arb::Effect::Speak("Public control".to_owned());
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            stage(ctx);
            let effect = arb::end(ctx, true);
            assert_eq!(effect, current());
            pending = Some(effect);
        }).textures_delta.clear();
        let mut passes = 0;
        let mut revoked = 0;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            passes += 1;
            stage(ctx);
            if ctx.current_pass_index() == 0 {
                revoke_reader_frame(ctx, || {
                    revoked += 1;
                    assert_eq!(pending.take(), Some(current()));
                });
                ctx.request_discard("synthetic reader preference change");
            }
            assert_eq!(arb::end(ctx, true), arb::Effect::None);
        }).textures_delta.clear();
        assert_eq!((passes, revoked), (2, 1));
        assert!(pending.is_none());
        for expected in [current(), arb::Effect::None] {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                stage(ctx);
                assert_eq!(arb::end(ctx, true), expected);
            }).textures_delta.clear();
        }
    }

    #[test]
    fn w52_access_speech_drain_panel_known_read_cannot_cross_wake_or_missing_frames(){
        let ctx=egui::Context::default();
        let scope=Scope{viewport:ctx.viewport_id(),visit:9,since:17,in_game:false,wake:0};
        ctx.run_ui(egui::RawInput::default(),|ui|{
            set_status(ui.ctx(),scope,true);
            assert!(read_known(ui.ctx(),scope));
            assert!(!read_known(ui.ctx(),Scope{wake:1,..scope}));
        }).textures_delta.clear();
        // Skip the actual settings paint; the old read must not serve a
        // later frame just because the same logical row/visit reappears.
        ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(read_known(ui.ctx(),scope));
        }).textures_delta.clear();
        ctx.run_ui(egui::RawInput::default(),|ui|{
            assert!(!read_known(ui.ctx(),scope));
        }).textures_delta.clear();
    }
    #[test]
    fn w50_reader_panel_stamp_and_unknown_preference_revoke_root_permission(){
        let ctx=egui::Context::default();
        let scope=Scope{viewport:ctx.viewport_id(),visit:9,since:17,in_game:false,wake:0};
        let other=Scope{visit:10,..scope};
        use crate::bigpicture::focus::reader::preference_read_known;
        assert!(preference_read_known(&ctx));
        set_status(&ctx,scope,true);
        assert!(read_known(&ctx,scope));
        assert!(!read_known(&ctx,other));
        assert!(preference_read_known(&ctx));
        set_status(&ctx,scope,false);
        assert!(!read_known(&ctx,scope));
        assert!(!preference_read_known(&ctx));
        // A cached enabled preference or the next menu paint must not
        // implicitly restore authority after failed explicit readback.
        let mut cfg=AccessibilityConfig::default();
        cfg.set_reader_settings(ReaderSettings{enabled:true,..Default::default()});
        assert!(cfg.reader_settings().enabled && !preference_read_known(&ctx));
        let id=Id::unique(("bp-set-row",ACCESSIBILITY,"disp-reader-enabled"));
        publish_label_map(&ctx,vec![(id,"Public controls".into())]);
        let map=Id::new(("w50-reader-accessibility-labels",ctx.viewport_id()));
        let (frame,pass,rows)=ctx.data(|d|d.get_temp::<(u64,u64,Vec<(Id,String)>)>(map)).unwrap();
        assert_eq!((frame,pass),(ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr()));
        assert_eq!(rows,vec![(id,"Public controls".into())]);
        set_status(&ctx,scope,true);
        assert!(preference_read_known(&ctx));
    }
    #[test]
    fn w52_display_scale_reader_only_offers_the_visible_typed_control_and_current_value() {
        use crate::bigpicture::focus::reader as arb;
        let ctx = egui::Context::default();
        let scope = arb::Scope { owner: 1, login: 2, visit: 3, layer: arb::Layer::Page };
        let auto = ViewScalePreference::Auto { restore: 1.0 };
        let slider = |key: &str, kind, value: &str| use_wide_slider(
            choice(key, "private title", "private note", value.into(), false, false,
                step_act(|_,_,_,_| panic!("reader cannot change a preference"))),
            WideSlider { kind, steps: 6, enabled: true }, 0.0);
        for pct in [85_u8, 100, 115, 125, 130, 150] {
            let manual = ViewScalePreference::Manual(f32::from(pct) / 100.0);
            let draft = SettingsScalePreview { section:DISPLAY, frame:ctx.cumulative_frame_nr(), visit:3,
                owner:ScaleFocusOwner::ManualView, edit:ScaleEdit::View { expected:auto, next:manual }, deadline:None };
            let row = slider("gen-scale", WideSliderKind::ViewScale, &format!("{pct}%"));
            let (id, label) = display_scale_label(&row, Some(manual), 100, None, Some(draft)).unwrap();
            assert_eq!(id, ScaleFocusOwner::ManualView.row(DISPLAY));
            assert_eq!(label, format!("{} {pct}% · {}", t!("Interface size"), t!("Not saved")));
            assert!(display_scale_label(&row, Some(auto), 100, None, None).is_none());
            let save = action_row("disp-scale-save", icons::CHECK, "private", act(|_,_,_|{}));
            assert!(display_scale_label(&save, Some(manual), 100, None, Some(draft)).is_some());
            assert!(display_scale_label(&save, Some(manual), 100, None, None).is_none());
        }
        let auto_row = toggle("disp-auto-ui-scale", "private", "private", true, act(|_,_,_|{}));
        let (_, label) = display_scale_label(&auto_row, Some(auto), 100, Some(1.42), None).unwrap();
        assert!(label.contains("1.42") && label.contains("100%") && !label.contains("private"));
        let text = slider("disp-acc-text-scale", WideSliderKind::TextScale, "125%");
        let preview = SettingsScalePreview { section:DISPLAY, frame:ctx.cumulative_frame_nr(), visit:3,
            owner:ScaleFocusOwner::Text, edit:ScaleEdit::Text { expected:100, next:125 }, deadline:None };
        let (_, pending) = display_scale_label(&text, Some(auto), 125, None, Some(preview)).unwrap();
        assert_eq!(pending, format!("{} 125% · {}", t!("UI Text Scale"), t!("Not saved")));
        let cancel = action_row("disp-scale-cancel", icons::CHECK, "private", act(|_,_,_|{}));
        assert_eq!(display_scale_label(&cancel, Some(auto), 125, None, Some(preview)).unwrap().1, t!("Cancel preview"));
        assert!(display_scale_label(&cancel, Some(auto), 100, None, None).is_none());
        let (id,label) = display_scale_label(&text, Some(auto), 125, None, None).unwrap();
        assert_eq!(label, format!("{} 125%", t!("UI Text Scale")));
        assert!(display_scale_label(&text, Some(auto), 100, None, None).is_none());
        for row in [slider("disp-brightness", WideSliderKind::Brightness, "125%"),
            slider("gen-scale", WideSliderKind::ViewScale, "private"),
            slider("gen-scale", WideSliderKind::TextScale, "125%")]
        {
            assert!(display_scale_label(&row, Some(ViewScalePreference::Manual(1.25)), 125, None, None).is_none());
        }
        for visible in [false, true] {
            let pass = egui::Context::default();
            arb::begin(&pass, true);
            arb::begin_layer(&pass, Some(scope));
            publish_label_map(&pass, vec![(id, label.clone())]);
            arb::offer_accessibility(&pass, id, visible);
            arb::select_with_scope(&pass, Some(scope), Some(id));
            assert_eq!(arb::end(&pass, true), if visible { arb::Effect::Speak(label.clone()) } else { arb::Effect::None });
        }
    }

    #[test]
    fn w52_accessibility_reader_text_preview_tracks_real_value_and_retired_controls() {
        let mut cfg = AccessibilityConfig::default();
        cfg.ui_text_scale_pct = 100;
        let slider = |value:u8, kind| use_wide_slider(
            choice("disp-acc-text-scale", "private fixture", "private note", format!("{value}%"), false, false,
                step_act(|_,_,_,_| panic!("reading never changes text scale"))),
            WideSlider { kind, steps: 6, enabled: true }, 0.0);
        let save = action_row("disp-scale-save", icons::CHECK, "private fixture", act(|_,_,_|{}));
        let cancel = action_row("disp-scale-cancel", icons::X, "private fixture", act(|_,_,_|{}));
        let name = t!("UI Text Scale");
        for value in [100_u8, 125, 150] {
            let row = slider(value, WideSliderKind::TextScale);
            let draft = (value != 100).then_some((100,value));
            let (id,label) = public_row_label(&row,&cfg,false,value,draft,None).unwrap();
            assert_eq!(id,Id::unique(("bp-set-row",ACCESSIBILITY,"disp-acc-text-scale")));
            let expected = if draft.is_some() {
                format!("{name} {value}% · {}",t!("Not saved"))
            } else { format!("{name} {value}%") };
            assert_eq!(label,expected);
            assert_eq!(public_row_label(&save,&cfg,false,value,draft,None).is_some(),draft.is_some());
            assert_eq!(public_row_label(&cancel,&cfg,false,value,draft,None).is_some(),draft.is_some());
            if value != 100 {
                assert!(public_row_label(&row,&cfg,false,value,None,None).is_none());
                assert!(public_row_label(&row,&cfg,false,value,Some((115,value)),None).is_none());
            }
        }
        assert!(public_row_label(&slider(125,WideSliderKind::ViewScale), &cfg,false,125,Some((100,125)),None).is_none());
        assert!(public_row_label(&slider(100,WideSliderKind::TextScale), &cfg,false,125,Some((100,125)),None).is_none());
        assert!(public_row_label(&save,&cfg,false,125,Some((115,125)),None).is_none());
    }

    #[test]
    fn w52_reader_mono_uses_only_visible_toggle_readback_and_public_name() {
        use crate::bigpicture::focus::reader as focus_reader;
        let cfg = AccessibilityConfig::default();
        let key = "disp-acc-mono-audio";
        let id = Id::unique(("bp-set-row", ACCESSIBILITY, key));
        let scope = focus_reader::Scope { owner: 1, login: 2, visit: 3, layer: focus_reader::Layer::Page };
        for (enabled, on, visible) in [(true, true, true), (true, false, true),
            (false, false, true), (false, true, true), (true, true, false)]
        {
            let ctx = egui::Context::default();
            let row = toggle_enabled(key, "private fixture", "untrusted note", on, enabled,
                act(|_, _, _| panic!("focus must never change audio routing")));
            let entry = public_row_label(&row, &cfg, false, 125, None, None).unwrap();
            assert_eq!(entry.0, id);
            // Exercise the retained-pass arbiter only. No backend or speech worker.
            focus_reader::begin(&ctx, true);
            focus_reader::begin_layer(&ctx, Some(scope));
            publish_label_map(&ctx, vec![entry]);
            focus_reader::offer_accessibility(&ctx, id, visible);
            focus_reader::select_with_scope(&ctx, Some(scope), Some(id));
            let expected = if !visible {
                focus_reader::Effect::None
            } else if enabled {
                focus_reader::Effect::Speak(format!("{} {}", t!("Mono Audio"), on_off(on)))
            } else {
                focus_reader::Effect::Speak(t!("Mono Audio").to_owned())
            };
            assert_eq!(focus_reader::end(&ctx, true), expected);
        }
        let wrong_kind = action_row(key, icons::REFRESH, "private fixture", act(|_, _, _| {}));
        assert!(public_row_label(&wrong_kind, &cfg, false, 125, None, None).is_none());
        let unknown = toggle("disp-acc-mono-audio-private", "private fixture", "", true, act(|_, _, _| {}));
        assert!(public_row_label(&unknown, &cfg, false, 125, None, None).is_none());
    }

    #[test]
    fn w52_reader_filter_uses_only_matching_public_feedback_and_visible_choice() {
        use accessibility::ColorblindFilterMode as Mode;
        use FilterOutputFeedback as Status;
        let mut cfg = AccessibilityConfig::default();
        let key = "disp-acc-colorblind";
        let id = Id::unique(("bp-set-row", ACCESSIBILITY, key));
        let make_row = |mode: Mode, note: &str| choice(key, "private fixture", note,
            mode.label(i18n::language()).to_owned(), false, false,
            menu_step(Mode::ALL.map(|m| m.label(i18n::language())),
                Mode::ALL.iter().position(|candidate| *candidate == mode),
                |_,_,_,_| panic!("reader never edits filter")));
        let base = |mode: Mode| format!("{} {}", t!("Colorblind Filter"), mode.label(i18n::language()));
        for (mode, feedback) in [
            (Mode::None, None),
            (Mode::Protanopia, Some(Status::HdrPaused)),
            (Mode::Protanopia, Some(Status::ProtectionOnly)),
            (Mode::Protanopia, Some(Status::Unconfirmed)),
            (Mode::Deuteranopia, Some(Status::DirectScanoutPaused)),
            (Mode::Tritanopia, Some(Status::Approximate)),
        ] {
            cfg.colorblind_mode = mode;
            let row = make_row(mode, filter_row_note(feedback));
            let (actual_id, label) = public_row_label(&row, &cfg, false, 125, None, feedback).unwrap();
            let expected = feedback.map_or_else(|| base(mode), |f| format!("{} · {}", base(mode), f.reason()));
            assert_eq!((actual_id, label.clone()), (id, expected.clone()));
            // The ordinary final-focus arbiter alone may speak this public
            // label. Construction and a clipped/covered control do not speak.
            use crate::bigpicture::focus::reader as focus_reader;
            let scope = focus_reader::Scope { owner: 1, login: 2, visit: 3, layer: focus_reader::Layer::Page };
            for visible in [true, false] {
                let ctx = egui::Context::default();
                focus_reader::begin(&ctx, true);
                focus_reader::begin_layer(&ctx, Some(scope));
                publish_label_map(&ctx, vec![(id, label.clone())]);
                focus_reader::offer_accessibility(&ctx, id, visible);
                focus_reader::select_with_scope(&ctx, Some(scope), Some(id));
                assert_eq!(focus_reader::end(&ctx, true), if visible {
                    focus_reader::Effect::Speak(expected.clone())
                } else { focus_reader::Effect::None });
            }
            let mut stale = make_row(mode, filter_row_note(feedback));
            if let Row::Choice { step, .. } = &mut stale {
                step.menu.as_mut().unwrap().selected = Some((Mode::ALL.iter().position(|m| *m == mode).unwrap() + 1) % Mode::ALL.len());
            }
            assert!(public_row_label(&stale, &cfg, false, 125, None, feedback).is_none());
            assert!(public_row_label(&make_row(mode, "private provider data"), &cfg, false, 125, None, feedback).is_none());
            if mode != Mode::None {
                assert!(public_row_label(&make_row(Mode::None, filter_row_note(feedback)), &cfg, false, 125, None, feedback).is_none());
                assert!(public_row_label(&row, &cfg, false, 125, None, None).is_none());
            }
        }
        cfg.colorblind_mode = Mode::None;
        let wrong = make_row(Mode::None, filter_row_note(Some(Status::HdrPaused)));
        assert!(public_row_label(&wrong, &cfg, false, 125, None, Some(Status::HdrPaused)).is_none());
        let wrong = action_row(key, icons::REFRESH, "private fixture", act(|_,_,_| {}));
        assert!(public_row_label(&wrong, &cfg, false, 125, None, None).is_none());
    }

    #[test]
    fn w50_reader_public_keys_are_explicit_and_never_accept_private_strings(){
        let cfg=AccessibilityConfig::default();
        for key in ["disp-acc-text-scale","disp-acc-high-contrast","disp-acc-reduced-motion","disp-acc-colorblind",
            "disp-scale-save","disp-scale-cancel","disp-reader-enabled","disp-reader-volume","disp-reader-rate","disp-reader-pitch",
            LANGUAGE_ROW]{
            assert!(label_for_key(key,&cfg,false,125).is_some());
        }
        for key in ["account-name","chat-message","osk-input","pin","password","game-title","disp-reader-private",
            "disp-reader-volume-secret","disp-reader-language-secret","arbitrary text"]{
            assert!(label_for_key(key,&cfg,false,125).is_none());
        }
    }
}
