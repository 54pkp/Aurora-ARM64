use super::super::system::{Backlight, Output};
use super::{BigPicture, DrawerRows, Frame, Step, icons, level, qa_id, t};
use super::{paint, w};
use egui::{Align2, pos2};

#[derive(Default)]
pub(super) struct Panel {
    preview: Option<(Output, Output)>,
    last_output: Option<Output>,
    last_volume: Option<u8>,
    last_mute: Option<(bool, Option<u16>, bool)>,
    last_brightness: Option<u8>,
    last_light: Option<Backlight>,
    suspend: bool,
    settle: bool,
}

impl Panel {
    pub(super) fn enter(&mut self) {
        self.cancel();
        self.settle = true;
    }

    pub(super) fn focus(&mut self, focused: bool) {
        if self.suspend == focused {
            self.enter();
        }
        self.suspend = !focused;
    }

    pub(super) fn ready(&mut self, ctx: &egui::Context) -> bool {
        if self.suspend {
            return false;
        }
        // The native viewport may not report focus on Wayland. Do not
        // retain an output confirmation behind a minimized or blurred root.
        if !super::super::handoff::focused(ctx) {
            self.enter();
            return false;
        }
        if std::mem::take(&mut self.settle) {
            ctx.request_repaint();
            return false;
        }
        true
    }

    pub(super) fn cancel(&mut self) -> bool {
        self.preview.take().is_some()
    }

    // One step previews a stable identity. Only a separate confirmation
    // commits it. Never reinterpret an old list position after hotplug.
    fn choose(&mut self, current: &Output, outputs: &[Output], step: i32, confirm: bool) -> Option<Output> {
        if self.preview.as_ref().is_some_and(|(from, to)| current != from || !outputs.contains(to)) {
            self.cancel();
            return None;
        }
        if step == 0
            && confirm
            && let Some((_, to)) = self.preview.take()
        {
            return Some(to);
        }
        if outputs.len() < 2 || (step == 0 && !confirm) {
            return None;
        }
        let selected = self.preview.as_ref().map_or(current, |(_, o)| o);
        let index = outputs.iter().position(|o| o == selected)?;
        let next = if step < 0 { (index + outputs.len() - 1) % outputs.len() } else { (index + 1) % outputs.len() };
        let to = &outputs[next];
        self.preview = (to != current).then(|| (current.clone(), to.clone()));
        None
    }

    // A queued step belongs to the displayed level. Allow coalescing our
    // own pending steps, but not a jump on a corrected device readback.
    fn level_ready(last: &mut Option<u8>, shown: Option<u8>, pending: bool, writable: bool) -> bool {
        // A read-only row was not a focus target on the preceding frame.
        let shown = shown.filter(|_| writable);
        let previous = std::mem::replace(last, shown);
        shown.is_some() && previous.is_some() && (pending || previous == shown)
    }

    fn volume_ready(&mut self, sys: &super::super::system::SystemStatus) -> bool {
        // The worker checks mute from snapshot to write. Also cover the
        // preceding frame: a step entered while muted must not become audible.
        let unmuted = self.last_mute.is_some_and(|(muted, _, _)| muted && !sys.volume_muted);
        Self::level_ready(&mut self.last_volume, sys.volume_percent, sys.controls.pending_audio, sys.can_set_volume)
            && !unmuted
    }

    // Hover can move focus while rows are being drawn. A pad activation
    // belongs to the previous focus. A simultaneous click owns its own row.
    fn directed_at(rows: &DrawerRows<'_>, step: Step, key: &str) -> bool {
        let id = qa_id(key);
        let ctx = rows.ui.ctx();
        if ctx.input(|i| i.pointer.primary_clicked()) {
            ctx.read_response(id).is_some_and(|r| r.clicked())
        } else {
            step.item == Some(id) && rows.focus.current == Some(id)
        }
    }

