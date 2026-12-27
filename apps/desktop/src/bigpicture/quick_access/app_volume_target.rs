//! QAM per-application volume. A readback is an observation, not a CAS.
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use egui::Id;
use model::AppId;

use super::super::system::audio_mixer::{
    AppAudioStream, PulseStreamReceipt, clamp_safe_volume_ceiling, parse_pactl_list_sink_inputs,
    set_stream_volume_clamped,
};
use super::{DrawerRows, Step, level, qa_id};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::bigpicture) enum StreamBackend {
    PulseSinkInput,
    // Published only by parse_observed_pulse_streams on an actual snapshot.
    ObservedPulseSinkInput,
    WirePlumberNode,
}

#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct Publication<'a> {
    pub(in crate::bigpicture) backend: StreamBackend,
    pub(in crate::bigpicture) streams: &'a [AppAudioStream],
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Binding {
    scope: Option<AppId>,
    numeric_id: u32,
    receipt: PulseStreamReceipt,
    app_id: Option<AppId>,
    app_name: String,
    binary_name: String,
}

fn numeric_id(value: &str) -> Option<u32> {
    (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

fn has_label(stream: &AppAudioStream) -> bool {
    let label = stream.app_name.trim();
    !label.is_empty() && label != "Unknown App" && !stream.app_name.chars().any(char::is_control)
}

fn transient_source(stream: &AppAudioStream) -> bool {
    [&stream.app_name, &stream.binary_name].into_iter().any(|name| {
        let base = name.trim().rsplit(['/', '\\']).next().unwrap_or("");
        ["pw-play", "pw-cat", "paplay", "aplay", "canberra-gtk-play"]
            .iter().any(|known| base.eq_ignore_ascii_case(known))
    })
}

impl StreamBackend {
    fn is_pulse(self) -> bool {
        matches!(self, Self::PulseSinkInput | Self::ObservedPulseSinkInput)
    }
}

// Never offer a launcher/system stream as a substitute for a running game.
// An unnamed or transient same-game contender still makes the game shortcut
// ambiguous: this differs from choosing a specific row in the full mixer.
fn display(playing: Option<AppId>, latest: Publication<'_>) -> Option<&AppAudioStream> {
    let game = playing.filter(|id| *id != 0)?;
    let mut candidates = latest.streams.iter().filter(|s| s.app_id == Some(game));
    candidates.next().filter(|s| has_label(s) && !transient_source(s) && candidates.next().is_none())
}

/// Preserve all competing rows and never interpret an unproven legacy
/// default as a value. The same shared parser now vouches per stream, so an
/// unrelated unreadable stream cannot block a known, exact mixer target.
pub(in crate::bigpicture) fn parse_observed_pulse_streams(raw: &str) -> Vec<AppAudioStream> {
    parse_pactl_list_sink_inputs(raw)
}

impl Binding {
    fn row_key(&self) -> String {
        format!(
            "app-volume:{:?}:{}:{}:{}:{:?}:{}:{}:{}:{}",
            self.scope,
            self.numeric_id,
            self.receipt.serial,
            self.receipt.sink,
            self.app_id,
            self.app_name.len(),
            self.app_name,
            self.binary_name.len(),
            self.binary_name,
        )
    }

    fn row_id(&self) -> Id {
        qa_id(&self.row_key())
    }

    fn verified_stream<'a>(&self, latest: Publication<'a>) -> Option<&'a AppAudioStream> {
        if !latest.backend.is_pulse() {
            return None;
        }
        let mut matching_id = latest.streams.iter()
            .filter(|s| numeric_id(&s.stream_id) == Some(self.numeric_id));
        let stream = matching_id.next()?;
        if matching_id.next().is_some()
            || stream.stream_id != self.numeric_id.to_string()
            || stream.pulse_receipt != Some(self.receipt)
            || stream.app_id != self.app_id
            || stream.app_name != self.app_name
            || stream.binary_name != self.binary_name
            || !has_label(stream)
            || transient_source(stream)
            || self.scope.is_some_and(|game| {
                self.receipt.game != Some(game)
                    || !display(Some(game), latest).is_some_and(|selected| std::ptr::eq(selected, stream))
            })
            || latest.streams.iter().filter(|s| {
                s.pulse_receipt.is_some_and(|r| r.serial == self.receipt.serial)
            }).count() != 1
        {
            return None;
        }
        Some(stream)
    }
}

fn select(playing: Option<AppId>, latest: Publication<'_>) -> Option<Binding> {
    select_stream(playing, latest, display(playing, latest)?)
}

