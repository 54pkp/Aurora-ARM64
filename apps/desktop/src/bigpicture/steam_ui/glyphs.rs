//! Vector-drawn SteamOS Game Mode gamepad glyph engine (`.FooterGlyphSize`, `25px`).
//!
//! Renders 100% vector `egui::Painter` controller badges so ARM64 Linux never
//! produces emoji/symbol tofu (`···`, `☰`, `×`, `○`, `□`, `△`) and gamepad mode
//! never leaks keyboard strings (`M`, `Q/E`, `Enter`, `Esc`, `F2`, `Tab`).

use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke, StrokeKind,
    pos2, vec2,
};
use ui::widgets as w;

use super::super::focus::Dir;
use super::super::input::{ButtonHintMode, Device, Press};
use super::super::paint::GlyphFamily;
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::primitives::{corner_radius, rect_is_finite, sanitize_scale};

include!("glyph_paint.rs");

/// Gamepad-first input-mode resolution for `ActiveSkin::SteamGameMode`.
/// Prevents stray/synthetic keyboard events on Odin 3 / handhelds from flipping
/// the bottom action bar to `M / Q/E / Enter / Esc / F2`.
pub(crate) fn effective_steam_pad_mode(
    pref: ButtonHintMode,
    deck_mode: bool,
    pads: usize,
    device: Device,
    odin_session: bool,
) -> bool {
    match pref {
        ButtonHintMode::Controller => true,
        ButtonHintMode::Keyboard => false,
        ButtonHintMode::Auto => {
            odin_session || deck_mode || pads > 0 || matches!(device, Device::Pad)
        }
    }
}

/// Last positively observed input modality for presentation, not for
/// physical action mapping. Unproved/synthetic navigation keeps the existing
/// handheld gamepad-first fallback.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HintInputContext { #[default] Unproved, Pad, Keyboard, Mouse, Touch, Neutral }

impl HintInputContext {
    pub(crate) fn observe(
        events: &[egui::Event],
        mapped_key: impl Fn(egui::Key) -> bool,
    ) -> Option<Self> {
        use egui::{Event, PointerButton, TouchPhase};

        events.iter().enumerate().rev().find_map(|(index, event)| match event {
            Event::Touch { phase: TouchPhase::Start, .. } => Some(Self::Touch),
            Event::PointerButton { pos, button, pressed: true, .. } => {
                let same_touch_start = |event: &Event| matches!(
                    event,
                    Event::Touch { phase: TouchPhase::Start, pos: at, .. } if at == pos
                );
                // egui-winit projects a touch start as a primary down at the
                // same point, normally immediately after its PointerMoved.
                // Move/End/Cancel don't emit downs. A separate mouse edge
                // must remain eligible even in a batch containing touch.
                let before = &events[..index];
                let mirror = *button == PointerButton::Primary && match before {
                    [.., start, Event::PointerMoved(at)] if at == pos => same_touch_start(start),
                    [.., start] => same_touch_start(start),
                    [] => false,
                };
                (!mirror).then_some(Self::Mouse)
            }
            Event::Key {
                key, physical_key: Some(_), pressed: true, repeat: false, modifiers, ..
            } if *modifiers == egui::Modifiers::NONE && mapped_key(*key) => Some(Self::Keyboard),
            _ => None,
        })
    }
}

pub(crate) fn effective_steam_pad_mode_for_input(pref:ButtonHintMode, deck_mode:bool,
    pads:usize, device:Device, odin_session:bool, context:HintInputContext)->bool {
    if pref!=ButtonHintMode::Auto {
        return effective_steam_pad_mode(pref,deck_mode,pads,device,odin_session);
    }
    match context {
        HintInputContext::Keyboard | HintInputContext::Mouse => false,
        HintInputContext::Pad => true,
        // Touch is direct activation, not a physical keyboard. Keep the
        // handheld/controller fallback when available; with no physical
        // controller use the existing desktop legend.
        HintInputContext::Touch | HintInputContext::Neutral => odin_session || deck_mode || pads>0,
        HintInputContext::Unproved => effective_steam_pad_mode(pref,deck_mode,pads,device,odin_session),
    }
}

/// Capture the active family and A/B display swap from one supplied live
/// observation. A/B ink changes only; logical Press and capability badges
/// remain independent.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) struct PromptPresentation {
    pub(crate) family: GlyphFamily,
    swap_face_ink: bool,
}

impl PromptPresentation {
    pub(crate) fn capture(pad_mode:bool,steam_skin:bool,
        observe_pad:impl FnOnce()->(Option<GlyphFamily>,bool))->Self {
        if !pad_mode { return Self{family:GlyphFamily::Keyboard,swap_face_ink:false}; }
        let (live_family,swapped_ab)=observe_pad();
        let fallback=GlyphFamily::from_pad_mode(true,swapped_ab);
        Self {
            family:if steam_skin {live_family.unwrap_or(fallback)} else {fallback},
            swap_face_ink:live_family.is_some()&&swapped_ab,
        }
    }
    pub(crate) fn glyph(self,press:Press)->SteamGlyph {
        let display=match (press,self.swap_face_ink) {
            (Press::A,true)=>Press::B,(Press::B,true)=>Press::A,_=>press,
        };
        SteamGlyph::from_press(display,self.family)
    }
    pub(crate) fn gesture_key(self)->(GlyphFamily,bool){(self.family,self.swap_face_ink)}
}