    fn observe(&mut self, sys: &super::super::system::SystemStatus) -> (bool, bool, bool) {
        let controls = &sys.controls;
        // An activation belongs to the values seen on the preceding frame.
        // A new default or reversed mute action must not inherit that press.
        let current_mute = (sys.volume_muted, controls.raw_volume, controls.pending_audio);
        // Validate even when the row is clipped and choose() is not called.
        let lost = self.preview.as_ref().is_some_and(|(from, to)| {
            controls.current.as_ref() != Some(from) || !controls.outputs.contains(to)
        });
        if lost {
            self.cancel();
        }
        let same_output = !lost && self.last_output == controls.current;
        let same_mute = same_output && self.last_mute == Some(current_mute);
        let same_light = self.last_light == controls.light;
        self.last_output = controls.current.clone();
        self.last_mute = Some(current_mute);
        self.last_light = controls.light.clone();
        (same_output, same_mute, same_light)
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, bp: &mut BigPicture, f: &Frame<'_>, step: Step) {
        let sys = &bp.sys_status;
        let controls = &sys.controls;
        let ctx = rows.ui.ctx().clone();
        let volume_ready = self.volume_ready(sys);
        let brightness_ready = Self::level_ready(
            &mut self.last_brightness,
            sys.brightness_percent,
            controls.pending_light,
            sys.can_set_brightness,
        );
        let (same_output, same_mute, same_light) = self.observe(sys);
        if !same_output || !same_light || !same_mute {
            if !same_output {
                self.cancel();
            }
            ctx.request_repaint();
        }
        rows.caption(t!("System"));
        // Read-only focus targets let the D-pad reveal each status even on
        // the game layer where no wheel or right-stick event is available.
        for (key, text) in [
            ("system-battery", format!("{} · {}", t!("Battery"), sys.battery_detail())),
            ("system-wifi", format!("{} · {}", t!("Wi-Fi"), sys.wifi_detail())),
        ] {
            let rect = rows.next_rect(84.0);
            let _ = rows.tile(qa_id(key), rect);
            let s = rows.s;
            paint::wrapped(rows.ui.painter(), pos2(rect.left() + 12.0 * s, rect.top() + 10.0 * s),
                &text, w::font(17.5 * s), rows.theme.text, (rect.width() - 24.0 * s).max(40.0), 3);
        }
        if f.app.demo || controls.unavailable {
            self.cancel();
            rows.note(t!("System controls unavailable."));
            return;
        }
        if rows.button(qa_id("system-refresh"), icons::GEAR, t!("Refresh devices"), "", false) && rows.active {
            self.cancel();
            bp.system.refresh_now(Some(&ctx));
        }
        if controls.loading {
            rows.note(t!("Reading devices…"));
        }
        if controls.audio_error {
            rows.note(t!("Audio change not confirmed."));
        }
        if controls.light_error {
            rows.note(t!("Brightness change not confirmed."));
        }
        if controls.pending_audio || controls.pending_light || controls.switching {
            rows.note(t!("Checking changes…"));
        }
        if let Some(output) = &controls.current {
            let item = qa_id("system-output");
            if !rows.active || rows.focus.current != Some(item) || controls.pending_audio || controls.switching {
                self.cancel();
            }
            // Keep the focus target registered during readback. Otherwise
            // Focus::end moves the controller back to the first status tile.
            if controls.outputs.len() > 1 {
                let rect = rows.next_rect(88.0);
                let hit = rows.tile(item, rect);
                let s = rows.s;
                let name_y = rect.bottom() - 26.0 * s;
                let name_at = pos2(rect.center().x, name_y);
                // Scrolling the selected name out of view revokes confirmation,
                // even if the focus ID survives a layout change.
                if !rows.clip.contains(name_at) {
                    self.cancel();
                } else if same_output && rows.active && !controls.switching && !controls.pending_audio {
                    let mut delta = if step.item == Some(item) { step.delta } else { 0 };
                    if let Some(pos) =
                        hit.response.as_ref().filter(|r| r.clicked()).and_then(|r| r.interact_pointer_pos())
                    {
                        if pos.x < rect.left() + 52.0 * s {
                            delta = -1;
                        }
                        if pos.x > rect.right() - 52.0 * s {
                            delta = 1;
                        }
                    }
                    if (delta != 0 || hit.activated)
                        && Self::directed_at(rows, step, "system-output")
                        && let Some(next) = self.choose(output, &controls.outputs, delta, hit.activated)
                    {
                        bp.system.switch_output(output, &next, &ctx);
                        ctx.request_repaint();
                    }
                }
                let text = if self.preview.is_some() { t!("Apply output") } else { t!("Default output") };
                let p = rows.ui.painter();
                for (icon, x) in
                    [(icons::CARET_LEFT, rect.left() + 26.0 * s), (icons::CARET_RIGHT, rect.right() - 26.0 * s)]
                {
                    p.text(pos2(x, rect.center().y), Align2::CENTER_CENTER, icon, w::font(21.0 * s), rows.theme.text);
                }
                let width = (rect.width() - 108.0 * s).max(1.0);
                paint::line(
                    p,
                    pos2(rect.center().x, rect.top() + 26.0 * s),
                    Align2::CENTER_CENTER,
                    text,
                    w::font_semibold(20.0 * s),
                    rows.theme.text,
                    width,
                );
                let selected = self.preview.as_ref().map_or(output, |(_, to)| to);
                let idx = controls.outputs.iter().position(|o| o == selected).unwrap_or(0);
                let name = format!("{}/{}  {}", idx + 1, controls.outputs.len(), selected.label);
                paint::line(p, name_at, Align2::CENTER_CENTER, &name, w::font(18.0 * s), rows.theme.text_dim, width);
            } else {
                self.cancel();
                rows.caption(t!("Default output"));
                rows.note(&output.label);
            }
            if self.preview.is_some() {
                rows.note(t!("Confirm to switch. Back cancels."));
            }
            if controls.outputs.is_empty() {
                rows.note(t!("Output selection unavailable."));
            }
            if controls.raw_volume.is_some_and(|v| v > 100) {
                rows.note(t!("Volume exceeds 100%."));
            }
            let icon = if sys.volume_muted { icons::SPEAKER_X } else { icons::SPEAKER_HIGH };
            if let Some(value) =
                level(rows, step, "volume", icon, t!("Volume"), sys.volume_percent, 0, sys.can_set_volume)
                && same_output
                && volume_ready
                && Self::directed_at(rows, step, "volume")
            {
                bp.system.set_levels(output, Some(value), false, &ctx);
                ctx.request_repaint();
            }
            let action = if sys.volume_muted { t!("Unmute") } else { t!("Mute") };
            if (sys.can_set_volume || controls.pending_audio)
                && rows.button(qa_id("mute"), icon, action, "", false)
                && sys.can_set_volume
                && (!sys.volume_muted || !controls.pending_audio)
                && rows.active
                && same_mute
                && Self::directed_at(rows, step, "mute")
                // A sliver of the tile can remain interactive after a status
                // note shifts the action text beyond the viewport.
                && rows.focus.focused().is_some_and(|(rect, _)| rows.clip.contains(rect.center()))
            {
                if sys.volume_muted {
                    if let Some(seen) = controls.raw_volume {
                        bp.system.unmute(output, seen, &ctx);
                    }
                } else {
                    bp.system.set_levels(output, None, true, &ctx);
                }
                ctx.request_repaint();
            }
        } else {
            self.cancel();
            if !controls.loading {
                rows.note(t!("Cannot read audio output."));
            }
        }
        if let Some(key) = &controls.light {
            if let Some(value) = level(
                rows,
                step,
                "brightness",
                icons::SPARKLE,
                t!("Brightness"),
                sys.brightness_percent,
                5,
                sys.can_set_brightness,
            ) && same_light
                && brightness_ready
                && Self::directed_at(rows, step, "brightness")
                && let Some(value) = key.level_target(sys.brightness_percent, value, ctx.input(|i| i.pointer.primary_clicked()))
            {
                bp.system.set_light(key, value, &ctx);
                ctx.request_repaint();
            }
            if !sys.can_set_brightness {
                rows.note(t!("Brightness is read-only."));
            }
        } else if !controls.loading {
            rows.note(t!("Cannot read brightness."));
        }
        rows.separator();
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::system::Target;
    use super::*;
    fn output(index: u32) -> Output {
        Output { target: Target::Pulse { name: format!("sink_{index}"), index }, label: "Headphones".into() }
    }
    #[test]
    fn volume_step_does_not_cross_an_external_unmute() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.current = Some(output(1));
        sys.controls.raw_volume = Some(40);
        sys.can_set_volume = true;
        sys.volume_percent = Some(40);
        sys.volume_muted = true;
        assert!(!p.volume_ready(&sys));
        p.observe(&sys);
        sys.volume_muted = false;
        assert!(!p.volume_ready(&sys));
        p.observe(&sys);
        assert!(p.volume_ready(&sys));
    }