fn select_stream(
    playing: Option<AppId>,
    latest: Publication<'_>,
    stream: &AppAudioStream,
) -> Option<Binding> {
    let receipt = stream.pulse_receipt?;
    if !has_label(stream) || playing.is_some_and(|id| receipt.game != Some(id)) {
        return None;
    }
    let binding = Binding {
        scope: playing,
        numeric_id: numeric_id(&stream.stream_id)?,
        receipt,
        app_id: stream.app_id,
        app_name: stream.app_name.clone(),
        binary_name: stream.binary_name.clone(),
    };
    binding.verified_stream(latest)?;
    Some(binding)
}

#[derive(Clone, Copy)]
enum Gesture {
    Pad {
        previous: Option<Id>,
        current: Option<Id>,
    },
    Pointer {
        pressed: bool,
        down: bool,
        released: bool,
        captured: bool,
    },
}

#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct Intent {
    binding: Binding,
    visit: Arc<AtomicBool>,
    volume_pct: u8,
}

impl Intent {
    pub(in crate::bigpicture) fn authorize<'a>(
        &self,
        latest: Publication<'a>,
    ) -> Option<(&'a str, u8)> {
        if !self.visit.load(Ordering::Acquire) {
            return None;
        }
        let stream = self.binding.verified_stream(latest)?;
        Some((stream.stream_id.as_str(), self.volume_pct))
    }
}

/// The same runner used by the live worker and by the no-I/O command sink.
/// If Pulse is missing, changed, or fails the write, do not try wpctl with
/// the same number. The CLI cannot make the read and write atomic.
pub(in crate::bigpicture) fn execute_pulse(
    intent: &Intent,
    ceiling: u8,
    fresh: impl Fn() -> bool,
    mut command: impl FnMut(&str, &[&str]) -> Option<String>,
) -> bool {
    if !fresh() || !intent.visit.load(Ordering::Acquire) {
        return false;
    }
    let Some(raw) = command("pactl", &["list", "sink-inputs"]) else {
        return false;
    };
    let streams = parse_observed_pulse_streams(&raw);
    let Some((id, requested)) = intent.authorize(Publication {
        backend: StreamBackend::ObservedPulseSinkInput,
        streams: &streams,
    }) else {
        return false;
    };
    let Ok(cmd) =
        set_stream_volume_clamped(id, requested.into(), clamp_safe_volume_ceiling(ceiling))
    else {
        return false;
    };
    let args: Vec<_> = cmd.args.iter().map(String::as_str).collect();
    if !fresh() || !intent.visit.load(Ordering::Acquire) || command(&cmd.program, &args).is_none() || !fresh() { return false; }
    let Some(raw) = command("pactl", &["list","sink-inputs"]) else { return false };
    let observed = parse_observed_pulse_streams(&raw);
    let applied = requested.min(clamp_safe_volume_ceiling(ceiling));
    fresh() && intent.visit.load(Ordering::Acquire) && intent.binding.verified_stream(Publication {
        backend: StreamBackend::ObservedPulseSinkInput, streams: &observed,
    }).and_then(AppAudioStream::observed_pulse_volume).is_some_and(|volume| volume.abs_diff(applied) <= 1)
}

#[derive(Default)]
pub(super) struct Gate {
    displayed: Option<Binding>,
    pointer_owner: bool,
    last_frame: Option<u64>,
    visit: Option<Arc<AtomicBool>>,
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.reset();
    }
}

impl Gate {
    pub(super) fn reset(&mut self) {
        if let Some(visit) = self.visit.take() {
            visit.store(false, Ordering::Release);
        }
        self.displayed = None;
        self.pointer_owner = false;
    }

    fn reduce(
        &mut self,
        frame: u64,
        shown: Option<&Binding>,
        gesture: Gesture,
        pending: bool,
        proposed: Option<u8>,
    ) -> Option<Intent> {
        if self.last_frame == Some(frame) {
            if self.displayed.as_ref() != shown {
                self.reset();
            }
            return None;
        }
        let consecutive = self.last_frame.and_then(|p| p.checked_add(1)) == Some(frame)
            && self.displayed.as_ref() == shown;
        self.last_frame = Some(frame);
        if !consecutive || shown.is_none() {
            self.reset();
        }
        let shown = shown?;
        self.displayed = Some(shown.clone());
        let visit = self
            .visit
            .get_or_insert_with(|| Arc::new(AtomicBool::new(true)));
        let directed = match gesture {
            Gesture::Pad { previous, current } => {
                self.pointer_owner = false;
                let id = shown.row_id();
                consecutive && previous == Some(id) && current == Some(id)
            }
            Gesture::Pointer {
                pressed,
                down,
                released,
                captured,
            } => {
                if pressed {
                    self.pointer_owner = consecutive && captured;
                }
                let owns = self.pointer_owner && (down || released);
                if released || !down {
                    self.pointer_owner = false;
                }
                owns
            }
        };
        if !directed || pending {
            return None;
        }
        Some(Intent {
            binding: shown.clone(),
            visit: Arc::clone(visit),
            volume_pct: proposed?.min(100),
        })
    }

