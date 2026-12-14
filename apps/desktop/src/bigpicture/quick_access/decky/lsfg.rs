//! Native LSFG-VK + SGSR settings. Opening the plugin's legacy panel
//! runs maintenance and can migrate settings, so never use it for a read.
mod editor;
mod live;
mod model;
mod save;

use super::super::Step;
use super::inventory::Status;
use editor::{Action, Editor, Section};
use save::Outcome;

use self::model::{Issue, Profile, Sample, Snapshot};
use super::inventory::Plugin;
use super::{DrawerRows, Frame, Navigation, qa_id};
use crate::bigpicture::{Playback, paint, quick_access::toggle_value};
use egui::{Align2, Rect, pos2};
use i18n::t;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;
use tokio::task::JoinHandle;
use ui::{icons, widgets as w};

const VERSION: &str = "1.0.4-motion862.research.2";
type Read = Result<Snapshot, Issue>;

#[derive(Default)]
pub(super) struct Panel {
    target: Playback,
    feed: Option<live::Feed>,
    pending: Option<(Receiver<Read>, JoinHandle<()>)>,
    result: Option<Read>,
    global: bool,
    expanded: Option<usize>,
    editor: Option<Editor>,
    saving: Option<Receiver<Outcome>>,
    notice: Option<Outcome>,
}