    #[test]
    fn pending_confirm_cannot_cross_an_output_or_mute_change() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.current = Some(output(1));
        sys.controls.raw_volume = Some(22);
        assert_eq!(p.observe(&sys), (false, false, true));
        assert_eq!(p.observe(&sys), (true, true, true));
        sys.volume_muted = true;
        assert_eq!(p.observe(&sys), (true, false, true));
        sys.controls.raw_volume = Some(97);
        assert_eq!(p.observe(&sys), (true, false, true));
        sys.controls.current = Some(output(2));
        assert_eq!(p.observe(&sys), (false, false, true));
    }
    #[test]
    fn focus_loss_or_section_entry_cancels_previous_confirmation() {
        let ctx = egui::Context::default();
        let mut p = Panel::default();
        p.enter();
        assert!(!p.ready(&ctx));
        assert!(p.ready(&ctx));
        p.preview = Some((output(1), output(2)));
        p.focus(false);
        assert!(p.preview.is_none());
        assert!(!p.ready(&ctx));
        p.focus(true);
        assert!(!p.ready(&ctx));
        assert!(p.ready(&ctx));
    }
    #[test]
    fn preview_is_revoked_even_while_the_row_is_clipped() {
        let mut p = Panel::default();
        let mut sys = super::super::super::system::SystemStatus::default();
        sys.controls.current = Some(output(1));
        sys.controls.outputs = vec![output(1), output(2)];
        p.observe(&sys);
        p.choose(&output(1), &sys.controls.outputs, 1, false);
        sys.controls.outputs[1] = output(3);
        assert!(!p.observe(&sys).0);
        assert!(p.preview.is_none());
        sys.controls.outputs[1] = output(2);
        p.observe(&sys);
        assert!(p.choose(&output(1), &sys.controls.outputs, 0, true).is_none());
    }

    #[test]
    fn output_selection_never_follows_a_reused_slot_or_label() {
        let mut p = Panel::default();
        let a = output(1);
        let b = output(2);
        let c = output(3);
        let choices = [a.clone(), b.clone()];
        assert_eq!(p.choose(&a, &[], 1, false), None);
        assert_eq!(p.choose(&a, &choices, 1, true), None);
        assert_eq!(p.choose(&a, &[a.clone(), c], 0, true), None);
        assert!(p.preview.is_none());
        assert_eq!(p.choose(&a, &choices, 0, true), None);
        assert!(p.cancel());
        assert_eq!(p.choose(&a, &choices, -1, false), None);
        assert_eq!(p.choose(&a, &choices, 0, true), Some(b));
        assert!(!p.cancel());
    }
}