    /// Production game audio preserves the slider shape even when the raw
    /// publication is absent or ambiguous. No sample must look like 0%.
    pub(super) fn draw_live_game(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        game: AppId,
        latest: Option<Publication<'_>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        let scope = Some(game);
        let latest = latest.filter(|p| p.backend.is_pulse());
        if latest.and_then(|p| display(scope, p)).is_none() {
            self.reset();
            level(rows, step, "app-volume-unknown", super::icons::SPEAKER_HIGH,
                super::t!("Per-app volume"), None, 0, false);
            rows.note(super::t!("Cannot read audio output."));
            return None;
        }
        let result = self.draw(rows, step, scope, latest, usable, pending);
        if pending {
            rows.note(super::t!("Applying the confirmed change…"));
        } else if latest.and_then(|p| select(scope, p)).is_none() {
            rows.note(super::t!("Unavailable"));
        }
        result
    }

    /// Reuse exactly the existing `level` widget (not a second focus/slider
    /// implementation). Its permissive drag calculation is only a proposal.
    pub(super) fn draw(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        playing: Option<AppId>,
        latest: Option<Publication<'_>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        let Some(latest) = latest else {
            self.reset();
            return None;
        };
        let Some(stream) = display(playing, latest) else {
            self.reset();
            return None;
        };
        let binding = (usable && rows.active)
            .then(|| select(playing, latest))
            .flatten();
        let name = if has_label(stream) {
            format!(
                "{} \u{00b7} {}",
                super::t!("Per-app volume"),
                stream.app_name
            )
        } else {
            super::t!("Per-app volume").to_owned()
        };
        self.draw_stream(rows, step, stream, latest.backend, &name, binding, pending)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_stream(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        stream: &AppAudioStream,
        backend: StreamBackend,
        name: &str,
        binding: Option<Binding>,
        pending: bool,
    ) -> Option<Intent> {
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let key = binding.as_ref().map_or_else(
            || "app-volume-readonly".to_owned(),
            Binding::row_key,
        );
        let current = backend.is_pulse().then(|| stream.observed_pulse_volume()).flatten();
        let (pressed, down, released) = ctx.input(|i| {
            (
                i.pointer.button_pressed(egui::PointerButton::Primary),
                i.pointer.primary_down(),
                i.pointer.button_released(egui::PointerButton::Primary),
            )
        });
        // Pointer ownership and controller direction must not be combined.
        // Keep capture possible while this same stream has pending readback.
        let level_step = if pressed || down || released
            || (step.delta > 0 && current.is_some_and(|pct| pct > 100))
        {
            Step {
                item: None,
                delta: 0,
            }
        } else {
            step
        };
        let proposed = level(
            rows,
            level_step,
            &key,
            super::icons::SPEAKER_HIGH,
            name,
            current,
            0,
            binding.is_some(),
        );
        let gesture = if pressed || down || released {
            let captured = binding
                .as_ref()
                .and_then(|b| ctx.read_response(b.row_id()))
                .is_some_and(|r| r.is_pointer_button_down_on() || r.clicked());
            Gesture::Pointer {
                pressed,
                down,
                released,
                captured,
            }
        } else {
            Gesture::Pad {
                previous: step.item,
                current: rows.focus.current,
            }
        };
        self.reduce(frame, binding.as_ref(), gesture, pending, proposed)
    }
}

/// Rows belong to the actual sink-input, not its position or a guessed app
/// name. Retiring a row drops its Gate and revokes any queued worker lease.
#[derive(Default)]
pub(super) struct Mixer {
    rows: BTreeMap<u32, Gate>,
}

fn active_tracks(latest: Publication<'_>) -> Vec<&AppAudioStream> {
    let mut result: Vec<_> = latest.streams.iter()
        .filter(|s| !transient_source(s))
        .collect();
    result.sort_by_key(|s| numeric_id(&s.stream_id));
    result
}

impl Mixer {
    pub(super) fn reset(&mut self) {
        self.rows.clear();
    }

