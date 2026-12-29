//! A local, single-worker reader for explicitly admitted public UI labels.
//!
//! The UI's focus admission path owns the privacy decision; no arbitrary
//! widget text, user content, input text, error text or account identity may
//! be passed to `speak`. This service never logs or stores utterances on disk.
//! Only the Linux production worker may launch the trusted local synthesizer.
//! Unit tests exercise the mailbox/parameters only, never audio or processes.

use super::ReaderSettings;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

const MAX_LABEL_BYTES: usize = 512;

struct Utterance {
    generation: u64,
    text: String,
    settings: ReaderSettings,
    language: i18n::Lang,
}

struct Mailbox {
    settings: ReaderSettings,
    language: i18n::Lang,
    generation: u64,
    pending: Option<Utterance>,
    active: Option<u64>,
    failed: bool,
    settings_revision: u64,
    probe_pending: bool,
    worker_started: bool,
    start_attempted: bool,
}

impl Default for Mailbox {
    fn default() -> Self {
        Self {
            settings: ReaderSettings::default(),
            language: i18n::Lang::English,
            generation: 0,
            pending: None,
            active: None,
            failed: false,
            settings_revision: 0,
            probe_pending: false,
            worker_started: false,
            start_attempted: false,
        }
    }
}

impl Mailbox {
    fn retire(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
    }

    // Frame-end no-focus cancellation may be called more than once. Wake
    // only when a pending or still-current active ticket actually exists.
    fn revoke_if_live(&mut self) -> bool {
        if self.pending.is_none() && self.active != Some(self.generation) {
            return false;
        }
        self.retire();
        true
    }

    /// Repeated frame publication is idempotent. Changes, including locale,
    /// invalidate the old ticket; disabling also discards pending text.
    fn configure(&mut self, settings: ReaderSettings, language: i18n::Lang) -> bool {
        let settings = settings.bounded();
        if self.settings == settings && self.language == language {
            return false;
        }
        self.retire();
        self.settings = settings;
        self.language = language;
        self.settings_revision = self.settings_revision.wrapping_add(1);
        self.probe_pending = settings.enabled;
        // An explicitly changed voice/setting is a fresh attempt. Do not
        // let an old voice's failure suppress the new one indefinitely.
        // Identical frame publication still preserves the failure receipt.
        self.failed = false;
        // Allow one worker start for a changed configuration, even if the
        // prior spawn failed while speech remained enabled.
        self.start_attempted = false;
        true
    }

    fn take_probe(&mut self) -> Option<u64> {
        std::mem::take(&mut self.probe_pending).then_some(self.settings_revision)
    }

    fn finish_probe(&mut self, revision: u64, available: bool) {
        // Focus offers and covers retire speech, not backend availability.
        // Only reconfiguration may make this receipt stale.
        if !available && self.settings.enabled && self.settings_revision == revision {
            self.failed = true;
        }
    }

    fn reserve_worker_start(&mut self) -> bool {
        if !self.settings.enabled || self.worker_started || self.start_attempted {
            return false;
        }
        self.start_attempted = true;
        self.worker_started = true;
        true
    }

    fn worker_start_failed(&mut self) {
        self.worker_started = false;
        self.failed = self.settings.enabled;
        self.pending = None;
    }

    fn offer(&mut self, text: &str) -> bool {
        if !self.settings.enabled || self.settings.volume == 0 {
            return false;
        }
        // Bound work before trimming; malformed text revokes any previous
        // focus but does not wake an otherwise idle worker.
        if text.len() > MAX_LABEL_BYTES || text.chars().any(char::is_control) {
            return self.revoke_if_live();
        }
        let text = text.trim();
        if text.is_empty() {
            return self.revoke_if_live();
        }
        self.retire();
        self.pending = Some(Utterance {
            generation: self.generation,
            text: text.to_owned(),
            settings: self.settings,
            language: self.settings.language.resolve(self.language),
        });
        true
    }

    fn current(&self, generation: u64) -> bool {
        self.settings.enabled && self.settings.volume > 0 && self.generation == generation
    }

