//! Passive feedback for hardware level keys and confirmed external changes.
use super::{steam_skin::SpPalette, system::SystemStatus};
use egui::{Align2, Context, FontId, Id, Order, Rect, pos2, vec2};
use i18n::t;
use std::time::{Duration, Instant};

const LIFETIME: f64 = 1.8;
const FADE_IN: f64 = 0.15;
const FADE_OUT: f64 = 0.30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Volume { percent: Option<u8>, muted: bool, available: bool },
    Brightness { percent: Option<u8>, available: bool },
}

impl Kind {
    pub(super) fn volume(s: &SystemStatus) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let pending = s.controls.pending_audio && s.controls.current.is_some() && s.volume_percent.is_some();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let pending = false;
        Self::Volume { percent: s.volume_percent, muted: s.volume_muted, available: s.can_set_volume || pending }
    }

    pub(super) fn brightness(s: &SystemStatus) -> Self {
        Self::Brightness { percent: s.brightness_percent, available: s.can_set_brightness }
    }

    fn display(self) -> (&'static str, String, Option<u8>) {
        let (label, percent, muted, available) = match self {
            Self::Volume { percent, muted, available } => (t!("Volume"), percent, muted, available),
            Self::Brightness { percent, available } => (t!("Brightness"), percent, false, available),
        };
        if !available { return (label, t!("Unavailable").into(), None); }
        if muted { return (label, t!("Muted").into(), Some(0)); }
        match percent {
            Some(p) => (label, format!("{}%", p.min(100)), Some(p.min(100))),
            None => (label, t!("Unavailable").into(), None),
        }
    }
}

#[derive(Clone, Copy)]
struct Entry { kind: Kind, start: f64, last: f64, last_mono: Instant }

#[derive(Default)]
pub(super) struct LevelHud {
    entry: Option<Entry>,
    volume: Option<(u8, bool)>,
    light: Option<u8>,
    next_audio: f64,
}

impl LevelHud {
    pub(super) fn needs_audio_refresh(&mut self, now: f64) -> bool {
        if now >= self.next_audio || self.next_audio - now > 5.0 {
            self.next_audio = now + 4.0;
            true
        } else { self.alive(now) }
    }

    pub(super) fn alive(&self, now: f64) -> bool {
        self.entry.is_some_and(|e| now >= e.start && now < e.last + LIFETIME)
    }

    // ROOT's egui clock may be parked behind a fullscreen game.
    pub(super) fn presentation_time(&self, now: f64) -> f64 {
        self.entry.map_or(now, |e| now.max(e.last + e.last_mono.elapsed().as_secs_f64()))
    }

    pub(super) fn clear(&mut self) { self.entry = None; }

    pub(super) fn show(&mut self, kind: Kind, now: f64) {
        let start = self.entry.filter(|e| self.alive(now)
            && std::mem::discriminant(&e.kind) == std::mem::discriminant(&kind))
            .map_or(now, |e| e.start);
        self.entry = Some(Entry { kind, start, last: now, last_mono: Instant::now() });
    }