impl Panel {
    #[cfg(target_arch = "aarch64")]
    pub(super) fn sample_label(&self) -> Option<&'static str> {
        if let Some(editor) = &self.editor {
            return Some(editor.label());
        }
        let Ok(Snapshot {
            sample: Some(s),
            global: Ok(_),
            game: Some(Ok(_)),
            ..
        }) = self.result.as_ref()?
        else {
            return None;
        };
        Some(if Instant::now() >= s.expires {
            "stale"
        } else if s.report.native_fps > 0. && s.report.output_fps > 0. {
            "lsfg"
        } else {
            "lsfg-pending"
        })
    }

    pub(super) fn back(&mut self) -> Option<&'static str> {
        let edit = self.editor.as_mut()?;
        if let Some(focus) = edit.back() {
            return Some(focus);
        }
        let focus = edit.section.button();
        self.editor = None;
        Some(focus)
    }

    pub(super) fn leave(&mut self) {
        if let Some((_, task)) = self.pending.take() {
            task.abort();
        }
        *self = Self::default();
    }

    fn refresh(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        if self.pending.is_some() {
            return;
        }
        self.feed = None;
        let id = self.target.profile();
        let (send, recv) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let result = tokio::task::spawn_blocking(move || model::snapshot(id))
                .await
                .unwrap_or(Err(Issue::Unreadable));
            if send.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some((recv, task));
    }

    fn collect(&mut self) {
        let Some((rx, _)) = &self.pending else { return };
        self.result = Some(match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Issue::Unreadable),
            Ok(result) => result,
        });
        self.pending = None;
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        f: &Frame<'_>,
        plugin: &Plugin,
        target: Playback,
        step: Step,
    ) -> Option<Navigation> {
        if target != self.target {
            self.leave();
            self.target = target;
        }
        self.collect();
        let preview = f.app.demo
            && target == Playback::Steam(999901)
            && plugin.status == Status::Unknown
            && std::env::var("AURORA_LSFG_FIXTURE").as_deref() == Ok("1")
            && std::env::var("HOME").as_deref() == Ok("/tmp/home");
        let writable = super::dedicated_session()
            && !f.app.demo
            && plugin.status == Status::Loaded
            && plugin.api_version == Some(1)
            && plugin.version.as_deref() == Some(VERSION)
            && plugin.loaded_version.as_deref() == Some(VERSION)
            && (target == Playback::Idle || target.profile().is_some_and(|id| id != 0));
        if let Some(editor) = self.editor.as_mut() {
            self.feed = None;
            if !writable && !preview {
                self.editor = None;
                self.notice = Some(Outcome::Unverified);
                return Some(Navigation::Focus("decky-back"));
            }
            return match editor.show(rows, step, preview)? {
                Action::Back => Some(Navigation::Back),
                Action::Focus(key) => Some(Navigation::Focus(key)),
                Action::Submit(request) if writable && rows.active => {
                    self.saving = Some(save::start(f, rows.ui.ctx().clone(), request));
                    self.editor = None;
                    self.result = None;
                    self.notice = None;
                    self.expanded = None;
                    Some(Navigation::Focus("decky-back"))
                }
                Action::Submit(_) => None,
            };
        }
        if rows.button(qa_id("decky-back"), icons::BACK, t!("Back to plugins"), "", false) {
            return Some(Navigation::Back);
        }
        rows.heading("LSFG-VK + SGSR");
        if plugin.api_version != Some(1)
            || plugin.version.as_deref() != Some(VERSION)
            || plugin.loaded_version.as_deref().is_some_and(|version| version != VERSION)
        {
            self.feed = None;
            rows.note(t!("This plugin version has not been verified. Settings were left untouched."));
            return None;
        }
        if let Some(rx) = self.saving.as_ref() {
            self.notice = Some(match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Outcome::Partial,
                Err(TryRecvError::Empty) => {
                    rows.note(t!("Saving settings…"));
                    return None;
                }
            });
            self.saving = None;
        }
        if let Some(outcome) = self.notice {
            rows.note(outcome.text());
        }
        if self.pending.is_none() && self.result.is_none() && rows.active {
            self.refresh(f, rows.ui.ctx().clone());
        }
        if self.pending.is_some() {
            rows.note(t!("Reading local settings…"));
            return None;
        }
        rows.note(if writable {
            t!("Frame data comes from the running game. Refresh to reload saved settings.")
        } else {
            if preview {
                t!("Preview only. Changes will not be saved.")
            } else {
                t!("Read only. Saved settings may differ from the running game.")
            }
        });
        if target == Playback::Multiple {
            rows.note(t!("Several games are running. Only global settings are shown."));
        } else if let Playback::Shortcut { profile: None, .. } = target {
            rows.note(t!("No profile ID for this shortcut. Only global settings are shown."));
        }
        if let Some(id) = target.profile() {
            let source = if self.global {
                t!("Global settings").to_owned()
            } else {
                t!("Game settings · {id}", id = id)
            };
            if rows.button(
                qa_id("lsfg-scope"),
                icons::CONTROLLER,
                t!("View saved settings"),
                &source,
                false,
            ) {
                self.global = !self.global;
                self.expanded = None;
                self.notice = None;
                rows.ui.ctx().request_repaint();
            }
        }
        if !self.global
            && rows.active
            && let Some(id) = target.profile().filter(|id| *id != 0)
            && let Some(Ok(snapshot)) = self.result.as_mut()
        {
            self.feed
                .get_or_insert_with(|| live::Feed::start(f.app._rt.handle(), id, rows.ui.ctx().clone()))
                .collect(&mut snapshot.sample);
        } else {
            self.feed = None;
        }
        if super::turnip::open(rows) {
            self.feed = None;
            return Some(Navigation::Turnip);
        }
        match &self.result {
            Some(Err(issue)) => rows.note(message(*issue)),
            Some(Ok(data)) => {
                if target.profile().is_some() && !self.global {
                    telemetry(rows, data.sample.as_ref());
                }
                let selected = if !self.global { data.game.as_ref() } else { None };
                if (writable || preview)
                    && let (Ok(global), Some(revision)) = (&data.global, &data.revision)
                {
                    let scope = match selected {
                        Some(Ok(game)) => target
                            .profile()
                            .filter(|id| *id != 0)
                            .map(|id| (id, &game.profile, game.overrides)),
                        Some(Err(_)) => None,
                        None if self.global || target == Playback::Idle => Some((0, global, [false; 3])),
                        None => None,
                    };
                    if let Some((id, profile, flags)) = scope {
                        for (index, section) in [Section::Frames, Section::Upscale].into_iter().enumerate() {
                            let from = if flags[index] { t!("Per-game") } else { t!("Global") };
                            if rows.button(qa_id(section.button()), icons::SLIDERS, section.title(), from, false) {
                                self.feed = None;
                                self.editor = Editor::new(section, id, flags[index], revision, global, profile);
                                self.notice = None;
                                return Some(Navigation::Focus("lsfg-cancel"));
                            }
                        }
                    }
                }
                match (&data.global, selected) {
                    (Err(issue), _) | (_, Some(Err(issue))) => rows.note(message(*issue)),
                    (Ok(_), Some(Ok(game))) => {
                        if game.inferred {
                            rows.note(t!("Scope inferred from a profile without section flags."));
                        }
                        details(rows, &game.profile, game.overrides, &mut self.expanded);
                    }
                    (Ok(global), None) => details(rows, global, [false; 3], &mut self.expanded),
                }
            }
            None => {}
        }
        rows.gap(12.0);
        if rows.button(qa_id("lsfg-refresh"), icons::REFRESH, t!("Refresh"), "", false) {
            self.notice = None;
            self.refresh(f, rows.ui.ctx().clone());
            rows.ui.ctx().request_repaint();
        }
        None
    }
}