    pub(super) fn draw(
        &mut self,
        rows: &mut DrawerRows<'_>,
        step: Step,
        publication: Option<Publication<'_>>,
        usable: bool,
        pending: bool,
    ) -> Option<Intent> {
        let Some(latest) = publication else {
            self.reset();
            rows.note(super::t!("Cannot read audio output."));
            return None;
        };
        let tracks = active_tracks(latest);
        if tracks.is_empty() {
            self.reset();
            rows.note(super::t!("Unavailable"));
            return None;
        }
        let active_ids: std::collections::BTreeSet<_> = tracks.iter()
            .filter_map(|s| numeric_id(&s.stream_id))
            .collect();
        self.rows.retain(|id, _| active_ids.contains(id));
        let mut duplicates = BTreeMap::new();
        for stream in &tracks {
            if has_label(stream) {
                *duplicates.entry(stream.app_name.as_str()).or_insert(0_usize) += 1;
            }
        }
        let mut ordinals = BTreeMap::new();
        let mut intent = None;
        for stream in tracks {
            let binding = (usable && rows.active)
                .then(|| select_stream(None, latest, stream))
                .flatten();
            let name = if !has_label(stream) {
                std::borrow::Cow::Borrowed(super::t!("Per-app volume"))
            } else if let Some(total) = duplicates.get(stream.app_name.as_str()).filter(|n| **n > 1) {
                let ordinal = ordinals.entry(stream.app_name.as_str()).or_insert(0_usize);
                *ordinal += 1;
                std::borrow::Cow::Owned(format!("{} ({ordinal}/{total})", stream.app_name))
            } else {
                std::borrow::Cow::Borrowed(stream.app_name.as_str())
            };
            // An invalid or duplicate ID must never inherit any persistent
            // row state. Still show the observed inventory without its input.
            let mut temporary = Gate::default();
            let gate = numeric_id(&stream.stream_id)
                .map(|id| self.rows.entry(id).or_default())
                .unwrap_or(&mut temporary);
            let next = gate.draw_stream(
                rows, step, stream, latest.backend, &name,
                binding, pending || intent.is_some(),
            );
            if intent.is_none() {
                intent = next;
            }
        }
        if pending {
            rows.note(super::t!("Applying the confirmed change…"));
        }
        intent
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers, PointerButton, Pos2, Rangef, Rect, vec2};
    use ui::{Theme, icons};

    use super::super::super::focus::{Focus, Place};
    use super::super::{DrawerRows, Step, level};
    use super::*;

    fn stream(id: &str, name: &str, app_id: Option<AppId>, volume: u8) -> AppAudioStream {
        AppAudioStream {
            stream_id: id.to_owned(),
            app_name: name.to_owned(),
            binary_name: format!("{name}-bin"),
            app_id,
            pulse_receipt: Some(PulseStreamReceipt {
                sink: 7,
                serial: 300 + id.parse::<u64>().unwrap(),
                game: app_id,
            }),
            volume_pct: volume,
            muted: false,
        }
    }