    /// The first sample only establishes a baseline; backend write projections are not readback.
    pub(super) fn observe(&mut self, s: &SystemStatus, now: f64, qam: bool) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (audio_pending, light_pending) = (s.controls.pending_audio, s.controls.pending_light);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (audio_pending, light_pending) = (false, false);
        let mut change = None;
        if !light_pending {
            if self.light.zip(s.brightness_percent).is_some_and(|(a, b)| a != b) {
                change = Some(Kind::brightness(s));
            }
            self.light = s.brightness_percent;
        }
        if !audio_pending {
            let value = s.volume_percent.map(|p| (p, s.volume_muted));
            if self.volume.zip(value).is_some_and(|(a, b)| a != b) {
                change = Some(Kind::volume(s));
            }
            self.volume = value;
        }
        if qam { self.clear(); } else if let Some(kind) = change { self.show(kind, now); }
    }

    fn alpha(&self, now: f64, reduced: bool, qam: bool) -> Option<f32> {
        if qam || !self.alive(now) { return None; }
        let e = self.entry?;
        Some(if reduced { 1.0 } else {
            ((now - e.start) / FADE_IN).min((e.last + LIFETIME - now) / FADE_OUT).clamp(0.0, 1.0) as f32
        })
    }

    pub(super) fn paint(&self, ctx: &Context, theme: &ui::Theme, now: f64, reduced: bool, qam: bool, steam: bool) {
        let Some(alpha) = self.alpha(now, reduced, qam) else { return };
        let e = self.entry.unwrap();
        let (label, value, percent) = e.kind.display();
        let screen = ctx.content_rect();
        let width = (screen.width() - 24.0).min(280.0);
        if width < 84.0 || screen.height() < 48.0 { return; }
        let size = vec2(width, 44.0);
        let top = pos2(screen.center().x - width * 0.5, screen.top() + (screen.height() * 0.05).clamp(4.0, 36.0));
        let (bg, fg, rail, fill) = if steam {
            (SpPalette::GREYNEUTRAL_2, SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_6, SpPalette::BLUE_8)
        } else { (theme.raised, theme.text, theme.border, theme.accent) };
        egui::Area::new(Id::unique("bp-hardware-level-hud")).order(Order::Foreground)
            .interactable(false).movable(false).fade_in(false).default_size(size).fixed_pos(top).show(ctx, |ui| {
                ui.set_min_size(size);
                let r = Rect::from_min_size(ui.min_rect().min, size);
                let p = ui.painter().with_clip_rect(r);
                p.rect_filled(r, 22, bg.gamma_multiply(alpha));
                p.text(r.min + vec2(16.0, 14.0), Align2::LEFT_CENTER, label, FontId::proportional(14.0), fg.gamma_multiply(alpha));
                p.text(pos2(r.right() - 16.0, r.top() + 14.0), Align2::RIGHT_CENTER, value, FontId::proportional(14.0), fg.gamma_multiply(alpha));
                let bar = Rect::from_min_max(r.min + vec2(16.0, 29.0), pos2(r.right() - 16.0, r.top() + 33.0));
                p.rect_filled(bar, 2, rail.gamma_multiply(alpha));
                if let Some(pct) = percent.filter(|&p| p > 0) {
                    p.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * f32::from(pct) / 100.0, bar.height())), 2, fill.gamma_multiply(alpha));
                }
            });
        if let Some(delay) = self.next_frame(now, reduced) { ctx.request_repaint_after(delay); }
    }

    pub(super) fn next_frame(&self, now: f64, reduced: bool) -> Option<Duration> {
        let e = self.entry.filter(|_| self.alive(now))?;
        let until = if !reduced && (now < e.start + FADE_IN || now >= e.last + LIFETIME - FADE_OUT) { 0.016 }
            else if reduced { e.last + LIFETIME - now } else { e.last + LIFETIME - FADE_OUT - now };
        Some(Duration::from_secs_f64(until.max(0.001)))
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::focus::Focus;

    fn volume(p: u8) -> Kind { Kind::Volume { percent: Some(p), muted: false, available: true } }

    #[test]
    fn latest_level_extends_without_stacking_and_respects_motion_and_qam() {
        let mut h = LevelHud::default();
        h.show(volume(0), 0.0);
        assert_eq!(h.alpha(0.0, false, false), Some(0.0));
        assert_eq!(h.alpha(0.0, true, false), Some(1.0));
        assert!((h.alpha(0.075, false, false).unwrap() - 0.5).abs() < 0.001);
        h.show(volume(5), 1.0);
        assert_eq!(h.entry.unwrap().start, 0.0);
        assert_eq!(h.entry.unwrap().kind, volume(5));
        assert!((h.alpha(2.65, false, false).unwrap() - 0.5).abs() < 0.001);
        assert_eq!(h.alpha(2.65, true, false), Some(1.0));
        assert_eq!(h.alpha(2.65, true, true), None);
        assert_eq!(h.alpha(2.8, false, false), None);
        assert_eq!(h.alpha(2.8, true, false), None);
        let mute = Kind::Volume { percent: Some(0), muted: true, available: true };
        let missing = Kind::Volume { percent: None, muted: true, available: false };
        assert_eq!(volume(0).display().1, "0%");
        assert_eq!(mute.display().1, t!("Muted"));
        assert_eq!(missing.display().1, t!("Unavailable"));
        assert_eq!(missing.display().2, None);
        h.show(Kind::Brightness { percent: Some(60), available: true }, 3.0);
        assert_eq!(h.entry.unwrap().start, 3.0);
    }

    #[test]
    fn external_changes_seed_then_notify_and_qam_consumes_the_receipt() {
        let mut h = LevelHud::default();
        let mut s = SystemStatus { volume_percent: Some(0), brightness_percent: Some(40),
            can_set_brightness: true, can_set_volume: true, ..Default::default() };
        assert!(h.needs_audio_refresh(0.0));
        assert!(!h.needs_audio_refresh(0.1));
        h.observe(&s, 0.0, false);
        assert!(!h.alive(0.0));
        s.volume_muted = true;
        h.observe(&s, 0.3, false);
        assert_eq!(h.entry.unwrap().kind, Kind::volume(&s));
        s.brightness_percent = Some(45);
        h.observe(&s, 0.4, true);
        assert!(!h.alive(0.4));
        h.observe(&s, 0.5, false);
        assert!(!h.alive(0.5));
        s.brightness_percent = Some(50);
        h.observe(&s, 1.0, false);
        assert_eq!(h.entry.unwrap().kind, Kind::brightness(&s));
    }

    #[test]
    fn both_skins_are_paint_only_and_leave_launcher_and_egui_focus_unchanged() {
        let ctx = Context::default();
        let theme = ui::Theme::default();
        let row = Id::unique("focused-game");
        let mut focus = Focus::default();
        focus.current = Some(row);
        let mut h = LevelHud::default();
        h.show(volume(35), 0.0);
        for steam in [false, true] {
            let _out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0))),
                ..Default::default()
            }, |ui| {
                let before = ui.ctx().memory(|m| m.focused());
                h.paint(ui.ctx(), &theme, 0.5, false, false, steam);
                assert_eq!(before, ui.ctx().memory(|m| m.focused()));
            });
            assert_eq!(focus.current, Some(row));
        }
    }
}