impl SteamGlyph {
    /// Map a logical `Press` + `GlyphFamily` to a canonical `SteamGlyph`.
    /// INVARIANT: When `family != GlyphFamily::Keyboard`, MUST NEVER return `SteamGlyph::KeyCap(_)`.
    /// Constructs every variant of `SteamGlyph` across all `Press` arms so 0 variants are dead.
    pub(crate) fn from_press(press: Press, family: GlyphFamily) -> Self {
        if matches!(family, GlyphFamily::Keyboard) {
            return match press {
                Press::A => Self::KeyCap("Enter"),
                Press::B => Self::KeyCap("Esc"),
                Press::X => Self::KeyCap("X"),
                Press::Y => Self::KeyCap("Y"),
                Press::Lb => Self::KeyCap("Q"),
                Press::Rb => Self::KeyCap("E"),
                Press::Lt => Self::KeyCap("["),
                Press::Rt => Self::KeyCap("]"),
                Press::L3 => Self::KeyCap("L3"),
                Press::R3 => Self::KeyCap("R3"),
                Press::Start => Self::KeyCap("M"),
                Press::Select => Self::KeyCap("Tab"),
                Press::QuickAccess => Self::KeyCap("F2"),
                Press::Move(Dir::Left | Dir::Right) => Self::KeyCap("←/→"),
                Press::Move(Dir::Up | Dir::Down) => Self::KeyCap("↑/↓"),
                Press::Scroll(_) => Self::KeyCap("Scroll"),
                // `input::key_map` binds the keyboard menu action to Home.
                Press::Guide => Self::KeyCap("Home"),
                Press::ToggleOsk
                | Press::Screenshot
                | Press::SaveClip
                | Press::BrightnessStep(_)
                | Press::VolumeStep(_)
                | Press::VolumeMute
                | Press::ToggleMagnifier
                | Press::ForceQuitPrompt => Self::KeyCap("Guide"),
            };
        }

        match press {
            Press::A => Self::FaceConfirm,
            Press::B => Self::FaceBack,
            Press::X => Self::FaceX,
            Press::Y => Self::FaceY,
            Press::Lb => Self::Lb,
            Press::Rb => Self::Rb,
            Press::Lt => Self::Lt,
            Press::Rt => Self::Rt,
            Press::L3 => Self::L3,
            Press::R3 => Self::R3,
            Press::Start => Self::Menu,
            Press::Select => Self::View,
            Press::QuickAccess => Self::QuickAccess,
            Press::Move(Dir::Left | Dir::Right) => Self::DpadHoriz,
            Press::Move(Dir::Up | Dir::Down) => Self::DpadVert,
            Press::Scroll(_) => Self::RStick,
            Press::BrightnessStep(_) => Self::LStick,
            Press::Guide
            | Press::ToggleOsk
            | Press::Screenshot
            | Press::SaveClip
            | Press::ToggleMagnifier
            | Press::VolumeStep(_)
            | Press::VolumeMute
            | Press::ForceQuitPrompt => Self::Steam,
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    // This integration test needs the native input-to-glyph host; the
    // shared painter is also included by renderer-only test hosts.
    #[test]
    fn touch_then_accepted_pad_repaints_auxiliary_prompts_without_stale_keychord() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1350.0, 180.0));
        let ctx = egui::Context::default();
        crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        // An actual touch event, then an accepted pad edge supplied by the caller.
        let tap = Event::Touch {
            device_id: TouchDeviceId(7),
            id: TouchId(4),
            phase: TouchPhase::Start,
            pos: pos2(33.0, 90.0),
            force: None,
        };
        let touch = HintInputContext::observe(&[tap], |_| false).unwrap();
        assert_eq!(touch, HintInputContext::Touch);
        let chord = SteamGlyph::key_chord("Ctrl+Alt+F10").expect("ASCII chord");
        let label = "Maintenir pour ouvrir les commandes supplémentaires";
        for (mode, connected, dpr, scale) in
            [(touch, 0, 1.42, 1.0), (HintInputContext::Pad, 1, 1.42, 1.5)]
        {
            let pad = effective_steam_pad_mode_for_input(
                ButtonHintMode::Auto,
                false,
                connected,
                Device::Keyboard,
                false,
                mode,
            );
            assert_eq!(pad, connected > 0);
            let live =
                PromptPresentation::capture(pad, true, || (Some(GlyphFamily::SteamDeck), false));
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpr);
            let mut occupied = Vec::new();
            let mut out = ctx.run_ui(input, |ui| {
                let p = ui.painter();
                let mut x = 24.0;
                for (press, caption, style) in [
                    (Press::Guide, label, GlyphStyle::PressedFlash),
                    (Press::Start, "", GlyphStyle::FooterLight),
                    (Press::Select, "", GlyphStyle::FooterLight),
                    (Press::QuickAccess, "", GlyphStyle::FooterLight),
                ] {
                    let glyph = if press == Press::Guide && !pad {
                        chord
                    } else {
                        live.glyph(press)
                    };
                    let rect = paint_prompt_item(
                        p,
                        pos2(x, 48.0),
                        glyph,
                        caption,
                        live.family,
                        style,
                        scale,
                    );
                    assert!(
                        (measure_prompt_item(p, glyph, caption, live.family, scale) - rect.width())
                            .abs()
                            < 0.02
                    );
                    x = rect.right() + 3.0;
                    occupied.push(rect);
                }
            });
            textures.finish(&mut out);
            assert_eq!(occupied.len(), 4);
            assert!(occupied.windows(2).all(|p| p[0].right() < p[1].left()));
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                if let Shape::Text(text) = &clipped.shape {
                    texts.push(text.galley.job.text.clone());
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    assert!(
                        occupied
                            .iter()
                            .any(|rect| rect.expand(0.04).contains_rect(ink))
                    );
                }
            }
            assert!(texts.contains(&label.to_uppercase()));
            assert_eq!(texts.iter().any(|s| s == "Ctrl+Alt+F10"), !pad);
            assert_eq!(texts.iter().any(|s| s == "STEAM"), pad);
            if pad {
                assert_eq!(
                    [Press::Start, Press::Select, Press::QuickAccess]
                        .map(|press| live.glyph(press)),
                    [SteamGlyph::Menu, SteamGlyph::View, SteamGlyph::QuickAccess]
                );
            }
        }
    }

    #[test]
    fn w53_m49w_localized_footer_keeps_live_face_ink_and_focus_at_fractional_scale() {
        use egui::{Event, Key, Modifiers, TouchDeviceId, TouchId, TouchPhase};

        for dpr in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(520.0, 140.0));
            let bar = Rect::from_min_max(pos2(20.25, 68.5), pos2(501.5, 129.25));
            let center = bar.center().y;
            let touch = Event::Touch {
                device_id: TouchDeviceId(3), id: TouchId(4),
                phase: TouchPhase::Start, pos: pos2(80.0, 32.0), force: None,
            };
            let escape = Event::Key {
                key: Key::Escape, physical_key: Some(Key::Escape),
                pressed: true, repeat: false, modifiers: Modifiers::NONE,
            };
            // A pad edge comes from the caller; the local part is real egui
            // modality observation, per-frame presentation and paint.
            let frames = [
                (true, None, false, ["Select", "Back"], ["A", "B"], 0),
                (false, Some(touch), true, ["Sélectionner", "Retour"], ["B", "A"], 1),
                (false, Some(escape), true, ["Выбрать", "Назад"], ["Enter", "Esc"], 0),
                (true, None, true, ["Seleccionar", "Atrás"], ["B", "A"], 1),
                (true, None, false, ["选择", "返回"], ["A", "B"], 0),
            ];
            let mut last = HintInputContext::Unproved;
            let mut widths = Vec::new();
            for (frame, (pad, edge, swap, labels, inks, flash)) in frames.into_iter().enumerate() {
                let mut input = egui::RawInput {
                    screen_rect: Some(screen), events: edge.into_iter().collect(), ..Default::default()
                };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                    .native_pixels_per_point = Some(dpr);
                let labels_upper = labels.map(str::to_uppercase);
                let mut rows = [(Rect::NOTHING, 0.0); 2];
                let mut out = ctx.run_ui(input, |ui| {
                    if pad {
                        last = HintInputContext::Pad;
                    } else {
                        last = ui.input(|i| HintInputContext::observe(&i.events, |k| k == Key::Escape)).unwrap_or(last);
                    }
                    let mode = effective_steam_pad_mode_for_input(
                        ButtonHintMode::Auto, true, 1, Device::Pad, false, last,
                    );
                    let pres = PromptPresentation::capture(mode, true, || (Some(GlyphFamily::Xbox), swap));
                    let p = ui.painter().with_clip_rect(bar);
                    super::super::footer_wash::paint_home_footer_wash(&p, bar);
                    let mut right = bar.right() - 3.0;
                    for j in [1, 0] {
                        let glyph = pres.glyph([Press::A, Press::B][j]);
                        let width = measure_prompt_item(&p, glyph, labels[j], pres.family, 1.42);
                        let style = if j == flash { GlyphStyle::PressedFlash } else { GlyphStyle::FooterLight };
                        let row = paint_prompt_item(
                            &p, pos2(right - width, center), glyph, labels[j], pres.family, style, 1.42,
                        );
                        rows[j] = (row, width);
                        right = row.left() - 4.0;
                    }
                });
                textures.finish(&mut out);
                assert!((out.pixels_per_point - dpr).abs() < 0.01);
                assert!(rows[0].0.right() < rows[1].0.left(), "frame {frame} order");
                for (j, (row, width)) in rows.into_iter().enumerate() {
                    assert!(bar.contains_rect(row), "frame {frame}: full action should fit");
                    assert!((row.width() - width).abs() < 0.05, "frame {frame}: width drift");
                    let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        Shape::Text(t) if row.contains_rect(t.visual_bounding_rect()) =>
                            Some((t.galley.job.text.as_str(), t.visual_bounding_rect(), shape.clip_rect,
                                t.galley.rect.translate(t.pos.to_vec2()))),
                        _ => None,
                    }).collect::<Vec<_>>();
                    assert_eq!(texts.iter().map(|x| x.0).collect::<Vec<_>>(),
                        [inks[j], labels_upper[j].as_str()], "frame {frame}: action {j}");
                    assert!(texts[0].1.right() < texts[1].1.left(), "frame {frame}: glyph/caption overlap");
                    for (part, (_, ink, clip, line)) in texts.into_iter().enumerate() {
                        assert!(ink.is_positive() && clip.contains_rect(ink), "frame {frame}: clipped ink");
                        // Accent/descender ink need not be symmetric around a
                        // typographic line. The badge checks physical ink;
                        // the caption checks the union used to center it.
                        let aligned = if part == 0 { ink } else { ink.union(line) };
                        assert!((aligned.center().y - center).abs() * dpr <= 2.5,
                            "frame {frame}: baseline {aligned:?}");
                    }
                }
                let flashes = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15 => Some(r.rect),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(flashes, [rows[flash].0], "frame {frame}: stale/missing flash");
                widths.push(rows[0].1);
            }
            assert!(widths[1] > widths[0] + 10.0 && widths[1] > widths[4] + 10.0,
                "localized long captions must renegotiate width: {widths:?}");
        }
    }

    #[test]
    fn w53_m29g_footer_observes_independent_mouse_edges_in_mixed_batches() {
        use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        use HintInputContext::{Keyboard, Mouse, Touch};

        let finger = pos2(40.0, 40.0);
        let mouse = pos2(71.0, 51.0);
        let touch = |phase| Event::Touch {
            device_id: TouchDeviceId(7),
            id: TouchId(1),
            phase,
            pos: finger,
            force: None,
        };
        let pointer = |pos, button, pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mouse_down = || pointer(mouse, PointerButton::Primary, true);
        let mirror = || pointer(finger, PointerButton::Primary, true);
        let key = || Event::Key {
            key: Key::Home,
            physical_key: Some(Key::Home),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let observe = |events: &[Event]| HintInputContext::observe(events, |k| k == Key::Home);

        // native start and its same-coordinate pointer projection
        let tap = || vec![touch(TouchPhase::Start), Event::PointerMoved(finger), mirror()];
        assert_eq!(observe(&tap()), Some(Touch));
        assert_eq!(observe(&[touch(TouchPhase::Start), mirror()]), Some(Touch));
        let mut latest_mouse = tap();
        latest_mouse.push(mouse_down());
        assert_eq!(observe(&latest_mouse), Some(Mouse));
        let mut latest_touch = vec![mouse_down()];
        latest_touch.extend(tap());
        assert_eq!(observe(&latest_touch), Some(Touch));

        for phase in [TouchPhase::Move, TouchPhase::End, TouchPhase::Cancel] {
            assert_eq!(observe(&[touch(phase), mouse_down()]), Some(Mouse));
            assert_eq!(observe(&[mouse_down(), touch(phase)]), Some(Mouse));
            // Coordinates alone cannot suppress a real down: these touch phases
            // do not emit one, even when the mouse is at the same location.
            assert_eq!(observe(&[touch(phase), mirror()]), Some(Mouse));
        }
        assert_eq!(
            observe(&[touch(TouchPhase::End), pointer(finger, PointerButton::Primary, false), Event::PointerGone]),
            None
        );
        assert_eq!(
            observe(&[touch(TouchPhase::Start), pointer(finger, PointerButton::Secondary, true)]),
            Some(Mouse)
        );

        let mut latest_key = tap();
        latest_key.extend([mouse_down(), key()]);
        assert_eq!(observe(&latest_key), Some(Keyboard));
        let mut key_then_touch = vec![key()];
        key_then_touch.extend(tap());
        assert_eq!(observe(&key_then_touch), Some(Touch));
    }

    #[test]
    fn m49g_footer_mixed_input_keeps_last_edge_and_repaints_chord_fallback() {
        use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for dpr in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let finger = pos2(186.0, 110.0);
            let touch = |phase| Event::Touch {
                device_id: TouchDeviceId(1),
                id: TouchId(2),
                phase,
                pos: finger,
                force: None,
            };
            let projected = |pressed| Event::PointerButton {
                pos: finger,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let key = |key, physical_key, repeat, modifiers| Event::Key {
                key,
                physical_key,
                pressed: true,
                repeat,
                modifiers,
            };
            let release = Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            let chord = SteamGlyph::key_chord("Shift+Ctrl+K").expect("configured keyboard chord");
            // Accepted pad edges are already scoped by the caller. A raw event
            // batch proving no fresh source must not replace the last modality.
            let steps = [
                (
                    true,
                    vec![],
                    HintInputContext::Pad,
                    GlyphFamily::Xbox,
                    "B",
                    None,
                ),
                (
                    false,
                    vec![Event::PointerMoved(pos2(186.1, 110.1))],
                    HintInputContext::Pad,
                    GlyphFamily::Xbox,
                    "B",
                    None,
                ),
                (
                    false,
                    vec![
                        touch(TouchPhase::Start),
                        Event::PointerMoved(finger),
                        projected(true),
                    ],
                    HintInputContext::Touch,
                    GlyphFamily::Xbox,
                    "B",
                    None,
                ),
                (
                    false,
                    vec![touch(TouchPhase::End), projected(false), Event::PointerGone],
                    HintInputContext::Touch,
                    GlyphFamily::Xbox,
                    "B",
                    None,
                ),
                (
                    false,
                    vec![key(Key::Escape, Some(Key::Escape), false, Modifiers::NONE)],
                    HintInputContext::Keyboard,
                    GlyphFamily::Keyboard,
                    "Esc",
                    Some(chord),
                ),
                (
                    false,
                    vec![
                        Event::PointerMoved(pos2(186.2, 110.2)),
                        key(Key::Escape, None, false, Modifiers::NONE),
                        key(Key::Home, Some(Key::Home), false, Modifiers::CTRL),
                        key(Key::F12, Some(Key::F12), false, Modifiers::NONE),
                        key(Key::Escape, Some(Key::Escape), true, Modifiers::NONE),
                        release,
                    ],
                    HintInputContext::Keyboard,
                    GlyphFamily::Keyboard,
                    "Esc",
                    None,
                ),
                (
                    true,
                    vec![],
                    HintInputContext::Pad,
                    GlyphFamily::Nintendo,
                    "A",
                    None,
                ),
                (
                    false,
                    vec![Event::PointerMoved(pos2(186.3, 110.3))],
                    HintInputContext::Pad,
                    GlyphFamily::Nintendo,
                    "A",
                    None,
                ),
            ];
            let mut last = HintInputContext::Unproved;
            let mut live = GlyphFamily::Xbox;
            let map = super::super::super::input::key_map(false);
            for (
                frame,
                (accepted_pad, events, wanted_hint, wanted_family, back_ink, configured_chord),
            ) in steps.into_iter().enumerate()
            {
                if accepted_pad {
                    last = HintInputContext::Pad;
                    live = wanted_family;
                }
                let mut raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 220.0))),
                    events,
                    ..Default::default()
                };
                raw.viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .native_pixels_per_point = Some(dpr);
                let mut occupied = Vec::new();
                let mut out = ctx.run_ui(raw, |ui| {
                    occupied.clear();
                    let observed = ui.input(|input| {
                        HintInputContext::observe(&input.events, |k| {
                            map.iter().any(|(key, _)| *key == k)
                        })
                    });
                    if !accepted_pad {
                        last = observed.unwrap_or(last);
                    }
                    assert_eq!(last, wanted_hint, "frame {frame}: source");
                    let pad_mode = effective_steam_pad_mode_for_input(
                        ButtonHintMode::Auto,
                        true,
                        1,
                        Device::Pad,
                        true,
                        last,
                    );
                    let presentation = PromptPresentation::capture(pad_mode, true, || {
                        assert!(pad_mode, "desktop presentation must not consult live pad");
                        (Some(live), false)
                    });
                    assert_eq!(presentation.family, wanted_family, "frame {frame}: family");
                    let menu = if pad_mode {
                        presentation.glyph(Press::Guide)
                    } else {
                        configured_chord.unwrap_or_else(|| presentation.glyph(Press::Guide))
                    };
                    for (x, glyph, label) in [
                        (20.0, presentation.glyph(Press::B), "Retour"),
                        (185.0, menu, "Menu"),
                    ] {
                        let painter = ui.painter();
                        let at = pos2(x, 30.0);
                        let rect = paint_prompt_item(
                            painter,
                            at,
                            glyph,
                            label,
                            presentation.family,
                            GlyphStyle::FooterLight,
                            1.5,
                        );
                        assert!(
                            (rect.width()
                                - measure_prompt_item(
                                    painter,
                                    glyph,
                                    label,
                                    presentation.family,
                                    1.5,
                                ))
                            .abs()
                                < 0.05
                        );
                        occupied.push(rect);
                    }
                });
                textures.finish(&mut out);
                assert!((out.pixels_per_point - dpr).abs() < 0.01);
                assert!(!occupied[0].intersects(occupied[1]));
                let text_at = |rect: Rect| {
                    out.shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            Shape::Text(text)
                                if rect.contains_rect(text.visual_bounding_rect()) =>
                            {
                                assert!(shape.clip_rect.contains_rect(text.visual_bounding_rect()));
                                Some(text.galley.job.text.as_str())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    text_at(occupied[0]),
                    [back_ink, "RETOUR"],
                    "frame {frame}: Back ink"
                );
                let menu_ink = text_at(occupied[1]);
                if wanted_family == GlyphFamily::Keyboard {
                    let expected = if configured_chord.is_some() {
                        "Shift+Ctrl+K"
                    } else {
                        "Home"
                    };
                    assert_eq!(menu_ink, [expected, "MENU"], "frame {frame}: menu ink");
                } else {
                    assert!(menu_ink.contains(&"MENU"));
                    assert!(!menu_ink.contains(&"Home") && !menu_ink.contains(&"Shift+Ctrl+K"));
                }
            }
        }
    }
    fn collect_shape<'a>(shape: &'a Shape, out: &mut Vec<&'a Shape>) {
        if let Shape::Vec(children) = shape {
            for child in children {
                collect_shape(child, out);
            }
        } else {
            out.push(shape);
        }
    }

    fn run_shapes(screen: Rect, mut draw: impl FnMut(&Painter)) -> Vec<Shape> {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_bold(12.0).family, egui::FontFamily::Name("bold".into())] {
            fonts.families.entry(family).or_insert_with(|| fallback.clone());
        }
        ctx.set_fonts(fonts);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| draw(ui.painter()),
        );
        textures.finish(&mut out);
        let mut flat = Vec::new();
        for clipped in &out.shapes {
            collect_shape(&clipped.shape, &mut flat);
        }
        flat.into_iter().cloned().collect()
    }

    fn emitted_texts(shapes: &[Shape]) -> Vec<String> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            })
            .collect()
    }

    fn assert_shapes_finite(shapes: &[Shape]) {
        for shape in shapes {
            match shape {
                Shape::Rect(r) => {
                    assert!(rect_is_finite(r.rect), "non-finite rect shape: {:?}", r.rect);
                    assert!(r.stroke.width.is_finite(), "non-finite rect stroke width");
                }
                Shape::Circle(c) => {
                    assert!(
                        c.center.x.is_finite()
                            && c.center.y.is_finite()
                            && c.radius.is_finite()
                            && c.radius >= 0.0,
                        "non-finite circle shape: {c:?}"
                    );
                    assert!(c.stroke.width.is_finite(), "non-finite circle stroke width");
                }
                Shape::LineSegment { points, stroke } => {
                    assert!(
                        points[0].x.is_finite()
                            && points[0].y.is_finite()
                            && points[1].x.is_finite()
                            && points[1].y.is_finite()
                            && stroke.width.is_finite(),
                        "non-finite line segment"
                    );
                }
                Shape::Path(path) => {
                    for pt in &path.points {
                        assert!(pt.x.is_finite() && pt.y.is_finite(), "non-finite path point: {pt:?}");
                    }
                    assert!(path.stroke.width.is_finite(), "non-finite path stroke width");
                }
                Shape::Text(t) => {
                    assert!(t.pos.x.is_finite() && t.pos.y.is_finite(), "non-finite text pos");
                }
                Shape::Mesh(m) => {
                    for v in &m.vertices {
                        assert!(
                            v.pos.x.is_finite() && v.pos.y.is_finite(),
                            "non-finite mesh vertex: {:?}",
                            v.pos
                        );
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn wave3_rounded_faces_scale_equally_and_honor_live_contrast_for_every_pad() {
        // The picture's incoming scale already includes the text-scale setting;
        // do not apply it a second time in either measuring or painting.
        for family in [GlyphFamily::Xbox, GlyphFamily::SteamDeck, GlyphFamily::Nintendo, GlyphFamily::PlayStation] {
            for s in [1.0, 1.25, 1.5] {
                let h = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
                let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(h, h));
                let shapes = run_shapes(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 200.0)), |p| {
                    p.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), true));
                    assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, family, h, s), h);
                    paint_glyph(p, rect, SteamGlyph::FaceConfirm, family, GlyphStyle::OdinFooterLight, s);
                });
                assert!(shapes.iter().any(|sh| matches!(sh, Shape::Rect(rr) if rr.rect == rect
                    && rr.fill == Color32::WHITE && rr.corner_radius.nw > 0)));
            }
            for style in [GlyphStyle::FooterLight, GlyphStyle::OdinFooterLight, GlyphStyle::PressedFlash, GlyphStyle::TabFlank] {
                let (fill, ink) = badge_colors(SteamGlyph::FaceConfirm, family, style, true);
                assert!(crate::bigpicture::steam_skin::wcag_contrast_ratio(fill, ink) >= 7.0);
            }
        }
    }

    #[test]
    fn w52_tc_pin_footer_keeps_options_semantics_and_compact_ink() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 160.0));
        let badges = [
            (GlyphFamily::SteamDeck, SteamGlyph::Menu, None),
            (GlyphFamily::Xbox, SteamGlyph::XboxStart, None),
            (GlyphFamily::Xbox, SteamGlyph::View, None),
            (GlyphFamily::SteamDeck, SteamGlyph::QuickAccess, None),
            (GlyphFamily::SteamDeck, SteamGlyph::Steam, Some("STEAM")),
            (GlyphFamily::SteamDeck, SteamGlyph::FaceConfirm, Some("A")),
            (GlyphFamily::SteamDeck, SteamGlyph::FaceBack, Some("B")),
            (GlyphFamily::Xbox, SteamGlyph::FaceX, Some("X")),
            (GlyphFamily::Xbox, SteamGlyph::FaceY, Some("Y")),
        ];
        for s in [1.0, 1.25, 1.5] {
            for fit in [1.0, 0.39] {
                for style in [GlyphStyle::OdinHomeDeckLight, GlyphStyle::PressedFlash] {
                    for (family, glyph, expected) in badges {
                        let mut cell = Rect::NOTHING;
                        let shapes = run_shapes(screen, |p| {
                            let height = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
                            let width = measure_glyph(p, glyph, family, height, s);
                            cell = Rect::from_min_size(pos2(20.0, 40.0), vec2(width, height) * fit);
                            paint_glyph(p, cell, glyph, family, style, s);
                        });
                        assert!(!shapes.is_empty(), "{family:?} {glyph:?} {fit} {style:?}");
                        let clip = cell.expand(0.05);
                        assert!(
                            shapes.iter().all(|shape| clip.contains_rect(shape.visual_bounding_rect())),
                            "{family:?} {glyph:?} escaped {cell:?} at {fit} {style:?}"
                        );
                        assert_eq!(
                            emitted_texts(&shapes),
                            expected.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                        );
                        if matches!(glyph, SteamGlyph::Menu | SteamGlyph::XboxStart) {
                            let (_, ink) = badge_colors(glyph, family, style, false);
                            let bars: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                                Shape::Rect(bar) if bar.fill == ink => Some(bar.rect),
                                _ => None,
                            }).collect();
                            assert_eq!(bars.len(), 3, "{family:?} must show Options, never Play");
                            assert!(bars.windows(2).all(|pair| pair[0].bottom() < pair[1].top()));
                            assert!(shapes.iter().any(|shape| matches!(shape, Shape::Rect(badge)
                                if badge.fill != ink && badge.rect.height() < cell.height()
                                && bars.iter().all(|bar| badge.rect.contains_rect(*bar)))));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_nintendo_aux_glyphs_remain_distinct_in_mixed_chord_ink() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 200.0));
        let family = GlyphFamily::Nintendo;
        let presses = [Press::Guide, Press::Lb, Press::Rb, Press::Select, Press::Start];
        assert_eq!(
            presses.map(|press| SteamGlyph::from_press(press, family)),
            [SteamGlyph::Steam, SteamGlyph::Lb, SteamGlyph::Rb, SteamGlyph::View, SteamGlyph::Menu],
        );
        for scale in [1.0, 1.5] {
            for fit in [0.39, 1.0] {
                for (contrast, style) in [
                    (false, GlyphStyle::FooterLight),
                    (false, GlyphStyle::PressedFlash),
                    (true, GlyphStyle::FooterLight),
                ] {
                    let mut cells = Vec::new();
                    let shapes = run_shapes(screen, |p| {
                        p.ctx().data_mut(|d| d.insert_temp(
                            egui::Id::unique("aurora_decky_live_high_contrast"), contrast,
                        ));
                        cells.clear();
                        let mut x = 20.0;
                        for press in presses {
                            let glyph = SteamGlyph::from_press(press, family);
                            let h = SpMetrics::FOOTER_GLYPH_HEIGHT * scale;
                            let width = measure_glyph(p, glyph, family, h, scale);
                            let cell = Rect::from_min_size(pos2(x, 40.0), vec2(width, h) * fit);
                            paint_glyph(p, cell, glyph, family, style, scale);
                            cells.push(cell);
                            x = cell.right() + 10.0;
                        }
                    });
                    assert_eq!(cells.len(), 5);
                    assert!(cells.windows(2).all(|pair| pair[0].right() < pair[1].left()));
                    let labels = emitted_texts(&shapes);
                    if fit == 1.0 {
                        assert_eq!(labels, ["HOME", "L", "R"].map(str::to_owned));
                    } else {
                        assert!(labels.iter().all(|label| ["HOME", "L", "R"].contains(&label.as_str())));
                    }
                    for (index, glyph, bars) in [(3, SteamGlyph::View, 1), (4, SteamGlyph::Menu, 2)] {
                        let cell = cells[index];
                        let (fill, ink) = badge_colors(glyph, family, style, contrast);
                        let plate = shapes.iter().find_map(|shape| match shape {
                            Shape::Rect(r) if r.fill == fill && cell.contains_rect(r.rect) => Some(r.rect),
                            _ => None,
                        }).expect("current action plate");
                        let marks: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                            Shape::Rect(r) if r.fill == ink && plate.contains_rect(r.rect) => Some(r.rect),
                            _ => None,
                        }).collect();
                        assert_eq!(marks.len(), bars);
                        assert!(marks.iter().all(|r| r.center().distance(plate.center()) < 0.05));
                        assert!(marks[0].width() > marks[0].height());
                        if bars == 2 {
                            assert!(marks[1].height() > marks[1].width());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn gamepad_families_never_emit_keycaps_or_keyboard_strings() {
        let all_presses = [
            Press::Move(Dir::Up),
            Press::Move(Dir::Down),
            Press::Move(Dir::Left),
            Press::Move(Dir::Right),
            Press::A,
            Press::B,
            Press::X,
            Press::Y,
            Press::Lb,
            Press::Rb,
            Press::Lt,
            Press::Rt,
            Press::L3,
            Press::R3,
            Press::Scroll(1),
            Press::Scroll(-1),
            Press::Start,
            Press::Select,
            Press::Guide,
            Press::QuickAccess,
            Press::ToggleOsk,
            Press::Screenshot,
            Press::SaveClip,
            Press::BrightnessStep(1),
            Press::BrightnessStep(-1),
            Press::ToggleMagnifier,
            Press::ForceQuitPrompt,
        ];
        let gamepad_families = [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Nintendo,
        ];
        let forbidden_exact = ["Enter", "Esc", "M", "F2", "Q", "E", "Tab", "Backspace"];
        let forbidden_substrings = ["Enter", "Esc", "F2", "Tab", "Backspace"];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0));

        for family in gamepad_families {
            for press in all_presses {
                let glyph = SteamGlyph::from_press(press, family);
                assert!(
                    !matches!(glyph, SteamGlyph::KeyCap(_)),
                    "gamepad family {family:?} must never emit KeyCap for {press:?}"
                );
                let shapes = run_shapes(screen, |p| {
                    let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                    let w = measure_glyph(p, glyph, family, h, 1.0);
                    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(w, h));
                    paint_glyph(p, rect, glyph, family, GlyphStyle::FooterLight, 1.0);
                });
                for text in emitted_texts(&shapes) {
                    assert!(
                        !forbidden_exact
                            .iter()
                            .any(|bad| text.eq_ignore_ascii_case(bad)),
                        "gamepad glyph {glyph:?} ({family:?}) emitted forbidden keyboard token {text:?}"
                    );
                    assert!(
                        !forbidden_substrings.iter().any(|bad| text.contains(bad)),
                        "gamepad glyph {glyph:?} ({family:?}) contained forbidden keyboard string {text:?}"
                    );
                }
            }
        }

        // Explicit Keyboard family maps to KeyCap variants.
        assert_eq!(
            SteamGlyph::from_press(Press::A, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Enter")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::B, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Esc")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Start, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("M")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::QuickAccess, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("F2")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Lb, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Q")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Rb, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("E")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Select, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Tab")
        );
    }

    #[test]
    fn w52_m24t_confirmed_input_changes_glyph_family_without_remapping() {
        use HintInputContext::*;
        let resolve=|context|effective_steam_pad_mode_for_input(ButtonHintMode::Auto,true,1,
            Device::Keyboard,true,context);
        assert!(resolve(Unproved) && resolve(Pad));
        assert!(!resolve(Keyboard) && !resolve(Mouse));
        assert!(resolve(Touch));
        assert!(!effective_steam_pad_mode_for_input(ButtonHintMode::Auto,false,0,Device::Pad,false,Neutral));
        assert!(effective_steam_pad_mode_for_input(ButtonHintMode::Controller,false,0,Device::Keyboard,false,Keyboard));
        assert!(!effective_steam_pad_mode_for_input(ButtonHintMode::Keyboard,true,1,Device::Pad,true,Pad));
        let nintendo=PromptPresentation::capture(true,true,|| (Some(GlyphFamily::Nintendo),true));
        assert_eq!(nintendo.family,GlyphFamily::Nintendo);
        assert_eq!(nintendo.glyph(Press::A),SteamGlyph::FaceBack);
        assert_eq!(nintendo.glyph(Press::B),SteamGlyph::FaceConfirm);
        assert_eq!(nintendo.glyph(Press::Lb),SteamGlyph::Lb);
        let mouse=PromptPresentation::capture(false,true,|| panic!("pointer legend does not retain/read pad identity"));
        assert_eq!(mouse.glyph(Press::A),SteamGlyph::KeyCap("Enter"));
        let xbox=PromptPresentation::capture(true,true,|| (Some(GlyphFamily::Xbox),false));
        assert_eq!(xbox.glyph(Press::A),SteamGlyph::FaceConfirm);
        assert_eq!(xbox.glyph(Press::Select),SteamGlyph::View);
    }

    #[test]
    fn w52_m24t_compact_shoulders_triggers_sticks_and_long_caps_fit_ink() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(500.0,280.0));
        for family in [GlyphFamily::Xbox,GlyphFamily::Nintendo,GlyphFamily::PlayStation,GlyphFamily::SteamDeck,GlyphFamily::Keyboard] {
            for scale in [1.0,1.25,1.5] {
                for fit in [1.0,0.39] {
                    let glyphs=[SteamGlyph::Lb,SteamGlyph::Rb,SteamGlyph::Lt,SteamGlyph::Rt,
                        SteamGlyph::L3,SteamGlyph::R3,SteamGlyph::Menu,SteamGlyph::View,
                        SteamGlyph::KeyCap("Ctrl + Shift + F10")];
                    for glyph in glyphs {
                        let mut cell=Rect::NOTHING;
                        let shapes=run_shapes(screen,|p|{
                            let height=SpMetrics::FOOTER_GLYPH_HEIGHT*scale;
                            let width=measure_glyph(p,glyph,family,height,scale);
                            cell=Rect::from_min_size(pos2(20.0,20.0),vec2(width,height)*fit);
                            paint_glyph(p,cell,glyph,family,GlyphStyle::FooterLight,scale);
                        });
                        assert!(!shapes.is_empty());
                        for shape in &shapes {
                            if let Shape::Text(text)=shape {
                                assert!(cell.expand(0.05).contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())),
                                    "{glyph:?} {family:?} {fit} ink out of assigned cell");
                            }
                        }
                    }
                    let mut rect=Rect::NOTHING;
                    let shapes=run_shapes(screen,|p|{
                        rect=paint_prompt_item(p,pos2(20.0,200.0),SteamGlyph::View,
                            "Options / View · Désactiver les fonctions",family,GlyphStyle::FooterLight,scale);
                        assert!((rect.width()-measure_prompt_item(p,SteamGlyph::View,
                            "Options / View · Désactiver les fonctions",family,scale)).abs()<0.05);
                    });
                    for shape in shapes {
                        if let Shape::Text(text)=shape {
                            assert!(rect.expand(0.05).contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn effective_steam_pad_mode_is_gamepad_first() {
        // Explicit overrides always win.
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Controller,
            false,
            0,
            Device::Keyboard,
            false,
        ));
        assert!(!effective_steam_pad_mode(
            ButtonHintMode::Keyboard,
            true,
            2,
            Device::Pad,
            true,
        ));

        // Auto is strictly gamepad-first whenever Odin session, deck mode, connected pad, or Pad device is active.
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            0,
            Device::Keyboard,
            true,
        ));
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            true,
            0,
            Device::Keyboard,
            false,
        ));
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            1,
            Device::Keyboard,
            false,
        ));
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            0,
            Device::Pad,
            false,
        ));
        assert!(!effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            0,
            Device::Keyboard,
            false,
        ));
    }

    #[test]
    fn compact_mixed_footer_badges_keep_their_marks_in_order_and_in_bounds() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(650.0, 200.0));
        for family in [GlyphFamily::Xbox, GlyphFamily::PlayStation, GlyphFamily::Nintendo, GlyphFamily::SteamDeck] {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for fit in [0.22, 0.4, 1.0] {
                    for style in [GlyphStyle::FooterLight, GlyphStyle::PressedFlash] {
                        let buttons = [SteamGlyph::Lb, SteamGlyph::Rt, SteamGlyph::L3, SteamGlyph::DpadHoriz];
                        let mut badges = Vec::new();
                        let shapes = run_shapes(screen, |p| {
                            let h = SpMetrics::FOOTER_GLYPH_HEIGHT * scale;
                            let mut x = 30.0;
                            for glyph in buttons {
                                let width = measure_glyph(p, glyph, family, h, scale);
                                let rect = Rect::from_min_size(pos2(x, 30.0), vec2(width, h) * fit);
                                badges.push(rect);
                                paint_glyph(p, rect, glyph, family, style, scale);
                                x = rect.right() + 2.0;
                            }
                        });
                        assert!(!shapes.is_empty());
                        for shape in &shapes {
                            assert!(badges.iter().any(|r| r.expand(0.05).contains_rect(shape.visual_bounding_rect())),
                                "{family:?} {scale} {fit} {style:?}: {:?} escaped all badges",
                                shape.visual_bounding_rect());
                        }
                        if fit >= 0.4 {
                            assert_eq!(
                                emitted_texts(&shapes),
                                [
                                    shoulder_label(SteamGlyph::Lb, family),
                                    trigger_label(SteamGlyph::Rt, family),
                                    "L3",
                                ].map(str::to_owned),
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn vector_glyphs_paint_all_variants_and_guard_nan() {
        let all_glyphs = [
            SteamGlyph::Steam,
            SteamGlyph::QuickAccess,
            SteamGlyph::Menu,
            SteamGlyph::View,
            SteamGlyph::FaceConfirm,
            SteamGlyph::FaceBack,
            SteamGlyph::FaceX,
            SteamGlyph::FaceY,
            SteamGlyph::Lb,
            SteamGlyph::Rb,
            SteamGlyph::Lt,
            SteamGlyph::Rt,
            SteamGlyph::LStick,
            SteamGlyph::RStick,
            SteamGlyph::L3,
            SteamGlyph::R3,
            SteamGlyph::DpadHoriz,
            SteamGlyph::DpadVert,
            SteamGlyph::KeyCap("Enter"),
        ];
        let all_families = [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Nintendo,
            GlyphFamily::Keyboard,
        ];
        let all_styles = [
            GlyphStyle::FooterLight,
            GlyphStyle::PressedFlash,
            GlyphStyle::TabFlank,
        ];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0));

        // 1. Exhaustive rendering across all SteamGlyph × GlyphFamily × GlyphStyle combinations.
        for glyph in all_glyphs {
            for family in all_families {
                for style in all_styles {
                    let shapes = run_shapes(screen, |p| {
                        let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                        let gw = measure_glyph(p, glyph, family, h, 1.0);
                        assert!(gw.is_finite() && gw > 0.0, "non-positive width for {glyph:?}");
                        let pw = measure_prompt_item(p, glyph, "Select", family, 1.0);
                        assert!(pw.is_finite() && pw > gw, "prompt width must exceed glyph width");
                        let rect = paint_prompt_item(
                            p,
                            pos2(16.0, 40.0),
                            glyph,
                            "Select",
                            family,
                            style,
                            1.0,
                        );
                        assert!(rect.is_positive(), "prompt rect must be positive for {glyph:?}");
                        assert!((rect.width() - pw).abs() < 1e-2);
                    });
                    assert!(
                        !shapes.is_empty(),
                        "must emit shapes for {glyph:?} ({family:?}, {style:?})"
                    );
                    assert_shapes_finite(&shapes);
                    let texts = emitted_texts(&shapes);
                    assert!(
                        texts.iter().any(|t| t == "SELECT"),
                        "paint_prompt_item must uppercase label to SELECT"
                    );
                }
            }
        }

        // 1b. TabFlank uses translucent white 15% silhouette + FIELD_LABEL ink.
        assert_eq!(
            GlyphStyle::TabFlank.colors(),
            (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::FIELD_LABEL)
        );
        let tab_flank_shapes = run_shapes(screen, |p| {
            let h = 22.0;
            let w = measure_glyph(p, SteamGlyph::Lb, GlyphFamily::SteamDeck, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Lb,
                GlyphFamily::SteamDeck,
                GlyphStyle::TabFlank,
                1.0,
            );
        });
        assert_shapes_finite(&tab_flank_shapes);
        assert!(
            tab_flank_shapes
                .iter()
                .any(|s| matches!(s, Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15)),
            "TabFlank LB badge must fill with SURFACE_TRANSLUCENT_15"
        );

        // 2. QuickAccess emits 3 vector circle dots and zero text.
        let qa_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::QuickAccess, GlyphFamily::SteamDeck, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::QuickAccess,
                GlyphFamily::SteamDeck,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        let qa_dots = qa_shapes
            .iter()
            .filter(|s| matches!(s, Shape::Circle(c) if c.fill == SpPalette::FOCUS_INK))
            .count();
        assert_eq!(qa_dots, 3, "QuickAccess pill must draw 3 filled vector circles");
        assert!(emitted_texts(&qa_shapes).is_empty(), "QuickAccess must emit 0 text shapes");

        // 3. Menu emits 3 horizontal bars and zero text.
        let menu_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::Menu, GlyphFamily::SteamDeck, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Menu,
                GlyphFamily::SteamDeck,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        let menu_bars = menu_shapes
            .iter()
            .filter(|s| matches!(s, Shape::Rect(r) if r.fill == SpPalette::FOCUS_INK))
            .count();
        assert_eq!(menu_bars, 3, "Menu pill must draw 3 horizontal vector bars");
        assert!(emitted_texts(&menu_shapes).is_empty(), "Menu must emit 0 text shapes");

        // 4. PlayStation face glyphs emit pure vector geometry with zero Unicode text shapes.
        for ps_face in [
            SteamGlyph::FaceConfirm,
            SteamGlyph::FaceBack,
            SteamGlyph::FaceX,
            SteamGlyph::FaceY,
        ] {
            let ps_shapes = run_shapes(screen, |p| {
                let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                paint_glyph(
                    p,
                    Rect::from_min_size(pos2(10.0, 10.0), vec2(h, h)),
                    ps_face,
                    GlyphFamily::PlayStation,
                    GlyphStyle::FooterLight,
                    1.0,
                );
            });
            assert!(
                emitted_texts(&ps_shapes).is_empty(),
                "PlayStation {ps_face:?} must draw pure vectors with 0 text shapes"
            );
            assert!(
                ps_shapes.len() >= 2,
                "PlayStation {ps_face:?} must emit circle badge + geometric vector symbol"
            );
        }

        // 5. Nintendo face button swap (Confirm=B, Back=A, X=Y, Y=X).
        for (glyph, expected) in [
            (SteamGlyph::FaceConfirm, "B"),
            (SteamGlyph::FaceBack, "A"),
            (SteamGlyph::FaceX, "Y"),
            (SteamGlyph::FaceY, "X"),
        ] {
            let nin_shapes = run_shapes(screen, |p| {
                let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                paint_glyph(
                    p,
                    Rect::from_min_size(pos2(10.0, 10.0), vec2(h, h)),
                    glyph,
                    GlyphFamily::Nintendo,
                    GlyphStyle::FooterLight,
                    1.0,
                );
            });
            assert_eq!(emitted_texts(&nin_shapes), vec![expected.to_string()]);
        }

        // 6. LB/RB asymmetric corner radius and LT/RT convex polygon contour.
        let lb_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::Lb, GlyphFamily::Xbox, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Lb,
                GlyphFamily::Xbox,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        assert!(
            lb_shapes
                .iter()
                .any(|s| matches!(s, Shape::Rect(r) if r.corner_radius.nw > r.corner_radius.ne)),
            "LB must use asymmetric CornerRadius with nw > ne"
        );
        let lt_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::Lt, GlyphFamily::Xbox, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Lt,
                GlyphFamily::Xbox,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        assert!(
            lt_shapes.iter().any(|s| matches!(s, Shape::Path(_))),
            "LT must emit a convex_polygon Path shape"
        );

        // 7. NaN and degenerate rects emit 0 shapes and never panic.
        let bad_shapes = run_shapes(screen, |p| {
            assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, GlyphFamily::Xbox, f32::NAN, 1.0), 0.0);
            assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, GlyphFamily::Xbox, 0.0, 1.0), 0.0);
            assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, GlyphFamily::Xbox, -10.0, 1.0), 0.0);

            for bad_rect in [
                Rect::from_min_size(pos2(f32::NAN, 10.0), vec2(25.0, 25.0)),
                Rect::from_min_size(pos2(10.0, 10.0), vec2(f32::INFINITY, 25.0)),
                Rect::ZERO,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(-25.0, 25.0)),
            ] {
                paint_glyph(
                    p,
                    bad_rect,
                    SteamGlyph::QuickAccess,
                    GlyphFamily::SteamDeck,
                    GlyphStyle::FooterLight,
                    1.0,
                );
            }

            let bad_prompt = paint_prompt_item(
                p,
                pos2(f32::NAN, 20.0),
                SteamGlyph::FaceConfirm,
                "Select",
                GlyphFamily::SteamDeck,
                GlyphStyle::FooterLight,
                1.0,
            );
            assert_eq!(bad_prompt, Rect::NOTHING);
        });
        assert!(
            bad_shapes.is_empty(),
            "NaN and degenerate rects must emit 0 shapes, got {}",
            bad_shapes.len()
        );
    }
}