fn message(issue: Issue) -> &'static str {
    match issue {
        Issue::Missing => t!("No saved LSFG settings found."),
        Issue::Unreadable => t!("Could not read LSFG settings."),
        Issue::Invalid => t!("Invalid LSFG settings. No defaults were substituted."),
        Issue::Version => t!("Unsupported profile format. No migration was performed."),
    }
}

fn telemetry(rows: &mut DrawerRows<'_>, sample: Option<&Sample>) {
    let Some(sample) = sample else {
        rows.note(t!("No recent frame data for this game."));
        return;
    };
    let left = sample.expires.saturating_duration_since(Instant::now());
    if left.is_zero() {
        rows.note(t!("Frame data expired. Refresh for a new sample."));
        return;
    }
    // Redraw once at expiry. Never run an idle sampling loop.
    rows.ui.ctx().request_repaint_after(left);
    let d = &sample.report;
    let s = rows.s;
    let area = rows.next_rect(94.0);
    let width = area.width() * 0.5;
    for (i, (title, value)) in [(t!("Native FPS"), d.native_fps), (t!("Layer output FPS"), d.output_fps)]
        .into_iter()
        .enumerate()
    {
        let r = Rect::from_min_max(
            pos2(area.left() + i as f32 * width + 4. * s, area.top()),
            pos2(area.left() + (i + 1) as f32 * width - 4. * s, area.bottom() - 6. * s),
        );
        if r.intersects(rows.clip) {
            let p = rows.ui.painter();
            p.rect_filled(r, 10. * s, rows.theme.raised);
            let x = r.left() + 14. * s;
            paint::line(
                p,
                pos2(x, r.top() + 10. * s),
                Align2::LEFT_TOP,
                title,
                w::font_medium(17. * s),
                rows.theme.text_dim,
                r.width() - 28. * s,
            );
            let number = if value > 0. { format!("{value:.1}") } else { "—".into() };
            paint::line(
                p,
                pos2(x, r.bottom() - 10. * s),
                Align2::LEFT_BOTTOM,
                &number,
                w::font_bold(32. * s),
                rows.theme.text,
                r.width() - 28. * s,
            );
        }
    }
    let p95 = if d.output_frametime_p95_ms > 0. {
        format!("P95  {:.2} ms", d.output_frametime_p95_ms)
    } else {
        String::new()
    };
    rows.note(&format!(
        "{}×{} → {}×{}     {p95}",
        d.render_width, d.render_height, d.output_width, d.output_height
    ));
    if d.native_fps == 0. || d.output_fps == 0. {
        rows.note(t!("Waiting for frame rate data…"));
    }
    rows.note(&format!(
        "FG {}   ·   SGSR {}   ·   Vela {}",
        toggle_value(d.fg_active),
        toggle_value(d.sgsr_active),
        toggle_value(d.vela_detected)
    ));
    if d.fg_active
        && let (Some(actual), Some(expected)) = (d.actual_gen_frames, d.expected_gen_frames)
    {
        rows.note(&t!(
            "Generated frames · {actual} of {expected} expected",
            actual = actual,
            expected = expected
        ));
    }
    if d.passthrough_active {
        rows.note(t!("Pass-through is active."));
    }
    if d.vela_yielded_sgsr {
        rows.note(t!("SGSR is yielding to Vela."));
    }
}

