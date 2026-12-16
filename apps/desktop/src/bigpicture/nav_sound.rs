//! Zero-dependency synthesized UI navigation sound effects for Big Picture.
//!
//! Generates subtle, short 16-bit mono PCM WAV cues in memory using pure Rust
//! stdlib and plays them asynchronously on a single background worker thread
//! via PipeWire (`pw-play`), falling back to PulseAudio (`paplay`) or ALSA
//! (`aplay`). Rapid inputs are debounced/coalesced so scrolling never queues a
//! backlog or spawns runaway processes, and playback silently no-ops when
//! disabled or when no audio playback binary is available.

use std::f32::consts::TAU;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// PCM sample rate (Hz) used for all synthesized UI cues.
pub const SAMPLE_RATE: u32 = 44_100;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;

/// Minimum interval between consecutive focus-move ticks so rapid D-pad/stick
/// scrolling stays crisp and never floods the audio pipeline.
const FOCUS_DEBOUNCE: Duration = Duration::from_millis(45);
/// Minimum interval between other UI cues.
const ACTION_DEBOUNCE: Duration = Duration::from_millis(25);
/// Drop a queued cue if it waited too long behind an in-flight sound.
const MAX_QUEUE_AGE: Duration = Duration::from_millis(120);

/// UI navigation audio cues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cue {
    /// Subtle, crisp tick when focus moves between items.
    FocusMove,
    /// Soft two-tone ascending chime on confirm/select.
    Confirm,
    /// Soft descending thud on back/cancel.
    Back,
    /// Gentle ascending pip on tab switch.
    TabSwitch,
}

impl Cue {
    #[cfg(test)]
    pub const ALL: [Cue; 4] = [Cue::FocusMove, Cue::Confirm, Cue::Back, Cue::TabSwitch];

    fn filename(self) -> &'static str {
        match self {
            Cue::FocusMove => "focus_move.wav",
            Cue::Confirm => "confirm.wav",
            Cue::Back => "back.wav",
            Cue::TabSwitch => "tab_switch.wav",
        }
    }

    fn min_interval(self) -> Duration {
        match self {
            Cue::FocusMove => FOCUS_DEBOUNCE,
            Cue::Confirm | Cue::Back | Cue::TabSwitch => ACTION_DEBOUNCE,
        }
    }
}

/// Synthesize a clean, subtle 16-bit mono PCM WAV buffer for `cue`.
pub fn synthesize_wav(cue: Cue) -> Vec<u8> {
    let samples = synthesize_pcm(cue);
    encode_wav_pcm16(&samples, SAMPLE_RATE)
}

/// Synthesize mono 16-bit signed PCM samples for `cue`.
pub fn synthesize_pcm(cue: Cue) -> Vec<i16> {
    match cue {
        Cue::FocusMove => {
            // Short 24 ms gentle wooden/glass tick (860 -> 1080 Hz).
            synth_sweep(24, 860.0, 1080.0, 0.11, 2.5, 16.0)
        }
        Cue::Confirm => {
            // Subtle 64 ms two-note ascending chime (660 Hz then 990 Hz).
            let mut a = synth_sweep(30, 660.0, 680.0, 0.14, 3.0, 12.0);
            let b = synth_sweep(44, 990.0, 1010.0, 0.13, 3.0, 16.0);
            let overlap = (SAMPLE_RATE as usize * 10) / 1000;
            let total = a.len() + b.len().saturating_sub(overlap);
            a.resize(total, 0);
            let start = total - b.len();
            for (i, sample) in b.into_iter().enumerate() {
                a[start + i] = a[start + i].saturating_add(sample);
            }
            a
        }
        Cue::Back => {
            // Soft 48 ms descending thud (410 -> 210 Hz).
            synth_sweep(48, 410.0, 210.0, 0.14, 3.0, 18.0)
        }
        Cue::TabSwitch => {
            // Crisp 42 ms ascending sweep (520 -> 780 Hz) with slight harmonic.
            synth_sweep(42, 520.0, 780.0, 0.12, 2.5, 15.0)
        }
    }
}