#[cfg(test)]
mod m57v_aux_footer_key_tests {
    use super::*;

    #[test]
    fn compact_aux_caps_center_visible_ink_and_keep_distinct_marks() {
        for dpr in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 100.0));
            for family in [GlyphFamily::Xbox, GlyphFamily::SteamDeck, GlyphFamily::PlayStation, GlyphFamily::Nintendo] {
                for h in [10.5_f32, 16.0, 25.0] {
                    for style in [GlyphStyle::FooterLight, GlyphStyle::PressedFlash] {
                        let presses = [Press::Lb, Press::Rb, Press::Select, Press::Start, Press::Guide];
                        let glyphs = presses.map(|press| SteamGlyph::from_press(press, family));
                        assert_eq!(glyphs, [SteamGlyph::Lb, SteamGlyph::Rb, SteamGlyph::View, SteamGlyph::Menu, SteamGlyph::Steam]);
                        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                        let mut cells = Vec::new();
                        let mut out = ctx.run_ui(raw, |ui| {
                            let p = ui.painter();
                            let mut x = 21.25;
                            for glyph in glyphs.into_iter().chain([SteamGlyph::XboxGuide, SteamGlyph::XboxStart]) {
                                let w = measure_glyph(p, glyph, family, h, 1.5);
                                let rect = Rect::from_min_size(pos2(x, 42.25-h*0.5), vec2(w, h));
                                cells.push(rect);
                                paint_glyph(p, rect, glyph, family, style, 1.5);
                                x = rect.right()+4.0;
                            }
                        });
                        textures.finish(&mut out);
                        for (idx, cell) in cells.iter().enumerate() {
                            let shapes: Vec<_> = out.shapes.iter().filter(|s| s.clip_rect == *cell).collect();
                            assert!(!shapes.is_empty(), "missing aux mark {idx} {family:?} {h} {dpr}");
                            assert!(shapes.iter().all(|s| cell.expand(0.05).contains_rect(s.shape.visual_bounding_rect())));
                            if matches!(idx,0|1|4) {
                                let label = if idx == 4 { steam_pill_label(family) } else { shoulder_label(glyphs[idx], family) };
                                let found: Vec<_> = shapes.iter().filter_map(|s| match &s.shape {
                                    Shape::Text(t) if t.galley.text()==label => Some(t.galley.mesh_bounds.translate(t.pos.to_vec2())),
                                    _ => None
                                }).collect();
                                assert_eq!(found.len(),1, "missing badge-owned label {label} {family:?} {h} {dpr}");
                                assert!(cell.contains_rect(found[0]) && found[0].is_positive());
                                let offset=(found[0].center()-cell.center())*dpr;
                                assert!(offset.x.abs() <= 0.5 && offset.y.abs() <= 0.5,
                                    "{label} {family:?} at logical {h} dpr {dpr}: ink center offset {offset:?}");
                            } else {
                                assert!(!shapes.iter().any(|s| matches!(s.shape, Shape::Text(_))), "vector glyph must not become keyboard strings");
                            }
                            if idx > 0 { assert!(cells[idx-1].right() < cell.left()); }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn auxiliary_prompt_width_and_caption_baseline_match_actual_paint() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 140.0));
        for (scale, label) in [(0.65_f32,"Options"), (1.0,"Afficher"), (1.5,"Afficher les options")] {
            let mut occupied=Vec::new();
            let mut out=ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p=ui.painter();
                let mut x=20.0;
                for glyph in [SteamGlyph::Lb,SteamGlyph::Rb,SteamGlyph::View,SteamGlyph::Menu,SteamGlyph::Steam] {
                    let width=measure_prompt_item_inset(p,glyph,label,GlyphFamily::SteamDeck,scale,1.35);
                    let rect=paint_prompt_item_inset(p,pos2(x,70.0),glyph,label,GlyphFamily::SteamDeck,GlyphStyle::FooterLight,scale,1.35);
                    assert!((rect.width()-width).abs()<0.01);
                    occupied.push(rect);
                    x=rect.right()+5.0;
                }
            });
            textures.finish(&mut out);
            for row in &occupied {
                let caption=out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text()==label.to_uppercase() && row.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2()))=>Some(t),
                    _=>None
                }).expect("full real current caption");
                assert!(!caption.galley.elided);
                let ink=caption.galley.mesh_bounds.translate(caption.pos.to_vec2());
                assert!(row.contains_rect(ink));
                assert!((ink.center().y-row.center().y).abs()<=2.0*scale+0.5);
            }
            for pair in occupied.windows(2) { assert!(pair[0].right()<pair[1].left()); }
        }
    }
}