    fn take_speech(&mut self) -> Option<Utterance> {
        if self.active.is_some() {
            return None;
        }
        let job = self.pending.take()?;
        self.active = Some(job.generation);
        Some(job)
    }

    fn finish(&mut self, generation: u64, success: Option<bool>) {
        if self.active != Some(generation) {
            return;
        }
        self.active = None;
        if self.current(generation) {
            if let Some(success) = success {
                self.failed = !success;
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SpeechParams {
    amplitude: u8,
    speed: u16,
    pitch: u8,
    voice: &'static str,
}

/// Keep all option operands bounded/typed and map locale to literal voice
/// IDs, not settings strings. espeak's pitch upper bound is 99.
fn speech_params(settings: ReaderSettings, lang: i18n::Lang, classic: bool) -> SpeechParams {
    let settings = settings.bounded();
    SpeechParams {
        amplitude: settings.volume,
        speed: 80 + u16::from(settings.rate) * 180 / 100,
        pitch: settings.pitch.min(99),
        voice: match lang {
            i18n::Lang::English => "en",
            i18n::Lang::French => "fr",
            i18n::Lang::Russian => "ru",
            i18n::Lang::Spanish => "es",
            i18n::Lang::SimplifiedChinese if classic => "zh",
            i18n::Lang::SimplifiedChinese => "cmn",
        },
    }
}

#[derive(Default)]
struct Engine {
    state: Mutex<Mailbox>,
    changed: Condvar,
}

impl Engine {
    fn lock(&self) -> MutexGuard<'_, Mailbox> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(Engine::default)
}

/// Publish the current locally persisted, explicitly enabled preference.
/// The hot path is only an in-memory mailbox update. Initial enable can
/// create one sleeping background thread; it alone performs process I/O.
pub(crate) fn set_current(settings: ReaderSettings) {
    let engine = engine();
    let changed = {
        let mut state = engine.lock();
        state.configure(settings, i18n::language())
    };
    if changed {
        engine.changed.notify_one();
        #[cfg(all(target_os = "linux", not(test)))]
        ensure_worker(engine);
    }
}

/// Caller must admit a visible public static label (possibly a public
/// on/off or numeric value). Never pass arbitrary runtime widget strings.
pub(crate) fn speak(text: &str) {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        let engine = engine();
        let changed = {
            let mut state = engine.lock();
            if state.language != i18n::language() {
                // Even for a manual voice, a UI-language switch not yet
                // published cannot submit text from the old interface.
                state.revoke_if_live()
            } else if state.worker_started {
                state.offer(text)
            } else {
                false
            }
        };
        if changed {
            engine.changed.notify_one();
        }
    }
    // Unsupported platforms and test binaries must not launch a program or
    // retain speech text even if a preference is enabled.
    #[cfg(not(all(target_os = "linux", not(test))))]
    let _ = text;
}

/// Revoke the active ticket and the single pending utterance. This does not
/// change the user's preference, so a later admitted focus can speak again.
pub(crate) fn cancel() {
    let engine = engine();
    let changed = engine.lock().revoke_if_live();
    if changed {
        engine.changed.notify_one();
    }
}

/// This is an unavailable/error indication, not a claim that sound reached
/// the speakers. Only a current utterance's successful exit clears an error.
pub(crate) fn failed() -> bool {
    let state = engine().lock();
    state.settings.enabled && (state.failed || !cfg!(all(target_os = "linux", not(test))))
}

#[cfg(target_os = "linux")]
fn ensure_worker(engine: &'static Engine) {
    if !engine.lock().reserve_worker_start() {
        return;
    }
    if std::thread::Builder::new()
        .name("aurora-public-reader".into())
        .spawn(move || linux::run(engine))
        .is_err()
    {
        engine.lock().worker_start_failed();
    }
}

// Keep the production backend type-checked by Linux test builds; tests
// cannot reach its launch path because publication/speak are gated above.
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::{self, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    // Never search PATH or execute a user-supplied path, shell, service or
    // network provider. Both binaries are distro-owned local tools.
    const SYNTHESIZERS: [(&str, bool); 2] = [
        ("/usr/bin/espeak-ng", false),
        ("/usr/bin/espeak", true),
    ];
    const POLL: Duration = Duration::from_millis(20);
    const MAX_SPEECH: Duration = Duration::from_secs(20);

    enum Work {
        Probe(u64),
        Speech(Utterance),
    }

    fn next(engine: &Engine) -> Work {
        let mut state = engine.lock();
        loop {
            if let Some(revision) = state.take_probe() {
                return Work::Probe(revision);
            }
            if let Some(job) = state.take_speech() {
                return Work::Speech(job);
            }
            // Idle (including disabled) does not poll or wake periodically.
            state = engine.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn available() -> bool {
        SYNTHESIZERS.iter().any(|(path, _)| {
            std::fs::metadata(path)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    }

    pub(super) fn run(engine: &'static Engine) {
        loop {
            match next(engine) {
                Work::Probe(revision) => {
                    let available = available();
                    engine.lock().finish_probe(revision, available);
                }
                Work::Speech(job) => {
                    let result = render(engine, &job);
                    engine.lock().finish(job.generation, result);
                }
            }
        }
    }

    struct OwnedChild {
        child: Child,
        reaped: bool,
    }

    impl OwnedChild {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            let result = self.child.try_wait()?;
            self.reaped = result.is_some();
            Ok(result)
        }
    }

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if !self.reaped {
                // Stop only our own child and reap it before another can play.
                // Never search for or signal unrelated player processes.
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    fn launch(job: &Utterance) -> io::Result<OwnedChild> {
        let parent = unsafe { libc::getpid() };
        for (exe, classic) in SYNTHESIZERS {
            let p = speech_params(job.settings, job.language, classic);
            let mut command = Command::new(exe);
            command.args(["--stdin", "-b", "1", "-a"])
                .arg(p.amplitude.to_string())
                .arg("-s").arg(p.speed.to_string())
                .arg("-p").arg(p.pitch.to_string())
                .args(["-v", p.voice])
                // Do not consume user-defined synthesizer data paths or loader
                // overrides; the fixed distro program uses its installed data.
                .env_remove("ESPEAK_DATA_PATH")
                .env_remove("ESPEAKNG_DATA_PATH")
                .env_remove("LD_PRELOAD")
                .env_remove("LD_LIBRARY_PATH")
                .env_remove("LD_AUDIT")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // The job is owned by this app's persistent worker, including
            // abrupt process exit. The second parent check closes fork/exit
            // before prctl. No arbitrary code or allocation in pre_exec.
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                        || libc::getppid() != parent
                    {
                        return Err(io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    Ok(())
                });
            }
            match command.spawn() {
                Ok(child) => return Ok(OwnedChild { child, reaped: false }),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::from(io::ErrorKind::NotFound))
    }

    fn render(engine: &Engine, job: &Utterance) -> Option<bool> {
        if !engine.lock().current(job.generation) {
            return None;
        }
        let mut active = match launch(job) {
            Ok(child) => child,
            Err(_) => return Some(false),
        };
        let mut stdin = match active.child.stdin.take() {
            Some(pipe) => pipe,
            None => return Some(false),
        };
        // A single short nonblocking write, smaller than Linux PIPE_BUF.
        // The lock only covers this bounded write and ticket check, never
        // spawn, blocking pipe I/O, wait, or cleanup. Revocation before the
        // check prevents stale text entering the new child at all.
        let fd = stdin.as_raw_fd();
        if unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
        } {
            return Some(false);
        }
        {
            let state = engine.lock();
            if !state.current(job.generation) {
                return None;
            }
            if !matches!(stdin.write(job.text.as_bytes()), Ok(n) if n == job.text.len()) {
                return Some(false);
            }
        }
        drop(stdin);
        let deadline = Instant::now() + MAX_SPEECH;
        loop {
            if !engine.lock().current(job.generation) {
                return None; // OwnedChild cancels/reaps before next utterance.
            }
            match active.try_wait() {
                Ok(Some(status)) => return Some(status.success()),
                Err(_) => return Some(false),
                Ok(None) if Instant::now() >= deadline => return Some(false),
                Ok(None) => {}
            }
            let state = engine.lock();
            if !state.current(job.generation) {
                return None;
            }
            // Notifications wake immediately for replacement/revocation;
            // bounded polling only while the one owned child is active.
            let (_state, _) = engine.changed.wait_timeout(state, POLL)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> ReaderSettings {
        ReaderSettings { enabled: true, ..Default::default() }
    }

    #[test]
    fn w50_reader_latest_wins_idempotent_and_revocation_is_generation_bound() {
        let mut state = Mailbox::default();
        assert!(!state.offer("Public control"));
        assert!(state.configure(on(), i18n::Lang::English));
        assert!(state.offer("Public control"));
        let old = state.take_speech().unwrap();
        assert!(!state.configure(on(), i18n::Lang::English));
        assert!(state.current(old.generation));
        assert!(state.offer("Public toggle: On"));
        assert!(state.offer("Public volume: 50"));
        assert!(state.take_speech().is_none()); // one child at a time
        assert!(!state.current(old.generation));
        state.finish(old.generation, Some(false));
        assert!(!state.failed);
        let latest = state.take_speech().unwrap();
        assert_eq!(latest.text, "Public volume: 50");
        state.finish(latest.generation, Some(false));
        assert!(state.failed);
        state.offer("Public next control");
        let canceled = state.take_speech().unwrap();
        assert!(state.revoke_if_live());
        assert!(!state.revoke_if_live()); // idle revocation does not wake
        assert!(!state.current(canceled.generation));
        state.finish(canceled.generation, Some(true));
        assert!(state.failed); // old success cannot clear current error
        state.offer("Public fresh control");
        let current = state.take_speech().unwrap();
        state.finish(current.generation, Some(true));
        assert!(!state.failed);
        assert!(state.configure(ReaderSettings::default(), i18n::Lang::English));
        assert!(!state.current(current.generation));
        assert!(!state.offer("Public control"));
        assert!(state.configure(on(), i18n::Lang::English));
        assert!(state.pending.is_none()); // enable cannot replay old focus
    }

    #[test]
    fn w50_reader_volume_zero_language_change_and_input_bounds_revoke() {
        let mut state = Mailbox::default();
        state.configure(on(), i18n::Lang::English);
        state.offer("Public control");
        let before = state.generation;
        assert!(state.configure(on(), i18n::Lang::SimplifiedChinese));
        assert!(!state.current(before));
        assert!(state.pending.is_none());
        state.offer("公开控件");
        let chinese = state.take_speech().unwrap();
        assert_eq!(chinese.language, i18n::Lang::SimplifiedChinese);
        state.offer(&"a".repeat(MAX_LABEL_BYTES + 1));
        assert!(!state.current(chinese.generation));
        assert!(state.pending.is_none());
        state.finish(chinese.generation, None);
        assert!(!state.revoke_if_live());
        state.offer("a\0b");
        assert!(state.pending.is_none());
        state.offer("   ");
        assert!(state.pending.is_none());
        state.offer("Public control");
        let before = state.generation;
        state.configure(ReaderSettings { volume: 0, ..on() }, i18n::Lang::English);
        assert!(!state.current(before));
        assert!(!state.offer("Public control"));
        assert!(state.pending.is_none());
    }

    #[test]
    fn w50_reader_manual_voice_is_fresh_even_when_interface_is_unchanged() {
        use super::super::ReaderLanguage;
        let mut state = Mailbox::default();
        state.configure(on(), i18n::Lang::English);
        state.offer("Public control");
        let automatic = state.take_speech().unwrap();
        assert_eq!(automatic.language, i18n::Lang::English);
        let manual = ReaderSettings { language: ReaderLanguage::French, ..on() };
        assert!(state.configure(manual, i18n::Lang::English));
        assert!(!state.current(automatic.generation));
        state.finish(automatic.generation, Some(false));
        assert!(!state.failed);
        state.offer("Public control");
        let french = state.take_speech().unwrap();
        assert_eq!(french.language, i18n::Lang::French);
        state.finish(french.generation, Some(false));
        assert!(state.failed);
        assert!(!state.configure(manual, i18n::Lang::English));
        assert!(state.failed);
        let spanish = ReaderSettings { language: ReaderLanguage::Spanish, ..manual };
        state.configure(spanish, i18n::Lang::English);
        assert!(!state.failed); // new explicit voice may retry
        state.offer("Public control");
        let old_spanish = state.take_speech().unwrap();
        assert!(state.configure(spanish, i18n::Lang::Russian)); // UI text changed
        assert!(!state.current(old_spanish.generation));
        state.finish(old_spanish.generation, None);
        state.offer("Public control");
        let new_spanish = state.take_speech().unwrap();
        assert_eq!(new_spanish.language, i18n::Lang::Spanish);
        state.finish(new_spanish.generation, Some(true));
        assert!(state.configure(on(), i18n::Lang::Russian));
        state.offer("Public control");
        assert_eq!(state.take_speech().unwrap().language, i18n::Lang::Russian);
    }

    #[test]
    fn w51_reader_backend_probe_survives_cover_but_not_reconfiguration() {
        let mut state = Mailbox::default();
        assert!(state.configure(on(), i18n::Lang::English));
        let initial_probe = state.take_probe().unwrap();
        assert!(state.offer("Public control"));
        assert!(state.offer("Public next control"));
        assert!(state.revoke_if_live()); // OSK/PIN/authorization cover
        assert!(state.take_speech().is_none());
        state.finish_probe(initial_probe, false);
        assert!(state.failed); // Focus revocation must not mask an absent backend.

        assert!(state.configure(on(), i18n::Lang::French));
        let fresh_probe = state.take_probe().unwrap();
        state.finish_probe(initial_probe, false);
        assert!(!state.failed);
        state.finish_probe(fresh_probe, true);
        assert!(!state.failed);

        assert!(state.configure(ReaderSettings::default(), i18n::Lang::French));
        assert!(state.take_probe().is_none());
        state.finish_probe(fresh_probe, false);
        assert!(!state.failed);
    }

    #[test]
    fn w51_reader_failed_worker_retries_only_on_changed_configuration() {
        let mut state = Mailbox::default();
        assert!(!state.reserve_worker_start());
        assert!(state.configure(on(), i18n::Lang::English));
        assert!(state.reserve_worker_start());
        assert!(state.offer("Public control"));
        state.worker_start_failed();
        assert!(state.failed);
        assert!(state.take_speech().is_none());
        assert!(!state.configure(on(), i18n::Lang::English));
        assert!(!state.reserve_worker_start()); // Identical frames never spin.

        let changed = ReaderSettings { rate: 30, ..on() };
        assert!(state.configure(changed, i18n::Lang::English));
        assert!(state.reserve_worker_start());
        assert!(!state.reserve_worker_start()); // Still only one live worker.
    }

    #[test]
    fn w50_reader_parameters_are_bounded_literal_voices_not_option_text() {
        assert_eq!(speech_params(on(), i18n::Lang::English, false), SpeechParams {
            amplitude: 100, speed: 170, pitch: 50, voice: "en"
        });
        let high = ReaderSettings { enabled: true, volume: 255, rate: 255, pitch: 255, ..on() };
        assert_eq!(speech_params(high, i18n::Lang::SimplifiedChinese, false), SpeechParams {
            amplitude: 100, speed: 260, pitch: 99, voice: "cmn"
        });
        assert_eq!(speech_params(high, i18n::Lang::SimplifiedChinese, true).voice, "zh");
        let low = ReaderSettings { enabled: true, volume: 0, rate: 0, pitch: 0, ..on() };
        assert_eq!(speech_params(low, i18n::Lang::Russian, false), SpeechParams {
            amplitude: 0, speed: 80, pitch: 0, voice: "ru"
        });
        assert_eq!(speech_params(on(), i18n::Lang::French, false).voice, "fr");
        assert_eq!(speech_params(on(), i18n::Lang::Spanish, false).voice, "es");
    }
}