fn synth_sweep(
    duration_ms: u32,
    start_hz: f32,
    end_hz: f32,
    gain: f32,
    attack_ms: f32,
    decay_ms: f32,
) -> Vec<i16> {
    let n = ((SAMPLE_RATE as u64 * u64::from(duration_ms)) / 1000).max(1) as usize;
    let sr = SAMPLE_RATE as f32;
    let attack_s = (attack_ms / 1000.0).max(0.0005);
    let decay_s = (decay_ms / 1000.0).max(0.001);
    let total_s = n as f32 / sr;
    let mut out = Vec::with_capacity(n);
    let mut phase = 0.0_f32;

    for i in 0..n {
        let t = i as f32 / sr;
        let frac = (t / total_s).clamp(0.0, 1.0);
        let freq = start_hz + (end_hz - start_hz) * frac;
        phase = (phase + TAU * freq / sr) % TAU;

        // Smooth attack + exponential tail + short fade-out at the very end to avoid clicks.
        let attack = (t / attack_s).min(1.0);
        let decay = (-(t / decay_s)).exp();
        let tail_fade = if frac > 0.85 {
            ((1.0 - frac) / 0.15).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let env = attack * decay * tail_fade;
        let wave = phase.sin() * 0.85 + (phase * 2.0).sin() * 0.15;
        let v = (wave * env * gain).clamp(-1.0, 1.0);
        out.push((v * i16::MAX as f32).round() as i16);
    }
    out
}

/// Encode mono 16-bit little-endian PCM samples into a standard RIFF WAVE file.
pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * u32::from(CHANNELS) * u32::from(BITS_PER_SAMPLE / 8);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);

    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (PCM)
    wav.extend_from_slice(&CHANNELS.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

/// Pure rate-limiter/debouncer used to prevent audio spam during fast scrolling.
#[derive(Default)]
pub(crate) struct RateLimiter {
    last_played: Option<(Cue, Instant)>,
}

impl RateLimiter {
    pub(crate) fn allow(&mut self, cue: Cue, now: Instant) -> bool {
        if let Some((prev_cue, prev_at)) = self.last_played {
            let elapsed = now.saturating_duration_since(prev_at);
            // Always allow a distinct non-focus action cue unless it's a duplicate burst;
            // throttle rapid focus-move ticks strictly.
            let min_gap = if prev_cue == cue {
                cue.min_interval()
            } else if cue == Cue::FocusMove {
                FOCUS_DEBOUNCE
            } else {
                Duration::ZERO
            };
            if elapsed < min_gap {
                return false;
            }
        }
        self.last_played = Some((cue, now));
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BackendKind {
    PwPlay,
    PaPlay,
    APlay,
}

#[derive(Clone, Debug)]
struct Backend {
    kind: BackendKind,
    bin: PathBuf,
}

impl Backend {
    fn detect() -> Option<Self> {
        let candidates = [
            (BackendKind::PwPlay, "pw-play"),
            (BackendKind::PaPlay, "paplay"),
            (BackendKind::APlay, "aplay"),
        ];
        for (kind, name) in candidates {
            if let Some(bin) = find_in_path(name) {
                return Some(Self { kind, bin });
            }
        }
        None
    }

    fn play_file(&self, path: &Path) {
        let mut cmd = Command::new(&self.bin);
        if self.kind == BackendKind::APlay {
            cmd.arg("-q");
        }
        cmd.arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = cmd.status();
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    #[cfg(unix)]
    {
        for dir in ["/usr/bin", "/usr/local/bin", "/bin"] {
            let candidate = Path::new(dir).join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

struct CueFiles {
    focus_move: PathBuf,
    confirm: PathBuf,
    back: PathBuf,
    tab_switch: PathBuf,
}

impl CueFiles {
    fn materialize() -> Option<Self> {
        let dir = std::env::temp_dir().join(format!("aurora-nav-sounds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        let write = |cue: Cue| -> Option<PathBuf> {
            let path = dir.join(cue.filename());
            std::fs::write(&path, synthesize_wav(cue)).ok()?;
            Some(path)
        };
        Some(Self {
            focus_move: write(Cue::FocusMove)?,
            confirm: write(Cue::Confirm)?,
            back: write(Cue::Back)?,
            tab_switch: write(Cue::TabSwitch)?,
        })
    }

    fn path(&self, cue: Cue) -> &Path {
        match cue {
            Cue::FocusMove => &self.focus_move,
            Cue::Confirm => &self.confirm,
            Cue::Back => &self.back,
            Cue::TabSwitch => &self.tab_switch,
        }
    }
}

struct Mailbox {
    pending: Mutex<Option<(Cue, Instant)>>,
    limiter: Mutex<RateLimiter>,
    wake: Condvar,
}

struct Player {
    mailbox: &'static Mailbox,
}

impl Player {
    fn global() -> Option<&'static Self> {
        static PLAYER: OnceLock<Option<Player>> = OnceLock::new();
        PLAYER
            .get_or_init(|| {
                let backend = Backend::detect()?;
                let files = CueFiles::materialize()?;
                let mailbox: &'static Mailbox = Box::leak(Box::new(Mailbox {
                    pending: Mutex::new(None),
                    limiter: Mutex::new(RateLimiter::default()),
                    wake: Condvar::new(),
                }));
                let spawn_ok = std::thread::Builder::new()
                    .name("bp-nav-sound".into())
                    .spawn(move || worker_loop(mailbox, backend, files))
                    .is_ok();
                if !spawn_ok {
                    return None;
                }
                Some(Player { mailbox })
            })
            .as_ref()
    }

    fn enqueue(&self, cue: Cue, now: Instant) -> bool {
        {
            let Ok(mut limiter) = self.mailbox.limiter.lock() else {
                return false;
            };
            if !limiter.allow(cue, now) {
                return false;
            }
        }
        if let Ok(mut pending) = self.mailbox.pending.lock() {
            // Overwrite any unstarted cue so rapid navigation never builds a backlog.
            *pending = Some((cue, now));
            self.mailbox.wake.notify_one();
            true
        } else {
            false
        }
    }
}

fn worker_loop(mailbox: &'static Mailbox, backend: Backend, files: CueFiles) {
    loop {
        let item = {
            let Ok(mut guard) = mailbox.pending.lock() else {
                return;
            };
            while guard.is_none() {
                let Ok(next) = mailbox.wake.wait(guard) else {
                    return;
                };
                guard = next;
            }
            guard.take()
        };
        if let Some((cue, queued_at)) = item {
            if queued_at.elapsed() <= MAX_QUEUE_AGE {
                backend.play_file(files.path(cue));
            }
        }
    }
}

/// Play a UI navigation cue asynchronously if `enabled` is true.
///
/// Non-blocking, debounced, and silently no-ops when disabled or when no audio
/// playback backend (`pw-play`, `paplay`, `aplay`) is available.
pub fn play(cue: Cue, enabled: bool) -> bool {
    if !enabled {
        return false;
    }
    let Some(player) = Player::global() else {
        return false;
    };
    player.enqueue(cue, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_headers_and_pcm_payloads_are_valid_for_all_cues() {
        for cue in Cue::ALL {
            let pcm = synthesize_pcm(cue);
            assert!(!pcm.is_empty(), "{cue:?} produced empty PCM");
            assert!(pcm.iter().any(|&s| s != 0), "{cue:?} produced silent PCM");
            // Keep cues subtle (well below clipping).
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            assert!(peak < 12_000, "{cue:?} peak {peak} is too loud for a subtle UI cue");

            let wav = synthesize_wav(cue);
            assert!(wav.len() > 44);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[12..16], b"fmt ");
            assert_eq!(&wav[36..40], b"data");

            let riff_size = u32::from_le_bytes(wav[4..8].try_into().unwrap());
            let audio_format = u16::from_le_bytes(wav[20..22].try_into().unwrap());
            let channels = u16::from_le_bytes(wav[22..24].try_into().unwrap());
            let sample_rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
            let bits = u16::from_le_bytes(wav[34..36].try_into().unwrap());
            let data_size = u32::from_le_bytes(wav[40..44].try_into().unwrap());

            assert_eq!(audio_format, 1);
            assert_eq!(channels, 1);
            assert_eq!(sample_rate, SAMPLE_RATE);
            assert_eq!(bits, 16);
            assert_eq!(data_size as usize, pcm.len() * 2);
            assert_eq!(riff_size, 36 + data_size);
            assert_eq!(wav.len(), 44 + data_size as usize);
        }
    }

    #[test]
    fn rate_limiter_debounces_rapid_focus_moves_without_blocking_actions() {
        let mut limiter = RateLimiter::default();
        let t0 = Instant::now();

        assert!(limiter.allow(Cue::FocusMove, t0));
        // Rapid scroll ticks inside the debounce window are dropped.
        assert!(!limiter.allow(Cue::FocusMove, t0 + Duration::from_millis(10)));
        assert!(!limiter.allow(Cue::FocusMove, t0 + Duration::from_millis(44)));
        // Once past FOCUS_DEBOUNCE, focus tick is allowed again.
        assert!(limiter.allow(Cue::FocusMove, t0 + FOCUS_DEBOUNCE));

        // A distinct confirm/back/tab cue immediately after a focus move is allowed.
        let t1 = t0 + FOCUS_DEBOUNCE + Duration::from_millis(5);
        assert!(limiter.allow(Cue::Confirm, t1));
        // Duplicate confirm within ACTION_DEBOUNCE is throttled.
        assert!(!limiter.allow(Cue::Confirm, t1 + Duration::from_millis(10)));
        assert!(limiter.allow(Cue::Confirm, t1 + ACTION_DEBOUNCE));
    }

    #[test]
    fn disabled_play_is_silent_noop() {
        for cue in Cue::ALL {
            assert!(!play(cue, false));
        }
    }

    #[test]
    fn ui_nav_sounds_setting_defaults_true_and_roundtrips() {
        let mut prefs = crate::app::Prefs::default();
        assert!(prefs.ui_nav_sounds);

        // Missing field in older saved JSON defaults to true.
        let legacy: crate::app::Prefs = serde_json::from_str("{}").unwrap();
        assert!(legacy.ui_nav_sounds);

        // Explicit false persists across JSON roundtrip.
        prefs.ui_nav_sounds = false;
        let encoded = serde_json::to_string(&prefs).unwrap();
        let decoded: crate::app::Prefs = serde_json::from_str(&encoded).unwrap();
        assert!(!decoded.ui_nav_sounds);

        // Explicit true persists across JSON roundtrip.
        prefs.ui_nav_sounds = true;
        let encoded = serde_json::to_string(&prefs).unwrap();
        let decoded: crate::app::Prefs = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.ui_nav_sounds);
    }
}