    fn pulse(streams: &[AppAudioStream]) -> Publication<'_> {
        Publication {
            backend: StreamBackend::PulseSinkInput,
            streams,
        }
    }

    fn old_selector(playing: AppId, streams: &[AppAudioStream]) -> Option<&AppAudioStream> {
        streams
            .iter()
            .find(|s| s.app_id == Some(playing))
            .or_else(|| streams.first())
    }

    fn slider(
        ctx: &egui::Context,
        focus: &mut Focus,
        key: &str,
        current: u8,
        delta: i32,
        events: Vec<Event>,
    ) -> (Option<u8>, bool) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let mut result = None;
        let _ = ctx
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    if result.is_some() {
                        return;
                    }
                    let previous = focus.current;
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows {
                        ui,
                        theme: &theme,
                        focus,
                        clip: screen,
                        span: Rangef::new(160.0, 620.0),
                        y: 90.0,
                        s: 1.0,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    let result_level = level(
                        &mut rows,
                        Step {
                            item: previous,
                            delta,
                        },
                        key,
                        icons::SPEAKER_HIGH,
                        "Per-app volume fixture",
                        Some(current),
                        0,
                        true,
                    );
                    let captures = ctx.read_response(qa_id(key)).is_some_and(|response| {
                        response.clicked() || response.is_pointer_button_down_on()
                    });
                    result = Some((result_level, captures));
                },
            )
            .textures_delta
            .clear();
        result.expect("real QAM slider")
    }

    fn pointer(pressed: bool) -> Vec<Event> {
        let pos = Pos2::new(538.0, 135.0);
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    fn draw(
        ctx: &egui::Context,
        focus: &mut Focus,
        gate: &mut Gate,
        playing: Option<AppId>,
        latest: Publication<'_>,
        delta: i32,
        events: Vec<Event>,
    ) -> Option<Intent> {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let theme = Theme::default();
        let mut result = None;
        let _ = ctx
            .run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let previous = focus.current;
                    focus.begin(ui, None, false);
                    let mut rows = DrawerRows {
                        ui,
                        theme: &theme,
                        focus,
                        clip: screen,
                        span: Rangef::new(160.0, 620.0),
                        y: 90.0,
                        s: 1.0,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    let candidate = gate.draw(
                        &mut rows,
                        Step {
                            item: previous,
                            delta,
                        },
                        playing,
                        Some(latest),
                        true,
                        false,
                    );
                    if candidate.is_some() {
                        assert!(result.is_none(), "more than one intent in a real frame");
                        result = candidate;
                    }
                },
            )
            .textures_delta
            .clear();
        result
    }

    #[test]
    fn only_live_game_streams_can_be_volume_targets() {
        let mut effect = stream("43", "pw-play", Some(42), 100);
        assert!(display(Some(42), pulse(std::slice::from_ref(&effect))).is_none());
        effect.app_name = "UI sound".into();
        effect.binary_name = "/usr/bin/pw-play".into();
        let game = stream("44", "Game", Some(42), 35);
        let contenders = [effect.clone(), game.clone()];
        assert!(display(None, pulse(&contenders)).is_none());
        assert!(display(Some(0), pulse(&contenders)).is_none());
        assert!(display(Some(7), pulse(&contenders)).is_none());
        // A transient row with the same game property is ambiguous even if
        // its label is excluded: the game shortcut may not guess ownership.
        assert!(display(Some(42), pulse(&contenders)).is_none());
        assert!(select(Some(42), pulse(&contenders)).is_none());
        assert!(select_stream(None, pulse(&contenders), &contenders[0]).is_none());
        assert_eq!(select_stream(None, pulse(&contenders), &contenders[1]).unwrap().numeric_id, 44);

        // An unrelated UI stream is not a competing game receipt. Bind both
        // the displayed app and the exact parsed receipt to that distinction.
        let mut unrelated = stream("43", "UI sound", None, 100);
        unrelated.binary_name = "/usr/bin/pw-play".into();
        let streams = [unrelated, game];
        assert_eq!(display(Some(42), pulse(&streams)).unwrap().stream_id, "44");
        assert_eq!(select(Some(42), pulse(&streams)).unwrap().numeric_id, 44);
        assert!(select(Some(7), pulse(&streams)).is_none());
        assert!(select_stream(None, pulse(&streams), &streams[0]).is_none());
    }

    #[test]
    fn qam_per_app_volume_old_level_sends_game_pad_or_release_to_the_other_stream() {
        let playing = [stream("41", "Synthetic game", Some(42), 26)];
        let replacement = [stream("88", "Synthetic chat", None, 47)];
        let key = "app-volume";
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        focus.current = Some(qa_id(key));
        let original = old_selector(42, &playing).unwrap();
        assert_eq!(original.stream_id, "41");
        slider(&ctx, &mut focus, key, original.volume_pct, 0, vec![]);
        let chosen = old_selector(42, &replacement).unwrap();
        let pad = slider(&ctx, &mut focus, key, chosen.volume_pct, 1, vec![]).0;
        assert_eq!(
            pad.map(|pct| (chosen.stream_id.as_str(), pct)),
            Some(("88", 52))
        );

        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        slider(&ctx, &mut focus, key, original.volume_pct, 0, vec![]);
        let (_, held) = slider(&ctx, &mut focus, key, original.volume_pct, 0, pointer(true));
        assert!(held, "real original row owns the press");
        let (pct, clicked) = slider(&ctx, &mut focus, key, chosen.volume_pct, 0, pointer(false));
        assert!(clicked, "same old widget ID treats release as its click");
        assert_eq!(pct.map(|_| chosen.stream_id.as_str()), Some("88"));

        focus.current = Some(qa_id("volume"));
        assert_eq!(
            slider(&ctx, &mut focus, "volume", 33, 1, vec![]).0,
            Some(38)
        );
    }

    #[test]
    fn qam_per_app_volume_real_draw_does_not_retarget_old_pad_or_pointer() {
        let playing = [stream("41", "Game A", Some(42), 26)];
        let game_b = [stream("41", "Game B", Some(77), 47)];
        let chat = [stream("88", "Synthetic Chat", None, 47)];
        let a = select(Some(42), pulse(&playing)).unwrap();
        let b = select(Some(77), pulse(&game_b)).unwrap();
        assert_ne!(a.row_id(), b.row_id());
        let mut gate = Gate::default();
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        focus.current = Some(a.row_id());
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&playing),
                0,
                vec![]
            )
            .is_none()
        );
        let own = draw(
            &ctx,
            &mut focus,
            &mut gate,
            Some(42),
            pulse(&playing),
            1,
            vec![],
        )
        .unwrap();
        assert_eq!(own.authorize(pulse(&playing)), Some(("41", 31)));
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(77),
                pulse(&game_b),
                1,
                vec![]
            )
            .is_none()
        );
        assert!(
            own.authorize(pulse(&playing)).is_none(),
            "old token revoked even with original stream unchanged"
        );
        focus.current = Some(b.row_id());
        assert_eq!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(77),
                pulse(&game_b),
                1,
                vec![]
            )
            .unwrap()
            .authorize(pulse(&game_b)),
            Some(("41", 52))
        );

        let mut gate = Gate::default();
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&playing),
                0,
                vec![]
            )
            .is_none()
        );
        let press = draw(
            &ctx,
            &mut focus,
            &mut gate,
            Some(42),
            pulse(&playing),
            0,
            pointer(true),
        )
        .unwrap();
        assert_eq!(
            press.authorize(pulse(&playing)).map(|(id, _)| id),
            Some("41")
        );
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&chat),
                0,
                vec![]
            )
            .is_none()
        );
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                None,
                pulse(&chat),
                1,
                pointer(false)
            )
            .is_none()
        );
        assert!(press.authorize(pulse(&playing)).is_none());
        // An idle desktop never offers an actionable game-volume binding.
        assert!(select(None, pulse(&chat)).is_none());
    }

    #[test]
    fn qam_per_app_volume_real_draw_rejects_drag_that_started_off_the_row() {
        let desktop = [stream("88", "Synthetic app", Some(42), 33)];
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut gate = Gate::default();
        let outside = Pos2::new(100.0, 30.0);
        let inside = Pos2::new(538.0, 135.0);
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                0,
                vec![]
            )
            .is_none()
        );
        let events = vec![
            Event::PointerMoved(outside),
            Event::PointerButton {
                pos: outside,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ];
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                0,
                events
            )
            .is_none()
        );
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                1,
                vec![Event::PointerMoved(inside)]
            )
            .is_none()
        );
        assert!(
            draw(
                &ctx,
                &mut focus,
                &mut gate,
                Some(42),
                pulse(&desktop),
                1,
                pointer(false)
            )
            .is_none()
        );
    }

    fn raw(id: &str, sink: u32, serial: u64, game: Option<u32>, name: &str) -> String {
        let game_prop = game.map_or(String::new(), |id| format!("\t\tsteam.app_id = \"{id}\"\n"));
        format!(
            "Sink Input #{id}\n\tSink: {sink}\n\tVolume: front-left: 17039 / 26% / 0.00 dB\n\tProperties:\n\t\tapplication.name = \"{name}\"\n\t\tapplication.process.binary = \"binary\"\n\t\tobject.serial = \"{serial}\"\n{game_prop}\n"
        )
    }

    #[test]
    fn w09_qam_game_volume_requires_an_observed_sample_and_uncontested_owner() {
        let one = raw("41", 7, 341, Some(42), "Game").replace("26%", "100%");
        let valid = parse_observed_pulse_streams(&one);
        let publish = |streams| Publication { backend: StreamBackend::ObservedPulseSinkInput, streams };
        assert_eq!(display(Some(42), publish(&valid)).unwrap().volume_pct, 100);
        assert!(display(None, publish(&valid)).is_none());
        assert!(select(Some(42), publish(&valid)).is_some());
        let missing = one.replace("100%", "unknown");
        assert_eq!(parse_pactl_list_sink_inputs(&missing)[0].volume_pct, 100);
        let missing_rows = parse_observed_pulse_streams(&missing);
        assert!(!missing_rows.is_empty());
        assert!(select(Some(42), publish(&missing_rows)).is_none());
        let duplicate = one.replace("\tProperties:", "\tVolume: front-left: 2000 / 3%\n\tProperties:");
        let duplicate_rows = parse_observed_pulse_streams(&duplicate);
        assert!(select(Some(42), publish(&duplicate_rows)).is_none());
        let both = one + raw("42", 7, 342, Some(42), "Unknown App").as_str();
        let both = parse_observed_pulse_streams(&both);
        assert_eq!(both.len(), 2);
        assert!(select(Some(42), publish(&both)).is_none());
    }

    #[test]
    fn w10_k7_mixer_lists_later_tracks_and_unknown_does_not_poison_other_receipts() {
        let known: String = (1..=6).map(|id|
            raw(&id.to_string(), 7, 340+id, None, &format!("App {id}"))
        ).collect();
        let missing = raw("7", 7, 347, None, "Unreadable").replace("26%", "unknown");
        let alternate = raw("8", 7, 348, None, "Real 100").replace("26%", "100%");
        let streams = parse_observed_pulse_streams(&format!("{known}{missing}{alternate}"));
        let publication = pulse(&streams);
        let tracks = active_tracks(publication);
        assert_eq!(tracks.len(), 8);
        assert_eq!(tracks[4].stream_id, "5");
        assert_eq!(tracks[6].observed_pulse_volume(), None);
        assert_eq!(tracks[7].observed_pulse_volume(), Some(100));
        assert!(select_stream(None, publication, tracks[6]).is_none());
        let selected = select_stream(None, publication, tracks[4]).unwrap();
        assert_eq!(selected.numeric_id, 5);
        assert!(selected.verified_stream(publication).is_some());

        let collision = missing.replace("object.serial = \"347\"", "object.serial = \"345\"");
        let duplicate = parse_observed_pulse_streams(&format!("{known}{collision}"));
        assert!(selected.verified_stream(pulse(&duplicate)).is_none());
    }

    #[test]
    fn w10_k7_mixer_worker_rejects_recycled_row_and_checks_real_readback() {
        let first = raw("5", 7, 345, None, "Fixture");
        let snapshot = parse_observed_pulse_streams(&first);
        let b = select_stream(None, pulse(&snapshot), &snapshot[0]).unwrap();
        let mut gate = Gate::default();
        let focused = Gesture::Pad { previous: Some(b.row_id()), current: Some(b.row_id()) };
        assert!(gate.reduce(1, Some(&b), focused, false, Some(65)).is_none());
        let intent = gate.reduce(2, Some(&b), focused, false, Some(65)).unwrap();
        let replaced = raw("5", 7, 440, None, "Fixture");
        let mut reads = 0;
        assert!(!execute_pulse(&intent, 80, || true, |tool, args| {
            assert_eq!((tool, args), ("pactl", ["list", "sink-inputs"].as_slice()));
            reads += 1;
            Some(replaced.clone())
        }));
        assert_eq!(reads, 1);

        let mut writes = 0;
        assert!(!execute_pulse(&intent, 80, || true, |tool, args| {
            assert_eq!(tool, "pactl");
            if args == ["list", "sink-inputs"] {
                // The server accepted the action but did not apply the level.
                Some(first.clone())
            } else {
                assert_eq!(args, ["set-sink-input-volume", "5", "65%"]);
                writes += 1;
                Some(String::new())
            }
        }));
        assert_eq!(writes, 1);
        assert!(execute_pulse(&intent, 80, || true, |tool, args| {
            assert_eq!(tool, "pactl");
            if args == ["list", "sink-inputs"] {
                Some(if writes == 1 { first.clone() } else { first.replace("26%", "65%") })
            } else {
                assert_eq!(args, ["set-sink-input-volume", "5", "65%"]);
                writes += 1;
                Some(String::new())
            }
        }));
        assert_eq!(writes, 2);
        gate.reset();
        assert!(!execute_pulse(&intent, 80, || true, |_, _| panic!("retired row issued a command")));
    }

    #[test]
    fn qam_per_app_volume_authorization_distinguishes_real_pulse_receipts_and_ambiguous_names() {
        let first = raw("41", 7, 341, Some(42), "Game");
        let stable = parse_pactl_list_sink_inputs(&first);
        let target = select(Some(42), pulse(&stable)).unwrap();
        let keyboard = Gesture::Pad {
            previous: Some(target.row_id()),
            current: Some(target.row_id()),
        };
        let mut gate = Gate::default();
        assert!(
            gate.reduce(1, Some(&target), keyboard, false, Some(32))
                .is_none()
        );
        assert!(
            gate.reduce(2, Some(&target), keyboard, true, Some(32))
                .is_none()
        );
        let intent = gate
            .reduce(3, Some(&target), keyboard, false, Some(32))
            .unwrap();
        assert!(
            gate.reduce(3, Some(&target), keyboard, false, Some(32))
                .is_none()
        );
        assert_eq!(intent.authorize(pulse(&stable)), Some(("41", 32)));
        assert!(
            intent
                .authorize(Publication {
                    backend: StreamBackend::WirePlumberNode,
                    streams: &stable
                })
                .is_none()
        );
        let name_hint_only = raw("41", 7, 341, None, "steam_app_42");
        assert_eq!(
            parse_pactl_list_sink_inputs(&name_hint_only)[0].app_id,
            Some(42)
        );
        for changed in [
            String::new(),
            raw("41", 8, 341, Some(42), "Game"),
            raw("41", 7, 444, Some(42), "Game"),
            raw("41", 7, 341, Some(77), "Another app"),
            first.replace("\t\tobject.serial = \"341\"\n", ""),
            first.replace(
                "object.serial = \"341\"",
                "object.serial = \"341\"\n\t\tobject.serial = \"342\"",
            ),
            first.replace(
                "steam.app_id = \"42\"",
                "steam.app_id = \"42\"\n\t\tSteamAppId = \"77\"",
            ),
            format!(
                "{first}{}",
                raw("44", 7, 444, Some(42), "Second game stream")
            ),
            format!(
                "{first}{}",
                raw("041", 7, 444, Some(77), "Duplicate number")
            ),
            format!("{first}{}", raw("44", 7, 341, Some(77), "Duplicate serial")),
            name_hint_only,
        ] {
            let latest = parse_pactl_list_sink_inputs(&changed);
            assert!(intent.authorize(pulse(&latest)).is_none(), "{changed}");
        }
        // A changed publication in a second egui pass of this very frame
        // revokes the accepted intent rather than retargeting the old step.
        let moved = parse_pactl_list_sink_inputs(&raw("41", 8, 341, Some(42), "Game"));
        let replacement = select(Some(42), pulse(&moved)).unwrap();
        assert!(
            gate.reduce(3, Some(&replacement), keyboard, false, Some(36))
                .is_none()
        );
        assert!(intent.authorize(pulse(&stable)).is_none());
    }

    #[test]
    fn qam_per_app_volume_worker_checks_current_identity_and_never_crosses_backends() {
        use std::cell::Cell;
        let first = raw("41", 7, 341, Some(42), "Game");
        let streams = parse_pactl_list_sink_inputs(&first);
        let binding = select(Some(42), pulse(&streams)).unwrap();
        let status = Gesture::Pad {
            previous: Some(binding.row_id()),
            current: Some(binding.row_id()),
        };
        let mut gate = Gate::default();
        gate.reduce(1, Some(&binding), status, false, None);
        let intent = gate
            .reduce(2, Some(&binding), status, false, Some(80))
            .unwrap();
        for (read, live_after_read, respond, expected_writes, expected_success) in [
            (Some(first.clone()), true, true, 1, true),
            (Some(first.clone()), true, false, 1, false),
            (Some(first.clone()), false, true, 0, false),
            (
                Some(raw("41", 8, 341, Some(42), "Game")),
                true,
                true,
                0,
                false,
            ),
            (
                Some(raw("41", 7, 443, Some(42), "Game")),
                true,
                true,
                0,
                false,
            ),
            (
                Some(raw("41", 7, 341, Some(77), "Other app")),
                true,
                true,
                0,
                false,
            ),
            (None, true, true, 0, false),
        ] {
            let live = Cell::new(true);
            let mut calls = Vec::new();
            let good = execute_pulse(
                &intent,
                60,
                || live.get(),
                |command, args| {
                    calls.push(format!("{command} {}", args.join(" ")));
                    if args == ["list", "sink-inputs"] {
                        live.set(live_after_read);
                        if calls.len() > 1 { read.as_ref().map(|s| s.replace("26%", "60%")) } else { read.clone() }
                    } else {
                        assert_eq!(command, "pactl");
                        assert_eq!(args, ["set-sink-input-volume", "41", "60%"]);
                        respond.then(String::new)
                    }
                },
            );
            assert_eq!(good, expected_success);
            assert_eq!(calls[0], "pactl list sink-inputs");
            assert_eq!(calls.len(), 1 + expected_writes + usize::from(expected_success), "{calls:?}");
        }

        // A final read can outlive the worker deadline without changing the
        // focused game. Its apparently matching levels are not a fresh receipt.
        let still_fresh = Cell::new(true);
        let mut reads = 0;
        assert!(!execute_pulse(&intent, 60, || still_fresh.get(), |cmd, args| {
            assert_eq!(cmd, "pactl");
            if args == ["list", "sink-inputs"] {
                reads += 1;
                if reads == 2 { still_fresh.set(false); }
                Some(first.replace("26%", "60%"))
            } else {
                assert_eq!(args, ["set-sink-input-volume", "41", "60%"]);
                Some(String::new())
            }
        }));
        assert_eq!(reads, 2);

        // The queue was valid, but the drawer changed/closed while the worker
        // was obtaining its authoritative snapshot.
        let live = Cell::new(0);
        assert!(!execute_pulse(
            &intent,
            60,
            || true,
            |tool, args| {
                assert_eq!((tool, args), ("pactl", ["list", "sink-inputs"].as_slice()));
                live.set(live.get() + 1);
                gate.reset();
                Some(first.clone())
            }
        ));
        assert_eq!(live.get(), 1);
        assert!(!execute_pulse(
            &intent,
            60,
            || true,
            |_, _| panic!("revoked jobs never access the provider")
        ));
    }
}