fn details(rows: &mut DrawerRows<'_>, p: &Profile, flags: [bool; 3], expanded: &mut Option<usize>) {
    rows.caption(t!("Saved settings"));
    let backend = if p.fg_backend == "odin" { "Odin" } else { "LSFG" };
    let scale = match p.scale_mode.as_str() {
        "off" => t!("Off"),
        "auto" => t!("Automatic"),
        x => x,
    };
    let frame = if p.passthrough_only {
        t!("Pass-through only").to_owned()
    } else if p.fg_enabled {
        format!("{backend}   {}×", p.multiplier)
    } else {
        t!("Off").to_owned()
    };
    let up = if p.sgsr_enabled { scale } else { t!("Off") };
    let label = format!("CPU {}", toggle_value(p.cpu_boost_enabled));
    let sections = [
        ("lsfg-fg", icons::CHART_BAR, t!("Frame generation"), frame.as_str()),
        ("lsfg-up", icons::MONITOR, "SGSR", up),
        ("lsfg-opt", icons::SLIDERS, t!("Performance settings"), label.as_str()),
    ];
    for (i, (id, icon, title, value)) in sections.into_iter().enumerate() {
        let origin = if flags[i] { t!("Per-game") } else { t!("Global") };
        let arrow = if *expanded == Some(i) {
            icons::CARET_UP
        } else {
            icons::CARET_DOWN
        };
        if rows.button(qa_id(id), icon, title, &format!("{value} · {origin}  {arrow}"), false) {
            *expanded = (*expanded != Some(i)).then_some(i);
            rows.ui.ctx().request_repaint();
        }
        if *expanded != Some(i) {
            continue;
        }
        let mut line = |label: &str, value: &str| rows.note(&format!("{label}   {value}"));
        match i {
            0 => {
                line(t!("Backend"), backend);
                if p.fg_backend == "odin" {
                    line(t!("Model"), &p.odin_model);
                }
                line(t!("Performance mode"), toggle_value(p.performance_mode));
                line("FP16", toggle_value(p.fp16_enabled));
                line(t!("Flow scale"), &format!("{:.0}%", p.flow_scale * 100.));
                line(t!("Uncapped presentation"), toggle_value(p.uncapped_present));
                line(t!("Smooth divisor pacing"), toggle_value(p.smooth_divisor_pacing));
                line(t!("Low latency pacing"), toggle_value(p.low_latency_pacing));
                line(t!("Phase FIFO pacing"), toggle_value(p.phase_fifo_pacing));
            }
            1 => {
                line(t!("Sharpness"), &format!("{:.2}", p.sgsr_sharpness));
                line(t!("Directional edge detection"), toggle_value(p.sgsr_edge_dir));
                line(
                    t!("Processing order"),
                    if p.pipeline_order == "pre_fg" {
                        "SGSR → FG"
                    } else {
                        "FG → SGSR"
                    },
                );
                line(t!("Keep SGSR with Vela"), toggle_value(p.vela_override_sgsr));
            }
            _ => {
                line(t!("CPU boost"), toggle_value(p.cpu_boost_enabled));
                line(t!("Steam background throttling"), toggle_value(p.steam_tamer_enabled));
                let temp = p
                    .thermal_target_c
                    .map(|c| format!("{c} °C"))
                    .unwrap_or_else(|| t!("System default").to_owned());
                line(t!("Saved thermal target"), &temp);
            }
        }
        rows.gap(8.);
    }
}
