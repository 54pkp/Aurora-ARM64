use super::*;
use crate::builtin::library::install_storage;
use crate::builtin::{is_soundtrack_app, is_soundtrack_entry};
use crate::odin_resume::{Input, InputStamp};
use client::odin_storage::{MoveSnapshot, MoveTicket, Selection};
use local::manage::MovePhase;
use local::odin_storage::{LibraryId, StorageError};
use local::storage_breakdown::{self, MovePreflightError, MovePreflightReport};
#[cfg(test)]
use local::storage_breakdown::TargetLibraryProbe;
use std::path::Path;

// Both the amount reviewed and the final storage guard must include the
// full cross-library reserve. A same-mount rename has its own headroom.
const MOVE_MIN_SAFETY_MARGIN: u64 = storage_breakdown::DEFAULT_MOVE_SAFETY_MARGIN_BYTES;
const MOVE_MAX_SAFETY_MARGIN: u64 = 512 * 1024 * 1024;
const SAME_MOUNT_MARGIN: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
struct Visit {
    account: model::SteamId,
    login_epoch: u64,
    page: f64,
    epoch: u64,
    frame: u64,
    wake: Option<InputStamp>,
}

impl Visit {
    fn same_context(self, old: Self) -> bool {
        self.account == old.account
            && self.login_epoch != 0
            && self.login_epoch == old.login_epoch
            && self.page == old.page
            && self.epoch == old.epoch
    }

    fn follows(self, old: Self) -> bool {
        self.same_context(old)
            && self.wake == old.wake
            && (old.frame..=old.frame.saturating_add(1)).contains(&self.frame)
    }
}

type SpaceResult = Result<u64, StorageError>;
#[derive(Clone, Copy, Debug)]
struct SpaceSample {
    result: SpaceResult,
    checked_at: std::time::Instant,
}
type SpaceSlot = std::sync::Arc<std::sync::OnceLock<SpaceSample>>;
#[derive(Clone, Copy, Debug)]
struct ShaderSample {
    bytes: Option<u64>,
    checked_at: std::time::Instant,
}
type ShaderSlot = std::sync::Arc<std::sync::OnceLock<ShaderSample>>;

const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
// Optional readout only: a stuck directory read may keep its own bounded
// permit, but can never occupy either capacity permit or extend consent.
const SHADER_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const SHADER_ENTRY_LIMIT: usize = 65_536;
const SHADER_DEPTH_LIMIT: usize = 64;
const SPACE_REVIEW_TTL: std::time::Duration = std::time::Duration::from_secs(15);

fn move_safety_margin(game_bytes: u64) -> u64 {
    (game_bytes / 20).clamp(MOVE_MIN_SAFETY_MARGIN, MOVE_MAX_SAFETY_MARGIN)
}

fn move_required_bytes(game_bytes: u64, same_mount: bool) -> Result<u64, StorageError> {
    if same_mount {
        return Ok(SAME_MOUNT_MARGIN);
    }
    game_bytes
        .checked_add(move_safety_margin(game_bytes))
        .ok_or(StorageError::SizeOverflow)
}

fn format_preflight_space_line(game_bytes: u64, same_mount: bool) -> Option<String> {
    if !same_mount && game_bytes == 0 {
        return None;
    }
    let need = move_required_bytes(game_bytes, same_mount).ok()?;
    Some(t!("Space required: {size}", size = super::install::capacity_bound(need, true)))
}

fn shader_cache_line(size: &str) -> String {
    format!("{} · {}", t!("Shader cache"), size)
}

fn format_shader_cache_line(shader_cache_bytes: u64) -> Option<String> {
    (shader_cache_bytes > 0).then(|| shader_cache_line(&ui::bytes(shader_cache_bytes)))
}

fn shader_cache_galley(painter: &egui::Painter, font: egui::FontId,
    color: egui::Color32, width: f32, text: String,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text, font, color, width.max(1.0));
    job.wrap.break_anywhere = true;
    painter.layout_job(job)
}

// Reserve the same informational area for every result, including no data.
// ui::bytes formats at most 8 integer digits and a decimal with one digit,
// in one of these five units. Measure the widest digit/dot with the actual
// font and locale rather than assuming a fixed character or pixel width.
fn shader_cache_reserved_height(painter: &egui::Painter, font: egui::FontId,
    color: egui::Color32, width: f32,
) -> f32 {
    let widest = "0123456789.".chars().map(|c| {
        let width = painter.layout_no_wrap(c.to_string(), font.clone(), color).size().x;
        (c, width)
    }).max_by(|a, b| a.1.total_cmp(&b.1)).map_or('8', |(c, _)| c);
    let number = widest.to_string().repeat(10);
    [t!("B"), t!("KB"), t!("MB"), t!("GB"), t!("TB")].into_iter()
        .map(|unit| shader_cache_galley(painter, font.clone(), color, width,
            shader_cache_line(&format!("{number} {unit}"))).size().y)
        .fold(font.size, f32::max)
}

// Only the reserved size participates in the action layout; an unexpectedly
// tall optional result is accommodated by the scrollable body, not the footer.
fn shader_review_heights(required: f32, gap: f32, reserved: f32, actual: Option<f32>) -> (f32, f32) {
    (required + gap + reserved, required + gap + reserved.max(actual.unwrap_or(0.0)))
}

fn validate_move_space(available: u64, game_bytes: u64, same_mount: bool) -> SpaceResult {
    if available == 0 {
        return Err(StorageError::Full);
    }
    let required = move_required_bytes(game_bytes, same_mount)?;
    if available < required {
        return Err(StorageError::Insufficient {
            required,
            available,
        });
    }
    Ok(available)
}

fn same_drive(
    source: &Path,
    dest: &Path,
    source_canonical: Option<&Path>,
    dest_canonical: Option<&Path>,
) -> bool {
    source == dest
        || source_canonical
            .zip(dest_canonical)
            .is_some_and(|(a, b)| a == b)
        || source_canonical.is_some_and(|a| a == dest)
        || dest_canonical.is_some_and(|b| b == source)
}

fn targets_same_mount(source: Option<&LibraryId>, dest: Option<&LibraryId>) -> bool {
    source.zip(dest).is_some_and(|(a, b)| a.shares_rename_domain(b))
}

fn is_title_active(state: &client::State, id: AppId) -> bool {
    state.playing == Some(id) || state.launching == Some(id)
}

fn is_soundtrack_target(
    state: &client::State,
    local_state: &local::LocalState,
    game: &model::InstalledGame,
) -> bool {
    is_soundtrack_app(state, local_state, game.app_id) || local::is_soundtrack(game)
}

fn preflight_error_label(error: StorageError) -> String {
    match error {
        StorageError::Insufficient {
            required,
            available,
        } => t!(
            "Not enough space: need {need}, {free} free",
            need = super::install::capacity_bound(required, true),
            free = super::install::capacity_bound(available, false)
        ),
        other => install_storage::message(other).to_string(),
    }
}

#[cfg(test)]
fn run_move_preflight_with_probe(
    game: &model::InstalledGame,
    dest: &Path,
    running_apps: &[AppId],
    probe: TargetLibraryProbe,
) -> Result<MovePreflightReport, String> {
    storage_breakdown::preflight_move_game_with_probe(
        game,
        dest,
        running_apps,
        storage_breakdown::DEFAULT_MOVE_SAFETY_MARGIN_BYTES,
        probe,
    )
    .map_err(|reason| move_preflight_message(reason, &game.library, dest))
}

fn move_preflight_message(reason: MovePreflightError, from: &Path, to: &Path) -> String {
    match reason {
        MovePreflightError::ProtectedPrefix(root) if root == from =>
            t!("Move stopped. The Proton save path for this game already exists in the original library and may hold local saves.").into(),
        MovePreflightError::ProtectedPrefix(root) if root == to =>
            t!("Move stopped. The Proton save path for this game already exists in the destination library and may hold local saves.").into(),
        MovePreflightError::UnverifiedPrefix(_) | MovePreflightError::ProtectedPrefix(_) =>
            t!("Move stopped. Could not verify this game's Proton save paths. Check both library drives and try again.").into(),
        MovePreflightError::InsufficientSpace { required_bytes, available_bytes, .. } =>
            preflight_error_label(StorageError::Insufficient { required: required_bytes, available: available_bytes }),
        other => t!("Move preflight check failed: {reason}", reason = other),
    }
}

fn run_move_preflight(
    game: &model::InstalledGame,
    dest: &Path,
    running_apps: &[AppId],
    same_mount: bool,
) -> Result<MovePreflightReport, MovePreflightError> {
    storage_breakdown::preflight_move_game_at_selection(
        game, dest, running_apps, Some(move_safety_margin(game.size_on_disk)),
        same_mount.then_some(SAME_MOUNT_MARGIN),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveTargetState {
    Ready,
    SameDrive,
    TitleRunning,
    Occupied,
    ScanIncomplete,
    Busy,
    Storage(StorageError),
}

fn evaluate_move_target(
    is_same: bool,
    occupied: bool,
    scanned: bool,
    title_active: bool,
    busy: bool,
    capture: Result<(), StorageError>,
) -> MoveTargetState {
    if is_same {
        return MoveTargetState::SameDrive;
    }
    if title_active {
        return MoveTargetState::TitleRunning;
    }
    if let Err(error) = capture {
        return MoveTargetState::Storage(error);
    }
    if occupied {
        return MoveTargetState::Occupied;
    }
    if !scanned {
        return MoveTargetState::ScanIncomplete;
    }
    if busy {
        return MoveTargetState::Busy;
    }
    MoveTargetState::Ready
}

fn move_target_status(state: MoveTargetState) -> String {
    match state {
        MoveTargetState::Ready => t!("Review move").to_string(),
        MoveTargetState::SameDrive => t!("Already on this drive").to_string(),
        MoveTargetState::TitleRunning => t!("Close the game first.").to_string(),
        MoveTargetState::Occupied => t!("Installed").to_string(),
        MoveTargetState::ScanIncomplete => t!("Scan incomplete").to_string(),
        MoveTargetState::Busy => t!("Busy").to_string(),
        MoveTargetState::Storage(error) => preflight_error_label(error),
    }
}

fn move_refusal_toast(state: MoveTargetState) -> Option<String> {
    match state {
        MoveTargetState::Ready => None,
        MoveTargetState::SameDrive => Some(t!("This game is already on this drive.").to_string()),
        MoveTargetState::TitleRunning => Some(t!("Close the game first.").to_string()),
        MoveTargetState::Occupied => Some(install_storage::message(StorageError::Occupied).to_string()),
        MoveTargetState::ScanIncomplete => Some(
            t!("Some library files could not be read. Check the drive and rescan.").to_string(),
        ),
        MoveTargetState::Busy => Some(t!("Busy").to_string()),
        MoveTargetState::Storage(error) => Some(preflight_error_label(error)),
    }
}

fn library_content_note(
    state: &client::State,
    installations: &[model::InstalledGame],
    root: &Path,
    canonical: &Path,
) -> Option<String> {
    let summary = local::summarize_installed_with(
        installations
            .iter()
            .filter(|g| g.library == root || g.library == canonical),
        |g| {
            let owned = state.apps.as_ref().and_then(|apps| apps.get(&g.app_id));
            is_soundtrack_entry(owned, Some(g))
        },
    );
    if summary.soundtracks == 0 {
        return None;
    }
    if summary.games > 0 {
        Some(t!(
            "{n} games · {m} soundtracks · {size}",
            n = summary.games,
            m = summary.soundtracks,
            size = ui::bytes(summary.bytes())
        ))
    } else {
        Some(t!(
            "{n} soundtracks · {size}",
            n = summary.soundtracks,
            size = ui::bytes(summary.soundtrack_bytes)
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ReviewedSpace {
    bytes: u64,
    valid_until: std::time::Instant,
}

impl ReviewedSpace {
    fn current(self, now: std::time::Instant) -> bool { now < self.valid_until }
}

// The same row can change from a harmless Recheck to consenting to a
// different capacity. Never reuse its interaction identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SpaceAction {
    Checking,
    Recheck,
    ExpiredRecheck,
    Confirm(ReviewedSpace),
}

#[derive(Clone, Copy)]
struct PresentedSpaceAction {
    action: SpaceAction,
    frame: u64,
    rect: Rect,
}

fn observe_presented_space_action(
    previous: &mut Option<PresentedSpaceAction>,
    action: SpaceAction,
    frame: u64,
    rect: Rect,
    visible: bool,
) -> bool {
    let displayed = visible && action != SpaceAction::Checking;
    let continuous = displayed && previous.is_some_and(|old| {
        old.action == action && old.rect == rect && old.frame.checked_add(1) == Some(frame)
    });
    *previous = displayed.then_some(PresentedSpaceAction { action, frame, rect });
    continuous
}

enum SpaceProbe {
    Checking { slot: SpaceSlot, deadline: std::time::Instant },
    Ready(Result<ReviewedSpace, StorageError>),
    Expired,
}

impl SpaceProbe {
    fn ready_capacity(&self) -> Option<ReviewedSpace> {
        match self { Self::Ready(Ok(capacity)) => Some(*capacity), _ => None }
    }

    fn expired(&self) -> bool { matches!(self, Self::Expired) }

    fn confirmation_action(&self, confirming: Option<ReviewedSpace>) -> SpaceAction {
        match self {
            // The independent second read is not a new user choice. Preserve
            // focus/identity while resolving the already reviewed capacity.
            Self::Checking { .. } => confirming.map_or(SpaceAction::Checking, SpaceAction::Confirm),
            Self::Ready(Ok(capacity)) => SpaceAction::Confirm(confirming.unwrap_or(*capacity)),
            Self::Ready(Err(_)) => SpaceAction::Recheck,
            Self::Expired => SpaceAction::ExpiredRecheck,
        }
    }

    // Preserve the old checking deadline. Success is then leased from the
    // real worker sample, not the first paint. Focus/repaint cannot renew it.
    fn observe(&mut self, now: std::time::Instant, wake: impl FnOnce(std::time::Duration)) -> Option<SpaceResult> {
        if let Self::Checking { slot, deadline } = self {
            let result = if now >= *deadline {
                Err(StorageError::SpaceUnknown)
            } else if let Some(sample) = slot.get() {
                if sample.checked_at > now {
                    Err(StorageError::SpaceUnknown)
                } else {
                    sample.result.map(|bytes| ReviewedSpace {
                        bytes, valid_until: sample.checked_at + SPACE_REVIEW_TTL,
                    })
                }
            } else {
                wake(*deadline - now);
                return None;
            };
            *self = Self::Ready(result);
        }
        match self {
            Self::Ready(Ok(capacity)) if capacity.current(now) => {
                wake(capacity.valid_until - now);
                Some(Ok(capacity.bytes))
            }
            Self::Ready(Ok(_)) => {
                *self = Self::Expired;
                Some(Err(StorageError::SpaceUnknown))
            }
            Self::Ready(Err(error)) => Some(Err(*error)),
            Self::Expired => Some(Err(StorageError::SpaceUnknown)),
            Self::Checking { .. } => unreachable!("checking probe resolved above"),
        }
    }
}

// Second check never renews the originally reviewed capacity's consent.
// Retire a pending slot too; its late answer cannot become a new review.
fn expire_reviewed_space(
    confirming: &mut Option<ReviewedSpace>, space: &mut SpaceProbe, now: std::time::Instant,
) {
    if confirming.is_some_and(|old| !old.current(now)) {
        *confirming = None;
        *space = SpaceProbe::Expired;
    }
}

fn format_shortfall_required_line(probe: Option<&SpaceResult>) -> Option<String> {
    let Some(Err(StorageError::Insufficient { required, .. })) = probe else { return None };
    Some(t!("Space required: {size}", size = super::install::capacity_bound(*required, true)))
}

fn expired_space_label() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "Storage check expired. Recheck storage.",
        i18n::Lang::SimplifiedChinese => "存储检查已过期，请重新检查。",
        i18n::Lang::Russian => "Проверка места устарела. Проверьте снова.",
        i18n::Lang::French => "Vérification du stockage expirée. Vérifiez à nouveau.",
        i18n::Lang::Spanish => "La comprobación de almacenamiento caducó. Vuelve a comprobar.",
    }
}

fn move_space_status(probe: Option<&SpaceResult>, expired: bool) -> String {
    if expired { return expired_space_label().into(); }
    match probe {
        None => t!("Checking storage…").to_string(),
        Some(Err(error)) => preflight_error_label(*error),
        Some(Ok(bytes)) => t!("{free} free", free = super::install::capacity_bound(*bytes, false)),
    }
}

// Allow one replacement while a disconnected volume is blocked, but never
// spawn an unbounded number of threads on repeated Cancel / Recheck.
struct ProbePermit(&'static std::sync::atomic::AtomicUsize);

impl ProbePermit {
    fn acquire(active: &'static std::sync::atomic::AtomicUsize) -> Option<Self> {
        use std::sync::atomic::Ordering::Relaxed;
        let previous = active.fetch_add(1, Relaxed);
        let permit = Self(active);
        // An excess reservation drops here, before starting any work.
        (previous < 2).then_some(permit)
    }
}

impl Drop for ProbePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

// The report has one consumer: the exact review that launched this second
// check. Losing that review drops the mailbox; a new visit or click never
// shares it, even when paths, amount and app are identical.
type FinalResult = Result<u64, MovePreflightError>;
type FinalSlot = std::sync::Arc<std::sync::OnceLock<FinalResult>>;
type FinalReturn = std::sync::Weak<std::sync::OnceLock<FinalResult>>;

fn checked_move_space(
    check: impl Fn() -> SpaceResult,
    final_check: Option<(ReviewedSpace, FinalReturn)>,
    alive: impl Fn() -> bool,
    final_read: impl FnOnce() -> FinalResult,
) -> SpaceResult {
    let free = check()?;
    if let Some((expected, mailbox)) = final_check
        && free == expected.bytes && expected.current(std::time::Instant::now())
        && alive() && mailbox.strong_count() != 0
    {
        // Both the existing live filesystem preflight and the mount-bound
        // read after it run on this worker. Neither is a move or a command.
        let report = final_read();
        if alive() && mailbox.strong_count() != 0 {
            if let Err(MovePreflightError::InsufficientSpace {
                required_bytes, available_bytes, ..
            }) = &report {
                // The final read now knows this target cannot be submitted.
                // Show the new shortfall and a recheck, not old positive
                // capacity followed by a late rejection from the mailbox.
                return Err(StorageError::Insufficient {
                    required: *required_bytes,
                    available: *available_bytes,
                });
            }
            if report.is_ok() {
                let after = check()?;
                if after != free { return Ok(after); }
            }
            if let Some(slot) = mailbox.upgrade() { let _ = slot.set(report); }
        }
    }
    Ok(free)
}

fn spawn_move_space_check(ctx: &egui::Context,
    read: impl FnOnce(&dyn Fn() -> bool) -> SpaceResult + Send + 'static,
) -> SpaceProbe {
    static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let unavailable = SpaceProbe::Ready(Err(StorageError::SpaceUnknown));
    let Some(permit) = ProbePermit::acquire(&ACTIVE) else { return unavailable };
    let deadline = std::time::Instant::now() + PROBE_TIMEOUT;
    let slot = SpaceSlot::default();
    let pending = std::sync::Arc::downgrade(&slot);
    let ctx = ctx.clone();
    if std::thread::Builder::new().spawn(move || {
        let alive = || pending.strong_count() != 0 && std::time::Instant::now() < deadline;
        if !alive() { return; }
        let result = read(&alive);
        let checked_at = std::time::Instant::now();
        drop(permit);
        if let Some(slot) = pending.upgrade() {
            let _ = slot.set(SpaceSample { result, checked_at });
            ctx.request_repaint();
        }
    }).is_err() { return unavailable; }
    SpaceProbe::Checking { slot, deadline }
}

fn probe_space(
    selection: &Selection, dest: &Path, g: &model::InstalledGame, same_mount: bool,
    ctx: &egui::Context, final_check: Option<(ReviewedSpace, FinalReturn)>,
    running: [Option<AppId>; 2],
) -> SpaceProbe {
    let (copy, path, game) = (selection.clone(), dest.to_path_buf(), g.clone());
    spawn_move_space_check(ctx, move |alive| checked_move_space(
        || copy.available(&game, &path).and_then(|free|
            validate_move_space(free, game.size_on_disk, same_mount)),
        final_check, alive,
        || run_move_preflight(&game, &path, &running.into_iter().flatten().collect::<Vec<_>>(), same_mount)
            .map(|report| report.available_bytes),
    ))
}

// The cache result is informational. Drop our strong reference on timeout
// or review cancellation, and never carry a worker/result into a new visit.
#[derive(Default)]
enum ShaderProbe {
    #[default]
    Deferred,
    Unavailable,
    Checking { slot: ShaderSlot, deadline: std::time::Instant },
    Ready(Option<u64>),
}

impl ShaderProbe {
    fn can_start(&self, required: Option<ReviewedSpace>, now: std::time::Instant) -> bool {
        matches!(self, Self::Deferred) && required.is_some_and(|c| c.current(now))
    }

    fn observe(&mut self, now: std::time::Instant, wake: impl FnOnce(std::time::Duration)) -> Option<u64> {
        if let Self::Checking { slot, deadline } = self {
            let result = if now >= *deadline {
                None
            } else if let Some(sample) = slot.get() {
                if sample.checked_at >= *deadline {
                    None
                } else if sample.checked_at > now {
                    // A worker may publish between this frame's time sample
                    // and reading its slot. Wait for a real next sample;
                    // never treat a future stamp as ready or extend deadline.
                    wake(std::time::Duration::ZERO);
                    return None;
                } else {
                    sample.bytes
                }
            } else {
                wake(*deadline - now);
                return None;
            };
            *self = Self::Ready(result);
        }
        match self {
            Self::Ready(bytes) => *bytes,
            _ => None,
        }
    }
}

fn shader_work_current(pending: &std::sync::Weak<std::sync::OnceLock<ShaderSample>>,
    now: std::time::Instant, deadline: std::time::Instant,
) -> bool {
    now < deadline && pending.strong_count() != 0
}

// Complete-only, best effort. Return no estimate on I/O failure, overflow,
// cancellation, elapsed time or a capped walk. Do not follow links/reparse
// points, revisit directories or cross device boundaries. A blocking OS call
// cannot itself be cancelled, so retain the independent permit until it exits.
fn bounded_shader_cache_bytes(root: &Path, alive: impl Fn() -> bool) -> Option<u64> {
    use std::fs;
    let mut stack = vec![(root.to_owned(), 0usize)];
    let mut remaining = SHADER_ENTRY_LIMIT;
    let mut total = 0u64;
    #[cfg(unix)]
    let mut visited = std::collections::HashSet::new();
    #[cfg(unix)]
    let mut device = None;
    while let Some((dir, depth)) = stack.pop() {
        if !alive() { return None; }
        let meta = fs::symlink_metadata(&dir).ok()?;
        if !meta.is_dir() || local::is_symlink_or_reparse(&meta) { return None; }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if *device.get_or_insert(meta.dev()) != meta.dev()
                || !visited.insert((meta.dev(), meta.ino())) { return None; }
        }
        for entry in fs::read_dir(&dir).ok()? {
            if !alive() || remaining == 0 { return None; }
            remaining -= 1;
            let path = entry.ok()?.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            if local::is_symlink_or_reparse(&meta) { return None; }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if device != Some(meta.dev()) { return None; }
            }
            if meta.is_file() {
                total = total.checked_add(meta.len())?;
            } else if meta.is_dir() {
                if depth >= SHADER_DEPTH_LIMIT { return None; }
                stack.push((path, depth + 1));
            } else {
                return None;
            }
        }
    }
    alive().then_some(total)
}

fn probe_shader_cache(selection: &Selection, dest: &Path, g: &model::InstalledGame,
    ctx: &egui::Context,
) -> ShaderProbe {
    static ACTIVE_SHADER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let Some(permit) = ProbePermit::acquire(&ACTIVE_SHADER) else { return ShaderProbe::Unavailable };
    let deadline = std::time::Instant::now() + SHADER_PROBE_TIMEOUT;
    let slot = ShaderSlot::default();
    let pending = std::sync::Arc::downgrade(&slot);
    let copy = selection.clone();
    let source = g.library.clone();
    let destination = dest.to_owned();
    let app = g.app_id;
    let ctx = ctx.clone();
    if std::thread::Builder::new().spawn(move || {
        let alive = || shader_work_current(&pending, std::time::Instant::now(), deadline);
        let matches_selection = || Selection::capture(&source, &destination).as_ref() == Ok(&copy);
        let bytes = (|| {
            if !alive() || !matches_selection() { return None; }
            // The cached selected identity is not enough if removable media
            // changed without a completed scan. Check the same live source
            // again, solely on the optional worker and without using that
            // read to authorize a move.
            let expected = local::odin_storage::scanned_library(&source).ok()?;
            if !alive() || !matches_selection()
                || local::odin_storage::recheck(&source, Some(&expected)).is_err() { return None; }
            let steamapps = source.join("steamapps");
            let shader_parent = steamapps.join("shadercache");
            // The parent components must not redirect an otherwise regular
            // application directory outside the selected library.
            let shader_dir = shader_parent.join(app.to_string());
            #[cfg(unix)]
            let mut device = None;
            for path in [&steamapps, &shader_parent, &shader_dir] {
                if !alive() { return None; }
                let meta = std::fs::symlink_metadata(path).ok()?;
                if !meta.is_dir() || local::is_symlink_or_reparse(&meta) { return None; }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if *device.get_or_insert(meta.dev()) != meta.dev() { return None; }
                }
            }
            let bytes = bounded_shader_cache_bytes(&shader_dir, &alive)?;
            if !alive() || !matches_selection()
                || local::odin_storage::recheck(&source, Some(&expected)).is_err() { return None; }
            Some(bytes)
        })();
        let checked_at = std::time::Instant::now();
        drop(permit);
        if shader_work_current(&pending, checked_at, deadline) && let Some(slot) = pending.upgrade() {
            let _ = slot.set(ShaderSample { bytes, checked_at });
            ctx.request_repaint();
        }
    }).is_err() {
        return ShaderProbe::Unavailable;
    }
    ShaderProbe::Checking { slot, deadline }
}

// A failed capacity check invalidates consent, not the selected paths.
// Identity or occupancy errors, however, require a fresh selection.
fn retry_probe(error: StorageError) -> bool {
    use StorageError::*;
    matches!(error, DownloadBusy | ReadOnly | PermissionDenied | SpaceUnknown | Full | Insufficient { .. })
}

fn still_confirmed(expected: u64, observed: Option<u64>) -> bool {
    observed == Some(expected)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewStep {
    Wait,
    Cancel,
    Refuse(StorageError),
    CapacityChanged,
    Dispatch,
}

// A cancelled review has no transaction to roll back: never enqueue its
// MoveGame. Once enqueued, staging cleanup belongs solely to the locked mover.
fn review_step(cancelled: bool, expected: Option<u64>, probe: Option<&SpaceResult>) -> ReviewStep {
    if cancelled {
        return ReviewStep::Cancel;
    }
    match (expected, probe) {
        (_, Some(Err(e))) if !retry_probe(*e) => ReviewStep::Refuse(*e),
        (Some(want), Some(Ok(free))) if still_confirmed(want, Some(*free)) => ReviewStep::Dispatch,
        (Some(_), Some(Ok(_))) => ReviewStep::CapacityChanged,
        _ => ReviewStep::Wait,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum MoveEnqueueError {
    InputChanged,
    TransportUnavailable,
}

fn enqueue_confirmed_move(
    input: Option<&Input>,
    stamp: Option<InputStamp>,
    enqueue: impl FnOnce() -> bool,
) -> Result<(), MoveEnqueueError> {
    // Serialize only the original nonblocking send with input invalidation.
    let delivered = match (input, stamp) {
        (Some(input), Some(stamp)) => input.if_current(stamp, enqueue),
        (None, None) => Some(enqueue()),
        _ => None,
    };
    match delivered {
        Some(true) => Ok(()),
        Some(false) => Err(MoveEnqueueError::TransportUnavailable),
        None => Err(MoveEnqueueError::InputChanged),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReviewedCopy {
    app: AppId,
    source: PathBuf,
    folder: PathBuf,
    updated: Option<u64>,
    bytes: u64,
    state: model::InstallState,
}

impl ReviewedCopy {
    fn new(g: &model::InstalledGame) -> Self {
        Self { app: g.app_id, source: g.library.clone(), folder: g.install_dir.clone(),
            updated: g.last_updated, bytes: g.size_on_disk, state: g.state }
    }

    fn still_current(&self, g: &model::InstalledGame) -> bool {
        (self.app, &self.source, &self.folder, self.updated, self.bytes, self.state)
            == (g.app_id, &g.library, &g.install_dir, g.last_updated, g.size_on_disk, g.state)
    }
}

// This is a focus anchor, not consent and not the pointer interaction ID.
// In particular, two copies of the same AppID don't share a return anchor.
fn move_origin(visit: Visit, copy: &ReviewedCopy, destination: &Path) -> Id {
    Id::unique(("bp-manage-move-origin", visit.account, visit.login_epoch,
        visit.page.to_bits(), visit.epoch, copy.app))
        .with((&copy.source, &copy.folder, copy.updated, copy.bytes, copy.state as u8))
        .with(destination)
}

/// The stable navigation ID outlives changes to mounts and input.
/// A Back receipt is not consent and can restore only a current action.
#[derive(Clone)]
struct MoveReturn {
    origin: Id,
    selection: Selection,
    wake: Option<InputStamp>,
    inventory: u64,
}

impl MoveReturn {
    fn matches(&self, origin: Id, wake: Option<InputStamp>, inventory: u64,
        selectable: bool, selection: Option<&Selection>) -> bool
    {
        selectable && self.origin == origin && self.wake == wake
            && self.inventory == inventory && selection == Some(&self.selection)
    }
}

fn move_return_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-manage-move-return", ctx.viewport_id()))
}

fn take_move_return(ctx: &egui::Context) -> Option<MoveReturn> {
    let key = move_return_key(ctx);
    ctx.data_mut(|data| {
        let anchor = data.get_temp::<MoveReturn>(key)?;
        data.remove::<MoveReturn>(key);
        Some(anchor)
    })
}

pub(super) struct StartMoveReview {
    visit: Visit,
    inventory: u64,
    opened_frame: u64,
    copy: ReviewedCopy,
    destination: PathBuf,
    selection: Selection,
    same_mount: bool,
    space: SpaceProbe,
    shader_cache: ShaderProbe,
    confirming: Option<ReviewedSpace>,
    final_receipt: Option<FinalSlot>,
    presented_space_action: Option<PresentedSpaceAction>,
    presented_layout: Option<MoveReviewLayout>,
}

impl StartMoveReview {
    fn origin(&self) -> Id {
        move_origin(self.visit, &self.copy, &self.destination)
    }

    fn button(&self, action: &'static str) -> Id {
        self.origin().with((self.opened_frame, action))
    }

    fn confirm_button(&self, action: SpaceAction) -> Id {
        self.button("space-action").with(action)
    }

    fn observe_space(&mut self, now: std::time::Instant, wake: impl FnOnce(std::time::Duration)) -> Option<SpaceResult> {
        expire_reviewed_space(&mut self.confirming, &mut self.space, now);
        let mut next = self.confirming.map(|capacity| capacity.valid_until - now);
        let result = self.space.observe(now, |delay| {
            next = Some(next.map_or(delay, |old| old.min(delay)));
        });
        if self.space.expired() { self.confirming = None; }
        if self.confirming.is_none() { self.final_receipt = None; }
        if let Some(delay) = next { wake(delay); }
        result
    }

    fn recheck_with(&mut self, start: impl FnOnce(&Self, Option<(ReviewedSpace, FinalReturn)>) -> SpaceProbe) {
        self.confirming = self.space.ready_capacity();
        self.final_receipt = self.confirming.map(|_| FinalSlot::default());
        let proof = self.confirming.zip(self.final_receipt.as_ref().map(std::sync::Arc::downgrade));
        self.space = start(self, proof);
    }

    fn recheck(&mut self, game: &model::InstalledGame, ctx: &egui::Context, running: [Option<AppId>; 2]) {
        self.recheck_with(|r, proof| probe_space(&r.selection, &r.destination, game, r.same_mount, ctx, proof, running));
        ctx.request_repaint();
    }

    fn observe_shader_cache(&mut self, game: &model::InstalledGame, ctx: &egui::Context,
        now: std::time::Instant,
    ) -> Option<String> {
        // Required capacity must have finished successfully first. This
        // prevents even a concurrently scheduled optional read racing the
        // first mandatory I/O; once admitted, its independent worker/result
        // has no authority over recheck, consent or dispatch.
        if self.shader_cache.can_start(self.space.ready_capacity(), now) {
            self.shader_cache = probe_shader_cache(&self.selection, &self.destination, game, ctx);
        }
        self.shader_cache.observe(now, |delay| ctx.request_repaint_after(delay))
            .and_then(format_shader_cache_line)
    }

    fn consent_current(&self, now: std::time::Instant) -> bool {
        self.confirming.is_some_and(|original| original.current(now))
            && self.space.ready_capacity().is_some_and(|checked| checked.current(now))
    }

    fn matches_origin(&self, visit: Visit, game: &model::InstalledGame) -> bool {
        visit.same_context(self.visit) && self.copy.still_current(game)
    }

    fn follows_inventory(&self, visit: Visit, game: &model::InstalledGame, inventory: u64) -> bool {
        self.inventory == inventory && visit.follows(self.visit) && self.copy.still_current(game)
    }
}

#[derive(Clone)]
struct MoveFailure {
    origin: Id,
    wake: Option<InputStamp>,
    selection: Selection,
    short: &'static str,
    reason: String,
}

fn move_failure_key(ctx: &egui::Context) -> Id {
    Id::unique(("manage-move-retry-reason", ctx.viewport_id()))
}

fn record_move_failure(ctx: &egui::Context, origin: Id, selection: Selection, visit: Visit,
    short: &'static str, reason: String,
) {
    let key = move_failure_key(ctx);
    ctx.data_mut(|d| d.insert_temp(key, MoveFailure { origin, wake: visit.wake, selection, short, reason }));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveReviewDenial {
    Changed, TitleRunning, Busy, ScanIncomplete, SameDrive, CopyInstalled,
    FolderClaimed, DestinationUnavailable, SelectionChanged, Storage(StorageError),
}

impl MoveReviewDenial {
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Changed => (t!("Storage changed"), t!("Storage or session changed. Review the move again.")),
            Self::TitleRunning => (t!("Busy"), t!("Close the game first.")),
            Self::Busy => (t!("Busy"), t!("Busy")),
            Self::ScanIncomplete => (t!("Scan incomplete"), t!("Some library files could not be read. Check the drive and rescan.")),
            Self::SameDrive => (t!("Already on this drive"), t!("This game is already on this drive.")),
            Self::CopyInstalled => (t!("Installed"), t!("This game is already installed in this library folder.")),
            Self::FolderClaimed => (t!("Unavailable"), install_storage::message(StorageError::Occupied)),
            Self::DestinationUnavailable => (t!("Drive unavailable"), install_storage::message(StorageError::Unavailable)),
            Self::SelectionChanged => (t!("Storage changed"), install_storage::message(StorageError::LibraryChanged)),
            Self::Storage(error) => (t!("Unavailable"), install_storage::message(error)),
        }
    }
}

// A discovery refresh can bump the revision and also explain why the reviewed
// target was lost. Report the latter without ever renewing consent.
fn check_start_move_review(
    r: &StartMoveReview,
    g: &model::InstalledGame,
    visit: Visit,
    inventory: (&local::LocalState, u64),
    source: Option<&Path>,
    (title_active, busy, enabled): (bool, bool, bool),
    capture: impl FnOnce(&Path, &Path) -> Result<Selection, StorageError>,
) -> Result<(), MoveReviewDenial> {
    use MoveReviewDenial::*;
    if title_active {
        return Err(TitleRunning);
    }
    let (local, revision) = inventory;
    let destination = &r.destination;
    let root = r.selection.destination();
    if !complete_pair(&local.incomplete_scans, &g.library, destination)
        || !complete_pair(&local.incomplete_scans, &g.library, root)
    {
        return Err(ScanIncomplete);
    }
    if busy {
        return Err(Busy);
    }
    if !enabled || !visit.follows(r.visit) || !r.copy.still_current(g) {
        return Err(Changed);
    }
    if same_drive(&g.library, destination, source, Some(root)) {
        return Err(SameDrive);
    }
    if !local.libraries.contains(destination) {
        return Err(DestinationUnavailable);
    }
    match capture(&g.library, destination) {
        Ok(selection) if selection == r.selection => {}
        Ok(_) | Err(StorageError::LibraryChanged | StorageError::Occupied) => return Err(SelectionChanged),
        Err(StorageError::Unavailable) => return Err(DestinationUnavailable),
        Err(error) => return Err(Storage(error)),
    }
    if contains_copy(&local.installations, g.app_id, destination, root) {
        return Err(CopyInstalled);
    }
    if folder_claimed(&local.installations, g, destination, root) {
        return Err(FolderClaimed);
    }
    if revision != r.inventory {
        return Err(Changed);
    }
    Ok(())
}

fn show_move_failure(bp: &mut BigPicture, ctx: &egui::Context, f: &mut Frame,
    r: &StartMoveReview, visit: Visit, short: &'static str, reason: String,
) {
    let origin = r.origin();
    record_move_failure(ctx, origin, r.selection.clone(), visit, short, reason.clone());
    bp.manage.next_focus = Some(origin);
    bp.focus.current = None;
    bp.focus.take_press();
    bp.focus.pause_frame();
    f.actions.push(extensions::Action::Toast(reason));
    ctx.request_repaint();
}

fn review_step_refusal(step: ReviewStep) -> Option<(&'static str, String)> {
    match step {
        ReviewStep::Refuse(error) => Some((
            match error {
                StorageError::LibraryChanged => t!("Storage changed"),
                StorageError::Unavailable => t!("Drive unavailable"),
                _ => t!("Unavailable"),
            }, preflight_error_label(error))),
        ReviewStep::CapacityChanged => Some((t!("Storage changed"),
            t!("Storage or session changed. Review the move again.").to_string())),
        _ => None,
    }
}

fn final_capacity_matches(expected: Option<u64>, available: u64) -> bool {
    available != 0 && expected == Some(available)
}

#[allow(clippy::too_many_arguments)]
fn consume_reviewed_move(r: &mut StartMoveReview, g: &model::InstalledGame, visit: Visit,
    revision: u64, authenticated: bool, input: Option<&Input>,
    capture: impl FnOnce(&Path, &Path) -> Result<Selection, StorageError>,
    enqueue: impl FnOnce(&StartMoveReview) -> bool,
) -> Result<(), (&'static str, String)> {
    let changed = || (t!("Storage changed"), t!("Storage or session changed. Review the move again.").to_string());
    let expired = || (t!("Recheck storage"), expired_space_label().to_string());
    // Taking the mailbox is one-shot, including on refusal. No result from
    // this click can stand in for a later click on the same pair of paths.
    let mailbox = r.final_receipt.take().ok_or_else(changed)?;
    if !authenticated || !r.follows_inventory(visit, g, revision)
        || capture(&g.library, &r.destination).as_ref() != Ok(&r.selection) { return Err(changed()); }
    if !r.consent_current(std::time::Instant::now()) { return Err(expired()); }
    match mailbox.get() {
        None => return Err(changed()),
        Some(Err(reason)) => {
            let short = match reason {
                MovePreflightError::GameRunning { .. } => t!("Busy"),
                MovePreflightError::TargetUnmounted(_) | MovePreflightError::SourceUnavailable(_) =>
                    t!("Drive unavailable"),
                MovePreflightError::DestinationOccupied(_) => t!("Installed"),
                MovePreflightError::InsufficientSpace { .. } | MovePreflightError::FreeSpaceUnknown(_) =>
                    t!("Recheck storage"),
                _ => t!("Unavailable"),
            };
            return Err((short, move_preflight_message(reason.clone(), &g.library, &r.destination)));
        }
        Some(Ok(available)) if !final_capacity_matches(r.confirming.map(|c| c.bytes), *available)
            || !final_capacity_matches(r.space.ready_capacity().map(|c| c.bytes), *available) =>
            return Err(changed()),
        Some(Ok(_)) => {}
    }
    let lost_consent = std::cell::Cell::new(false);
    match enqueue_confirmed_move(input, visit.wake, || {
        if !r.consent_current(std::time::Instant::now()) { lost_consent.set(true); return false; }
        enqueue(r)
    }) {
        Ok(()) => Ok(()),
        Err(_) if lost_consent.get() => Err(expired()),
        Err(MoveEnqueueError::InputChanged) => Err(changed()),
        Err(MoveEnqueueError::TransportUnavailable) => Err((t!("Unavailable"),
            t!("The request could not be sent. Review the changes and try again.").into())),
    }
}

fn finish_dispatched_move_focus(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    steam_skin: bool,
    app_id: AppId,
) {
    let _ = take_move_return(ctx);
    bp.manage.next_focus = None;
    bp.preferred = None;
    if steam_skin {
        bp.focus.current = None;
    } else {
        let fav = Id::unique(("bp-manage-fav", app_id));
        bp.preferred = Some(fav);
        bp.focus.current = Some(fav);
    }
    bp.focus.take_press();
    bp.focus.pause_frame();
    ctx.request_repaint();
}

fn move_admission_text(view: client::MoveAdmissionView, lang: i18n::Lang) -> Option<String> {
    let text = |key: &'static str| i18n::tr_for_language(lang, key);
    match view {
        client::MoveAdmissionView::Waiting => Some(format!("{} {}", text("Request sent."), text("Waiting for confirmation"))),
        client::MoveAdmissionView::OtherSource => Some(text("Storage changed").into()),
        client::MoveAdmissionView::Rejected(reason) => Some(text(reason.label_key()).into()),
        client::MoveAdmissionView::Clear => None,
    }
}

fn paint_move_admission_note(ui: &Ui, view: client::MoveAdmissionView, lang: i18n::Lang,
    color: egui::Color32, scale: f32, y: &mut f32, left: f32, width: f32) -> bool {
    if let Some(text) = move_admission_text(view, lang) {
        *y = paint::wrapped(ui.painter(), pos2(left, *y), &text,
            w::font(17.0 * scale), color, width, usize::MAX).bottom() + 8.0 * scale;
    }
    view.blocks_move()
}

fn move_admission_block(f: &Frame, g: &model::InstalledGame, ctx: &egui::Context) -> Option<&'static str> {
    use client::MoveAdmissionView;
    let view = f.app.client.reviewed_move_admission(&f.app.state, g);
    if view.blocks_move() { ctx.request_repaint_after(std::time::Duration::from_millis(250)); }
    match view {
        MoveAdmissionView::Waiting => Some(t!("Waiting for confirmation")),
        MoveAdmissionView::OtherSource => Some(t!("Storage changed")),
        MoveAdmissionView::Clear | MoveAdmissionView::Rejected(_) => None,
    }
}

fn dispatch_reviewed_move(bp: &mut BigPicture, ctx: &egui::Context, f: &mut Frame,
    g: &model::InstalledGame, mut r: StartMoveReview, visit: Visit, input: Option<&Input>,
) {
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
    if move_admission_block(f, g, ctx).is_some() {
        finish_dispatched_move_focus(bp, ctx, f.is_steam_skin(), g.app_id);
        return;
    }
    match consume_reviewed_move(&mut r, g, visit, f.app.local_rev, authenticated_move(f),
        input, Selection::capture, |review| f.app.client.try_enqueue_reviewed_move_scoped(
            &f.app.state, g.clone(), review.destination.clone(), review.selection.clone()),
    ) {
        Ok(()) => finish_dispatched_move_focus(bp, ctx, f.is_steam_skin(), g.app_id),
        // A racing second review is occupied, not a failed transport or
        // a reason to clear the first request's lease.
        Err(_) if move_admission_block(f, g, ctx).is_some() =>
            finish_dispatched_move_focus(bp, ctx, f.is_steam_skin(), g.app_id),
        Err((short, reason)) => show_move_failure(bp, ctx, f, &r, visit, short, reason),
    }
}

/// Evidence for the real Stop button drawn in the previous pass.
#[derive(Clone, Copy)]
struct StopFooterPaint {
    frame: u64,
    layout: MoveReviewLayout,
    dpr: u32,
    rect: Rect,
    clip: Rect,
    down: Option<super::super::RecordingContactDown>,
}

impl StopFooterPaint {
    fn follows(self, old: Self) -> bool {
        old.frame.checked_add(1) == Some(self.frame)
            && self.layout == old.layout && self.dpr == old.dpr
            && self.rect == old.rect && self.clip == old.clip
    }
}

/// A Stop review is separate from preflight and cannot dispatch MoveGame.
pub(super) struct StopMoveReview {
    ticket: MoveTicket,
    phase: MovePhase,
    visit: Visit,
    opened_frame: u64,
    viewport: egui::ViewportId,
    stop_paint: Option<StopFooterPaint>,
}

pub(super) enum Review {
    Start(StartMoveReview),
    Stop(StopMoveReview),
    // Back dispatch has no current storage view. It requests a return;
    // only the same visit's next paint may restore the exact Stop row.
    StopReturn(StopMoveReview),
}

impl Review {
    fn as_start(&self) -> Option<&StartMoveReview> {
        if let Self::Start(review) = self { Some(review) } else { None }
    }

    fn into_start(self) -> Option<StartMoveReview> {
        if let Self::Start(review) = self { Some(review) } else { None }
    }
}

pub(super) fn stop_row_id(ticket: &MoveTicket) -> Id {
    Id::unique(("bp-manage-stop-move", ticket.owner(), ticket.login_epoch(), ticket.app(), ticket.job()))
}

fn stop_sent_key(ctx: &egui::Context, ticket: &MoveTicket) -> Id {
    Id::unique(("bp-manage-stop-sent", ctx.viewport_id(), ticket.owner(), ticket.app()))
}

pub(super) fn stop_already_sent(ctx: &egui::Context, ticket: &MoveTicket) -> bool {
    // The accepted request belongs to this exact ticket, not the phase in
    // which the user reviewed it. A later cancellable phase is still pending.
    // viewport_id also locks Context. Resolve it before every data access.
    let key = stop_sent_key(ctx, ticket);
    ctx.data(|d| d.get_temp::<MoveTicket>(key).is_some_and(|sent| &sent == ticket))
}

pub(super) fn stop_pending_label(lang: i18n::Lang) -> &'static str {
    match lang {
        i18n::Lang::English => "Stop requested",
        i18n::Lang::SimplifiedChinese => "已请求停止",
        i18n::Lang::Russian => "Остановка запрошена",
        i18n::Lang::French => "Arrêt demandé",
        i18n::Lang::Spanish => "Detención solicitada",
    }
}

/// Called only after the current authorization, review and input gates pass.
/// Keep the external send outside egui's memory lock, and record only success.
fn send_stop_once(ctx: &egui::Context, ticket: &MoveTicket, send: impl FnOnce() -> bool) -> bool {
    let key = stop_sent_key(ctx, ticket);
    if stop_already_sent(ctx, ticket) || !send() {
        return false;
    }
    let receipt = ticket.clone();
    ctx.data_mut(|d| d.insert_temp(key, receipt));
    true
}

fn stop_visit(bp: &BigPicture, f: &Frame, ctx: &egui::Context, input: Option<&Input>) -> Visit {
    Visit {
        account: f.app.state.steam_id,
        login_epoch: f.app.state.launch_epoch,
        page: bp.page_since,
        epoch: bp.page_focus_epoch,
        frame: ctx.cumulative_frame_nr(),
        wake: input.map(Input::stamp),
    }
}

fn move_mounts_observed_with(
    ticket: &MoveTicket, libraries: &[PathBuf], incomplete: &[PathBuf],
    lookup: impl Fn(&Path) -> Result<LibraryId, StorageError>,
) -> bool {
    // The progress renderer and the Stop review must agree, including an
    // incomplete scan under either endpoint's canonical (not just requested)
    // name. A stale review cannot remain actionable after progress withdraws.
    let proofs = ticket.observed_mounts_with(libraries, incomplete, lookup);
    proofs.source && proofs.destination
}

/// Shared presentation/Stop witness. This only uses local discovery, never a
/// live disk probe; a worker alone can declare success or failure.
pub(super) fn move_mounts_observed(f: &Frame, ticket: &MoveTicket) -> bool {
    move_mounts_observed_with(ticket, &f.app.local.libraries,
        &f.app.local.incomplete_scans, |root| f.app.local.scanned_library(root))
}

fn stop_can_offer(ctx: &egui::Context, snapshot: &MoveSnapshot, in_flight: bool) -> bool {
    super::progress::move_stop_current(ctx, snapshot, in_flight)
        && !stop_already_sent(ctx, &snapshot.ticket)
}

fn stop_scope(bp: &BigPicture, ui: &Ui, f: &Frame, id: AppId, snapshot: &MoveSnapshot) -> bool {
    let ticket = &snapshot.ticket;
    ui.is_enabled()
        && f.is_steam_skin()
        && authenticated_move(f)
        && bp.page() == Page::GameManage(id)
        && !bp.manage.confirm_uninstall
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none()
        && !bp.osk_open()
        && super::super::handoff::focused(ui.ctx())
        && stop_can_offer(ui.ctx(), snapshot, f.app.state.moving.contains_key(&id))
        && ticket.app() == id
        && ticket.matches_session(f.app.state.steam_id, f.app.state.launch_epoch)
        && move_mounts_observed(f, ticket)
        && bp.installation(f.app, id).is_some_and(|game| ticket.matches_source(game))
        && f.app.local.installations.iter().filter(|game| game.install_dir.as_path() == ticket.source_path()).count() == 1
}

pub(super) fn stoppable_move<'a>(
    bp: &BigPicture,
    ui: &Ui,
    f: &'a Frame,
    id: AppId,
) -> Option<&'a MoveSnapshot> {
    f.app.state.move_status(id).filter(|snapshot| stop_scope(bp, ui, f, id, snapshot))
}

pub(super) fn open_stop_review(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: AppId) -> bool {
    if bp.manage.review.is_some() || ui.ctx().current_pass_index() != 0 {
        return false;
    }
    let Some(snapshot) = stoppable_move(bp, ui, f, id) else { return false };
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let visit = stop_visit(bp, f, ui.ctx(), input.as_ref());
    let keep = stop_review_button(&snapshot.ticket, visit, visit.frame, "keep-moving");
    bp.manage.review = Some(Review::Stop(StopMoveReview {
        ticket: snapshot.ticket.clone(),
        phase: snapshot.phase,
        visit,
        opened_frame: visit.frame,
        viewport: ui.ctx().viewport_id(),
        stop_paint: None,
    }));
    super::enter_move_cancel(bp, keep);
    bp.manage.review_text_offset = 0.0;
    ui.ctx().request_repaint();
    true
}

fn stop_review_button(ticket: &MoveTicket, visit: Visit, opened_frame: u64, action: &'static str) -> Id {
    stop_row_id(ticket).with((visit.page.to_bits(), visit.epoch, opened_frame, action))
}

fn stop_return_focus(ticket: &MoveTicket, still_visible: bool) -> Option<Id> {
    still_visible.then(|| stop_row_id(ticket))
}

fn stop_return_current(
    review: &StopMoveReview,
    visit: Visit,
    viewport: egui::ViewportId,
    observed: Option<&MoveTicket>,
) -> bool {
    viewport == review.viewport && visit.follows(review.visit) && observed == Some(&review.ticket)
}

// Back is a presentation handoff only. A replaced or retired ticket is
// never allowed to claim another operation's Storage or Stop row.
fn stop_observation_return(
    review: &StopMoveReview, visit: Visit, viewport: egui::ViewportId,
    observed: Option<&MoveTicket>, stoppable: Option<&MoveTicket>,
    inspect: impl FnOnce() -> Option<Id>,
) -> (bool, Option<Id>) {
    if !stop_return_current(review, visit, viewport, observed) {
        return (false, None);
    }
    let restore = stop_return_current(review, visit, viewport, stoppable);
    let inspection = if !restore { inspect() } else { None };
    (restore, inspection)
}

fn close_stop_review(bp: &mut BigPicture, ticket: &MoveTicket, still_visible: bool) {
    // A withdrawn/replaced or already-stopping ticket has no action row to
    // restore. Let the current page choose a fresh anchor instead of the
    // hidden modal/old job consuming the next press.
    let focus = stop_return_focus(ticket, still_visible);
    bp.focus.current = focus;
    bp.preferred = focus;
    bp.focus.by_pointer = false;
    bp.focus.take_press();
    bp.focus.pause_frame();
}

fn stop_confirmed(activated: bool, moved: bool, frame: u64, opened: u64, phase: MovePhase, observed: MovePhase) -> bool {
    observed == phase && observed.can_cancel() && fresh_confirmation(activated, moved, frame, opened)
}

fn stop_footer_contact(
    current: StopFooterPaint, prior: Option<StopFooterPaint>, eligible: bool,
    events: &[egui::Event],
) -> (bool, Option<super::super::RecordingContactDown>, bool) {
    let continuous = eligible && prior.is_some_and(|old| current.follows(old));
    let (down, released) = super::super::recording_contact_edges(
        events, current.rect, prior.and_then(|old| old.down), continuous,
    );
    (continuous, down, released)
}

fn stop_footer_activation(continuous: bool, clicked: Option<bool>, controller: bool, released: bool) -> bool {
    continuous && clicked.is_some_and(|clicked| if clicked { released } else { controller })
}

fn show_stop_modal(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId, mut review: StopMoveReview) -> f32 {
    use super::super::steam_skin::SpPalette;
    use super::super::steam_ui::modals::zoo;

    let ctx = ui.ctx().clone();
    let input = ctx.data(|d| d.get_temp::<Input>(Id::NULL));
    let visit = stop_visit(bp, f, &ctx, input.as_ref());
    let observed = stoppable_move(bp, ui, f, id)
        .filter(|snapshot| snapshot.ticket == review.ticket)
        .map(|snapshot| snapshot.phase);
    let viewport = f.view.intersect(ui.clip_rect()).intersect(ctx.content_rect());
    if ctx.viewport_id() != review.viewport
        || !visit.follows(review.visit) || observed != Some(review.phase)
        || !viewport.is_finite() || !viewport.is_positive()
    {
        let live_ticket = f.app.state.move_status(id).map(|snapshot| &snapshot.ticket);
        let same_observation = stop_return_current(&review, visit, ctx.viewport_id(), live_ticket);
        close_stop_review(bp, &review.ticket, false);
        if same_observation && viewport.is_positive()
            && ctx.current_pass_index() == 0 && !ctx.will_discard() {
            // Withdraw the old confirmation immediately. Same-ticket phase
            // advance or missing target can return only navigation on the
            // next real paint, not stop consent.
            review.visit = visit;
            bp.manage.review = Some(Review::StopReturn(review));
        }
        ctx.request_repaint();
        // Do not replay this frame's A/tap on an action behind the closed review.
        return f.view.height();
    }

    let keep_id = stop_review_button(&review.ticket, review.visit, review.opened_frame, "keep-moving");
    let stop_id = stop_review_button(&review.ticket, review.visit, review.opened_frame, "confirm-stop");
    let fresh = visit.frame == review.opened_frame;
    if fresh || !matches!(bp.focus.current, Some(row) if row == keep_id || row == stop_id) {
        super::enter_move_cancel(bp, keep_id);
    }
    bp.preferred = Some(keep_id);

    let s = f.s;
    let keep = t!("Keep moving");
    let stop = t!("Stop move");
    let measure = move_confirm_modal_layout(viewport, s, [0.0; 2], 0.0).1.width().max(1.0);
    let mut rows = Vec::new();
    let reason = if review.phase == MovePhase::CopiedSourceRetained {
        t!("The copy has been published. If stopped, check both libraries before trying again.")
    } else {
        t!("The original files stay in place. The move will clean up its own temporary files when it is safe.")
    };
    // The consent dialog names the immutable ticket, not the current
    // picker order/name, a fresh mount, or a different copy of the game.
    let source = review.ticket.source_path();
    let destination = review.ticket.selection().destination_requested();
    let target = source.file_name().map(|folder| destination.join("steamapps/common").join(folder));
    let target = target.as_deref().unwrap_or(destination);
    for (text, font, color) in [
        (t!("Stop moving this game?").to_owned(), w::font_semibold(23.0 * s), SpPalette::HIGH_EMPHASIS),
        (t!("Move from {path}", path = source.display()), w::font(17.5 * s), SpPalette::FIELD_LABEL),
        (t!("Move to {path}", path = target.display()), w::font(17.5 * s), SpPalette::HIGH_EMPHASIS),
        (reason.to_owned(), w::font(18.0 * s), SpPalette::GREYNEUTRAL_12),
    ] {
        let mut job = egui::text::LayoutJob::simple(text, font, color, measure);
        job.wrap.break_anywhere = true;
        rows.push((ui.painter().layout_job(job), color));
    }
    let gap = 8.0 * s;
    let text_h = rows.iter().map(|(galley, _)| galley.size().y).sum::<f32>()
        + rows.len().saturating_sub(1) as f32 * gap;
    let wanted = [
        move_footer_label_width(ui, icons::X, keep, s),
        move_footer_label_width(ui, icons::DRIVES, stop, s),
    ];
    let (card, body, [keep_rect, stop_rect]) = move_confirm_modal_layout(viewport, s, wanted, text_h);
    let footer_clip = card.intersect(viewport);
    let stop_visible = move_footer_label_visible(ui, stop_rect, footer_clip, icons::DRIVES, stop, s);
    let current = ctx.current_pass_index() == 0 && !ctx.will_discard();
    if current && !stop_visible && bp.focus.current == Some(stop_id) {
        super::enter_move_cancel(bp, keep_id);
    }
    let chrome = zoo::paint_d01_modal_shell(ui, viewport, card, 1.0, s, !fresh && current);
    let scrolling = paint_move_review_body(
        ui, body, keep_id.with("body"), rows, text_h, gap, f.stick_scroll,
        !fresh && current, fresh, &mut bp.manage.review_text_offset,
    );

    let mut buttons = ui.new_child(egui::UiBuilder::new().max_rect(card));
    if fresh || !current || scrolling { buttons.disable(); }
    let back = move_footer_label_visible(ui, keep_rect, footer_clip, icons::X, keep, s)
        .then(|| zoo::zoo_focus_button(
        &buttons, &mut bp.focus, keep_id, keep_rect, footer_clip,
        Some(icons::X), keep, zoo::ZooButtonState::Idle, false, true, s,
    ));
    let paint = StopFooterPaint {
        frame: visit.frame, layout: MoveReviewLayout::new(viewport, s),
        dpr: ctx.pixels_per_point().to_bits(), rect: stop_rect, clip: footer_clip, down: None,
    };
    let (continuous, controller, down, released) = buttons.input(|input| {
        let (continuous, down, released) = stop_footer_contact(
            paint, review.stop_paint, !fresh && current && !scrolling && stop_visible, &input.events,
        );
        let pointer = input.pointer.primary_down() || input.pointer.primary_released()
            || input.events.iter().any(|event| matches!(event, egui::Event::Touch { .. }));
        let repeated_enter = input.events.iter().any(|event| matches!(event,
            egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: true, .. }));
        let controller = continuous && !pointer && !repeated_enter
            && bp.focus.last_dir.is_none() && bp.focus.controller_press_on(stop_id);
        (continuous, controller, down, released)
    });
    let confirm = stop_visible.then(|| zoo::zoo_focus_button(
        &buttons, &mut bp.focus, stop_id, stop_rect, footer_clip,
        Some(icons::DRIVES), stop, zoo::ZooButtonState::Idle, false, true, s,
    ));
    if !current || ctx.will_discard() {
        review.visit = visit;
        bp.manage.review = Some(Review::Stop(review));
        return f.view.height();
    }
    let response = confirm.as_ref().and_then(|hit| hit.response.as_ref())
        .filter(|response| response.enabled() && response.rect == stop_rect
            && response.interact_rect == stop_rect);
    // Capture only a real first pass. On a reflow, clip, or scroll, any
    // earlier down/press is retired; the new geometry cannot consume it.
    review.stop_paint = (!fresh && !scrolling && response.is_some())
        .then_some(StopFooterPaint { down, ..paint });
    if !fresh && !scrolling
        && (chrome.dismissed_outside || back.is_some_and(|hit| hit.activated)) {
        close_stop_review(bp, &review.ticket, true);
        ctx.request_repaint();
    } else if stop_footer_activation(continuous, response.map(egui::Response::clicked), controller, released)
        && confirm.as_ref().is_some_and(|hit| observed.is_some_and(|phase|
            stop_confirmed(hit.activated, bp.focus.moved, visit.frame, review.opened_frame, review.phase, phase)))
    {
        let mut transport_failed = false;
        send_stop_once(&ctx, &review.ticket, || {
            let mut send = || {
                let admitted = f.app.client.try_enqueue_cancel_move_scoped(review.ticket.clone());
                transport_failed = !admitted;
                admitted
            };
            match (input, visit.wake) {
                // Current input proves only the lease; propagate the actual
                // transport result inside Option, including Some(false).
                (Some(input), Some(stamp)) => input.if_current(stamp, send).unwrap_or(false),
                (None, None) => send(),
                _ => false,
            }
        });
        if transport_failed {
            f.app.toast(f.now, t!("Unavailable"), t!("The request could not be sent. Review the changes and try again."));
        }
        close_stop_review(bp, &review.ticket,
            !stop_already_sent(&ctx, &review.ticket));
        ctx.request_repaint();
    } else {
        review.visit = visit;
        bp.manage.review = Some(Review::Stop(review));
    }
    f.view.height()
}

#[cfg(test)]
#[test]
fn stop_confirmation_requires_a_fresh_activation_in_the_reviewed_cancellable_phase() {
    use MovePhase::*;
    assert!(!stop_confirmed(true, false, 10, 10, Copying, Copying));
    assert!(!stop_confirmed(true, true, 11, 10, Copying, Copying));
    assert!(!stop_confirmed(false, false, 11, 10, Copying, Copying));
    assert!(!stop_confirmed(true, false, 11, 10, Copying, CopiedSourceRetained));
    assert!(!stop_confirmed(true, false, 11, 10, Committing, Committing));
    assert!(!stop_confirmed(true, false, 11, 10, Cancelled, Cancelled));
    assert!(stop_confirmed(true, false, 11, 10, CopiedSourceRetained, CopiedSourceRetained));
}

#[cfg(test)]
#[test]
fn m25j_stop_footer_retires_pre_reflow_contact_and_rearms_only_a_fresh_one() {
    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
    let footer = Rect::from_min_size(pos2(500.0, 402.0), vec2(160.0, 56.0));
    let mock = StopFooterPaint {
        frame: 20, layout: MoveReviewLayout::new(viewport, 1.0),
        dpr: 1.0_f32.to_bits(), rect: footer, clip: viewport, down: None,
    };
    let pointer = |pressed| egui::Event::PointerButton {
        pos: footer.center(), button: egui::PointerButton::Primary, pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let touch = |id, phase| egui::Event::Touch {
        device_id: egui::TouchDeviceId(1), id: egui::TouchId(id), phase,
        pos: footer.center(), force: None,
    };
    for (start, end, foreign) in [
        (pointer(true), pointer(false), Some(egui::Event::WindowFocused(false))),
        (touch(11, egui::TouchPhase::Start), touch(11, egui::TouchPhase::End),
            Some(touch(12, egui::TouchPhase::End))),
    ] {
        let frame21 = StopFooterPaint { frame: 21, ..mock };
        let (continuous, down, released) =
            stop_footer_contact(frame21, Some(mock), true, std::slice::from_ref(&start));
        assert!(continuous && down.is_some() && !released);
        let recorded = StopFooterPaint { down, ..frame21 };
        let frame22 = StopFooterPaint { frame: 22, ..mock };
        let (continuous, _, released) =
            stop_footer_contact(frame22, Some(recorded), true, std::slice::from_ref(&end));
        assert!(stop_footer_activation(continuous, Some(true), false, released));
        let forged = foreign.unwrap();
        let (continuous, _, released) =
            stop_footer_contact(frame22, Some(recorded), true, &[forged, end.clone()]);
        assert!(!stop_footer_activation(continuous, Some(true), false, released));

        let scaled = StopFooterPaint {
            layout: MoveReviewLayout::new(viewport, 1.5), ..frame22
        };
        for variant in [
            scaled,
            StopFooterPaint { frame: 23, ..frame22 },
            StopFooterPaint { dpr: 2.0_f32.to_bits(), ..frame22 },
            StopFooterPaint { rect: footer.translate(vec2(1.0, 0.0)), ..frame22 },
            StopFooterPaint { clip: viewport.shrink(1.0), ..frame22 },
        ] {
            let (continuous, _, released) =
                stop_footer_contact(variant, Some(recorded), true, std::slice::from_ref(&end));
            assert!(!stop_footer_activation(continuous, Some(true), true, released));
        }
        let (continuous, down, released) =
            stop_footer_contact(frame22, Some(recorded), false, std::slice::from_ref(&end));
        assert!(!continuous && down.is_none() && !released, "scroll or clipped footer retires contact");

        let (continuous, down, released) =
            stop_footer_contact(scaled, Some(recorded), true, std::slice::from_ref(&end));
        assert!(!continuous && down.is_none() && !released);
        let new_down_frame = StopFooterPaint { frame: 23, ..scaled };
        let (continuous, down, released) =
            stop_footer_contact(new_down_frame, Some(scaled), true, &[start]);
        assert!(continuous && down.is_some() && !released);
        let new_release_frame = StopFooterPaint { frame: 24, ..scaled };
        let (continuous, _, released) = stop_footer_contact(
            new_release_frame, Some(StopFooterPaint { down, ..new_down_frame }), true, &[end],
        );
        assert!(stop_footer_activation(continuous, Some(true), false, released));
        assert!(stop_footer_activation(continuous, Some(false), true, false));
        assert!(!stop_footer_activation(continuous, None, true, true));
    }
}

#[cfg(test)]
fn synthetic_stop_tickets() -> [MoveTicket; 4] {
    // Only synthetic in-memory identities; no capture/discovery/mount probes.
    fn volume(root: &str, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root, "canonical": root, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": "/fixture",
            "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    }
    let source = model::InstalledGame {
        app_id: 42, name: "Fixture".into(),
        install_dir: "/fixture/source/steamapps/common/fixture".into(),
        library: "/fixture/source".into(), size_on_disk: 32, last_updated: Some(1),
        last_update_bytes: None, last_played: None, playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let selection = Selection::selected(volume("/fixture/source", 10), volume("/fixture/target", 20)).unwrap();
    let ticket = MoveTicket::new(10, 3, 42, 9, selection.clone(), &source);
    let replacement = MoveTicket::new(10, 3, 42, 10, selection.clone(), &source);
    let relogin = MoveTicket::new(10, 4, 42, 9, selection, &source);
    let remount = Selection::selected(volume("/fixture/source", 10), volume("/fixture/target", 21)).unwrap();
    let same_path_remount = MoveTicket::new(10, 3, 42, 9, remount, &source);
    [ticket, replacement, relogin, same_path_remount]
}

#[cfg(test)]
#[test]
fn stop_receipt_does_not_reenter_context_and_is_scoped_to_viewport_ticket_and_phase() {
    use MovePhase::Copying;

    let [ticket, replacement, relogin, same_path_remount] = synthetic_stop_tickets();
    assert_eq!(stop_return_focus(&ticket, true), Some(stop_row_id(&ticket)));
    assert_eq!(stop_return_focus(&ticket, false), None);
    assert_ne!(stop_return_focus(&ticket, true), stop_return_focus(&replacement, true));
    assert_ne!(stop_return_focus(&ticket, true), stop_return_focus(&relogin, true));
    let opened = Visit { account: 10, login_epoch: 3, page: 1.0, epoch: 3, frame: 5, wake: None };
    let next = Visit { frame: 6, ..opened };
    let review = StopMoveReview {
        ticket: ticket.clone(), phase: Copying, visit: opened,
        opened_frame: opened.frame, viewport: egui::ViewportId::ROOT, stop_paint: None,
    };
    assert!(stop_return_current(&review, next, egui::ViewportId::ROOT, Some(&ticket)));
    assert!(!stop_return_current(&review, next, egui::ViewportId::ROOT, None));
    assert!(!stop_return_current(&review, next, egui::ViewportId::ROOT, Some(&replacement)));
    assert!(!stop_return_current(&review, next, egui::ViewportId::ROOT, Some(&same_path_remount)));
    assert!(!stop_return_current(&review, next, egui::ViewportId::from_hash_of("different"), Some(&ticket)));
    assert!(!stop_return_current(&review, Visit { frame: 7, ..next }, egui::ViewportId::ROOT, Some(&ticket)));

    // B/withdrawal with the same ticket: either the still-present Stop or
    // a separately verified read-only inspection row, never both. A
    // replacement ticket/visit must not execute the inspection callback.
    let storage = Id::unique("synthetic-storage-inspection");
    assert_eq!(stop_observation_return(&review, next, egui::ViewportId::ROOT, Some(&ticket), Some(&ticket),
        || panic!("navigation already has Stop")), (true, None));
    assert_eq!(stop_observation_return(&review, next, egui::ViewportId::ROOT, Some(&ticket), None,
        || Some(storage)), (false, Some(storage)));
    assert_eq!(stop_observation_return(&review, next, egui::ViewportId::ROOT, Some(&replacement), None,
        || panic!("replacement must not own inspection")), (false, None));
    assert_eq!(stop_observation_return(&review, next, egui::ViewportId::ROOT, Some(&replacement), Some(&ticket),
        || panic!("inconsistent Stop and current ticket")), (false, None));
    assert_eq!(stop_observation_return(&review, next, egui::ViewportId::ROOT, None, None,
        || panic!("no current ticket")), (false, None));
    assert_eq!(stop_observation_return(&review, Visit { frame: 7, ..next }, egui::ViewportId::ROOT,
        Some(&ticket), None, || panic!("old visit")), (false, None));

    fn frame(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, viewport: egui::ViewportId, draw: impl FnOnce(&egui::Context)) {
        let mut raw = egui::RawInput { viewport_id: viewport, ..Default::default() };
        if viewport != egui::ViewportId::ROOT {
            raw.viewports.insert(viewport, egui::ViewportInfo {
                parent: Some(egui::ViewportId::ROOT), ..Default::default()
            });
        }
        let mut draw = Some(draw);
        let mut out = ctx.run_ui(raw, |ui| {
            assert_eq!(ui.ctx().viewport_id(), viewport);
            if let Some(draw) = draw.take() { draw(ui.ctx()); }
        });
        textures.finish(&mut out);
    }

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let root = egui::ViewportId::ROOT;
    let other = egui::ViewportId::from_hash_of("stop-receipt-second-viewport");
    let mut requests = Vec::new();
    frame(&ctx, &mut textures, root, |ctx| {
        assert!(!stop_already_sent(ctx, &ticket));
        assert!(!send_stop_once(ctx, &ticket, || false));
        assert!(!stop_already_sent(ctx, &ticket), "rejected input is not a sent receipt");
        assert!(send_stop_once(ctx, &ticket, || {
            requests.push(Command::CancelMoveScoped { ticket: ticket.clone() });
            true
        }));
        assert!(stop_already_sent(ctx, &ticket));
        assert!(!send_stop_once(ctx, &ticket, || panic!("duplicate cancel")));
        assert!(!stop_already_sent(ctx, &replacement));
        assert!(!stop_already_sent(ctx, &relogin));
        assert!(!stop_already_sent(ctx, &same_path_remount));
        let snapshot = |phase| {
            let mut snapshot = MoveSnapshot::read(ticket.clone(), &local::manage::Progress::default());
            snapshot.phase = phase;
            snapshot
        };
        for phase in [Copying, MovePhase::CopiedSourceRetained] {
            assert!(super::progress::move_stop_pending(ctx, &snapshot(phase), true));
            assert!(!super::progress::move_stop_pending(ctx, &snapshot(phase), false));
        }
        for phase in [MovePhase::Publishing, MovePhase::StopRequested, MovePhase::Cancelled] {
            assert!(!super::progress::move_stop_pending(ctx, &snapshot(phase), true));
        }
    });
    // A different real egui viewport in the same Context has its own key.
    frame(&ctx, &mut textures, other, |ctx| {
        assert!(!stop_already_sent(ctx, &ticket));
    });
    // A subsequent frame in the original viewport still suppresses that ticket.
    frame(&ctx, &mut textures, root, |ctx| {
        assert!(stop_already_sent(ctx, &ticket));
        assert!(!send_stop_once(ctx, &ticket, || panic!("replayed cancel")));
    });
    assert_eq!(requests.len(), 1);
    assert!(matches!(&requests[0], Command::CancelMoveScoped { ticket: sent } if sent == &ticket));
}

#[cfg(test)]
#[test]
fn w53_move_stop_queued_stays_single_across_cancellable_phase() {
    use super::super::{focus::Place, steam_ui::modals::zoo};
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    use MovePhase::*;

    let [ticket, replacement, _, _] = synthetic_stop_tickets();
    let snapshot = |ticket: &MoveTicket, phase| {
        let mut snapshot = MoveSnapshot::read(ticket.clone(), &local::manage::Progress::default());
        snapshot.phase = phase;
        snapshot
    };
    let copying = snapshot(&ticket, Copying);
    let retained = snapshot(&ticket, CopiedSourceRetained);
    let replacement_copy = snapshot(&replacement, Copying);
    let root = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    for (lang, pending_label, stop_label) in [
        (i18n::Lang::English, "Stop requested", "Stop move"),
        (i18n::Lang::SimplifiedChinese, "已请求停止", "停止移动"),
    ] {
        assert_eq!(stop_pending_label(lang), pending_label);
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let row_id = stop_row_id(&ticket);
            let row = Rect::from_min_size(pos2(24.0, 120.0), vec2(320.0, 58.0 * scale));
            bp.focus.current = Some(row_id);
            let mut opened_frame = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(root), focused: true,
                ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, true);
                if stop_can_offer(ui.ctx(), &copying, true)
                    && bp.focus.item(ui, row_id, row, root, Place::Page).activated
                {
                    opened_frame = Some(ui.ctx().cumulative_frame_nr());
                }
                bp.focus.end(&[row_id], row_id);
            });
            textures.finish(&mut out);
            let opened_frame = opened_frame.expect("live Stop row opens an independent review");
            assert!(!stop_confirmed(true, false, opened_frame + 1, opened_frame, Copying, CopiedSourceRetained));
            assert!(stop_can_offer(&ctx, &retained, true), "without a sent receipt a fresh review is possible");

            let visit = Visit { account: ticket.owner(), login_epoch: ticket.login_epoch(),
                page: 1.0, epoch: 3, frame: opened_frame, wake: None };
            let stop_id = stop_review_button(&ticket, visit, opened_frame, "confirm-stop");
            let footer = Rect::from_min_size(pos2(600.0, 400.0), vec2(220.0 * scale, 56.0 * scale));
            let touch_events = |pressed| vec![
                Event::PointerMoved(footer.center()),
                Event::PointerButton { pos: footer.center(), button: PointerButton::Primary, pressed,
                    modifiers: Modifiers::NONE },
                Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End },
                    pos: footer.center(), force: None },
            ];
            let mut previous = None;
            let mut commands = Vec::new();
            for events in [Vec::new(), touch_events(true), touch_events(false)] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(root), focused: true, events,
                    ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    let frame = ui.ctx().cumulative_frame_nr();
                    let clip = root.intersect(ui.clip_rect());
                    let paint = StopFooterPaint { frame, layout: MoveReviewLayout::new(root, scale),
                        dpr: ui.ctx().pixels_per_point().to_bits(), rect: footer, clip, down: None };
                    let eligible = stop_can_offer(ui.ctx(), &copying, true);
                    let (continuous, down, released) = ui.input(|input| {
                        stop_footer_contact(paint, previous, eligible, &input.events)
                    });
                    let hit = zoo::zoo_focus_button(ui, &mut bp.focus, stop_id, footer, clip,
                        Some(icons::DRIVES), stop_label, zoo::ZooButtonState::Idle, false, true, scale);
                    let clicked = hit.response.as_ref().filter(|r|
                        r.enabled() && r.rect == footer && r.interact_rect == footer).map(egui::Response::clicked);
                    previous = Some(StopFooterPaint { down, ..paint });
                    if stop_footer_activation(continuous, clicked, false, released)
                        && stop_confirmed(hit.activated, bp.focus.moved, frame, opened_frame, Copying, Copying)
                    {
                        send_stop_once(ui.ctx(), &ticket, || {
                            commands.push(Command::CancelMoveScoped { ticket: ticket.clone() });
                            true
                        });
                    }
                    bp.focus.end(&[stop_id], stop_id);
                });
                textures.finish(&mut out);
            }

            assert_eq!(commands.len(), 1, "only the real footer touch release may enqueue");
            assert!(super::progress::move_stop_pending(&ctx, &retained, true));
            assert!(!stop_can_offer(&ctx, &retained, true), "same ticket cannot reopen after the worker advances");
            assert!(!send_stop_once(&ctx, &ticket, || panic!("same ticket emitted a duplicate")));
            for phase in [Publishing, StopRequested, Cancelled] {
                let actual = snapshot(&ticket, phase);
                assert!(!super::progress::move_stop_pending(&ctx, &actual, !phase.is_terminal()));
                assert!(!stop_can_offer(&ctx, &actual, !phase.is_terminal()));
            }
            assert!(stop_can_offer(&ctx, &replacement_copy, true));
            assert!(!super::progress::move_stop_pending(&ctx, &replacement_copy, true));
            assert!(send_stop_once(&ctx, &replacement, || {
                commands.push(Command::CancelMoveScoped { ticket: replacement.clone() });
                true
            }));
            assert!(matches!(&commands[..], [
                Command::CancelMoveScoped { ticket: first }, Command::CancelMoveScoped { ticket: second }
            ] if first == &ticket && second == &replacement));
        }
    }
}

// An accepted Storage Y opens the real Properties Installed Files picker,
// not a destination or a move request. The receiver consumes this origin
// once, after the new view has checked the same source again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StorageMoveVisit { owner: model::SteamId, login: u64, visit: u64, opened: u64, frame: u64 }

impl StorageMoveVisit {
    fn follows(self, origin: Self) -> bool {
        self.owner != 0 && self.login != 0 && self.owner == origin.owner && self.login == origin.login
            && self.visit == origin.visit && self.opened == origin.opened
            && self.frame.checked_sub(origin.frame) == Some(1)
    }
}

#[derive(Clone)]
struct StorageMoveOrigin {
    scope: StorageMoveVisit, copy: ReviewedCopy, volume: LibraryId,
}

#[test]
fn w32_storage_move_visit_requires_same_owner_login_new_visit_and_later_frame() {
    let origin = StorageMoveVisit { owner: 17, login: 4, visit: 7, opened: 9, frame: 100 };
    let later = StorageMoveVisit { frame: 101, ..origin };
    assert!(later.follows(origin));
    assert!(!origin.follows(origin));
    assert!(!StorageMoveVisit { frame: 102, ..origin }.follows(origin));
    assert!(!StorageMoveVisit { frame: 103, ..origin }.follows(origin));
    for changed in [StorageMoveVisit { owner: 18, ..later },
        StorageMoveVisit { login: 5, ..later }, StorageMoveVisit { visit: 8, ..later },
        StorageMoveVisit { opened: 10, ..later }, StorageMoveVisit { login: 0, ..later }] {
        assert!(!changed.follows(origin));
    }
}

fn storage_move_origin_key(ctx: &egui::Context) -> Id {
    Id::unique(("w32-storage-move-origin", ctx.viewport_id()))
}

fn take_storage_move_origin(ctx: &egui::Context, frame: u64) -> Option<StorageMoveOrigin> {
    let key = storage_move_origin_key(ctx);
    ctx.data_mut(|data| {
        let origin = data.get_temp::<StorageMoveOrigin>(key)?;
        if origin.scope.frame == frame {
            return None;
        }
        data.remove::<StorageMoveOrigin>(key);
        Some(origin)
    })
}

#[test]
fn w33_m1011_storage_move_origin_waits_for_later_frame_and_is_taken_once() {
    let ctx = egui::Context::default();
    let scope = StorageMoveVisit { owner: 17, login: 4, visit: 7, opened: 9, frame: 100 };
    let copy = ReviewedCopy {
        app: 42,
        source: PathBuf::from("/synthetic/Library"),
        folder: PathBuf::from("/synthetic/Library/steamapps/common/Game"),
        updated: Some(19),
        bytes: 82,
        state: model::InstallState::Installed,
    };
    let volume: LibraryId = serde_json::from_value(serde_json::json!({
        "root": "/synthetic/Library", "canonical": "/synthetic/Library",
        "boot": "synthetic-boot", "mount": 9, "unique_mount": 10,
        "mount_point": "/synthetic", "device": 11, "root_inode": 12,
        "apps_inode": 13, "apps_device": 11,
    })).unwrap();

    assert!(take_storage_move_origin(&ctx, 101).is_none());
    let key = storage_move_origin_key(&ctx);
    ctx.data_mut(|data| data.insert_temp(key, StorageMoveOrigin {
        scope, copy: copy.clone(), volume: volume.clone(),
    }));
    assert!(take_storage_move_origin(&ctx, 100).is_none());
    let taken = take_storage_move_origin(&ctx, 101).expect("later frame takes the original ticket");
    assert_eq!(taken.scope, scope);
    assert_eq!(taken.copy, copy);
    assert_eq!(taken.volume, volume);
    assert!(take_storage_move_origin(&ctx, 101).is_none());
}

impl BigPicture {
    pub(in crate::bigpicture) fn open_storage_move_picker(
        &mut self, f: &mut Frame, ctx: &egui::Context, game: &model::InstalledGame, volume: LibraryId,
    ) -> bool {
        use crate::bigpicture::steam_ui::game_menus::GamePropertiesTab;
        if !authenticated_move(f) || self.page() != Page::Settings
            || f.app.state.launch_epoch == 0 || game.app_id == 0
            || local::odin_storage::scanned_library(&game.library).as_ref() != Ok(&volume) {
            return false;
        }
        let depth = self.stack.len();
        self.open(Page::GameManage(game.app_id), f.now);
        if self.stack.len() <= depth || self.page() != Page::GameManage(game.app_id) { return false; }
        self.slot = Default::default();
        // The normal native Properties refresh resets General on a new AppID.
        // Run that same initialization for this exact already-verified source
        // before setting the tab; never fake a GearDestination or press A.
        self.manage.refresh_if_needed(game.app_id, Some(game), &f.app.local.libraries, false);
        self.manage.property_tab = GamePropertiesTab::InstalledFiles;
        self.focus.current = Some(GamePropertiesTab::InstalledFiles.id());
        self.focus.take_press();
        self.focus.pause_frame();
        let origin = StorageMoveOrigin { scope: StorageMoveVisit {
            owner: f.app.state.steam_id, login: f.app.state.launch_epoch,
            visit: self.page_focus_epoch, opened: self.page_since.to_bits(), frame: ctx.cumulative_frame_nr(),
        }, copy: ReviewedCopy::new(game), volume };
        let key = storage_move_origin_key(ctx);
        ctx.data_mut(|data| data.insert_temp(key, origin));
        ctx.request_repaint();
        true
    }

    pub(in crate::bigpicture) fn take_storage_move_picker(
        &mut self, f: &Frame, ctx: &egui::Context, game: &model::InstalledGame, allowed: bool,
    ) -> bool {
        let frame = ctx.cumulative_frame_nr();
        // Never consume a request in the opener's frame or a throwaway extra
        // layout pass. Its first real subsequent frame consumes it even on
        // refusal (no retry, no auto-replay after a revoked gate).
        if ctx.current_pass_index() != 0 || ctx.will_discard() { return false; }
        let Some(origin) = take_storage_move_origin(ctx, frame) else { return false; };
        use crate::bigpicture::steam_ui::game_menus::GamePropertiesTab;
        let current = StorageMoveVisit { owner: f.app.state.steam_id, login: f.app.state.launch_epoch,
            visit: self.page_focus_epoch, opened: self.page_since.to_bits(), frame };
        allowed && authenticated_move(f) && current.follows(origin.scope)
            && self.page() == Page::GameManage(game.app_id)
            && self.stack.iter().rev().nth(1) == Some(&Page::Settings)
            && self.manage.property_tab == GamePropertiesTab::InstalledFiles
            && origin.copy.still_current(game)
            && f.app.local.installations.iter().filter(|g| g.app_id == game.app_id).count() == 1
            && f.app.local.libraries.contains(&game.library)
            && local::odin_storage::scanned_library(&game.library).as_ref() == Ok(&origin.volume)
    }

    // The native review hides Properties while it is active; re-open only
    // the same picker, not any consent, so Back can reveal its exact row.
    pub(in crate::bigpicture) fn installed_move_picker_return_pending(&self, id: AppId) -> bool {
        self.page() == Page::GameManage(id)
            && self.manage.app_id == Some(id)
            && self.manage.next_focus.is_some()
    }

    // Properties retired the original picker before it could take its Back receipt.
    pub(in crate::bigpicture) fn retire_installed_move_picker_return(&mut self, ctx: &egui::Context) {
        self.manage.next_focus = None;
        let key = move_return_key(ctx);
        ctx.data_mut(|d| d.remove::<MoveReturn>(key));
    }

    // Shared by the Cancel row and the controller Back handler.
    pub(in crate::bigpicture) fn cancel_move_review(&mut self) -> bool {
        let Page::GameManage(id) = self.page() else { return false };
        let Some(review) = self.manage.review.take() else { return false };
        match review {
            Review::Start(review) => {
                if self.manage.app_id != Some(id) || review.copy.app != id || self.page_since != review.visit.page
                    || self.page_focus_epoch != review.visit.epoch
                {
                    return false;
                }
                self.manage.next_focus = Some(review.origin());
                self.focus.current = None;
                self.focus.take_press();
                self.focus.pause_frame();
                true
            }
            Review::Stop(review) => {
                if review.ticket.app() != id || self.page_since != review.visit.page || self.page_focus_epoch != review.visit.epoch {
                    return false;
                }
                close_stop_review(self, &review.ticket, false);
                self.manage.review = Some(Review::StopReturn(review));
                true
            }
            Review::StopReturn(review) => {
                if review.ticket.app() != id || self.page_since != review.visit.page || self.page_focus_epoch != review.visit.epoch {
                    return false;
                }
                self.manage.review = Some(Review::StopReturn(review));
                self.focus.take_press();
                self.focus.pause_frame();
                true
            }
        }
    }
}

fn contains_copy(rows: &[model::InstalledGame], id: AppId, root: &Path, canonical: &Path) -> bool {
    rows.iter()
        .any(|row| row.app_id == id && !local::is_soundtrack(row) && (row.library == root || row.library == canonical))
}

// Some titles install into identically named folders; a different app's row
// is a collision too. Never offer to merge its in-install saves on either drive.
fn folder_claimed(rows: &[model::InstalledGame], game: &model::InstalledGame, root: &Path, canonical: &Path) -> bool {
    let Some(folder) = game.install_dir.file_name() else { return true };
    rows.iter().any(|row| (row.library == root || row.library == canonical)
        && !local::is_soundtrack(row) && row.install_dir.file_name().is_some_and(|other| other.eq_ignore_ascii_case(folder)))
}

fn fresh_confirmation(activated: bool, moved: bool, frame: u64, previous: u64) -> bool {
    activated && !moved && frame > previous
}

// Discovery can retain visible game rows even if other manifests on the
// volume failed to parse. A cached LibraryId alone cannot prove ownership.
fn complete_pair(incomplete: &[PathBuf], from: &Path, to: &Path) -> bool {
    !incomplete.iter().any(|root| root == from || root == to)
}

#[cfg(test)]
#[test]
fn w52_cross_device_move_requires_both_original_scan_roots() {
    // Exercise the Stop modal's real witness using a synthetic discovery
    // snapshot; do not probe disks. Windows fixtures need an absolute prefix.
    let fixture = Path::new(if cfg!(windows) { "X:/fixture" } else { "/fixture" });
    let source = fixture.join("source-alias");
    let source_canonical = fixture.join("source");
    let dest = fixture.join("target-alias");
    let dest_canonical = fixture.join("target");
    let other = fixture.join("other");
    let volume = |root: &Path, canonical: &Path, mount: u64| -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root, "canonical": canonical, "boot": "fixture-boot", "mount": mount,
            "unique_mount": mount, "mount_point": fixture, "device": mount,
            "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    };
    let from = volume(&source, &source_canonical, 1);
    let to = volume(&dest, &dest_canonical, 2);
    let game = model::InstalledGame {
        app_id: 91, name: "Fixture".into(), library: source.clone(),
        install_dir: source.join("steamapps/common/Fixture"), size_on_disk: 4096,
        last_updated: Some(10), last_update_bytes: None, last_played: None,
        playtime_minutes: None, state: model::InstallState::Installed,
    };
    let ticket = MoveTicket::new(17, 4, 91, 1, Selection::selected(from.clone(), to.clone()).unwrap(), &game);
    let both = [source.clone(), dest.clone(), other.clone()];
    let lookup = |root: &Path| {
        if root == source { Ok(from.clone()) }
        else if root == dest { Ok(to.clone()) }
        else { Err(StorageError::Unavailable) }
    };
    let observed = |roots: &[PathBuf], unread: &[PathBuf]| {
        move_mounts_observed_with(&ticket, roots, unread, lookup)
    };
    assert!(observed(&both, &[]));
    assert!(!observed(&both[1..], &[]));
    assert!(!observed(&both[..1], &[]));
    for unread in [&source, &dest, &dest_canonical, &source_canonical] {
        assert!(!observed(&both, &[unread.clone()]), "incomplete scan at {unread:?} cannot keep Stop actionable");
    }
    assert!(observed(&both, &[other.clone()]));

    // The target disappears even if the inventory still names both roots.
    assert!(!move_mounts_observed_with(&ticket, &both, &[], |root|
        if root == source { Ok(from.clone()) } else { Err(StorageError::Unavailable) }));
    // The identical target path on a new mount cannot revive old Stop consent.
    assert!(!move_mounts_observed_with(&ticket, &both, &[], |root|
        if root == source { Ok(from.clone()) } else { Ok(volume(&dest, &dest_canonical, 3)) }));
    // The exact original mount and complete scan restore the *witness* only;
    // the modal still requires a fresh review/activation of a current phase.
    assert!(observed(&both, &[]));
}

// A local scan can remove the InstalledGame row entirely, so the normal move
// renderer may not run on the frame after the card disappears. Remember only
// the last source shown in this account, login, app, viewport and visit. Never infer
// that an uninstalled game belongs on removable storage.
#[derive(Clone, PartialEq)]
struct MoveSourceVisit {
    owner: model::SteamId,
    login_epoch: u64,
    game: AppId,
    page: u64,
    root: std::sync::Arc<Path>,
    directory: std::sync::Arc<Path>,
    missing: bool,
}

fn source_key(ctx: &egui::Context) -> Id {
    Id::unique(("manage-move-source", ctx.viewport_id()))
}

fn remember_source(ctx: &egui::Context, owner: model::SteamId, login_epoch: u64, game: AppId, page: u64,
                   root: &Path, directory: &Path, missing: bool) -> bool {
    // Resolve viewport_id before grabbing egui's data lock, never inside it.
    let key = source_key(ctx);
    ctx.data_mut(|d| {
        if owner == 0 || login_epoch == 0 || game == 0 {
            d.remove::<MoveSourceVisit>(key);
            return false;
        }
        if d.get_temp::<MoveSourceVisit>(key).is_some_and(|s| {
            (s.owner, s.login_epoch, s.game, s.page, s.missing) == (owner, login_epoch, game, page, missing)
                && s.root.as_ref() == root && s.directory.as_ref() == directory
        }) { return false; }
        d.insert_temp(key, MoveSourceVisit {
            owner, login_epoch, game, page, root: root.into(), directory: directory.into(), missing,
        });
        true
    })
}

fn missing_origin<'a>(
    previous: Option<&'a MoveSourceVisit>, owner: model::SteamId, login_epoch: u64, game: AppId, page: u64,
    current: Option<(&'a Path, &'a Path)>, present: impl Fn(&Path) -> bool,
    exact_scan: impl Fn(&Path, &Path) -> bool,
) -> Option<(&'a Path, &'a Path)> {
    if owner == 0 || login_epoch == 0 || game == 0 { return None; }
    let previous = previous.filter(|p|
        (p.owner, p.login_epoch, p.game, p.page) == (owner, login_epoch, game, page));
    previous.and_then(|previous| {
        let source = (previous.root.as_ref(), previous.directory.as_ref());
        // A mount label or root alone does not rediscover a copy. On reinsert
        // require the same install directory in a complete, unique scan.
        (!present(source.0)
            || (previous.missing && !(current == Some(source) && exact_scan(source.0, source.1))))
            .then_some(source)
    }).or_else(|| current.filter(|(root, _)| !present(root)))
}

fn complete_source_copy(
    rows: &[model::InstalledGame], incomplete: &[PathBuf], id: AppId, root: &Path, directory: &Path,
) -> bool {
    !incomplete.iter().any(|entry| entry == root)
        && rows.iter().filter(|g| {
            g.app_id == id && g.library == root && g.install_dir == directory && !local::is_soundtrack(g)
        }).take(2).count() == 1
}

fn observe_move_source(
    bp: &BigPicture, ctx: &egui::Context, f: &Frame, id: AppId, live: Option<&model::InstalledGame>,
) -> Option<(PathBuf, PathBuf)> {
    let key = source_key(ctx);
    if !authenticated_move(f) {
        ctx.data_mut(|d| d.remove::<MoveSourceVisit>(key));
        return None;
    }
    let owner = f.app.state.steam_id;
    let login_epoch = f.app.state.launch_epoch;
    let page = bp.page_focus_epoch;
    let old = ctx.data_mut(|d| {
        let old = d.get_temp::<MoveSourceVisit>(key);
        let current = old.filter(|p|
            (p.owner,p.login_epoch,p.game,p.page) == (owner,login_epoch,id,page));
        if current.is_none() { d.remove::<MoveSourceVisit>(key); }
        current
    });
    let live = live.filter(|g| g.app_id == id && !g.library.as_os_str().is_empty() && !g.install_dir.as_os_str().is_empty());
    let seen = live.map(|g| (g.library.as_path(), g.install_dir.as_path()));
    let missing = missing_origin(old.as_ref(), owner, login_epoch, id, page, seen,
        |root| source_available(&f.app.local.libraries, root),
        |root, directory| {
            complete_source_copy(&f.app.local.installations, &f.app.local.incomplete_scans, id, root, directory)
                && local::odin_storage::scanned_library(root).is_ok()
        }).map(|(root, directory)| (root.to_owned(), directory.to_owned()));
    if missing.is_none() {
        if let Some((root, directory)) = seen {
            remember_source(ctx, owner, login_epoch, id, page, root, directory, false);
        } else if old.is_some() {
            // A normal uninstall with the prior volume still attached is not
            // lost storage, and must not keep an install blocked.
            ctx.data_mut(|d| d.remove::<MoveSourceVisit>(key));
        }
    }
    missing
}

fn source_available(libraries: &[PathBuf], root: &Path) -> bool {
    libraries.iter().any(|p| p == root)
        && !matches!(local::odin_storage::scanned_library(root),
                     Err(StorageError::Unavailable | StorageError::LibraryChanged))
}

fn rescan_requested(activated: bool, fresh: bool, allowed: bool) -> Option<extensions::Action> {
    (activated && fresh && allowed).then_some(extensions::Action::ReloadLocal)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetScope {
    owner: model::SteamId,
    login_epoch: u64,
    game: AppId,
    page: u64,
    source: PathBuf,
}

impl TargetScope {
    fn new(bp: &BigPicture, f: &Frame, game: AppId, source: &Path) -> Self {
        Self {
            owner: f.app.state.steam_id,
            login_epoch: f.app.state.launch_epoch,
            game,
            page: bp.page_focus_epoch,
            source: source.to_owned(),
        }
    }
}

// These are display hints only. No retained path or configured-but-missing
// root is authorization; the current scanner and Selection still decide.
#[derive(Clone)]
struct TargetVisit {
    scope: TargetScope,
    paths: Vec<PathBuf>,
    scanned: Vec<PathBuf>,
    refresh_config: bool,
}

fn target_key(ctx: &egui::Context) -> Id {
    Id::unique(("manage-move-targets", ctx.viewport_id()))
}

fn merge_targets(previous: &[PathBuf], configured: &[PathBuf], scanned: &[PathBuf], source: &Path,
                 picked: Option<&Path>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    previous.iter().chain(configured).chain(scanned)
        .map(PathBuf::as_path).chain(picked)
        .filter(|path| *path != source && !path.as_os_str().is_empty() && seen.insert(path.to_path_buf()))
        .map(Path::to_owned).collect()
}

fn move_targets(ctx: &egui::Context, scope: &TargetScope, f: &Frame, picked: Option<&Path>) -> Vec<PathBuf> {
    if !authenticated_move(f) { return Vec::new(); }
    let key = target_key(ctx);
    let previous = ctx.data(|d| d.get_temp::<TargetVisit>(key)).filter(|p| p.scope == *scope);
    let scanned = &f.app.local.libraries;
    // The existing install-location provider exposes configured offline roots.
    // Read it on a new visit, a scanner change or explicit rescan, not per frame.
    let refresh = previous.as_ref().is_none_or(|p| p.refresh_config || p.scanned != *scanned);
    let configured = if refresh {
        local::install_locations(&f.app.local.steam_root, picked)
    } else { Vec::new() };
    let prior = previous.as_ref().map_or(&[][..], |p| p.paths.as_slice());
    let paths = merge_targets(prior, &configured, scanned, &scope.source, picked);
    ctx.data_mut(|d| d.insert_temp(key, TargetVisit {
        scope: scope.clone(), paths: paths.clone(), scanned: scanned.clone(), refresh_config: false,
    }));
    paths
}

struct ReadyTarget<T> {
    destination: PathBuf,
    selection: T,
    rect: Rect,
    fully_visible: bool,
    contact: Option<super::super::RecordingContactDown>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetListStamp {
    inventory: u64,
    scale_bits: u32,
    displayed: Vec<PathBuf>,
    scanned: Vec<PathBuf>,
}
struct TargetReadiness<T = Selection> {
    copy: ReviewedCopy,
    visit: Visit,
    list: TargetListStamp,
    ready: Vec<ReadyTarget<T>>,
}
fn readiness_for_list<'a, T>(old: Option<&'a TargetReadiness<T>>,
    list: &TargetListStamp) -> Option<&'a TargetReadiness<T>> {
    old.filter(|old| &old.list == list)
}

// Keep the original single-row style when it fits. A long, disambiguated
// destination and its actual short reason need separate measured lines;
// using a taller hit rectangle alone would still elide both in zoo_action_row.
fn move_row_needs_stack(width: f32, s: f32, label_width: f32, status_width: f32) -> bool {
    use super::super::steam_ui::modals::zoo;
    let inner = (width - 2.0 * zoo::CONTEXT_MENU_PAD_CSS * s).max(1.0);
    let gap = if status_width > 0.0 { 12.0*s } else { 0.0 };
    status_width > inner * 0.42 || label_width + status_width + 28.0*s + gap > inner
}
fn move_row_galley(p: &egui::Painter, text: &str, font: egui::FontId,
    width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font,
        egui::Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}
fn move_target_clip(ui_clip: Rect, view: Rect, content: Rect) -> Rect {
    ui_clip.intersect(view).intersect(content)
}

fn move_target_height_limit(clip: Rect, min_h: f32, s: f32) -> f32 {
    if !clip.is_finite() || !clip.is_positive() {
        return 0.0;
    }
    let visible = clip.height();
    // Leave a little reveal margin, but do not take it out of the normal row.
    (visible - (4.0 * s).min(visible * 0.04)).max(min_h.min(visible))
}

fn compact_move_target_caption(ordinal: usize, label: &str) -> String {
    // The distinctive list position survives elision of even identical prefixes.
    format!("#{ordinal} · {label}")
}

fn compact_move_target_galley(p: &egui::Painter, text: &str, font: egui::FontId,
    width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font,
        egui::Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

// Compacting an oversized label must not discard the actual reason just
// because the original short-row height was smaller than the available clip.
// Keep the same reveal limit so a controller can still show the entire row.
fn compact_move_target_height(base_h: f32, limit: f32, title_h: f32,
    reason_h: f32, gap: f32, pad_y: f32) -> f32 {
    if limit <= 0.0 { return base_h; }
    let content = title_h + if reason_h > 0.0 { gap + reason_h } else { 0.0 };
    (content + 2.0 * pad_y).max(base_h).min(limit)
}

fn compact_move_reason_fits(limit: f32, title_h: f32, reason_h: f32, gap: f32) -> bool {
    limit > 0.0 && title_h + gap + reason_h <= limit
}

#[allow(clippy::too_many_arguments)]
fn draw_move_target_row(bp: &mut BigPicture, ui: &Ui, f: &Frame, id: Id,
    left: f32, y: f32, width: f32, min_h: f32, clip: Rect, ordinal: usize, label: &str, status: &str)
    -> (super::super::focus::Hit, Rect, bool)
{
    use super::super::steam_skin::SpPalette;
    use super::super::steam_ui::modals::zoo;
    let s = f.s;
    let label_font = w::font_medium(16.0*s);
    let status_font = w::font(15.0*s);
    let painter = ui.painter();
    let label_width = painter.layout_no_wrap(label.to_owned(), label_font.clone(),
        egui::Color32::PLACEHOLDER).size().x;
    let status_width = painter.layout_no_wrap(status.to_owned(), status_font.clone(),
        egui::Color32::PLACEHOLDER).size().x;
    if !f.is_steam_skin() {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, min_h));
        return (super::steam_or_aurora_row(bp, ui, f, id, rect, icons::DRIVES,
            label, status, false, false), rect, false);
    }
    let limit = move_target_height_limit(clip, min_h, s);
    let base_h = if limit > 0.0 { min_h.min(limit) } else { min_h };
    if !move_row_needs_stack(width, s, label_width, status_width) {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, base_h));
        return (super::steam_or_aurora_row(bp, ui, f, id, rect, icons::DRIVES,
            label, status, false, false), rect, false);
    }
    let text_left = zoo::CONTEXT_MENU_PAD_CSS*s + 28.0*s;
    let text_width = (width - text_left - zoo::CONTEXT_MENU_PAD_CSS*s).max(1.0);
    let mut title = move_row_galley(painter, label, label_font.clone(), text_width);
    let mut reason = move_row_galley(painter, status, status_font.clone(), text_width);
    let pad_y = 8.0*s;
    let gap = 4.0*s;
    let content_h = title.size().y + gap + reason.size().y;
    let natural_h = min_h.max(content_h + 2.0 * pad_y);
    let compact = natural_h > limit;
    let compact_label;
    let label: &str = if compact {
        compact_label = compact_move_target_caption(ordinal, label);
        title = compact_move_target_galley(painter, &compact_label, label_font, text_width);
        // Keep a fully wrapped failure reason whenever the compact
        // destination leaves room. Only elide the reason if it really
        // cannot fit in the revealable viewport.
        if !status.is_empty() && !compact_move_reason_fits(limit, title.size().y, reason.size().y, gap) {
            reason = compact_move_target_galley(painter, status, status_font, text_width);
        }
        &compact_label
    } else { label };
    let height = if compact {
        compact_move_target_height(base_h, limit, title.size().y,
            if status.is_empty() { 0.0 } else { reason.size().y }, gap, pad_y)
    } else { natural_h };
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, height));
    let show_reason = !status.is_empty() && title.size().y + gap + reason.size().y <= rect.height();
    let content_h = title.size().y + if show_reason { gap + reason.size().y } else { 0.0 };
    // Same stable ID, original Steam card/icon/focus inversion, one hit
    // covers the *whole* measured row, never a second overlapping control.
    let hit = super::steam_or_aurora_row(bp, ui, f, id, rect, icons::DRIVES,
        "", "", false, false);
    let p = ui.painter().with_clip_rect(move_target_clip(ui.clip_rect(), f.view, clip).intersect(rect));
    let ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL };
    let sub = if hit.focused { SpPalette::FOCUS_INK } else { zoo::CONTEXT_MENU_IDLE_INK };
    let top = rect.top() + (rect.height() - content_h)*0.5;
    let reason_y = top + title.size().y + gap;
    paint::line_galley(&p,pos2(rect.left()+text_left,top),egui::Align2::LEFT_TOP,label,title,ink);
    if show_reason {
        paint::line_galley(&p,pos2(rect.left()+text_left,reason_y),egui::Align2::LEFT_TOP,status,reason,sub);
    }
    (hit, rect, compact)
}

#[allow(clippy::too_many_arguments)]
fn decorate_compact_move_target_row(
    ui: &Ui,
    steam_skin: bool,
    dim_color: egui::Color32,
    s: f32,
    app_id: AppId,
    hit: &mut super::super::focus::Hit,
    row_rect: Rect,
    dest: &Path,
    status: &str,
    selectable: bool,
    left: f32,
    width: f32,
    y: &mut f32,
) -> Option<Rect> {
    let full = format!("{}\n{status}", t!("Move to {path}", path = dest.display()));
    hit.response = hit.response.take().map(|response| {
        // Same real row, no competing focus widget. An elided
        // ordinal remains a full accessible destination/status.
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, selectable, full.as_str()));
        response.on_hover_text(full.clone())
    });
    if hit.focused {
        let c_dim = if steam_skin {
            crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12
        } else {
            dim_color
        };
        let galley = move_row_galley(ui.painter(), &full, w::font(17.0 * s), width);
        let painted = paint::line_galley(ui.painter(), pos2(left, *y), Align2::LEFT_TOP,
            &full, galley, c_dim);
        *y = painted.bottom() + 8.0 * s;
        super::record_action_margin(ui.ctx(), app_id, *y - row_rect.bottom());
        Some(painted)
    } else {
        None
    }
}

fn ready_key(ctx: &egui::Context) -> Id {
    Id::unique(("manage-move-ready", ctx.viewport_id()))
}

fn continuous_target<'a, T: PartialEq>(
    old: Option<&'a TargetReadiness<T>>, copy: &ReviewedCopy, visit: Visit,
    destination: &Path, selection: &T,
) -> Option<&'a ReadyTarget<T>> {
    old.filter(|old| &old.copy == copy && visit.follows(old.visit))?.ready.iter()
        .find(|row| row.destination == destination && &row.selection == selection)
}


fn shown_in_previous_frame(previous: Option<u64>, current: u64, fully_visible: bool) -> bool {
    fully_visible && previous.and_then(|frame| frame.checked_add(1)) == Some(current)
}

fn target_interaction(activated: bool, visible: bool, moved: bool, pass: usize, allowed: bool) -> bool {
    activated && visible && !moved && pass == 0 && allowed
}

#[derive(Clone)]
struct RescanVisit {
    scope: TargetScope,
    inventory: u64,
    frame: u64,
    first: u64,
    requested_at: Option<f64>,
    rect: Option<Rect>,
    contact: Option<super::super::RecordingContactDown>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerScan { Idle, Requested, Unconfirmed }

fn rescan_key(ctx: &egui::Context) -> Id {
    Id::unique(("manage-move-rescan-visit", ctx.viewport_id()))
}

fn picker_scan(old: Option<&RescanVisit>, scope: &TargetScope, inventory: u64, now: f64) -> PickerScan {
    if let Some(at) = old.filter(|old| old.scope == *scope && old.inventory == inventory)
        .and_then(|old| old.requested_at)
    {
        // Equal paths are not a scanner receipt. Match Properties' bounded
        // pending state; timeout means unconfirmed, not a fresh inventory.
        if now.is_finite() && now >= at && now < at + 15.0 {
            PickerScan::Requested
        } else {
            PickerScan::Unconfirmed
        }
    } else {
        PickerScan::Idle
    }
}

fn rescan_fresh(old: Option<&RescanVisit>, scope: &TargetScope, inventory: u64,
    frame: u64, now: f64) -> bool
{
    now.is_finite() && old.is_some_and(|old| old.scope == *scope && old.inventory == inventory
        && frame > old.first && old.frame.checked_add(1) == Some(frame)
        && picker_scan(Some(old), scope, inventory, now) != PickerScan::Requested)
}

fn authenticated_move(f: &Frame) -> bool {
    !f.app.demo && !f.app.exiting && f.app.state.steam_id != 0
        && f.app.state.launch_epoch != 0
        && f.app.state.phase == client::state::Phase::LoggedIn
}

fn move_rescan_id(scope: &TargetScope) -> Id {
    Id::unique(("manage-move-rescan", scope.owner, scope.login_epoch, scope.game, scope.page))
}

fn draw_move_rescan(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, scope: &TargetScope,
    busy: bool, inhibit: bool, y: &mut f32, left: f32, width: f32,
) {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let key = rescan_key(ctx);
    let inventory = f.app.local_rev;
    let old = ctx.data(|d| d.get_temp::<RescanVisit>(key))
        .filter(|p| p.scope == *scope && p.inventory == inventory);
    let mut visit = old.clone().filter(|v| (v.frame..=v.frame.saturating_add(1)).contains(&frame))
        .unwrap_or_else(|| RescanVisit { scope: scope.clone(), inventory, frame, first: frame,
            requested_at: old.as_ref().and_then(|p| p.requested_at), rect: None, contact: None });
    let scan = picker_scan(old.as_ref(), scope, inventory, f.now);
    if scan == PickerScan::Requested {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    let visible = ui.is_enabled() && !bp.launch_dialog && bp.menu.is_none()
        && bp.quick_access.is_none() && super::super::handoff::focused(ctx);
    let id = move_rescan_id(scope);
    let (h, gap) = move_row_metrics(f.is_steam_skin(), f.s);
    let rect = Rect::from_min_size(pos2(left, *y), vec2(width, h));
    let status = if busy { t!("Busy") } else {
        match scan {
            PickerScan::Idle => "",
            PickerScan::Requested => t!("Scan requested"),
            PickerScan::Unconfirmed => t!("Not confirmed"),
        }
    };
    let hit = super::steam_or_aurora_row(bp, ui, f, id, rect, icons::DRIVES,
        t!("Rescan libraries"), status, false, false);
    *y = rect.bottom() + gap;
    let current = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let entire_row = ui.clip_rect().intersect(f.view).intersect(ctx.content_rect()).contains_rect(rect)
        && hit.response.as_ref().is_some_and(|r| r.enabled() && r.rect == rect && r.interact_rect == rect);
    let allowed = current && visible && entire_row && !busy && !inhibit
        && scan != PickerScan::Requested && authenticated_move(f);
    let fresh = rescan_fresh(old.as_ref(), scope, inventory, frame, f.now)
        && old.as_ref().is_some_and(|p| p.rect == Some(rect));
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let (contact, released) = ui.input(|input| super::super::recording_contact_edges(
        &input.events, rect, old.as_ref().filter(|_| fresh).and_then(|p| p.contact),
        allowed && fresh && !bp.focus.moved,
    ));
    let activated = target_interaction(hit.activated && (!clicked || released), entire_row,
        bp.focus.moved, ctx.current_pass_index(), allowed);
    if let Some(action) = rescan_requested(activated, fresh, allowed) {
        if !f.actions.iter().any(|a| matches!(a, extensions::Action::ReloadLocal)) {
            super::super::screens::forget_folder_check(ctx);
            f.actions.push(action);
            visit.requested_at = Some(f.now);
            let key = target_key(ctx);
            let ready = ready_key(ctx);
            ctx.data_mut(|d| {
                d.remove::<std::sync::Arc<TargetReadiness>>(ready);
                if let Some(mut targets) = d.get_temp::<TargetVisit>(key).filter(|p| p.scope == *scope) {
                    targets.refresh_config = true;
                    d.insert_temp(key, targets);
                }
            });
            bp.manage.review = None;
            bp.focus.current = Some(id);
            bp.focus.pause_frame();
            ctx.request_repaint();
        }
    }
    if current {
        let waiting = picker_scan(Some(&visit), scope, inventory, f.now) == PickerScan::Requested;
        visit.frame = frame;
        visit.rect = (allowed && !waiting).then_some(rect);
        visit.contact = if waiting { None } else { contact };
        ctx.data_mut(|d| d.insert_temp(key, visit));
    }
}

fn missing_source_row(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, game: AppId,
    root: &Path, directory: &Path, busy: bool, y: &mut f32, left: f32, width: f32,
) {
    let ctx = ui.ctx();
    let scope = TargetScope::new(bp, f, game, root);
    let first = remember_source(ctx, scope.owner, scope.login_epoch, game, scope.page, root, directory, true);

    // Dropping the probe and consent cannot dispatch a move. A press meant for
    // Confirm or Uninstall must never activate the recovery control this visit.
    bp.manage.review = None;
    bp.manage.confirm_uninstall = false;
    bp.manage.next_focus = None;
    let safe = move_rescan_id(&scope);
    let visible = ui.is_enabled() && !bp.launch_dialog && bp.menu.is_none()
        && bp.quick_access.is_none() && super::super::handoff::focused(ctx);
    if first && visible {
        bp.preferred = Some(safe);
        bp.focus.current = Some(safe);
        bp.focus.pause_frame();
        ctx.request_repaint();
    }
    let s = f.s;
    let color = if f.is_steam_skin() { crate::bigpicture::steam_skin::SpPalette::AMBER } else { f.t.away };
    let explanation = if source_available(&f.app.local.libraries, root) {
        t!("The original game copy has not been verified. Rescan libraries before moving it.")
    } else {
        t!("The original game library is unavailable. Reconnect its drive or mount the microSD card, then rescan libraries.")
    };
    *y = paint::wrapped(ui.painter(), pos2(left, *y),
        explanation,
        w::font(18.0 * s), color, width, usize::MAX).bottom() + 10.0 * s;
    // Keep every previously seen or configured target row visible with a
    // truthful source-unavailable reason. No target row can open a review.
    let paths = move_targets(ctx, &scope, f, None);
    let labels = inventory_move_drive_labels(&f.app.local.libraries,root,&paths);
    let (h, gap) = move_row_metrics(f.is_steam_skin(), s);
    let row_clip = move_target_clip(ui.clip_rect(), f.view, ctx.content_rect());
    let unavailable = t!("Original game library unavailable");
    for (index, (path, caption)) in paths.iter().zip(labels).enumerate() {
        let (mut hit, rect, compact) = draw_move_target_row(bp, ui, f, Id::unique(("bp-manage-move", game, path)),
            left, *y, width, h, row_clip, index + 1, &t!("Move to {path}", path = caption),
            unavailable);
        *y = rect.bottom() + gap;
        if compact {
            let _ = decorate_compact_move_target_row(
                ui, f.is_steam_skin(), f.t.text_dim, s, game, &mut hit, rect, path,
                unavailable, false, left, width, y,
            );
        }
    }
    // Readiness from before removal cannot authorize a row after remount.
    let key = ready_key(ctx);
    ctx.data_mut(|d| d.remove::<TargetReadiness>(key));
    draw_move_rescan(bp, ui, f, &scope, busy, first, y, left, width);
}

#[derive(Clone)]
struct UninstallWatch {
    owner: model::SteamId,
    app: AppId,
    page: u64,
    library: LibraryId,
    game: PathBuf,
    saw_job: bool,
    result: Option<std::sync::Arc<std::sync::OnceLock<Result<local::odin_storage::UninstallResidue, StorageError>>>>,
}

// Observe the existing worker; never start an uninstall or remove remnants. A
// disappearance from the scanner alone does not establish that removal succeeded.
fn observe_uninstall(bp: &BigPicture, ctx: &egui::Context, f: &mut Frame, id: AppId) {
    let key = Id::unique(("manage-uninstall-postcondition", ctx.viewport_id()));
    let scope = (f.app.state.steam_id, id, bp.page_since.to_bits());
    let old = ctx.data(|d| d.get_temp::<UninstallWatch>(key));
    let old = old.filter(|w| (w.owner, w.app, w.page) == scope);
    if old.is_none() {
        if !bp.manage.confirm_uninstall { return; }
        let Some(g) = bp.installation(f.app, id) else { return };
        let Ok(library) = local::odin_storage::scanned_library(&g.library) else { return };
        let watch = UninstallWatch { owner: scope.0, app: id, page: scope.2, library,
            game: g.install_dir.clone(), saw_job: false, result: None };
        ctx.data_mut(|d| d.insert_temp(key, watch));
        return;
    }
    let mut watch = old.unwrap();
    if let Some(slot) = &watch.result {
        let Some(outcome) = slot.get() else { return };
        ctx.data_mut(|d| d.remove::<UninstallWatch>(key));
        let message = match outcome {
            Ok(residue) if !residue.manifest && !residue.install_dir => return,
            Ok(residue) => {
                let mut paths = Vec::new();
                if residue.manifest { paths.push(watch.library.root().join(format!("steamapps/appmanifest_{id}.acf"))); }
                if residue.install_dir { paths.push(watch.game); }
                format!("{}: {}", t!("Rescan libraries"), paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "))
            }
            Err(_) => t!("Some library files could not be read. Check the drive and rescan.").into(),
        };
        f.actions.push(extensions::Action::Toast(message));
        return;
    }
    if bp.manage.confirm_uninstall { return; }
    let Some(active) = with_library(f.app, f.actions, |lib, _| lib.game_manage_snapshot(id).uninstalling) else { return };
    if active {
        if !watch.saw_job { watch.saw_job = true; ctx.data_mut(|d| d.insert_temp(key, watch)); }
        return;
    }
    if !watch.saw_job && bp.installation(f.app, id).is_some() {
        ctx.data_mut(|d| d.remove::<UninstallWatch>(key)); // Cancel; do not inspect anything.
        return;
    }
    let library = watch.library.clone();
    let game = watch.game.clone();
    let slot = std::sync::Arc::new(std::sync::OnceLock::new());
    let (out, repaint) = (slot.clone(), ctx.clone());
    if std::thread::Builder::new().spawn(move || {
        let result = local::odin_storage::uninstall_residue_selected(&library, id, &game);
        let _ = out.set(result);
        repaint.request_repaint();
    }).is_err() { let _ = slot.set(Err(StorageError::Unavailable)); }
    watch.result = Some(slot);
    ctx.data_mut(|d| d.insert_temp(key, watch));
}

// Called before install/retry actions in both skins, including when a new scan
// removed the row so the normal move section cannot be entered.
pub(super) fn missing_source_before_actions(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, busy: bool,
    y: &mut f32, width: f32,
) -> bool {
    if !authenticated_move(f) {
        let key = source_key(ui.ctx());
        ui.ctx().data_mut(|d| d.remove::<MoveSourceVisit>(key));
        return false;
    }
    observe_uninstall(bp, ui.ctx(), f, id);
    let live = bp.installation(f.app, id);
    if live.is_some_and(|g| is_soundtrack_target(&f.app.state, &f.app.local, g)) { return false; }
    let Some((root, directory)) = observe_move_source(bp, ui.ctx(), f, id, live) else {
        return false;
    };
    let left = f.view.left() + f.pad;
    missing_source_row(bp, ui, f, id, &root, &directory, busy, y, left, width);
    true
}

fn move_save_protection_note() -> &'static str {
    t!("Installed content and its library records move, including saves inside the game folder. Other local saves and Steam Cloud data stay in place. If either library has a Proton prefix for this game, the move stops without overwriting it.")
}

fn paint_move_save_protection(ui: &Ui, left: f32, y: f32, width: f32, scale: f32, color: egui::Color32) -> f32 {
    paint::wrapped(ui.painter(), pos2(left, y), move_save_protection_note(),
        w::font(18.0 * scale), color, width, usize::MAX).bottom() + 10.0 * scale
}

fn move_confirm_modal_layout(view: Rect, s: f32, wanted: [f32; 2], text_h: f32) -> (Rect, Rect, [Rect; 2]) {
    move_confirm_modal_layout_prioritized(view, s, wanted, text_h, 0.0)
}

fn move_confirm_modal_layout_prioritized(
    view: Rect, s: f32, wanted: [f32; 2], text_h: f32, priority_h: f32,
) -> (Rect, Rect, [Rect; 2]) {
    use super::super::steam_ui::modals::{confirm_card_width, zoo};

    let inset = (18.0 * s).min(view.width().min(view.height()) * 0.04);
    let room = view.shrink(inset);
    let w = confirm_card_width(room, s).max(320.0 * s).min(room.width());
    let pad = (24.0 * s).min(w * 0.08).min(room.height() * 0.08);
    let inner_w = w - 2.0 * pad;
    let gap = (12.0 * s).min(inner_w * 0.08).min(room.height() * 0.05);
    let min = paint::MIN_HIT_TARGET_PX;
    let half_w = (inner_w - gap) * 0.5;
    // Each real equal-width button must fit, not just the sum of both labels.
    let stack = half_w < min || wanted.iter().any(|width| *width > half_w);
    let rows = if stack { 2.0 } else { 1.0 };
    let between = if stack { gap } else { 0.0 };
    let room_h = (room.height() - 2.0 * pad).max(0.0);
    let body_min = text_h.min((24.0 * s).max(priority_h));
    let max_btn_h = (room_h - body_min - gap - between) / rows;
    let pair = inner_w >= min && max_btn_h >= min;
    // paint_zoo_button reserves 2 * BUTTON_PAD_Y_CSS (20 CSS px) vertically
    // and wraps at 20 CSS px per line, so 2 wrapped lines require >= 60 CSS px.
    let wrap_h = if stack && wanted.iter().any(|width| *width > inner_w) { 62.0 } else { zoo::BUTTON_HEIGHT_CSS };
    let preferred = (wrap_h * s).max(min);
    let cancel_only = !pair && inner_w >= min && room_h >= min;
    let btn_h = if pair {
        preferred.min(max_btn_h)
    } else if cancel_only {
        preferred.min(room_h)
    } else {
        0.0
    };
    let actions_h = if pair { rows * btn_h + between } else { btn_h };
    let footer_gap = if actions_h > 0.0 { gap } else { 0.0 };
    let card_h = (2.0 * pad + text_h + footer_gap + actions_h).min(room.height());
    let card = Rect::from_center_size(room.center(), vec2(w, card_h));
    let content = card.shrink(pad);
    let y = content.bottom() - actions_h;
    let (cancel, confirm) = if pair && !stack {
        let c = Rect::from_min_size(pos2(content.left(), y), vec2(half_w, btn_h));
        let ok = Rect::from_min_size(pos2(c.right() + gap, y), vec2(half_w, btn_h));
        (c, ok)
    } else if pair {
        let c = Rect::from_min_size(pos2(content.left(), y), vec2(inner_w, btn_h));
        let ok = Rect::from_min_size(pos2(content.left(), c.bottom() + gap), vec2(inner_w, btn_h));
        (c, ok)
    } else if cancel_only {
        (Rect::from_min_size(pos2(content.left(), y), vec2(inner_w, btn_h)), Rect::NOTHING)
    } else {
        (Rect::NOTHING, Rect::NOTHING)
    };
    let body = Rect::from_min_max(content.min, pos2(content.right(), (y - footer_gap).max(content.top())));
    (card, body, [cancel, confirm])
}

fn move_footer_target_visible(rect: Rect, clip: Rect) -> bool {
    const EPS: f32 = 0.01;
    let min = paint::MIN_HIT_TARGET_PX;
    rect.width() + EPS >= min && rect.height() + EPS >= min && clip.contains_rect(rect)
}

fn move_footer_label_width(ui: &Ui, icon: &str, label: &str, s: f32) -> f32 {
    use super::super::steam_ui::modals::zoo::BUTTON_PAD_X_CSS;
    paint::text_width(ui.painter(), &format!("{icon}  {label}"), w::font(16.0 * s))
        + 2.0 * BUTTON_PAD_X_CSS * s
}

fn move_footer_label_visible(ui: &Ui, rect: Rect, clip: Rect, icon: &str, label: &str, s: f32) -> bool {
    use super::super::steam_ui::modals::zoo::{BUTTON_PAD_X_CSS, BUTTON_PAD_Y_CSS};

    if !move_footer_target_visible(rect, clip) {
        return false;
    }
    // Same text, font, padding and row cap as the shared Steam button painter.
    let pad_x = (BUTTON_PAD_X_CSS * s).min(rect.width() * 0.25);
    let pad_y = (BUTTON_PAD_Y_CSS * s).min(rect.height() * 0.25);
    let line_h = 20.0 * s;
    let text_w = (rect.width() - 2.0 * pad_x).max(1.0);
    let mut job = egui::text::LayoutJob::default();
    job.halign = egui::Align::Center;
    job.append(&format!("{icon}  {label}"), 0.0, egui::TextFormat {
        font_id: w::font(16.0 * s),
        line_height: Some(line_h),
        ..Default::default()
    });
    job.wrap.max_width = text_w;
    job.wrap.overflow_character = Some('…');
    job.wrap.max_rows = if rect.height() >= 52.0 * s {
        ((rect.height() - 2.0 * pad_y) / line_h).floor().max(1.0) as usize
    } else { 1 };
    let galley = ui.painter().layout_job(job);
    !galley.elided && galley.size().x <= text_w + 0.01 && galley.size().y <= rect.height()
}

fn move_review_offset(previous: f32, total_h: f32, visible_h: f32, delta: f32) -> f32 {
    let previous = if previous.is_finite() { previous } else { 0.0 };
    let delta = if delta.is_finite() { delta } else { 0.0 };
    (previous + delta).clamp(0.0, (total_h - visible_h).max(0.0))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_move_review_body(
    ui: &Ui,
    body: Rect,
    identity: Id,
    rows: Vec<(std::sync::Arc<egui::Galley>, egui::Color32)>,
    total_h: f32,
    gap: f32,
    pad_scroll: f32,
    armed: bool,
    fresh: bool,
    offset: &mut f32,
) -> bool {
    let clip = body.intersect(ui.clip_rect());
    if !clip.is_positive() { return false; }
    let overflow = (total_h - body.height()).max(0.0);
    let mut scrolling = false;
    let mut delta = 0.0;
    if overflow > 0.0 && armed {
        let response = ui.interact(clip, identity, egui::Sense::drag());
        let wheel = if response.hovered() {
            ui.ctx().input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y))
        } else { 0.0 };
        delta = pad_scroll - wheel - response.drag_delta().y;
        scrolling = response.dragged() || response.drag_stopped() || delta.abs() > 0.01;
    }
    let position = move_review_offset(if fresh { 0.0 } else { *offset }, total_h, body.height(), delta);
    if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
        *offset = position;
    }
    let p = ui.painter().with_clip_rect(clip);
    let mut y = body.top() - position;
    for (galley, ink) in rows {
        let h = galley.size().y;
        p.galley(pos2(body.left(), y), galley, ink);
        y += h + gap;
    }
    if overflow > 0.0 {
        let h = body.height() * body.height() / (body.height() + overflow);
        let y = body.top() + position / overflow * (body.height() - h);
        p.rect_filled(Rect::from_min_size(pos2(body.right() - 2.0, y), vec2(2.0, h)),
            egui::CornerRadius::ZERO, super::super::steam_skin::SpPalette::GREYNEUTRAL_11);
    }
    scrolling
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct MoveReviewLayout {
    view: [u32; 4],
    scale: u32,
}

impl MoveReviewLayout {
    fn new(view: Rect, scale: f32) -> Self {
        Self { view: [view.left().to_bits(), view.top().to_bits(),
            view.right().to_bits(), view.bottom().to_bits()], scale: scale.to_bits() }
    }
}

type MoveReviewRow = (std::sync::Arc<egui::Galley>, egui::Color32);

fn move_review_rows_height(rows: &[MoveReviewRow], gap: f32) -> f32 {
    rows.iter().map(|(galley, _)| galley.size().y).sum::<f32>()
        + gap * rows.len().saturating_sub(1) as f32
}

fn move_review_row(ui: &Ui, width: f32, text: String, font: egui::FontId, ink: egui::Color32) -> MoveReviewRow {
    let mut job = egui::text::LayoutJob::simple(text, font, ink, width.max(1.0));
    job.wrap.break_anywhere = true;
    (ui.painter().layout_job(job), ink)
}

fn paint_move_review_priority(ui: &Ui, area: Rect, rows: &[MoveReviewRow], gap: f32) -> bool {
    let clip = area.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    if !clip.is_finite() || !clip.is_positive() || !ui.is_visible() || rows.is_empty() {
        return false;
    }
    let painter = ui.painter().with_clip_rect(clip);
    let mut y = area.top();
    let mut displayed = true;
    for (galley, ink) in rows {
        // Normalize the actual laid-out bounds, not the nominal row rectangle.
        let at = pos2(area.left(), y) - galley.rect.min.to_vec2();
        let bounds = galley.rect.translate(at.to_vec2());
        displayed &= bounds.is_finite() && bounds.is_positive() && !galley.elided
            && clip.contains_rect(bounds);
        painter.galley(at, galley.clone(), *ink);
        y += galley.size().y + gap;
    }
    displayed
}

fn move_review_required_line(game_bytes: u64, same_mount: bool) -> Option<String> {
    format_preflight_space_line(game_bytes, same_mount).or_else(|| {
        // A zero discovery size is unknown, not a zero-sized copy. The
        // existing verifier still checks a minimum budget; show that lower
        // bound without presenting it as the complete measured requirement.
        if game_bytes != 0 || same_mount { return None; }
        let budget = move_required_bytes(0, false).ok()?;
        let minimum = super::install::capacity_bound(budget, false);
        let detail = format!("{} (≥ {minimum})", t!("Unknown"));
        Some(t!("Space required: {size}", size = detail))
    })
}

fn move_space_action_readable(probe: Option<&SpaceResult>, pair_painted: bool) -> bool {
    match probe {
        Some(Ok(_)) => pair_painted,
        Some(Err(_)) => true, // The existing retry is not consent to a move.
        None => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_d01_move_modal(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    g: &model::InstalledGame,
    mut r: StartMoveReview,
    next: Option<Id>,
    visit: Visit,
    input: Option<Input>,
) {
    let action = paint_d01_move_review(bp, ui, g, &mut r, next, visit,
        f.view, f.s, f.stick_scroll, &f.app.local.libraries);
    match action {
        D01ReviewAction::Close => {}
        D01ReviewAction::Cancel => {
            bp.manage.review = Some(Review::Start(r));
            bp.cancel_move_review();
            ui.ctx().request_repaint();
        }
        D01ReviewAction::Reject(short, reason) => show_move_failure(bp, ui.ctx(), f, &r, visit, short, reason),
        D01ReviewAction::Dispatch => dispatch_reviewed_move(bp, ui.ctx(), f, g, r, visit, input.as_ref()),
        action => {
            if matches!(action, D01ReviewAction::Recheck) {
                r.recheck(g, ui.ctx(), [f.app.state.playing, f.app.state.launching]);
            }
            if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() { r.visit = visit; }
            bp.manage.review = Some(Review::Start(r));
        }
    }
}

enum D01ReviewAction { Keep, Close, Cancel, Reject(&'static str, String), Dispatch, Recheck }

#[allow(clippy::too_many_arguments)]
fn paint_d01_move_review(bp: &mut BigPicture, ui: &mut Ui, g: &model::InstalledGame,
    r: &mut StartMoveReview, next: Option<Id>, visit: Visit, available: Rect, s: f32,
    stick_scroll: f32, libraries: &[PathBuf],
) -> D01ReviewAction {
    use super::super::steam_skin::SpPalette;
    use super::super::steam_ui::modals::zoo;

    let current = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let view = available.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    if !view.is_finite() || !view.is_positive() {
        if current {
            r.presented_layout = None;
            r.presented_space_action = None;
            r.confirming = None;
        }
        return D01ReviewAction::Keep;
    }
    let layout = MoveReviewLayout::new(view, s);
    if current && r.presented_layout != Some(layout) {
        r.presented_layout = Some(layout);
        r.presented_space_action = None;
        r.confirming = None;
    }
    let Some(folder) = g.install_dir.file_name() else {
        return D01ReviewAction::Close;
    };
    let target = r.destination.join("steamapps/common").join(folder);
    let drive_labels = inventory_move_drive_labels(libraries,&g.library,
        &[g.library.clone(),r.destination.clone()]);
    let source_display = format!("{} · {}",drive_labels[0],g.install_dir.display());
    let target_display = format!("{} · {}",drive_labels[1],target.display());
    let now = std::time::Instant::now();
    let probe = r.observe_space(now, |delay| ui.ctx().request_repaint_after(delay));
    let shader = r.observe_shader_cache(g, ui.ctx(), now);
    let live_probe = probe.as_ref();
    let displayed = probe.or_else(|| r.confirming.map(|c| Ok(c.bytes)));
    let probe = displayed.as_ref();
    let expired = r.space.expired();
    let cancel_id = r.button("cancel");
    let confirm_action = r.space.confirmation_action(r.confirming);
    let confirm_id = r.confirm_button(confirm_action).with(layout);
    let fresh = next == Some(cancel_id);
    let escaped = !matches!(bp.focus.current, Some(row) if row == cancel_id || row == confirm_id);
    if fresh || escaped {
        super::enter_move_cancel(bp, cancel_id);
    }
    bp.preferred = Some(cancel_id);

    let status = move_space_status(probe, expired);
    let confirm_label = if matches!(probe, Some(Err(_))) {
        t!("Recheck storage")
    } else {
        t!("Confirm move")
    };
    let wanted = [
        move_footer_label_width(ui, icons::X, t!("Cancel"), s),
        move_footer_label_width(ui, icons::DRIVES, confirm_label, s),
    ];
    let (_, measure, _) = move_confirm_modal_layout(view, s, wanted, view.height());

    let status_ink = match probe {
        None => SpPalette::GREYNEUTRAL_11,
        Some(Ok(_)) => SpPalette::BLUE_8,
        Some(Err(_)) => SpPalette::AMBER,
    };
    let row = |text, font, ink| move_review_row(ui, measure.width(), text, font, ink);
    let heading = row(if r.confirming.is_some() && live_probe.is_none() { t!("Checking storage…") } else { t!("Review move") }.to_owned(), w::font_bold(24.0 * s), SpPalette::HIGH_EMPHASIS);
    let mut rows = vec![
        row(t!("Move from {path}", path = source_display), w::font(17.5 * s), SpPalette::FIELD_LABEL),
        row(t!("Move to {path}", path = target_display), w::font(17.5 * s), SpPalette::HIGH_EMPHASIS),
        row(move_save_protection_note().to_owned(), w::font(16.5 * s), SpPalette::GREYNEUTRAL_12),
    ];
    let required = format_shortfall_required_line(probe)
        .or_else(|| move_review_required_line(g.size_on_disk, r.same_mount));
    let have_required = required.is_some();
    let mut space_rows: Vec<_> = required.into_iter()
        .map(|req| row(req, w::font(17.0 * s), SpPalette::GREYNEUTRAL_12)).collect();
    space_rows.push(row(status, w::font_semibold(17.5 * s), status_ink));

    let gap = 8.0 * s;
    let space_h = move_review_rows_height(&space_rows, gap);
    let capacity_ready = matches!(probe, Some(Ok(_)));
    // Preserve retry geometry on errors; only a real capacity pair can
    // reserve confirm space. Rounding slack is part of the layout, not proof.
    let priority_h = if capacity_ready && have_required { space_h + 1.0 } else { 0.0 };
    let required_h = move_review_rows_height(&rows, gap) + heading.0.size().y + 2.0 * gap + space_h;
    let shader_font = w::font(16.5 * s);
    let shader_ink = SpPalette::GREYNEUTRAL_12;
    let shader_width = measure.width().max(1.0);
    let reserved = shader_cache_reserved_height(ui.painter(), shader_font.clone(), shader_ink, shader_width);
    // As before, a late optional shader result changes only scrollable text.
    let shader_galley = shader.map(|text|
        shader_cache_galley(ui.painter(), shader_font, shader_ink, shader_width, text));
    let (layout_h, total_h) = shader_review_heights(required_h, gap, reserved,
        shader_galley.as_ref().map(|galley| galley.size().y));
    if let Some(galley) = shader_galley {
        rows.push((galley, shader_ink));
    }
    let (card, body, [cancel_rect, confirm_rect]) =
        move_confirm_modal_layout_prioritized(view, s, wanted, layout_h, priority_h);
    let footer_clip = card.intersect(view);
    let confirm_visible = move_footer_label_visible(ui, confirm_rect, footer_clip, icons::DRIVES, confirm_label, s);
    if current && !confirm_visible && bp.focus.current == Some(confirm_id) {
        super::enter_move_cancel(bp, cancel_id);
    }
    let chrome = zoo::paint_d01_modal_shell(ui, view, card, 1.0, s, !fresh && current);
    let mut details = body;
    let mut details_h = total_h;
    let mut pair_painted = false;
    if body.height() >= space_h {
        let heading_h = heading.0.size().y + gap;
        let mut at = body.top();
        if body.height() >= space_h + heading_h + gap + 24.0 * s {
            let header = Rect::from_min_max(body.min, pos2(body.right(), at + heading_h));
            // The heading has no role in establishing capacity visibility.
            paint_move_review_priority(ui, header, std::slice::from_ref(&heading), gap);
            at += heading_h;
        } else {
            rows.insert(0, heading);
        }
        let area = Rect::from_min_max(
            pos2(body.left(), at), pos2(body.right(), (at + space_h + 1.0).min(body.bottom())),
        );
        let painted = paint_move_review_priority(ui, area, &space_rows, gap);
        pair_painted = capacity_ready && have_required && painted;
        let used = at - body.top() + space_h + gap;
        details.min.y = (body.top() + used).min(body.bottom());
        details_h -= used;
    } else {
        // Very small view: let the user read the capacities first via scroll,
        // but don't count a clipped pair as consent.
        space_rows.push(heading);
        space_rows.append(&mut rows);
        rows = space_rows;
    }
    let readable = move_space_action_readable(probe, pair_painted);
    let scrolling = paint_move_review_body(
        ui, details, cancel_id.with("body"), rows, details_h, gap, stick_scroll,
        !fresh && current, fresh, &mut bp.manage.review_text_offset,
    );

    let mut cancel_ui = ui.new_child(egui::UiBuilder::new().max_rect(card));
    if fresh || !current { cancel_ui.disable(); }
    let cancel_hit = move_footer_label_visible(ui, cancel_rect, footer_clip, icons::X, t!("Cancel"), s)
        .then(|| zoo::zoo_focus_button(
        &cancel_ui,
        &mut bp.focus,
        cancel_id,
        cancel_rect,
        card,
        Some(icons::X),
        t!("Cancel"),
        zoo::ZooButtonState::Idle,
        false,
        true,
        s,
    ));
    let mut confirm_ui = ui.new_child(egui::UiBuilder::new().max_rect(card));
    if fresh || !current || scrolling { confirm_ui.disable(); }
    let confirm_enabled = readable;
    let confirm_idle = if matches!(probe, Some(Ok(_))) {
        zoo::ZooButtonState::PrimaryBlue
    } else {
        zoo::ZooButtonState::Idle
    };
    let confirm_hit = confirm_visible.then(|| zoo::zoo_focus_button(
        &confirm_ui,
        &mut bp.focus,
        confirm_id,
        confirm_rect,
        card,
        Some(icons::DRIVES),
        confirm_label,
        confirm_idle,
        false,
        confirm_enabled,
        s,
    ));
    if !current || ui.ctx().will_discard() {
        return D01ReviewAction::Keep;
    }
    let actionable_footer = !fresh && !scrolling && readable
        && confirm_hit.as_ref().and_then(|hit| hit.response.as_ref()).is_some_and(|resp| resp.enabled());
    // A release or A arriving with the first ready paint has not reviewed
    // these bytes. Require a previous real paint of this action.
    let action_presented = observe_presented_space_action(
        &mut r.presented_space_action, confirm_action, visit.frame, confirm_rect, actionable_footer,
    );
    if scrolling || (r.confirming.is_some() && !pair_painted)
        || !confirm_hit.as_ref().is_some_and(|hit| hit.focused && hit.response.is_some()) {
        r.confirming = None;
    }
    let cancel = !fresh && ((!scrolling && chrome.dismissed_outside)
        || cancel_hit.is_some_and(|hit| hit.activated));
    let mut step = review_step(cancel, r.confirming.map(|capacity| capacity.bytes), live_probe);
    if step == ReviewStep::Dispatch && (!pair_painted || !actionable_footer || !action_presented || !ui.is_visible()) {
        r.confirming = None;
        step = ReviewStep::Wait;
    }
    let rejected = review_step_refusal(step);
    if step == ReviewStep::Cancel { return D01ReviewAction::Cancel; }
    if let Some((short, message)) = rejected { return D01ReviewAction::Reject(short, message); }
    if step == ReviewStep::Dispatch { return D01ReviewAction::Dispatch; }
    if matches!(probe, Some(Err(_))) { r.confirming = None; }
    if !fresh && !escaped && !scrolling && action_presented
        && confirm_hit.is_some_and(|hit| hit.response.is_some()
            && fresh_confirmation(hit.activated, bp.focus.moved, visit.frame, r.visit.frame))
        && live_probe.is_some()
    { D01ReviewAction::Recheck } else { D01ReviewAction::Keep }
}

/// Top-level centered `D01` Move Folder confirmation modal for SteamGameMode.
/// Returns `Some(height)` when the modal is active and painted; returns `None`
/// if the review expired or was invalidated so `manage::page` returns to Properties.
pub(super) fn show_modal(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    id: AppId,
) -> Option<f32> {
    if matches!(bp.manage.review.as_ref(), Some(Review::StopReturn(_))) {
        if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            && let Some(Review::StopReturn(review)) = bp.manage.review.take()
        {
            let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
            let visit = stop_visit(bp, f, ui.ctx(), input.as_ref());
            let observed = stoppable_move(bp, ui, f, id).map(|snapshot| &snapshot.ticket);
            let exact = f.app.state.move_status(id).map(|snapshot| &snapshot.ticket);
            let (restore, inspection) = stop_observation_return(&review, visit, ui.ctx().viewport_id(), exact,
                observed, || {
                    if !ui.is_enabled() || !ui.is_visible() || !authenticated_move(f)
                        || !super::super::handoff::focused(ui.ctx()) || bp.menu.is_some()
                        || bp.quick_access.is_some() || bp.game_gear_menu.is_some()
                        || bp.osk_open() || bp.launch_dialog || bp.manage.confirm_uninstall
                    { return None; }
                    super::progress::move_inspection_target(bp, f, id, &review.ticket)
                });
            close_stop_review(bp, &review.ticket, restore);
            if let Some(target) = inspection {
                bp.preferred = Some(target);
                bp.focus.redirect_direction(target);
                bp.focus.take_press();
                bp.focus.pause_frame();
                ui.ctx().request_repaint();
            }
        }
        return None;
    }
    if matches!(bp.manage.review.as_ref(), Some(Review::Stop(_))) {
        if let Some(Review::Stop(review)) = bp.manage.review.take() {
            return Some(show_stop_modal(bp, ui, f, id, review));
        }
    }
    let Some(g) = bp.installation(f.app, id).cloned() else {
        bp.manage.review = None;
        // A closed modal must not replay Confirm onto an install or retry row.
        bp.focus.current = None;
        bp.focus.pause_frame();
        ui.ctx().request_repaint();
        return None;
    };
    if move_admission_block(f, &g, ui.ctx()).is_some() {
        // Stop/StopReturn were handled above; only a new Start review
        // is retired while the original transport admission is uncertain.
        bp.manage.review = None;
        finish_dispatched_move_focus(bp, ui.ctx(), f.is_steam_skin(), id);
        return None;
    }
    let title_active = is_title_active(&f.app.state, id);
    let soundtrack = is_soundtrack_target(&f.app.state, &f.app.local, &g);
    if soundtrack {
        bp.manage.review = None;
        return None;
    }
    let (op_busy, launch_pending) = with_library(f.app, f.actions, |lib, cx| {
        (lib.is_app_busy(cx, id), lib.launch_dialog_pending())
    })
    .unwrap_or_default();
    let busy = op_busy
        || launch_pending
        || f.app.state.download_held(id)
        || f.app.state.restoring.as_ref().is_some_and(|job| job.app_id == id)
        || title_active
        || f.app.exiting
        || f.app.demo
        || super::progress::worker_active(&f.app.state, id);
    let interactable = ui.is_enabled()
        && !bp.manage.confirm_uninstall
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none()
        && !bp.osk_open()
        && !bp.launch_dialog
        && super::super::handoff::focused(ui.ctx());
    let enabled = !busy && interactable && authenticated_move(f);
    if !source_available(&f.app.local.libraries, &g.library) {
        bp.manage.review = None;
        bp.focus.current = None;
        bp.focus.pause_frame();
        ui.ctx().request_repaint();
        return None;
    }
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let visit = Visit {
        account: f.app.state.steam_id,
        login_epoch: f.app.state.launch_epoch,
        page: bp.page_since,
        epoch: bp.page_focus_epoch,
        frame: ui.ctx().cumulative_frame_nr(),
        wake: input.as_ref().map(Input::stamp),
    };
    let source_lib = local::odin_storage::scanned_library(&g.library).ok();
    let next = bp.manage.next_focus.take();
    let had_start = matches!(bp.manage.review.as_ref(), Some(Review::Start(_)));
    let previous = bp.manage.review.as_ref().and_then(Review::as_start)
        .filter(|r| r.matches_origin(visit, &g) && authenticated_move(f))
        .map(|r| (r.origin(), r.selection.clone()));
    let review = bp.manage.review.take().and_then(Review::into_start).map(|r| {
        check_start_move_review(
            &r, &g, visit, (&f.app.local, f.app.local_rev),
            source_lib.as_ref().map(LibraryId::canonical_root),
            (title_active, busy, enabled), Selection::capture,
        ).map(|()| r)
    }).transpose();
    let denial = review.as_ref().err().copied().unwrap_or(MoveReviewDenial::Changed);
    if let Ok(Some(r)) = review {
        render_d01_move_modal(bp, ui, f, &g, r, next, visit, input);
        return Some(f.view.height());
    }
    if had_start {
        bp.manage.next_focus = previous.as_ref().map(|(origin, _)| *origin);
        bp.focus.current = None;
        bp.focus.take_press();
        bp.focus.pause_frame();
        if let Some((origin, selection)) = previous {
            let (short, reason) = denial.labels();
            record_move_failure(ui.ctx(), origin, selection, visit, short, reason.into());
            f.actions.push(extensions::Action::Toast(reason.into()));
        }
        ui.ctx().request_repaint();
    }
    None
}

pub(super) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    g: &model::InstalledGame,
    busy: bool,
    y: &mut f32,
    left: f32,
    width: f32,
) {
    let id = g.app_id;
    let s = f.s;
    let title_active = is_title_active(&f.app.state, id);
    let soundtrack = is_soundtrack_target(&f.app.state, &f.app.local, g);
    if title_active || soundtrack {
        // Refuse uninstalling or moving while the title is running/launching or for audio-only content.
        bp.manage.confirm_uninstall = false;
    }
    if soundtrack {
        bp.manage.review = None;
        return;
    }
    let admission = f.app.client.reviewed_move_admission(&f.app.state, g);
    let color = if f.is_steam_skin() { crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
    if paint_move_admission_note(ui, admission, i18n::language(), color, s, y, left, width) {
        if matches!(bp.manage.review.as_ref(), Some(Review::Start(_))) {
            bp.manage.review = None;
            finish_dispatched_move_focus(bp, ui.ctx(), f.is_steam_skin(), id);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        return; // no new destination hit, review, progress or Stop
    }
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let visit = Visit {
        account: f.app.state.steam_id,
        login_epoch: f.app.state.launch_epoch,
        page: bp.page_since,
        epoch: bp.page_focus_epoch,
        frame: ui.ctx().cumulative_frame_nr(),
        wake: input.as_ref().map(Input::stamp),
    };
    // A game can begin launching or running while the live storage check is pending.
    let busy = busy || title_active || f.app.exiting || f.app.demo
        || super::progress::worker_active(&f.app.state, id);
    let interactable = ui.is_enabled()
        && !bp.manage.confirm_uninstall
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none()
        && !bp.osk_open()
        && !bp.launch_dialog
        && super::super::handoff::focused(ui.ctx());
    let enabled = !busy && interactable && authenticated_move(f);
    if let Some((root, directory)) = observe_move_source(bp, ui.ctx(), f, id, Some(g)) {
        missing_source_row(bp, ui, f, id, &root, &directory, busy, y, left, width);
        return;
    }
    // The picker shows the configured path. The scanner may report the
    // same destination by its canonical root instead. No I/O in this loop.
    let complete = |dest: &Path, root: &Path| {
        let incomplete = &f.app.local.incomplete_scans;
        complete_pair(incomplete, &g.library, dest) && complete_pair(incomplete, &g.library, root)
    };
    let source_lib = local::odin_storage::scanned_library(&g.library).ok();
    let copy = ReviewedCopy::new(g);
    let had_review = bp.manage.review.is_some();
    let commit_focus = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let mut next = if commit_focus { bp.manage.next_focus.take() } else { bp.manage.next_focus };
    let previous = bp.manage.review.as_ref().and_then(Review::as_start)
        .filter(|r| r.matches_origin(visit, g) && authenticated_move(f))
        .map(|r| (r.origin(), r.selection.clone()));
    let review = bp.manage.review.take().and_then(Review::into_start).map(|r| {
        check_start_move_review(
            &r, g, visit, (&f.app.local, f.app.local_rev),
            source_lib.as_ref().map(LibraryId::canonical_root),
            (title_active, busy, enabled), Selection::capture,
        ).map(|()| r)
    }).transpose();
    let denial = review.as_ref().err().copied().unwrap_or(MoveReviewDenial::Changed);
    if let Ok(Some(mut r)) = review {
        if f.is_steam_skin() {
            render_d01_move_modal(bp, ui, f, g, r, next, visit, input);
            return;
        }
        let (c_text, c_dim) = (f.t.text, f.t.text_dim);
        let Some(folder) = g.install_dir.file_name() else {
            return;
        };
        let target = r.destination.join("steamapps/common").join(folder);
        let drive_labels=inventory_move_drive_labels(&f.app.local.libraries,&g.library,
            &[g.library.clone(),r.destination.clone()]);
        for label in [
            t!("Move from {path}", path = format!("{} · {}",drive_labels[0],g.install_dir.display())),
            t!("Move to {path}", path = format!("{} · {}",drive_labels[1],target.display())),
        ] {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                &label,
                w::font(18.0 * s),
                c_text,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        }
        // Read-only on every confirmation (including a same-mount rename);
        // neither a focused action nor proof that cloud sync has completed.
        *y = paint_move_save_protection(ui, left, *y, width, s, c_dim);
        let now = std::time::Instant::now();
        let probe = r.observe_space(now, |delay| ui.ctx().request_repaint_after(delay));
        if let Some(req) = format_shortfall_required_line(probe.as_ref())
            .or_else(|| format_preflight_space_line(g.size_on_disk, r.same_mount))
        {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                &req,
                w::font(18.0 * s),
                c_dim,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        }
        let shader_font = w::font(17.0 * s);
        let reserved = shader_cache_reserved_height(ui.painter(), shader_font.clone(), c_dim, width);
        if let Some(text) = r.observe_shader_cache(g, ui.ctx(), now) {
            let galley = shader_cache_galley(ui.painter(), shader_font, c_dim, width, text);
            let region = Rect::from_min_size(pos2(left, *y), vec2(width.max(1.0), reserved));
            // The legacy review uses a fixed read-only area too. At extreme
            // narrow sizes, omit an unreadable optional estimate rather than
            // change the action target or draw a clipped value.
            if galley.size().y <= reserved + 0.01 {
                ui.painter().with_clip_rect(region).galley(region.min, galley, c_dim);
            }
        }
        *y += reserved + 10.0 * s;
        let row_h = (58.0 * s).max(44.0);
        let row_step = row_h + (8.0 * s).max(6.0);
        let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let live_probe = probe.as_ref();
        let displayed = probe.or_else(|| r.confirming.map(|c| Ok(c.bytes)));
        let probe = displayed.as_ref();
        let expired = r.space.expired();
        let cancel_id = r.button("cancel");
        let confirm_action = r.space.confirmation_action(r.confirming);
        let confirm_id = r.confirm_button(confirm_action);
        if next == Some(cancel_id)
            || !matches!(bp.focus.current, Some(row) if row == cancel_id || row == confirm_id)
        {
            super::enter_move_cancel(bp, cancel_id);
        }
        // One adjacent row below Cancel (or above Confirm) plus breathing room.
        // The shared host scroller clamps this margin on exceptionally short viewports.
        if bp.focus.current == Some(cancel_id) || bp.focus.current == Some(confirm_id) {
            super::record_action_margin(ui.ctx(), id, super::move_review_margin(row_step, s));
        }
        let cancel = super::steam_or_aurora_row(
            bp,
            ui,
            f,
            cancel_id,
            row(*y),
            icons::X,
            t!("Cancel"),
            "",
            false,
            false,
        )
        .activated;
        *y += row_step;
        let status = move_space_status(probe, expired);
        let confirm_rect = row(*y);
        let confirm_hit = super::steam_or_aurora_row(
            bp,
            ui,
            f,
            confirm_id,
            confirm_rect,
            icons::DRIVES,
            if matches!(probe, Some(Err(_))) { t!("Recheck storage") } else { t!("Confirm move") },
            &status,
            true,
            false,
        );
        // Navigating to another action while the probe is pending withdraws
        // the click. Keep the fresh probe as information, never auto-submit it.
        if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() {
            *y += row_step;
            bp.manage.review = Some(Review::Start(r));
            return;
        }
        let action_presented = observe_presented_space_action(
            &mut r.presented_space_action, confirm_action, visit.frame, confirm_rect,
            probe.is_some()
                && ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect()).contains_rect(confirm_rect)
                && confirm_hit.response.as_ref().is_some_and(|resp| resp.enabled()),
        );
        if !confirm_hit.focused || !confirm_hit.response.as_ref().is_some_and(|resp| resp.enabled())
            || !ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect()).contains_rect(confirm_rect) {
            r.confirming = None;
        }
        *y += row_step;
        // Even the first probe can discover a replacement card before the
        // next library scan. Never offer an in-place retry for that identity.
        if r.confirming.is_some() && (!action_presented || !ui.is_visible()) { r.confirming = None; }
        let step = review_step(cancel, r.confirming.map(|capacity| capacity.bytes), live_probe);
        let rejected = review_step_refusal(step);
        if step == ReviewStep::Cancel {
            bp.manage.review = Some(Review::Start(r));
            bp.cancel_move_review();
            ui.ctx().request_repaint();
        } else if let Some((short, message)) = rejected {
            show_move_failure(bp, ui.ctx(), f, &r, visit, short, message);
        } else if step == ReviewStep::Dispatch {
            dispatch_reviewed_move(bp, ui.ctx(), f, g, r, visit, input.as_ref());
        } else {
            // Capacity failures remain visible but withdraw consent.
            if matches!(probe, Some(Err(_))) {
                r.confirming = None;
            }
            // Recheck the live mounts and the exact space the user reviewed.
            // Only a later, still-current UI visit can dispatch the command.
            if action_presented && confirm_hit.response.is_some() && ui.ctx().current_pass_index() == 0
                && fresh_confirmation(confirm_hit.activated, bp.focus.moved, visit.frame, r.visit.frame)
                && live_probe.is_some()
            {
                // A failed initial probe only offers a new check. Even if that
                // succeeds, the newly visible capacity still needs confirmation.
                r.recheck(g, ui.ctx(), [f.app.state.playing, f.app.state.launching]);
            }
            r.visit = visit;
            bp.manage.review = Some(Review::Start(r));
        }
        return;
    }

    if had_review {
        next = previous.as_ref().map(|(origin, _)| *origin);
        bp.focus.take_press();
        bp.focus.pause_frame();
        if let Some((origin, selection)) = previous {
            let (short, reason) = denial.labels();
            record_move_failure(ui.ctx(), origin, selection, visit, short, reason.into());
            f.actions.push(extensions::Action::Toast(reason.into()));
        }
    }
    let mut focused_note: Option<String> = None;
    let scope = TargetScope::new(bp, f, id, &g.library);
    let inventory = f.app.local_rev;
    let scan_key = rescan_key(ui.ctx());
    let last_rescan = ui.ctx().data(|d| d.get_temp::<RescanVisit>(scan_key));
    let scan = picker_scan(last_rescan.as_ref(), &scope, inventory, f.now);
    let targets = move_targets(ui.ctx(), &scope, f, None);
    let current_list = TargetListStamp { inventory, scale_bits: s.to_bits(), displayed: targets.clone(),
        scanned: f.app.local.libraries.iter().cloned().collect() };
    let ready_id = ready_key(ui.ctx());
    let previous_ready = ui.ctx().data(|d| d.get_temp::<std::sync::Arc<TargetReadiness>>(ready_id));
    // Keep retained/missing drive rows truthful, but no old contact or
    // readiness survives a changed visible or actually scanned list.
    let old_ready = readiness_for_list(previous_ready.as_deref(), &current_list);
    let list_changed = previous_ready.is_some() && old_ready.is_none();
    if list_changed {
        bp.focus.take_press();
        bp.focus.pause_frame();
        ui.ctx().request_repaint();
    }
    let failure_key = move_failure_key(ui.ctx());
    let failure = ui.ctx().data(|d| d.get_temp::<MoveFailure>(failure_key))
        .filter(|notice| notice.wake == visit.wake);
    let return_anchor = next.filter(|_| commit_focus).and_then(|_| take_move_return(ui.ctx()));
    let mut returned_to_drive = false;
    let mut ready = Vec::new();
    let mut missing_destination = false;
    if targets.is_empty() {
        let color = if f.is_steam_skin() { crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
        *y = paint::wrapped(ui.painter(), pos2(left, *y),
            t!("No other library drives available. Connect a drive and rescan libraries."),
            w::font(17.0 * s), color, width, usize::MAX).bottom() + 8.0 * s;
    }
    let labels = inventory_move_drive_labels(&f.app.local.libraries,&g.library,&targets);
    let (move_h, move_gap) = move_row_metrics(f.is_steam_skin(), s);
    let row_clip = move_target_clip(ui.clip_rect(), f.view, ui.ctx().content_rect());
    for (index, (dest, caption)) in targets.into_iter().zip(labels).enumerate() {
        let dest_present = f.app.local.libraries.contains(&dest);
        let dest_lib = dest_present
            .then(|| local::odin_storage::scanned_library(&dest).ok())
            .flatten();
        let is_same = same_drive(
            &g.library,
            &dest,
            source_lib.as_ref().map(LibraryId::canonical_root),
            dest_lib.as_ref().map(LibraryId::canonical_root),
        );
        let choice = if is_same {
            Err(StorageError::Occupied)
        } else if dest_present {
            Selection::capture(&g.library, &dest)
        } else {
            Err(StorageError::Unavailable)
        };
        let root = choice.as_ref().map_or(dest.as_path(), Selection::destination);
        // Keep exact configured path rows stable even if an alias changes
        // or disappears. Same-source aliases are explicitly refused.
        let occupied = contains_copy(&f.app.local.installations, id, &dest, root)
            || folder_claimed(&f.app.local.installations, g, &dest, root);
        let scanned = complete(&dest, root);
        let state = evaluate_move_target(
            is_same,
            occupied,
            scanned,
            title_active,
            busy,
            choice.as_ref().map(|_| ()).map_err(|e| *e),
        );
        let origin = move_origin(visit, &copy, &dest);
        let notice = failure.as_ref().filter(|notice| notice.origin == origin);
        let replacement = notice.is_some_and(|notice| {
            choice.as_ref().is_ok_and(|current| current != &notice.selection)
        });
        let status = match (dest_present, state) {
            (false, _) | (_, MoveTargetState::Storage(StorageError::Unavailable)) => {
                missing_destination = true;
                t!("Drive unavailable").to_string()
            }
            (_, MoveTargetState::Storage(StorageError::LibraryChanged)) => {
                missing_destination = true;
                t!("Storage changed").to_string()
            }
            (_, MoveTargetState::Ready) if scan == PickerScan::Requested => t!("Scan requested").to_string(),
            (_, MoveTargetState::Ready) if scan == PickerScan::Unconfirmed => t!("Not confirmed").to_string(),
            (_, MoveTargetState::Ready) if replacement => t!("Storage changed").to_string(),
            (_, MoveTargetState::Ready) if notice.is_some() =>
                notice.map_or_else(|| move_target_status(state), |notice| notice.short.to_string()),
            (_, state) => move_target_status(state),
        };
        let selectable = enabled && scan == PickerScan::Idle && state == MoveTargetState::Ready;
        let continuing = choice.as_ref().ok().filter(|_| selectable).and_then(|selection|
            continuous_target(old_ready.as_deref(), &copy, visit, &dest, selection));
        // Preserve the stable navigation row used by Properties. Pointer
        // consent is independently tracked below against the copy and mount.
        let action_row = Id::unique(("bp-manage-move", id, &dest));
        if next == Some(origin)
            && return_anchor.as_ref().is_some_and(|anchor|
                anchor.matches(origin, visit.wake, inventory, selectable, choice.as_ref().ok()))
        {
            bp.preferred = Some(action_row);
            bp.focus.current = Some(action_row);
            bp.focus.by_pointer = false;
            bp.focus.pause_frame();
            returned_to_drive = true;
        }
        let (mut hit, row_rect, compact) = draw_move_target_row(bp, ui, f, action_row,
            left, *y, width, move_h, row_clip, index + 1, &t!("Move to {path}", path = caption), &status);
        *y = row_rect.bottom() + move_gap;
        if compact {
            let _ = decorate_compact_move_target_row(
                ui, f.is_steam_skin(), f.t.text_dim, s, id, &mut hit, row_rect, &dest,
                &status, selectable, left, width, y,
            );
        }
        if hit.focused {
            focused_note = library_content_note(&f.app.state, &f.app.local.installations, &dest, root);
        }
        if let Some(notice) = notice {
            let reason = if replacement {
                MoveReviewDenial::SelectionChanged.labels().1
            } else { notice.reason.as_str() };
            let color = if f.is_steam_skin() {
                crate::bigpicture::steam_skin::SpPalette::AMBER
            } else { f.t.away };
            // The parent manages the actual vertical scroll. A fixed 3-line
            // ellipsis used to hide the decisive final part of a long error
            // (and sometimes even the free-space amount) from pad users.
            let galley = move_row_galley(ui.painter(), reason, w::font(17.0 * s), width);
            *y = paint::line_galley(ui.painter(), pos2(left, *y), Align2::LEFT_TOP,
                reason, galley, color).bottom() + 8.0 * s;
            if hit.focused {
                super::record_action_margin(ui.ctx(), id, *y - row_rect.bottom());
            }
        }
        // A clipped row can hold controller focus for scroll reveal. It can't
        // open a review until this exact copy/mount has been fully shown.
        let visible = row_rect.is_finite() && row_clip.is_finite() && row_clip.is_positive()
            && move_footer_target_visible(row_rect, row_clip) && hit.response.as_ref().is_some_and(|r|
                r.enabled() && r.rect == row_rect && r.interact_rect == row_rect);
        let input_allowed = !list_changed && !had_review && next.is_none() && bp.manage.review.is_none()
            && scan == PickerScan::Idle && interactable && !ui.ctx().will_discard() && authenticated_move(f);
        let activated = target_interaction(hit.activated, visible, bp.focus.moved,
            ui.ctx().current_pass_index(), input_allowed);
        if !selectable {
            if activated && let Some(message) = move_refusal_toast(state) {
                f.actions.push(extensions::Action::Toast(message));
            }
            continue;
        }

        let Ok(selection) = choice else { continue; };
        let stable = shown_in_previous_frame(old_ready.as_ref().map(|old| old.visit.frame),
            visit.frame, continuing.is_some_and(|old| old.fully_visible && old.rect == row_rect));
        let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        // The widget's stable navigation ID cannot carry a held mouse/finger
        // over a media replacement. Only contact beginning on this scoped,
        // fully shown row can release against the same geometry and selection.
        let can_track_contact = stable && visible && input_allowed && !bp.focus.moved
            && ui.ctx().current_pass_index() == 0;
        let (contact, released) = ui.input(|input| super::super::recording_contact_edges(
            &input.events, row_rect, continuing.and_then(|old| old.contact),
            can_track_contact,
        ));
        if activated && stable && (!clicked || released) {
            ui.ctx().data_mut(|d| { d.remove::<MoveFailure>(failure_key); });
            // Use the full copy budget unless both reviewed steamapps directories
            // share a kernel mount and device (not merely equal mountpoint strings).
            let same_mount = targets_same_mount(source_lib.as_ref(), dest_lib.as_ref());
            let space = probe_space(&selection, &dest, g, same_mount, ui.ctx(), None, [None; 2]);
            // Defer the independent optional scan until the first successful
            // capacity receipt is visible. Recheck never restarts that scan.
            let shader_cache = ShaderProbe::Deferred;
            let review = StartMoveReview {
                space,
                final_receipt: None,
                shader_cache,
                confirming: None,
                presented_space_action: None,
                presented_layout: None,
                visit,
                inventory,
                opened_frame: visit.frame,
                copy: copy.clone(),
                destination: dest,
                selection,
                same_mount,
            };
            let return_key = move_return_key(ui.ctx());
            let anchor = MoveReturn {
                origin: review.origin(),
                selection: review.selection.clone(),
                wake: visit.wake,
                inventory,
            };
            ui.ctx().data_mut(|data| data.insert_temp(return_key, anchor));
            bp.manage.next_focus = Some(review.button("cancel"));
            bp.manage.review = Some(Review::Start(review));
            bp.focus.take_press();
            bp.focus.pause_frame();
            ui.ctx().request_repaint();
            continue;
        }
        if activated {
            ui.ctx().request_repaint();
        }
        ready.push(ReadyTarget { destination: dest, selection, rect: row_rect, fully_visible: visible, contact });
    }
    // Only a completed primary render contributes UI readiness. This is
    // volatile interaction evidence, not an authorization or worker receipt.
    if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
        ui.ctx().data_mut(|d| d.insert_temp(ready_id, std::sync::Arc::new(TargetReadiness {
            copy, visit, list: current_list, ready,
        })));
    }
    if missing_destination {
        let color = if f.is_steam_skin() { crate::bigpicture::steam_skin::SpPalette::AMBER } else { f.t.away };
        *y = paint::wrapped(ui.painter(), pos2(left, *y),
            t!("Reconnect missing or changed drives, then rescan libraries."),
            w::font(17.0 * s), color, width, usize::MAX).bottom() + 8.0 * s;
    }
    if commit_focus && next.is_some() && !returned_to_drive && interactable && authenticated_move(f) {
        // A missing, replaced or no-longer-selectable drive can retain the
        // same display path. Return to the non-mutating rescan row instead.
        let rescan = move_rescan_id(&scope);
        bp.preferred = Some(rescan);
        bp.focus.current = Some(rescan);
        bp.focus.by_pointer = false;
        bp.focus.take_press();
        bp.focus.pause_frame();
    }
    let inhibit_rescan = next.is_some() || had_review || bp.manage.review.is_some();
    draw_move_rescan(bp, ui, f, &scope, busy, inhibit_rescan, y, left, width);
    if let Some(note) = focused_note {
        let c_dim = if f.is_steam_skin() {
            crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12
        } else {
            f.t.text_dim
        };
        *y = paint::wrapped(
            ui.painter(),
            pos2(left, *y),
            &note,
            w::font(17.0 * s),
            c_dim,
            width,
            usize::MAX,
        )
        .bottom()
            + 10.0 * s;
    }
}

#[cfg(test)]
#[test]
fn missing_move_source_is_visible_without_a_game_row_and_cannot_replay_confirm() {
    let old = MoveSourceVisit {
        owner: 3, login_epoch: 4, game: 17, page: 9, root: Path::new("card").into(),
        directory: Path::new("card/steamapps/common/title").into(), missing: false,
    };
    let card = (old.root.as_ref(), old.directory.as_ref());
    let internal = (Path::new("internal"), Path::new("internal/steamapps/common/title"));
    let other_on_card = (card.0, Path::new("card/steamapps/common/other"));
    let mounted = |p: &Path| p == internal.0;
    let exact = |root: &Path, dir: &Path| (root, dir) == card;
    assert_eq!(missing_origin(None, 3, 4, 17, 9, Some(card), mounted, exact), Some(card));
    assert_eq!(missing_origin(Some(&old), 3, 4, 17, 9, None, mounted, exact), Some(card));
    assert_eq!(missing_origin(Some(&old), 3, 4, 17, 9, Some(internal), mounted, exact), Some(card));
    assert_eq!(missing_origin(Some(&old), 3, 4, 17, 9, Some(card), |_| true, exact), None);
    let missing = MoveSourceVisit { missing: true, ..old.clone() };
    assert_eq!(missing_origin(Some(&missing), 3, 4, 17, 9, None, |_| true, exact), Some(card));
    assert_eq!(missing_origin(Some(&missing), 3, 4, 17, 9, Some(internal), |_| true, exact), Some(card));
    assert_eq!(missing_origin(Some(&missing), 3, 4, 17, 9, Some(other_on_card), |_| true, exact), Some(card));
    assert_eq!(missing_origin(Some(&missing), 3, 4, 17, 9, Some(card), |_| true, |_, _| false), Some(card));
    assert_eq!(missing_origin(Some(&missing), 3, 4, 17, 9, Some(card), |_| true, exact), None);
    for (owner, login_epoch, game, page) in [(4,4,17,9),(3,5,17,9),(3,0,17,9),
        (3,4,12,9),(3,4,17,10)] {
        assert_eq!(missing_origin(Some(&old), owner, login_epoch, game, page, None, mounted, exact), None);
    }
    // A fresh same-account login with a different selected installation
    // must not inherit the old removable-drive warning or Back anchor.
    assert_eq!(missing_origin(Some(&missing), 3,5,17,9,Some(internal),mounted,exact),None);
    let scope=TargetScope{owner:3,login_epoch:4,game:17,page:9,source:card.0.into()};
    let relogin=TargetScope{login_epoch:5,..scope.clone()};
    let reentry=TargetScope{page:10,..scope.clone()};
    assert_ne!(move_rescan_id(&scope),move_rescan_id(&relogin));
    assert_ne!(move_rescan_id(&scope),move_rescan_id(&reentry));
    assert!(rescan_requested(true, false, true).is_none());
    assert!(rescan_requested(true, true, false).is_none());
    assert!(rescan_requested(false, true, true).is_none());
    assert!(matches!(rescan_requested(true, true, true), Some(extensions::Action::ReloadLocal)));
}

#[cfg(test)]
fn w39_example_visit() -> Visit {
    Visit { account: 17, login_epoch: 4, page: 136.0, epoch: 11, frame: 9, wake: None }
}

#[cfg(test)]
fn w39_example_copy() -> ReviewedCopy {
    ReviewedCopy { app: 91, source: "internal".into(), folder: "internal/Library/Title".into(),
        updated: Some(12), bytes: 30, state: model::InstallState::Installed }
}

#[cfg(test)]
#[test]
fn w39_move_return_does_not_follow_target_copy_or_visit() {
    let copy = w39_example_copy();
    let visit = w39_example_visit();
    let card = Path::new("card");
    let origin = move_origin(visit, &copy, card);
    assert_eq!(origin, move_origin(Visit { frame: 10, ..visit }, &copy, card));
    assert_ne!(origin, move_origin(visit, &copy, Path::new("other/card")));
    assert_ne!(origin, move_origin(Visit { page: 137.0, ..visit }, &copy, card));
    assert_ne!(origin, move_origin(Visit { login_epoch: 5, ..visit }, &copy, card));
    let alternate = ReviewedCopy { folder: "internal/Other/Title".into(), ..copy.clone() };
    assert_ne!(origin, move_origin(visit, &alternate, card));
    let refreshed = ReviewedCopy { updated: Some(13), ..copy.clone() };
    assert_ne!(origin, move_origin(visit, &refreshed, card));
}

#[cfg(test)]
#[test]
fn w47_move_return_refuses_same_path_on_a_replacement_mount() {
    fn volume(path: &str, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": path, "canonical": path, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": path,
            "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    }

    let select = |mount| Selection::selected(
        volume("/fixture/source", 10), volume("/fixture/same-name", mount),
    ).unwrap();
    let visit = w39_example_visit();
    let copy = w39_example_copy();
    let path = Path::new("/fixture/same-name");
    let origin = move_origin(visit, &copy, path);
    let (input, transition) = Input::test_pair();
    let wake = Some(input.stamp());
    let return_anchor = MoveReturn { origin, selection: select(20), wake, inventory: 27 };
    assert!(return_anchor.matches(origin, wake, 27, true, Some(&select(20))));
    assert!(!return_anchor.matches(origin, wake, 28, true, Some(&select(20))));
    assert!(!return_anchor.matches(origin, wake, 27, true, Some(&select(21))));
    assert!(!return_anchor.matches(origin, wake, 27, true, None));
    assert!(!return_anchor.matches(origin, wake, 27, false, Some(&select(20))));
    let other_visit = move_origin(Visit { epoch: visit.epoch + 1, ..visit }, &copy, path);
    assert!(!return_anchor.matches(other_visit, wake, 27, true, Some(&select(20))));

    transition(crate::odin_resume::Action::PrepareForSleep);
    transition(crate::odin_resume::Action::Resume);
    assert!(!return_anchor.matches(origin, Some(input.stamp()), 27, true, Some(&select(20))));

    let ctx = egui::Context::default();
    let key = move_return_key(&ctx);
    ctx.data_mut(|data| data.insert_temp(key, return_anchor));
    assert!(take_move_return(&ctx).expect("first Back receipt")
        .matches(origin, wake, 27, true, Some(&select(20))));
    assert!(take_move_return(&ctx).is_none(), "Back receipt is consumed once");

    // The confirmation path, not just its Back focus, must expire on a new
    // published inventory even if mount, game, capacity and paths are equal.
    let game = model::InstalledGame {
        app_id: visit.account as AppId, name: "Fixture".into(), library: "/fixture/source".into(),
        install_dir: "/fixture/source/steamapps/common/Fixture".into(), size_on_disk: 11,
        last_updated: Some(4), last_update_bytes: None, last_played: None,
        playtime_minutes: None, state: model::InstallState::Installed,
    };
    let now = std::time::Instant::now();
    let capacity = ReviewedSpace { bytes: 8_192, valid_until: now + std::time::Duration::from_secs(20) };
    let review = StartMoveReview { visit, inventory: 27, opened_frame: visit.frame,
        copy: ReviewedCopy::new(&game), destination: path.to_owned(), selection: select(20),
        same_mount: false, space: SpaceProbe::Ready(Ok(capacity)),
        shader_cache: ShaderProbe::default(), final_receipt: None, confirming: Some(capacity), presented_space_action: None, presented_layout: None };
    let painted = Visit { frame: visit.frame + 1, ..visit };
    assert!(review.consent_current(now));
    assert!(review.follows_inventory(painted, &game, 27));
    assert!(!review.follows_inventory(painted, &game, 28));
    let replacement = model::InstalledGame { library: "/fixture/new-source".into(), ..game };
    assert!(!review.follows_inventory(painted, &replacement, 27));
    assert_eq!(review_step(true, Some(capacity.bytes), Some(&Ok(capacity.bytes))), ReviewStep::Cancel);
}

#[cfg(test)]
#[test]
fn w39_final_capacity_requires_exact_displayed_consent_even_with_room_to_move() {
    assert!(final_capacity_matches(Some(10_000), 10_000));
    assert!(!final_capacity_matches(Some(10_000), 10_001));
    assert!(!final_capacity_matches(Some(10_000), 9_999));
    assert!(!final_capacity_matches(None, 10_000));
    assert!(!final_capacity_matches(Some(0), 0));
    // B owns the result before any synchronous submission guard is called.
    assert_eq!(review_step(true, Some(10_000), Some(&Ok(10_000))), ReviewStep::Cancel);
}

#[cfg(test)]
fn fixture_target_scope() -> TargetScope {
    TargetScope { owner: 17, login_epoch: 4, game: 91, page: 11, source: PathBuf::from("internal") }
}

#[cfg(test)]
#[test]
fn ui_w09_move_missing_unselected_and_configured_paths_remain_stable() {
    let p = |name: &str| PathBuf::from(name);
    let first = merge_targets(&[], &[p("internal"), p("offline"), p("card")],
        &[p("internal"), p("card")], Path::new("internal"), None);
    assert_eq!(first, [p("offline"), p("card")]);
    let after = merge_targets(&first, &[p("internal"), p("new"), p("card")], &[p("internal"), p("new")],
        Path::new("internal"), Some(Path::new("selected")));
    assert_eq!(after, [p("offline"), p("card"), p("new"), p("selected")]);
    assert!(merge_targets(&[], &[], &[p("internal")], Path::new("internal"), None).is_empty());
}

#[cfg(test)]
#[test]
fn w44_move_long_destination_and_reason_measure_without_second_hit() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let p = ui.painter();
        for scale in [1.0, 1.5] {
            let width = 300.0;
            let label = "Move to ExtremelyLongStorageVolumeNameWithoutWhitespace1234567890";
            let status = "Not enough disk space on the destination";
            let font = egui::FontId::proportional(16.0*scale);
            let reason_font = egui::FontId::proportional(15.0*scale);
            let label_w = p.layout_no_wrap(label.into(),font.clone(),egui::Color32::WHITE).size().x;
            let status_w = p.layout_no_wrap(status.into(),reason_font.clone(),egui::Color32::WHITE).size().x;
            assert!(move_row_needs_stack(width,scale,label_w,status_w));
            assert!(!move_row_needs_stack(800.0,scale,90.0,80.0));
            let text_width = width - (2.0*super::super::steam_ui::modals::zoo::CONTEXT_MENU_PAD_CSS+28.0)*scale;
            let title = move_row_galley(p,label,font,text_width);
            let reason = move_row_galley(p,status,reason_font,text_width);
            assert!(title.rows.len() > 1);
            assert!(title.size().x <= text_width+1.0 && reason.size().x <= text_width+1.0);
            let content_h = title.size().y + 4.0*scale + reason.size().y + 16.0*scale;
            let min_h = move_row_metrics(true,scale).0;
            assert!(content_h > min_h);
        }
    });
    textures.finish(&mut out);
}
#[cfg(test)]
#[test]
fn w52_move_target_150_percent_long_duplicate_caption_can_reveal_one_row() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let scale = 1.5;
        // Both available and unavailable-source rows use the intersection of
        // the parent UI clip, actual view and content bounds.
        let clip = move_target_clip(
            Rect::from_min_max(pos2(5.0, 10.0), pos2(195.0, 200.0)),
            Rect::from_min_max(pos2(15.0, 20.0), pos2(210.0, 158.0)),
            Rect::from_min_max(pos2(0.0, 30.0), pos2(220.0, 190.0)),
        );
        assert_eq!(clip, Rect::from_min_size(pos2(15.0, 30.0), vec2(180.0, 128.0)));
        let min_h = move_row_metrics(true, scale).0;
        let limit = move_target_height_limit(clip, min_h, scale);
        let full = format!("Common volume prefix {}", "nested-library-directory".repeat(20));
        let font = egui::FontId::proportional(24.0);
        let natural = move_row_galley(ui.painter(), &full, font.clone(), 115.0);
        assert!(natural.size().y > clip.height());
        assert!(min_h <= limit && limit < clip.height());
        for n in [1, 2] {
            let caption = compact_move_target_caption(n, &full);
            assert!(caption.starts_with(&format!("#{n} · ")));
            assert!(caption.ends_with(&full));
            let compact = compact_move_target_galley(ui.painter(), &caption, font.clone(), 115.0);
            assert_eq!(compact.rows.len(), 1);
            assert!(compact.elided && compact.size().y < min_h);
        }
        let visible = Rect::from_min_size(clip.min, vec2(clip.width(), min_h));
        assert!(move_footer_target_visible(visible, clip));
        assert!(!move_footer_target_visible(visible.translate(vec2(0.0, 80.0)), clip));
        assert_eq!(move_target_height_limit(Rect::NOTHING, min_h, scale), 0.0);
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w52_move_compact_reason_and_second_library_touch_keep_exact_return() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let scale = 1.5;
        let clip = Rect::from_min_size(pos2(15.0, 30.0), vec2(280.0, 180.0));
        let base = move_row_metrics(true, scale).0;
        let limit = move_target_height_limit(clip, base, scale);
        let font = w::font(16.0 * scale);
        let label = "Repeated long synthetic volume and nested folder ".repeat(20);
        let title = compact_move_target_galley(ui.painter(),
            &compact_move_target_caption(2, &label), font.clone(), 170.0);
        let reason = compact_move_target_galley(ui.painter(), t!("Drive unavailable"),
            font, 170.0);
        let gap = 4.0 * scale;
        let pad = 8.0 * scale;
        let min_content = title.size().y + gap + reason.size().y;
        let height = compact_move_target_height(base, limit, title.size().y, reason.size().y, gap, pad);
        assert!(height >= base && height <= limit && height >= min_content);
        // A larger font or long fallback reason needs a taller compact row;
        // the available clip can fit it without making the target unrevealable.
        let tall = compact_move_target_height(60.0, 140.0, 40.0, 35.0, 6.0, 12.0);
        assert_eq!(tall, 105.0);
        assert_eq!(compact_move_target_height(60.0, 70.0, 40.0, 35.0, 6.0, 12.0), 70.0);
        assert!(compact_move_reason_fits(140.0, 40.0, 35.0, 6.0));
        assert!(!compact_move_reason_fits(70.0, 40.0, 35.0, 6.0));
        let wrapped_failure = move_row_galley(ui.painter(),
            "Original game library unavailable; reconnect and rescan", w::font(15.0 * scale), 170.0);
        assert!(wrapped_failure.rows.len() > 1 && !wrapped_failure.elided);
        let needed = title.size().y + gap + wrapped_failure.size().y;
        assert!(compact_move_reason_fits(needed + 1.0, title.size().y, wrapped_failure.size().y, gap));
        assert!(!compact_move_reason_fits(needed - 1.0, title.size().y, wrapped_failure.size().y, gap));

        // Synthetic physical volume identities and a second destination
        // fully shown after the first row scrolls away. No filesystem access.
        let volume = |path: &str, mount: u64| -> LibraryId {
            serde_json::from_value(serde_json::json!({
                "root": path, "canonical": path, "boot": "fixture-boot",
                "mount": mount, "unique_mount": mount, "mount_point": path,
                "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
            })).unwrap()
        };
        let first = PathBuf::from("/fixture/long-prefix-a");
        let second = PathBuf::from("/fixture/long-prefix-b");
        let select = |mount| Selection::selected(
            volume("/fixture/source", 10), volume("/fixture/long-prefix-b", mount),
        ).unwrap();
        let chosen = select(21);
        let copy = w39_example_copy();
        let visit = w39_example_visit();
        let next = Visit { frame: visit.frame + 1, ..visit };
        let rect = Rect::from_min_size(clip.min, vec2(clip.width(), height));
        assert!(move_footer_target_visible(rect, clip));
        let touch = |phase| egui::Event::Touch { device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(2), phase, pos: rect.center(), force: None };
        let (down, released) = super::super::recording_contact_edges(
            &[touch(egui::TouchPhase::Start)], rect, None, true);
        assert!(down.is_some() && !released);
        let list = TargetListStamp { inventory: 27, scale_bits: scale.to_bits(),
            displayed: vec![first.clone(), second.clone()], scanned: vec![first.clone(), second.clone()] };
        let old = TargetReadiness { copy: copy.clone(), visit, list: list.clone(), ready: vec![
            ReadyTarget { destination: second.clone(), selection: chosen.clone(), rect,
                fully_visible: true, contact: down }
        ]};
        let prior = continuous_target(readiness_for_list(Some(&old), &list), &copy, next, &second, &chosen);
        let release = |prior: Option<&ReadyTarget<Selection>>| super::super::recording_contact_edges(
            &[touch(egui::TouchPhase::End)], rect, prior.and_then(|row| row.contact), prior.is_some()).1;
        assert!(release(prior));
        assert!(!release(continuous_target(Some(&old), &copy, next, &first, &chosen)));
        assert!(!release(continuous_target(Some(&old), &copy, next, &second, &select(22))));
        let origin = move_origin(visit, &copy, &second);
        let anchor = MoveReturn { origin, selection: chosen.clone(), wake: visit.wake, inventory: 27 };
        let key = move_return_key(&ctx);
        ctx.data_mut(|d| d.insert_temp(key, anchor));
        let returned = take_move_return(&ctx).unwrap();
        assert!(returned.matches(origin, visit.wake, 27, true, Some(&chosen)));
        assert!(!returned.matches(move_origin(visit, &copy, &first), visit.wake, 27, true, Some(&chosen)));
        assert!(!returned.matches(origin, visit.wake, 27, true, Some(&select(22))));
        // A scan that reorders identical-prefix rows changes the published
        // list and inventory. Neither the old contact nor B may target the
        // ordinal now occupying that location; the caller's rescan fallback
        // receives the return instead. A newly reviewed exact row may proceed.
        let reordered = TargetListStamp { inventory: 28, scale_bits: scale.to_bits(),
            displayed: vec![second.clone(), first.clone()], scanned: vec![second.clone(), first.clone()] };
        assert!(readiness_for_list(Some(&old), &reordered).is_none());
        assert!(!release(continuous_target(readiness_for_list(Some(&old), &reordered), &copy, next, &second, &chosen)));
        assert!(!returned.matches(origin, visit.wake, 28, true, Some(&chosen)));
        assert!(!returned.matches(origin, visit.wake, 27, false, Some(&chosen)));
        let insufficient = Err(StorageError::Insufficient { required: 64, available: 12 });
        assert!(move_space_action_readable(Some(&insufficient), false), "error action is recheck only");
        assert!(!move_space_action_readable(Some(&Ok(64)), false));
        assert!(move_space_action_readable(Some(&Ok(64)), true));
        assert!(!move_space_action_readable(None, true));
        assert!(take_move_return(&ctx).is_none());
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w52_move_capacity_pair_is_pinned_at_150_percent_and_needs_actual_paint() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let scale = 1.5;
        let view = Rect::from_min_size(ui.clip_rect().min + vec2(10.0, 10.0), vec2(322.0, 310.0));
        let wanted = [126.0, 185.0];
        let (_, measure, _) = move_confirm_modal_layout(view, scale, wanted, 420.0);
        let rows = [
            move_review_row(ui, measure.width(), "Space required: 16.2 GiB".into(),
                egui::FontId::proportional(26.0), egui::Color32::WHITE),
            move_review_row(ui, measure.width(), "58.9 GiB free".into(),
                egui::FontId::proportional(26.0), egui::Color32::WHITE),
        ];
        let gap = 8.0 * scale;
        let h = move_review_rows_height(&rows, gap);
        let (card, body, [cancel, confirm]) =
            move_confirm_modal_layout_prioritized(view, scale, wanted, 420.0, h + 1.0);
        assert!(move_footer_target_visible(cancel, card));
        assert!(move_footer_target_visible(confirm, card));
        assert!(body.height() >= h);
        assert!(paint_move_review_priority(ui, body, &rows, gap));
        let truncated = Rect::from_min_size(body.min, vec2(body.width(), h - 2.0));
        assert!(!paint_move_review_priority(ui, truncated, &rows, gap));
        assert!(!paint_move_review_priority(ui, Rect::NOTHING, &rows, gap));
        let short = Rect::from_min_size(view.min, vec2(view.width(), 126.0));
        let (card, _, [cancel, confirm]) =
            move_confirm_modal_layout_prioritized(short, scale, wanted, 420.0, h + 1.0);
        assert!(move_footer_target_visible(cancel, card));
        assert!(!move_footer_target_visible(confirm, card));
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w52_move_capacity_swap_scroll_and_resize_retire_consent_but_not_recheck_or_cancel() {
    let now = std::time::Instant::now();
    let first = SpaceAction::Confirm(ReviewedSpace { bytes: 8192, valid_until: now });
    let new = SpaceAction::Confirm(ReviewedSpace { bytes: 9216, valid_until: now });
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(322.0, 310.0));
    let rect = Rect::from_min_size(pos2(10.0, 230.0), vec2(136.0, 56.0));
    let id = Id::new("w52 review");
    assert_ne!(id.with(MoveReviewLayout::new(view, 1.0)), id.with(MoveReviewLayout::new(view, 1.5)));
    assert_ne!(MoveReviewLayout::new(view, 1.5), MoveReviewLayout::new(view.translate(vec2(1.0, 0.0)), 1.5));
    let ok = Ok(9216);
    let err = Err(StorageError::SpaceUnknown);
    assert!(format_preflight_space_line(0, false).is_none());
    let budget = move_review_required_line(0, false).expect("the existing minimum still has a visible readout");
    assert!(budget.contains('≥') && budget.contains(t!("Unknown")));
    assert!(move_review_required_line(u64::MAX, false).is_none());
    assert!(!move_space_action_readable(Some(&ok), false));
    assert!(move_space_action_readable(Some(&ok), true));
    assert!(move_space_action_readable(Some(&err), false));
    assert!(!move_space_action_readable(None, true));
    let mut seen = None;
    assert!(!observe_presented_space_action(&mut seen, first, 10, rect, true));
    assert!(!observe_presented_space_action(&mut seen, new, 11, rect, true));
    assert!(observe_presented_space_action(&mut seen, new, 12, rect, true));
    assert!(fresh_confirmation(true, false, 12, 11)); // continued view, a new A press
    assert!(!observe_presented_space_action(&mut seen, new, 13, rect, false)); // scroll
    assert!(!observe_presented_space_action(&mut seen, new, 14, rect, true));
    assert!(observe_presented_space_action(&mut seen, new, 15, rect, true));
    assert_eq!(review_step(false, Some(9216), Some(&ok)), ReviewStep::Dispatch);
    assert_eq!(review_step(true, Some(9216), Some(&ok)), ReviewStep::Cancel);
    assert_eq!(review_step(false, Some(8192), Some(&ok)), ReviewStep::CapacityChanged);
}

#[cfg(test)]
#[test]
fn ui_w09_move_reconnected_target_requires_current_readiness_and_new_press() {
    let card = Path::new("card");
    let copy = w39_example_copy();
    let before = w39_example_visit();
    let after = Visit { frame: 10, ..before };
    let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(120.0, 45.0));
    let pointer = |pressed| egui::Event::PointerButton {
        pos: rect.center(), button: egui::PointerButton::Primary, pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let (down, _) = super::super::recording_contact_edges(&[pointer(true)], rect, None, true);
    assert!(down.is_some());
    let list = TargetListStamp { inventory: 5, scale_bits: 1.0f32.to_bits(), displayed: vec![card.to_owned()], scanned: vec![card.to_owned()] };
    let old = TargetReadiness { copy: copy.clone(), visit: before, list: list.clone(), ready: vec![
        ReadyTarget { destination: card.to_owned(), selection: 41u8, rect, fully_visible: true, contact: down },
    ] };
    let same = continuous_target(readiness_for_list(Some(&old), &list), &copy, after, card, &41);
    assert!(same.is_some());
    let missing = TargetListStamp { scanned: vec![], ..list.clone() };
    assert!(continuous_target(readiness_for_list(Some(&old), &missing), &copy, after, card, &41).is_none());
    let added = TargetListStamp { displayed: vec![card.to_owned(), PathBuf::from("new")], ..list.clone() };
    assert!(continuous_target(readiness_for_list(Some(&old), &added), &copy, after, card, &41).is_none());
    let reordered = TargetListStamp { displayed: vec![PathBuf::from("new"), card.to_owned()], ..added.clone() };
    let with_added = TargetReadiness { copy: copy.clone(), visit: before, list: added, ready: vec![
        ReadyTarget { destination: card.to_owned(), selection: 41u8, rect, fully_visible: true, contact: down },
    ] };
    assert!(readiness_for_list(Some(&with_added), &reordered).is_none());
    let release = |prior: Option<&ReadyTarget<u8>>| super::super::recording_contact_edges(
        &[pointer(false)], rect, prior.and_then(|target| target.contact), prior.is_some()
    ).1;
    assert!(release(same));
    let scaled = TargetListStamp { scale_bits: 1.5f32.to_bits(), ..list.clone() };
    assert!(!release(continuous_target(readiness_for_list(Some(&old), &scaled),
        &copy, after, card, &41)));
    let republished = TargetListStamp { inventory: 6, ..list };
    assert!(!release(continuous_target(readiness_for_list(Some(&old), &republished),
        &copy, after, card, &41)));
    assert!(!release(continuous_target(Some(&old), &copy, after, card, &42)));
    assert!(shown_in_previous_frame(Some(before.frame), after.frame, true));
    assert!(!shown_in_previous_frame(Some(before.frame), before.frame, true));
    assert!(!shown_in_previous_frame(Some(before.frame), after.frame, false));
    assert!(continuous_target(None, &copy, after, card, &41).is_none());
    assert!(continuous_target(Some(&old), &copy, after, Path::new("other target"), &41).is_none());
    // Same displayed target path, different target or source mount snapshot.
    assert!(continuous_target(Some(&old), &copy, after, card, &42).is_none());
    assert!(continuous_target(Some(&old), &copy, Visit { frame: 11, ..after }, card, &41).is_none());
    assert!(continuous_target(Some(&old), &copy, Visit { account: 18, ..after }, card, &41).is_none());
    assert!(continuous_target(Some(&old), &copy, Visit { login_epoch: 5, ..after }, card, &41).is_none());
    assert!(continuous_target(Some(&old), &copy, Visit { epoch: 12, ..after }, card, &41).is_none());
    assert!(target_interaction(true, true, false, 0, true));
    for bad in [(false, true, false, 0, true), (true, false, false, 0, true),
        (true, true, true, 0, true), (true, true, false, 1, true), (true, true, false, 0, false)] {
        assert!(!target_interaction(bad.0, bad.1, bad.2, bad.3, bad.4));
    }
}

#[cfg(test)]
#[test]
fn ui_w09_move_rescan_not_first_frame_duplicate_or_wrong_visit() {
    let scope = fixture_target_scope();
    let v = RescanVisit { scope: scope.clone(), inventory: 4, frame: 20, first: 20,
        requested_at: None, rect: None, contact: None };
    assert!(!rescan_fresh(Some(&v), &scope, 4, 20, 60.0));
    assert!(rescan_fresh(Some(&v), &scope, 4, 21, 60.0));
    assert!(!rescan_fresh(Some(&v), &scope, 4, 22, 60.0));
    assert!(!rescan_fresh(Some(&v), &TargetScope { page: 12, ..scope.clone() }, 4, 21, 60.0));
    let requested = RescanVisit { requested_at: Some(60.0), frame: 21, ..v };
    assert!(!rescan_fresh(Some(&requested), &scope, 4, 22, 60.2));
    assert!(!rescan_fresh(Some(&requested), &scope, 4, 22, 61.0));
    assert_eq!(picker_scan(Some(&requested), &scope, 4, 61.0), PickerScan::Requested);
    assert_eq!(picker_scan(Some(&requested), &scope, 4, 75.0), PickerScan::Unconfirmed);
    assert!(rescan_fresh(Some(&requested), &scope, 4, 22, 75.0)); // only a new explicit rescan
    assert_eq!(picker_scan(Some(&requested), &scope, 5, 61.0), PickerScan::Idle);
    assert!(!rescan_fresh(Some(&requested), &scope, 5, 22, 61.0)); // publication retires earlier gesture
}

#[cfg(test)]
#[test]
fn every_move_review_explains_save_protection_independently_of_capacity_probe() {
    assert!(format_preflight_space_line(0, true).is_some());
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 480.0))), ..Default::default()
    }, |ui| {
        let next = paint_move_save_protection(ui, 16.0, 20.0, 360.0, 1.0, egui::Color32::WHITE);
        assert!(next > 30.0, "note must reserve space above the confirmation buttons");
    });
    textures.finish(&mut out);
    let painted = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text)
        if text.galley.job.text == move_save_protection_note()));
    assert!(painted);
}

#[cfg(test)]
#[test]
fn review_expires_across_gaps_navigation_and_wake() {
    let (input, change) = Input::test_pair();
    let old = Visit {
        account: 17,
        login_epoch: 4,
        page: 1.0,
        epoch: 7,
        frame: 5,
        wake: Some(input.stamp()),
    };
    assert!(Visit { frame: 6, ..old }.follows(old));
    assert!(!Visit { frame: 7, ..old }.follows(old));
    assert!(!Visit { account: 19, ..old }.follows(old));
    assert!(!Visit { login_epoch: 5, ..old }.follows(old));
    let no_login = Visit { login_epoch: 0, ..old };
    assert!(!no_login.follows(no_login));
    assert!(!Visit { page: 2.0, ..old }.follows(old));
    assert!(!Visit { epoch: 8, ..old }.follows(old));
    change(crate::odin_resume::Action::PrepareForSleep);
    assert!(
        !Visit {
            wake: Some(input.stamp()),
            ..old
        }
        .follows(old)
    );
}

#[cfg(test)]
#[test]
fn w34_move_enqueue_distinguishes_closed_transport_from_expired_press() {
    use crate::odin_resume::Action;
    use MoveEnqueueError::{InputChanged, TransportUnavailable};

    let (input, invalidate) = Input::test_pair();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let stamp = input.stamp();

    assert_eq!(enqueue_confirmed_move(Some(&input), Some(stamp), || tx.send(()).is_ok()), Ok(()));
    rx.try_recv().expect("exactly one enqueue for a fresh press");
    assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    rx.close();
    assert_eq!(enqueue_confirmed_move(Some(&input), Some(stamp), || tx.send(()).is_ok()),
        Err(TransportUnavailable));
    assert_eq!(enqueue_confirmed_move(None, None, || tx.send(()).is_ok()), Err(TransportUnavailable));

    invalidate(Action::PrepareForSleep);
    let no_enqueue = || panic!("a stale, sleeping, or mismatched press must not call the transport");
    assert_eq!(enqueue_confirmed_move(Some(&input), Some(stamp), no_enqueue), Err(InputChanged));
    assert_eq!(enqueue_confirmed_move(Some(&input), Some(input.stamp()), no_enqueue), Err(InputChanged));
    invalidate(Action::Resume);
    assert_eq!(enqueue_confirmed_move(Some(&input), Some(stamp), no_enqueue), Err(InputChanged));
    assert_eq!(enqueue_confirmed_move(Some(&input), None, no_enqueue), Err(InputChanged));
    assert_eq!(enqueue_confirmed_move(None, Some(stamp), no_enqueue), Err(InputChanged));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    assert_eq!(enqueue_confirmed_move(Some(&input), Some(input.stamp()), || tx.send(()).is_ok()), Ok(()));
    rx.try_recv().expect("exactly one enqueue for a fresh press");
    assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    assert_eq!(enqueue_confirmed_move(None, None, || tx.send(()).is_ok()), Ok(()));
    rx.try_recv().expect("exactly one enqueue without a resume monitor");
    assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
}

#[cfg(test)]
#[test]
fn move_confirmation_requires_fresh_matching_space() {
    assert!(!fresh_confirmation(true, true, 4, 3));
    assert!(!fresh_confirmation(true, false, 3, 3));
    assert!(fresh_confirmation(true, false, 4, 3));
    assert!(still_confirmed(4096, Some(4096)));
    assert!(!still_confirmed(4096, Some(2048)));
    assert!(!still_confirmed(4096, None));
}


#[cfg(test)]
#[test]
fn cancel_with_a_ready_second_probe_does_not_dispatch_or_attempt_ui_rollback() {
    let ready = Ok(10);
    let low = Err(StorageError::Insufficient { required: 11, available: 10 });
    assert_eq!(review_step(true, Some(10), Some(&ready)), ReviewStep::Cancel);
    assert_eq!(review_step(false, None, Some(&ready)), ReviewStep::Wait); // discarded consent
    assert_eq!(review_step(false, Some(10), Some(&low)), ReviewStep::Wait);
    assert_eq!(review_step(false, Some(9), Some(&ready)), ReviewStep::CapacityChanged);
    assert_eq!(review_step(false, Some(10), Some(&ready)), ReviewStep::Dispatch);
    assert_eq!(review_step(false, Some(10), Some(&Err(StorageError::LibraryChanged))),
        ReviewStep::Refuse(StorageError::LibraryChanged));
}

#[cfg(test)]
#[test]
fn m46q_move_final_live_shortfall_replaces_all_prior_confirmation_evidence() {
    let cap = ReviewedSpace {
        bytes: 8_192,
        valid_until: std::time::Instant::now() + SPACE_REVIEW_TTL,
    };
    let final_slot = FinalSlot::default();
    let report = checked_move_space(
        || Ok(cap.bytes), Some((cap, std::sync::Arc::downgrade(&final_slot))), || true,
        || Err(MovePreflightError::InsufficientSpace {
            required_bytes: 9_216, margin_bytes: 512, available_bytes: 4_096,
        }),
    );
    assert_eq!(report, Err(StorageError::Insufficient { required: 9_216, available: 4_096 }));
    assert!(final_slot.get().is_none(), "a known shortfall is not a dispatch mailbox receipt");
    assert_eq!(review_step(false, Some(cap.bytes), Some(&report)), ReviewStep::Wait);
    assert_eq!(review_step(true, Some(cap.bytes), Some(&report)), ReviewStep::Cancel);
    let error = report.unwrap_err();
    let probe = SpaceProbe::Ready(Err(error));
    assert_eq!(probe.confirmation_action(Some(cap)), SpaceAction::Recheck);
    assert!(move_space_action_readable(Some(&report), false));
}

#[cfg(test)]
#[test]
fn m46q_move_shortfall_uses_latest_exact_required_amount() {
    let probe = Err(StorageError::Insufficient { required: 9_216, available: 4_096 });
    let actual = t!("Space required: {size}", size = super::install::capacity_bound(9_216, true));
    assert_eq!(format_shortfall_required_line(Some(&probe)).as_deref(), Some(actual.as_str()));
    assert!(format_shortfall_required_line(None).is_none());
    assert!(format_shortfall_required_line(Some(&Ok(8_192))).is_none());
    assert!(format_shortfall_required_line(Some(&Err(StorageError::SpaceUnknown))).is_none());
}


#[cfg(test)]
#[test]
fn cancelling_after_copy_staging_keeps_source_and_cleans_only_unpublished_output() {
    use local::manage::{MoveStep, Progress, move_game_checked};
    use std::{cell::Cell, fs, sync::atomic::Ordering};

    let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let from = tmp.path().join("internal");
    let to = tmp.path().join("card");
    let game = from.join("steamapps/common/Fixture");
    let target_common = to.join("steamapps/common");
    fs::create_dir_all(&game).unwrap();
    fs::create_dir_all(&target_common).unwrap();
    let manifest = "steamapps/appmanifest_91003.acf";
    let acf = br#""AppState" { "appid" "91003" "name" "Fixture" "installdir" "Fixture" "StateFlags" "4" }"#;
    fs::write(from.join(manifest), acf).unwrap();
    fs::write(game.join("in-game.save"), b"untouched-source").unwrap();
    let other = to.join("steamapps/compatdata/91004/pfx/save");
    fs::create_dir_all(other.parent().unwrap()).unwrap();
    fs::write(&other, b"other-app").unwrap();

    let rows = local::scan_library(&from);
    assert_eq!(rows.len(), 1);
    let progress = Progress::default();
    let copying = Cell::new(false);
    let cancelled_at_staging = Cell::new(false);
    // Force the cross-library copy path even though both scratch libraries
    // are on one disk. Signal cancellation only AFTER this copy was staged.
    let result = move_game_checked(&rows[0], &to, &progress, false, |step| {
        match step {
            MoveStep::Copy(_) => copying.set(true),
            MoveStep::Prepare if copying.get() => {
                assert!(!target_common.join("Fixture").exists());
                let entries: Vec<_> = fs::read_dir(&target_common).unwrap()
                    .map(|entry| entry.unwrap().path()).collect();
                assert_eq!(entries.len(), 1);
                assert_eq!(fs::read(entries[0].join("in-game.save")).unwrap(), b"untouched-source");
                cancelled_at_staging.set(true);
                progress.cancel.store(true, Ordering::Relaxed);
            }
            MoveStep::Copied | MoveStep::Renamed => panic!("cancelled copy must not publish"),
            _ => {}
        }
        Ok(())
    });
    assert!(cancelled_at_staging.get());
    assert_eq!(result.unwrap_err(), "Operation cancelled.");
    assert_eq!(fs::read(game.join("in-game.save")).unwrap(), b"untouched-source");
    assert_eq!(fs::read(from.join(manifest)).unwrap(), acf);
    assert_eq!(fs::read(other).unwrap(), b"other-app");
    assert!(fs::read_dir(target_common).unwrap().next().is_none());
    assert!(!to.join(manifest).exists());
}

#[cfg(test)]
#[test]
fn partial_copy_io_failure_keeps_in_install_saves_and_retires_only_our_staging_in_both_directions() {
    use local::manage::{move_game_checked, MoveStep, Progress};
    use std::{cell::Cell, fs};
    for (source, dest) in [("internal", "card"), ("card", "internal")] {
        let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let from = tmp.path().join(source);
        let to = tmp.path().join(dest);
        let common = to.join("steamapps/common");
        let save_rel = "profiles/first/slot.save";
        let save = from.join("steamapps/common/Fixture").join(save_rel);
        let workshop = from.join("steamapps/workshop/content/91007/mod.bin");
        let neighbour = common.join("Neighbour/slot.save");
        let outside = from.join("steamapps/compatdata/91008/pfx/slot.save");
        for (path, bytes) in [(&save, &b"user-only-save"[..]), (&workshop, b"mod"),
                              (&neighbour, b"neighbour"), (&outside, b"other-prefix")] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let acf = br#""AppState" { "appid" "91007" "name" "Fixture" "installdir" "Fixture" "StateFlags" "4" }"#;
        let manifest = "steamapps/appmanifest_91007.acf";
        fs::write(from.join(manifest), acf).unwrap();
        let game = local::scan_library(&from).pop().unwrap();
        let changed = Cell::new(false);
        let saw_partial = Cell::new(false);
        let result = move_game_checked(&game, &to, &Progress::default(), false, |step| {
            match step {
                MoveStep::Copy(_) => {
                    fs::write(&workshop, b"changed after initial walk").unwrap();
                    changed.set(true);
                }
                MoveStep::Prepare if changed.get() => {
                    // Real install contents copied first; the subsequent Workshop
                    // size check failed. No public installation has been exposed.
                    assert!(!common.join("Fixture").exists());
                    saw_partial.set(fs::read_dir(&common).unwrap().flatten().map(|e| e.path())
                        .any(|p| p != common.join("Neighbour") && fs::read(p.join(save_rel)).ok().as_deref() == Some(b"user-only-save")));
                }
                MoveStep::Copied | MoveStep::Renamed => panic!("partial copy published"),
                _ => {}
            }
            Ok(())
        });
        assert!(result.unwrap_err().contains("size changed"));
        assert!(saw_partial.get());
        assert_eq!(fs::read(save).unwrap(), b"user-only-save");
        assert_eq!(fs::read(from.join(manifest)).unwrap(), acf);
        assert!(!to.join(manifest).exists());
        assert_eq!(fs::read_dir(common).unwrap().count(), 1);
        assert_eq!(fs::read(neighbour).unwrap(), b"neighbour");
        assert_eq!(fs::read(outside).unwrap(), b"other-prefix");
        assert!(!to.join("steamapps/workshop/content/91007").exists());
    }
}

#[cfg(test)]
#[test]
fn protected_prefix_before_move_and_language_manifest_after_publish() {
    use local::manage::{move_game_checked, Progress};
    use local::storage_breakdown::{MovePreflightError, preflight_move_game_at_selection};
    use std::fs;
    let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let from = tmp.path().join("original");
    let to = tmp.path().join("card");
    let game = "steamapps/common/Fixture";
    let manifest = "steamapps/appmanifest_91007.acf";
    let acf = br#""AppState" { "appid" "91007" "name" "Fixture" "installdir" "Fixture" "StateFlags" "4" "UserConfig" { "language" "schinese" } }"#;
    fs::create_dir_all(from.join(game)).unwrap();
    fs::create_dir_all(to.join("steamapps/common")).unwrap();
    fs::write(from.join(game).join("save.bin"), b"original save").unwrap();
    fs::write(from.join(manifest), acf).unwrap();
    let selected = local::scan_library(&from).pop().unwrap();
    let check = || preflight_move_game_at_selection(&selected, &to, &[], Some(1), None);
    for (i, lib) in [&from, &to].into_iter().enumerate() {
        let prefix = lib.join("steamapps/compatdata/91007");
        fs::create_dir_all(&prefix).unwrap();
        fs::write(prefix.join("keeper"), b"keep").unwrap();
        assert_eq!(check().unwrap_err(), MovePreflightError::ProtectedPrefix(lib.clone()));
        assert_eq!(fs::read(from.join(manifest)).unwrap(), acf);
        fs::rename(&prefix, tmp.path().join(format!("protected-{i}"))).unwrap();
    }
    check().unwrap();
    move_game_checked(&selected, &to, &Progress::default(), false, |_| Ok(())).unwrap();
    assert!(!from.join(manifest).exists());
    assert_eq!(fs::read(to.join(manifest)).unwrap(), acf);
    assert_eq!(fs::read(to.join(game).join("save.bin")).unwrap(), b"original save");
    assert_eq!(local::scan_library(&to).pop().unwrap().library, to);
    for i in 0..2 {
        assert_eq!(fs::read(tmp.path().join(format!("protected-{i}/keeper"))).unwrap(), b"keep");
    }
}

#[cfg(test)]
#[test]
fn protected_prefix_refusal_identifies_only_the_selected_library() {
    let source = Path::new("/fixture/internal");
    let dest = Path::new("/fixture/card");
    let msg = |e| move_preflight_message(e, source, dest);
    assert_eq!(msg(MovePreflightError::ProtectedPrefix(source.into())),
        t!("Move stopped. The Proton save path for this game already exists in the original library and may hold local saves."));
    assert_eq!(msg(MovePreflightError::ProtectedPrefix(dest.into())),
        t!("Move stopped. The Proton save path for this game already exists in the destination library and may hold local saves."));
    let unknown = t!("Move stopped. Could not verify this game's Proton save paths. Check both library drives and try again.");
    assert_eq!(msg(MovePreflightError::UnverifiedPrefix(dest.into())), unknown);
    assert_eq!(msg(MovePreflightError::ProtectedPrefix(PathBuf::from("/fixture/other"))), unknown);
}

#[cfg(test)]
#[test]
fn move_probe_keeps_capacity_errors_but_retires_changed_targets() {
    use local::odin_storage::StorageError::*;
    for error in [SpaceUnknown, Full, Insufficient { required: 4, available: 1 }, ReadOnly, PermissionDenied] {
        assert!(retry_probe(error));
    }
    for error in [Unavailable, GameMissing, Occupied, LibraryChanged, IdentityUnknown, UnsafeDirectory] {
        assert!(!retry_probe(error));
    }
}

#[cfg(test)]
#[test]
fn move_probe_deadline_cannot_revive_a_late_confirmation() {
    use local::odin_storage::StorageError::SpaceUnknown;
    let start = std::time::Instant::now();
    let deadline = start + PROBE_TIMEOUT;
    let slot = SpaceSlot::default();
    let mut probe = SpaceProbe::Checking { slot: slot.clone(), deadline };
    let mut wait = None;
    assert_eq!(probe.observe(start, |d| wait = Some(d)), None);
    assert_eq!(wait, Some(PROBE_TIMEOUT));
    slot.set(SpaceSample { result: Ok(4096), checked_at: start }).unwrap();
    let result = probe.observe(deadline, |_| panic!()).unwrap();
    assert_eq!(result, Err(SpaceUnknown));
    assert!(!still_confirmed(4096, result.ok()));
    assert_eq!(probe.observe(deadline, |_| panic!()), Some(Err(SpaceUnknown)));
    let mut fresh = SpaceProbe::Checking { slot, deadline };
    assert_eq!(fresh.observe(start, |d| assert_eq!(d, SPACE_REVIEW_TTL)), Some(Ok(4096)));
    assert_eq!(fresh.observe(deadline, |d| assert_eq!(d, SPACE_REVIEW_TTL - PROBE_TIMEOUT)), Some(Ok(4096)));
    assert_eq!(fresh.observe(start + SPACE_REVIEW_TTL, |_| panic!()), Some(Err(SpaceUnknown)));
    assert!(fresh.expired());
    assert_eq!(fresh.observe(start + SPACE_REVIEW_TTL + PROBE_TIMEOUT, |_| panic!()), Some(Err(SpaceUnknown)));
}

#[cfg(test)]
#[test]
fn w51_reviewed_capacity_expires_even_during_second_check_or_late_paint() {
    let start = std::time::Instant::now();
    let slot = SpaceSlot::default();
    slot.set(SpaceSample { result: Ok(8192), checked_at: start }).unwrap();
    let mut ready = SpaceProbe::Checking { slot, deadline: start + PROBE_TIMEOUT };
    let later = start + std::time::Duration::from_secs(7);
    let mut wake = None;
    assert_eq!(ready.observe(later, |d| wake = Some(d)), Some(Ok(8192)));
    assert_eq!(wake, Some(SPACE_REVIEW_TTL - (later - start)));
    let old = ready.ready_capacity().unwrap();
    assert_eq!(old.valid_until, start + SPACE_REVIEW_TTL);
    let origin = Id::unique("synthetic-review");
    let confirm_id = origin.with(ready.confirmation_action(None));
    assert_eq!(ready.confirmation_action(None), SpaceAction::Confirm(old));
    let second = SpaceSlot::default();
    let mut in_flight = SpaceProbe::Checking { slot: second.clone(),
        deadline: old.valid_until + PROBE_TIMEOUT };
    let mut consent = Some(old);
    expire_reviewed_space(&mut consent, &mut in_flight, old.valid_until);
    assert!(consent.is_none() && in_flight.expired());
    assert_eq!(in_flight.confirmation_action(consent), SpaceAction::ExpiredRecheck);
    assert_ne!(confirm_id, origin.with(in_flight.confirmation_action(consent)));
    second.set(SpaceSample { result: Ok(8192), checked_at: old.valid_until }).unwrap();
    let observed = in_flight.observe(old.valid_until, |_| panic!());
    assert_eq!(observed, Some(Err(StorageError::SpaceUnknown)));
    assert_eq!(review_step(false, consent.map(|c| c.bytes), observed.as_ref()), ReviewStep::Wait);
    assert_eq!(review_step(true, consent.map(|c| c.bytes), observed.as_ref()), ReviewStep::Cancel);
}

#[cfg(test)]
#[test]
fn w52_move_review_recheck_and_new_sample_cannot_reuse_confirmation() {
    let clock = std::time::Instant::now();
    let old = ReviewedSpace { bytes: 8192, valid_until: clock + SPACE_REVIEW_TTL };
    let refreshed = ReviewedSpace { valid_until: old.valid_until + PROBE_TIMEOUT, ..old };
    let checking = SpaceProbe::Checking { slot: SpaceSlot::default(), deadline: clock + PROBE_TIMEOUT };
    let retry = SpaceProbe::Ready(Err(StorageError::SpaceUnknown));
    let ready = SpaceProbe::Ready(Ok(refreshed));
    let recheck = retry.confirmation_action(None);
    let confirm = ready.confirmation_action(None);
    assert_ne!(checking.confirmation_action(None), recheck);
    assert_ne!(confirm, recheck);
    assert_ne!(confirm, SpaceAction::Confirm(old), "the same byte count is a different sample");
    assert_eq!(checking.confirmation_action(Some(old)), SpaceAction::Confirm(old));
    assert_eq!(ready.confirmation_action(Some(old)), SpaceAction::Confirm(old));

    let rect = Rect::from_min_size(pos2(32.0, 40.0), vec2(130.0, 44.0));
    let mut seen = None;
    assert!(!observe_presented_space_action(&mut seen, recheck, 7, rect, true));
    assert!(observe_presented_space_action(&mut seen, recheck, 8, rect, true));
    // Even if the background probe finishes before a Checking paint, a
    // release from Recheck cannot consent here.
    assert!(!observe_presented_space_action(&mut seen, confirm, 9, rect, true));
    assert!(observe_presented_space_action(&mut seen, confirm, 10, rect, true));
    assert!(!observe_presented_space_action(&mut seen, confirm, 11, rect, false));
    assert!(!observe_presented_space_action(&mut seen, confirm, 12, rect, true));
    let moved = rect.translate(vec2(0.0, 1.0));
    assert!(!observe_presented_space_action(&mut seen, confirm, 13, moved, true));
    assert!(!observe_presented_space_action(&mut seen, confirm, 15, moved, true));
    assert!(observe_presented_space_action(&mut seen, confirm, 16, moved, true));
}

#[cfg(test)]
#[test]
fn move_probe_limits_blocked_checks_and_returns_capacity() {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocked = ProbePermit::acquire(&COUNT).unwrap();
    let _retry = ProbePermit::acquire(&COUNT).unwrap();
    assert!(ProbePermit::acquire(&COUNT).is_none());
    drop(blocked);
    assert!(ProbePermit::acquire(&COUNT).is_some());
}

#[cfg(test)]
#[test]
fn w52_move_optional_shader_is_independent_and_never_renews_confirmation() {
    let start = std::time::Instant::now();
    let sec = std::time::Duration::from_secs;
    let shader_slot = ShaderSlot::default();
    let mut shader = ShaderProbe::Checking { slot: shader_slot.clone(), deadline: start + SHADER_PROBE_TIMEOUT };
    let first = SpaceSlot::default();
    let mut space = SpaceProbe::Checking { slot: first.clone(), deadline: start + PROBE_TIMEOUT };
    assert_eq!(shader.observe(start, |d| assert_eq!(d, SHADER_PROBE_TIMEOUT)), None);
    first.set(SpaceSample { result: Ok(8192), checked_at: start + sec(1) }).unwrap();
    assert_eq!(space.observe(start + sec(1), |_| {}), Some(Ok(8192)));
    let original = space.ready_capacity().unwrap();
    let deferred = ShaderProbe::Deferred;
    assert!(!deferred.can_start(None, start));
    assert!(deferred.can_start(Some(original), start + sec(1)));
    assert!(!deferred.can_start(Some(original), original.valid_until));
    assert!(!shader.can_start(Some(original), start + sec(1)));
    assert!(!ShaderProbe::Unavailable.can_start(Some(original), start + sec(1)));
    assert_eq!(original.valid_until, start + sec(1) + SPACE_REVIEW_TTL);
    let action = space.confirmation_action(None);
    let second = SpaceSlot::default();
    let mut confirming = Some(original);
    // The capacity retry is independent, too: the optional traversal has not
    // supplied any result and cannot delay or alter the second capacity read.
    let mut second_space = SpaceProbe::Checking { slot: second.clone(), deadline: start + sec(2) + PROBE_TIMEOUT };
    assert_eq!(second_space.confirmation_action(confirming), action);
    second.set(SpaceSample { result: Ok(8192), checked_at: start + sec(3) }).unwrap();
    let result = second_space.observe(start + sec(3), |_| {});
    assert_eq!(review_step(false, confirming.map(|c| c.bytes), result.as_ref()), ReviewStep::Dispatch);
    assert_eq!(review_step(true, confirming.map(|c| c.bytes), result.as_ref()), ReviewStep::Cancel);
    // A later purely informational answer changes neither this exact
    // reviewed byte count, nor the original lease or action identity.
    shader_slot.set(ShaderSample { bytes: Some(384 * 1024 * 1024), checked_at: start + sec(7) }).unwrap();
    assert_eq!(shader.observe(start + sec(7), |_| panic!("resolved optional")), Some(384 * 1024 * 1024));
    assert_eq!(second_space.confirmation_action(confirming), action);
    assert_eq!(confirming, Some(original));
    expire_reviewed_space(&mut confirming, &mut second_space, original.valid_until);
    assert!(confirming.is_none() && second_space.expired());
    assert!(shader.observe(original.valid_until, |_| panic!()).is_some());
    assert_eq!(second_space.confirmation_action(None), SpaceAction::ExpiredRecheck);
}

#[cfg(test)]
#[test]
fn w52_move_optional_shader_timeout_and_cancel_revoke_only_its_weak_slot() {
    let start = std::time::Instant::now();
    let deadline = start + SHADER_PROBE_TIMEOUT;
    let slot = ShaderSlot::default();
    let weak = std::sync::Arc::downgrade(&slot);
    let mut shader = ShaderProbe::Checking { slot, deadline };
    assert!(shader_work_current(&weak, start, deadline));
    assert_eq!(shader.observe(start, |_| {}), None);
    assert_eq!(shader.observe(deadline, |_| panic!("expired optional")), None);
    assert!(weak.upgrade().is_none(), "timed-out review no longer owns a result slot");
    assert!(!shader_work_current(&weak, deadline, deadline));

    let replaced = ShaderSlot::default();
    let replaced_weak = std::sync::Arc::downgrade(&replaced);
    let old = ShaderProbe::Checking { slot: replaced, deadline };
    drop(old);
    assert!(replaced_weak.upgrade().is_none());
    assert!(!shader_work_current(&replaced_weak, start, deadline));
    let next = ShaderSlot::default();
    let next_weak = std::sync::Arc::downgrade(&next);
    assert!(shader_work_current(&next_weak, start, deadline));
    assert_ne!(next_weak.as_ptr(), replaced_weak.as_ptr(), "new review, new result slot");

    // A true capacity timeout still fails even if cache statistics succeeded.
    let mut capacity = SpaceProbe::Checking { slot: SpaceSlot::default(), deadline: start + PROBE_TIMEOUT };
    next.set(ShaderSample { bytes: Some(1), checked_at: start }).unwrap();
    let mut cache = ShaderProbe::Checking { slot: next, deadline };
    assert_eq!(cache.observe(start, |_| {}), Some(1));
    assert_eq!(capacity.observe(start + PROBE_TIMEOUT, |_| panic!()), Some(Err(StorageError::SpaceUnknown)));
    let forged = ShaderSlot::default();
    forged.set(ShaderSample { bytes: Some(1), checked_at: deadline }).unwrap();
    let mut cache = ShaderProbe::Checking { slot: forged, deadline };
    assert_eq!(cache.observe(start, |_| panic!()), None, "future sample cannot publish");
    assert_eq!(cache.observe(deadline, |_| panic!()), None);
    let racing = ShaderSlot::default();
    let sample_at = start + std::time::Duration::from_millis(1);
    racing.set(ShaderSample { bytes: Some(2), checked_at: sample_at }).unwrap();
    let mut cache = ShaderProbe::Checking { slot: racing, deadline };
    assert_eq!(cache.observe(start, |d| assert_eq!(d, std::time::Duration::ZERO)), None);
    assert_eq!(cache.observe(sample_at, |_| panic!()), Some(2));
}

#[cfg(test)]
#[test]
fn w52_move_optional_shader_has_its_own_bounded_permits() {
    static SHADER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static REQUIRED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let slow_shader = ProbePermit::acquire(&SHADER).unwrap();
    let replacement = ProbePermit::acquire(&SHADER).unwrap();
    assert!(ProbePermit::acquire(&SHADER).is_none());
    let first = ProbePermit::acquire(&REQUIRED).unwrap();
    let second = ProbePermit::acquire(&REQUIRED).unwrap();
    assert!(ProbePermit::acquire(&REQUIRED).is_none());
    drop(first);
    assert!(ProbePermit::acquire(&REQUIRED).is_some());
    drop(slow_shader);
    assert!(ProbePermit::acquire(&SHADER).is_some());
    drop(second);
    drop(replacement);
    // The cancelled branch must not start any real filesystem observation.
    assert_eq!(bounded_shader_cache_bytes(Path::new("/unused-fixture"), || false), None);
}

#[cfg(test)]
#[test]
fn w52_move_optional_shader_late_body_keeps_footer_and_review_target_rects() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut checks = Vec::new();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let p = ui.painter();
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for (w, h) in [(300.0, 400.0), (420.0, 580.0), (1280.0, 720.0)] {
                let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h));
                let wanted = [95.0 * scale, 162.0 * scale];
                let (_, measure, _) = move_confirm_modal_layout(view, scale, wanted, h);
                let width = measure.width().max(1.0);
                let font = w::font(16.5 * scale);
                let color = egui::Color32::WHITE;
                let reserved = shader_cache_reserved_height(p, font.clone(), color, width);
                let required = 190.0 * scale;
                let gap = 8.0 * scale;
                let (pending_layout, pending_body) = shader_review_heights(required, gap, reserved, None);
                let pending = move_confirm_modal_layout(view, scale, wanted, pending_layout);
                for bytes in [0, 1, 1023, 1024, 384 * 1024 * 1024, u64::MAX] {
                    let real = format_shader_cache_line(bytes).map(|text|
                        shader_cache_galley(p, font.clone(), color, width, text).size().y);
                    let (later_layout, later_body) = shader_review_heights(required, gap, reserved, real);
                    let later = move_confirm_modal_layout(view, scale, wanted, later_layout);
                    // Same reserve in the legacy UI gives the same two row
                    // bounds before and after a late value.
                    let legacy_before = 33.0 + reserved + 10.0 * scale;
                    let legacy_after = 33.0 + shader_cache_reserved_height(p, font.clone(),
                        color, width) + 10.0 * scale;
                    checks.push((pending == later, later_body >= pending_body, legacy_before == legacy_after));
                }
                let oversized = shader_review_heights(required, gap, reserved, Some(reserved + 100.0));
                checks.push((oversized.0 == pending_layout, oversized.1 > pending_body, true));
            }
        }
    });
    textures.finish(&mut out);
    assert!(!checks.is_empty());
    assert!(checks.into_iter().all(|(footer, body, legacy)| footer && body && legacy));
}

#[cfg(test)]
#[test]
fn move_review_names_same_visit_destination_changes_before_admission() {
    fn volume(root: &str, canonical: &str, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root, "canonical": canonical, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": canonical,
            "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    }
    use MoveReviewDenial::*;
    let game = model::InstalledGame {
        app_id: 91, name: "Fixture".into(),
        library: "/fixture/internal".into(),
        install_dir: "/fixture/internal/steamapps/common/Fixture".into(),
        size_on_disk: 4096, last_updated: Some(10), last_update_bytes: None,
        last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
    };
    let requested = "/fixture/card";
    let canonical = "/fixture/media/card";
    let select = |mount| Selection::selected(
        volume("/fixture/internal", "/fixture/internal", 10),
        volume(requested, canonical, mount),
    ).unwrap();
    let visit = w39_example_visit();
    let next = Visit { frame: visit.frame + 1, ..visit };
    let cap = ReviewedSpace { bytes: 4096, valid_until: std::time::Instant::now() + SPACE_REVIEW_TTL };
    let review = StartMoveReview {
        visit, inventory: 12, opened_frame: visit.frame, copy: ReviewedCopy::new(&game),
        destination: requested.into(), selection: select(20), same_mount: false,
        space: SpaceProbe::Ready(Ok(cap)), shader_cache: ShaderProbe::default(),
        final_receipt: None, confirming: Some(cap), presented_space_action: None, presented_layout: None,
    };
    let good = local::LocalState { libraries: vec![game.library.clone(), requested.into()], ..Default::default() };
    let sibling = model::InstalledGame {
        library: canonical.into(), install_dir: Path::new(canonical).join("steamapps/common/Fixture"),
        ..game.clone()
    };
    let mut local = good.clone();
    let check = |local: &local::LocalState, revision, visit, state, current| {
        check_start_move_review(&review, &game, visit, (local, revision), Some(&game.library), state, |from, to| {
            assert_eq!(from, game.library.as_path());
            assert_eq!(to, Path::new(requested));
            current
        })
    };
    let ready = (false, false, true);
    assert_eq!(check(&good, 12, next, ready, Ok(select(20))), Ok(()));
    assert_eq!(check(&good, 13, next, ready, Ok(select(20))), Err(Changed));

    local.installations.push(sibling.clone());
    assert_eq!(check(&local, 13, next, ready, Ok(select(20))), Err(CopyInstalled));
    local.installations[0].app_id = 92;
    assert_eq!(check(&local, 13, next, ready, Ok(select(20))), Err(FolderClaimed));
    assert_ne!(CopyInstalled.labels().1, FolderClaimed.labels().1);
    // Same requested and canonical paths, different backing volume.
    assert_eq!(check(&local, 13, next, ready, Ok(select(21))), Err(SelectionChanged));
    assert_eq!(check(&good, 13, next, ready, Err(StorageError::Unavailable)), Err(DestinationUnavailable));
    assert_eq!(check(&good, 13, next, ready, Err(StorageError::Occupied)), Err(SelectionChanged));
    local.libraries.retain(|root| root != Path::new(requested));
    assert_eq!(check(&local, 13, next, ready, Ok(select(20))), Err(DestinationUnavailable));
    local.incomplete_scans.push(canonical.into());
    assert_eq!(check(&local, 13, next, ready, Ok(select(20))), Err(ScanIncomplete));

    assert_eq!(check(&good, 12, next, (true, true, false), Ok(select(20))), Err(TitleRunning));
    assert_eq!(check(&good, 12, next, (false, true, false), Ok(select(20))), Err(Busy));
    assert_eq!(check(&good, 12, next, (false, false, false), Ok(select(20))), Err(Changed));
    assert_eq!(check(&good, 12, Visit { epoch: visit.epoch + 1, ..next }, ready, Ok(select(20))), Err(Changed));
    assert!(!fresh_confirmation(true, false, visit.frame, review.visit.frame));
    assert!(fresh_confirmation(true, false, next.frame, review.visit.frame));

    // Cancel still returns to the same selectable row when its receipt is
    // current, and never adopts a rebound volume or a stale inventory.
    let anchor = MoveReturn { origin: review.origin(), wake: visit.wake, inventory: 12, selection: select(20) };
    assert!(anchor.matches(review.origin(), visit.wake, 12, true, Some(&select(20))));
    assert!(!anchor.matches(review.origin(), visit.wake, 12, true, Some(&select(21))));
    assert!(!anchor.matches(review.origin(), visit.wake, 13, true, Some(&select(20))));
    assert!(!anchor.matches(review.origin(), visit.wake, 12, false, Some(&select(20))));
}

#[cfg(test)]
#[test]
fn move_review_requires_complete_scans_of_both_libraries() {
    use std::path::Path;
    let (a, b) = (Path::new("internal"), Path::new("card"));
    assert!(complete_pair(&["other".into()], a, b));
    assert!(!complete_pair(&[a.into()], a, b));
    assert!(!complete_pair(&[b.into()], a, b));

    let card = Path::new("/card");
    let canonical_card = Path::new("/run/media/card");
    let copy = model::InstalledGame {
        app_id: 42,
        name: String::new(),
        library: canonical_card.into(),
        install_dir: canonical_card.join("steamapps/common/Game"),
        size_on_disk: 10,
        last_updated: None,
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    assert!(contains_copy(std::slice::from_ref(&copy), 42, card, canonical_card));
    assert!(!contains_copy(std::slice::from_ref(&copy), 99, card, canonical_card));
}

#[cfg(test)]
#[test]
fn move_space_preflight_enforces_safety_margin_and_same_mount_headroom() {
    let gib = 1024 * 1024 * 1024u64;
    // The review must reserve at least the final cross-library preflight floor.
    assert!(move_safety_margin(gib) >= storage_breakdown::DEFAULT_MOVE_SAFETY_MARGIN_BYTES);
    assert_eq!(move_safety_margin(gib), MOVE_MIN_SAFETY_MARGIN);
    let need_1g = move_required_bytes(gib, false).unwrap();
    assert_eq!(need_1g, gib + MOVE_MIN_SAFETY_MARGIN);
    assert_eq!(validate_move_space(0, gib, false), Err(StorageError::Full));
    assert_eq!(
        validate_move_space(need_1g - 1, gib, false),
        Err(StorageError::Insufficient {
            required: need_1g,
            available: need_1g - 1,
        })
    );
    assert_eq!(validate_move_space(need_1g, gib, false), Ok(need_1g));

    // Large 40 GiB game -> 5% (2 GiB) is capped at 512 MiB safety margin.
    assert_eq!(move_safety_margin(40 * gib), MOVE_MAX_SAFETY_MARGIN);
    assert_eq!(
        move_required_bytes(u64::MAX, false),
        Err(StorageError::SizeOverflow)
    );

    // Same-mount rename only needs metadata headroom, never a full duplicate copy,
    // yet still refuses a completely full filesystem.
    assert_eq!(move_required_bytes(40 * gib, true), Ok(SAME_MOUNT_MARGIN));
    assert_eq!(validate_move_space(0, 40 * gib, true), Err(StorageError::Full));
    assert_eq!(
        validate_move_space(SAME_MOUNT_MARGIN - 1, 40 * gib, true),
        Err(StorageError::Insufficient {
            required: SAME_MOUNT_MARGIN,
            available: SAME_MOUNT_MARGIN - 1,
        })
    );
    assert_eq!(validate_move_space(SAME_MOUNT_MARGIN, 40 * gib, true), Ok(SAME_MOUNT_MARGIN));
}

#[cfg(test)]
#[test]
fn move_same_drive_and_mount_detection_fails_closed() {
    let internal = Path::new("/home/odin/.local/share/Steam");
    let sd = Path::new("/run/media/mmcblk0p1/SteamLibrary");
    let alias = Path::new("/mnt/card");

    assert!(same_drive(internal, internal, None, None));
    assert!(same_drive(Path::new("/sd"), Path::new("/sd/"), None, None));
    assert!(same_drive(sd, alias, Some(sd), Some(sd)));
    assert!(same_drive(sd, alias, None, Some(sd)));
    assert!(!same_drive(internal, sd, Some(internal), Some(sd)));

    // Unknown mount fails closed to cross-mount (false).
    assert!(!targets_same_mount(None, None));
    // Positive and changed-volume identity cases: odin_storage::tests below the UI.
}

#[cfg(test)]
#[test]
fn move_target_evaluation_blocks_running_same_drive_readonly_and_removed_sd() {
    assert_eq!(
        evaluate_move_target(true, false, true, false, false, Ok(())),
        MoveTargetState::SameDrive
    );
    assert_eq!(
        evaluate_move_target(false, false, true, true, false, Ok(())),
        MoveTargetState::TitleRunning
    );
    assert_eq!(
        evaluate_move_target(false, false, true, false, false, Err(StorageError::Unavailable)),
        MoveTargetState::Storage(StorageError::Unavailable)
    );
    assert_eq!(
        evaluate_move_target(false, false, true, false, false, Err(StorageError::ReadOnly)),
        MoveTargetState::Storage(StorageError::ReadOnly)
    );
    assert_eq!(
        evaluate_move_target(false, true, true, false, false, Ok(())),
        MoveTargetState::Occupied
    );
    assert_eq!(
        evaluate_move_target(false, false, false, false, false, Ok(())),
        MoveTargetState::ScanIncomplete
    );
    assert_eq!(
        evaluate_move_target(false, false, true, false, true, Ok(())),
        MoveTargetState::Busy
    );
    assert_eq!(
        evaluate_move_target(false, false, true, false, false, Ok(())),
        MoveTargetState::Ready
    );

    assert_eq!(move_refusal_toast(MoveTargetState::Ready), None);
    assert!(move_refusal_toast(MoveTargetState::SameDrive).is_some());
    assert!(move_refusal_toast(MoveTargetState::TitleRunning).is_some());
    assert!(move_refusal_toast(MoveTargetState::Storage(StorageError::ReadOnly)).is_some());
    let insuf = preflight_error_label(StorageError::Insufficient {
        required: 2 * 1024 * 1024 * 1024,
        available: 512 * 1024 * 1024,
    });
    assert!(!insuf.is_empty());
}

#[cfg(test)]
#[test]
fn move_soundtrack_and_active_title_guards_distinguish_media_storage() {
    let sd = Path::new("/run/media/sd");
    let mut state = client::State::default();
    state.apps = Some(
        [
            (10, model::OwnedApp { app_id: 10, kind: "game".into(), ..Default::default() }),
            (20, model::OwnedApp { app_id: 20, kind: "music".into(), ..Default::default() }),
        ]
        .into_iter()
        .collect(),
    );
    let game = model::InstalledGame {
        app_id: 10,
        name: "Game".into(),
        library: sd.into(),
        install_dir: sd.join("steamapps/common/Game"),
        size_on_disk: 4096,
        last_updated: None,
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let ost = model::InstalledGame {
        app_id: 20,
        name: "OST".into(),
        library: sd.into(),
        install_dir: sd.join("steamapps/music/OST"),
        size_on_disk: 1024,
        last_updated: None,
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let local_state = local::LocalState {
        games: vec![game.clone(), ost.clone()],
        installations: vec![game.clone(), ost.clone()],
        ..Default::default()
    };

    assert!(!is_soundtrack_target(&state, &local_state, &game));
    assert!(is_soundtrack_target(&state, &local_state, &ost));
    // Soundtrack copy in steamapps/music never collides with game copy occupancy check.
    assert!(!contains_copy(std::slice::from_ref(&ost), 20, sd, sd));
    let mut foreign = game.clone();
    foreign.app_id = 77;
    foreign.install_dir = sd.join("steamapps/common/gAmE");
    assert!(folder_claimed(std::slice::from_ref(&foreign), &game, sd, sd));
    assert!(!folder_claimed(std::slice::from_ref(&ost), &game, sd, sd));
    assert!(contains_copy(std::slice::from_ref(&game), 10, sd, sd));

    // Active title covers both running and launching states.
    assert!(!is_title_active(&state, 10));
    state.launching = Some(10);
    assert!(is_title_active(&state, 10));
    state.launching = None;
    state.playing = Some(10);
    assert!(is_title_active(&state, 10));
    assert!(!is_title_active(&state, 99));

    // Media storage summary distinguishes games and soundtracks cleanly.
    assert!(library_content_note(&state, &[game.clone()], sd, sd).is_none());
    let mixed = library_content_note(&state, &[game, ost.clone()], sd, sd).expect("mixed note");
    assert!(mixed.contains("1"));
    let audio_only = library_content_note(&state, &[ost], sd, sd).expect("audio-only note");
    assert!(audio_only.contains("1"));
}

#[cfg(test)]
#[test]
fn move_preflight_blocks_insufficient_destination_space() {
    let game = model::InstalledGame {
        app_id: 420,
        name: "Big Game".into(),
        library: PathBuf::from("/mnt/internal"),
        install_dir: PathBuf::from("/mnt/internal/steamapps/common/Big Game"),
        size_on_disk: 4 * 1024 * 1024 * 1024,
        last_updated: None,
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let dest = Path::new("/mnt/sdcard");
    let low_space_probe = TargetLibraryProbe {
        mounted: true,
        writable: true,
        free_space_bytes: Some(512 * 1024 * 1024),
    };
    let err = run_move_preflight_with_probe(&game, dest, &[], low_space_probe)
        .expect_err("insufficient space must fail preflight before MoveGame");
    assert!(!err.is_empty());

    let ample_probe = TargetLibraryProbe {
        mounted: true,
        writable: true,
        free_space_bytes: Some(10 * 1024 * 1024 * 1024),
    };
    let report = run_move_preflight_with_probe(&game, dest, &[], ample_probe)
        .expect("ample space passes preflight");
    assert_eq!(report.app_id, 420);
    assert_eq!(report.target_library, dest);
}

#[cfg(test)]
#[test]
fn ui_w42_move_preflight_preserves_visible_shortfall_and_byte_gate() {
    let mib = 1_u64 << 20;
    let gib = 1_u64 << 30;
    let from = Path::new("source");
    let to = Path::new("destination");
    for (required, available, need, free) in [
        (
            80 * mib,
            80 * mib - 1,
            format!("80.0 {}", t!("MB")),
            format!("79.9 {}", t!("MB")),
        ),
        (
            gib,
            gib - 1,
            format!("1.0 {}", t!("GB")),
            format!("1023.9 {}", t!("MB")),
        ),
        (
            80 * mib,
            0,
            format!("80.0 {}", t!("MB")),
            format!("0 {}", t!("B")),
        ),
        (
            u64::MAX,
            u64::MAX - 1,
            format!("16777216.0 {}", t!("TB")),
            format!("16777215.9 {}", t!("TB")),
        ),
    ] {
        let reason = MovePreflightError::InsufficientSpace {
            required_bytes: required,
            margin_bytes: 0,
            available_bytes: available,
        };
        assert_eq!(
            move_preflight_message(reason, from, to),
            t!("Not enough space: need {need}, {free} free", need = need, free = free),
        );
    }

    let game_bytes = 16 * mib;
    let required = move_required_bytes(game_bytes, false).unwrap();
    assert_eq!(
        validate_move_space(required - 1, game_bytes, false),
        Err(StorageError::Insufficient {
            required,
            available: required - 1,
        }),
    );
    assert_eq!(validate_move_space(required, game_bytes, false), Ok(required));
    assert_eq!(validate_move_space(0, game_bytes, false), Err(StorageError::Full));
}

#[cfg(test)]
#[test]
fn preflight_space_and_shader_cache_display_formatting() {
    let gib = 1024 * 1024 * 1024u64;
    // Rename requires its real 16 MiB headroom even with a zero-byte estimate.
    let same = t!("Space required: {size}", size = super::install::capacity_bound(SAME_MOUNT_MARGIN, true));
    assert_eq!(format_preflight_space_line(4 * gib, true), Some(same.clone()));
    assert_eq!(format_preflight_space_line(0, true), Some(same));
    assert_eq!(format_preflight_space_line(0, false), None);
    assert_eq!(format_preflight_space_line(u64::MAX, false), None);

    let cross_mount = format_preflight_space_line(2 * gib, false).expect("cross-mount line");
    let need = move_required_bytes(2 * gib, false).unwrap();
    assert_eq!(cross_mount, t!("Space required: {size}", size = super::install::capacity_bound(need, true)));
    // Just below a binary unit, successful free cannot round up to a larger
    // amount while the real byte count remains the final authorization.
    let free = gib - 1;
    let success = Ok(free);
    assert_eq!(move_space_status(Some(&success), false),
        t!("{free} free", free = super::install::capacity_bound(free, false)));
    assert_eq!(move_space_status(None, true), expired_space_label());

    // Zero shader cache is omitted; non-zero includes the localized Shader cache label.
    assert_eq!(format_shader_cache_line(0), None);
    let shader = format_shader_cache_line(384 * 1024 * 1024).expect("shader cache line");
    assert!(shader.contains(t!("Shader cache")));
}

#[cfg(test)]
#[test]
fn re3_move_confirm_d01_modal_layout_centers_card_and_places_side_by_side_buttons() {
    for (w, h) in [(1280.0, 720.0), (1920.0, 1080.0), (420.0, 600.0)] {
        let view = Rect::from_min_size(pos2(0.0, 40.0), vec2(w, h - 80.0));
        let (card, body, [cancel, confirm]) =
            move_confirm_modal_layout(view, 1.0, [140.0, 190.0], 260.0);
        assert!(view.contains_rect(card), "card must fit in {view:?}: {card:?}");
        assert!(card.contains_rect(body));
        assert!(card.contains_rect(cancel) && card.contains_rect(confirm));
        assert!(!cancel.intersects(confirm));
        assert!(body.bottom() < cancel.top());
        if w >= 1280.0 {
            assert!((cancel.top() - confirm.top()).abs() < 0.01, "wide viewport uses side-by-side buttons");
            assert!(cancel.right() < confirm.left());
        }
    }
}


#[cfg(test)]
#[test]
fn w45_move_modal_uses_each_measured_action_width_and_keeps_a_safe_exit() {
    let rect = |width, height| Rect::from_min_size(pos2(20.0, 30.0), vec2(width, height));
    for s in [1.0, 1.5] {
        let view = rect(500.0 * s, 380.0 * s);
        let (card, body, [back, confirm]) =
            move_confirm_modal_layout(view, s, [92.0 * s, 235.0 * s], 440.0 * s);
        // The sum fits, but the long action does not fit an equal half.
        assert!(view.contains_rect(card));
        assert!(body.is_positive());
        assert!(body.bottom() < back.top() && back.bottom() < confirm.top());
        assert!(move_footer_target_visible(back, card));
        assert!(move_footer_target_visible(confirm, card));

        let (card, _, [back, confirm]) =
            move_confirm_modal_layout(rect(320.0, 96.0), s, [98.0, 190.0], 900.0);
        assert!(move_footer_target_visible(back, card));
        assert!(!confirm.is_positive());
        let (card, _, [back, confirm]) =
            move_confirm_modal_layout(rect(32.0, 65.0), s, [98.0, 190.0], 900.0);
        assert!(!move_footer_target_visible(back, card));
        assert!(!move_footer_target_visible(confirm, card));
    }
}

#[cfg(test)]
#[test]
fn w52_m27y_move_modal_150_percent_wrapped_actions_and_readonly_insufficient_identity() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let scale = 1.5_f32;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 560.0));
        let cancel = t!("Cancel");
        // Long localized-length action label that exceeds one single-line stacked width at 150%.
        let long_action = "Confirm move to destination drive";
        let wanted = [
            move_footer_label_width(ui, icons::X, cancel, scale),
            move_footer_label_width(ui, icons::DRIVES, long_action, scale),
        ];
        let (card, _, [cancel_rect, confirm_rect]) =
            move_confirm_modal_layout_prioritized(view, scale, wanted, 180.0, 0.0);
        assert!(confirm_rect.top() > cancel_rect.bottom(), "long 150% footer buttons must stack");
        assert!(confirm_rect.height() >= 60.0 * scale, "wrapped stacked button must fit 2 lines");
        assert!(move_footer_label_visible(ui, cancel_rect, card, icons::X, cancel, scale));
        assert!(move_footer_label_visible(ui, confirm_rect, card, icons::DRIVES, long_action, scale));
    });
    textures.finish(&mut out);

    // Multi-frame SpaceProbe transitions keep action identity distinct across Ready / ReadOnly / Insufficient / Expired.
    let now = std::time::Instant::now();
    let ok_cap = ReviewedSpace { bytes: 64 << 20, valid_until: now + SPACE_REVIEW_TTL };
    let checking = SpaceProbe::Checking {
        slot: SpaceSlot::default(),
        deadline: now + PROBE_TIMEOUT,
    };
    let ready_ok = SpaceProbe::Ready(Ok(ok_cap));
    let readonly = SpaceProbe::Ready(Err(StorageError::ReadOnly));
    let insufficient = SpaceProbe::Ready(Err(StorageError::Insufficient {
        required: 128 << 20,
        available: 64 << 20,
    }));
    let expired = SpaceProbe::Expired;

    let act_checking = checking.confirmation_action(None);
    let act_confirm = ready_ok.confirmation_action(None);
    let act_readonly = readonly.confirmation_action(None);
    let act_insufficient = insufficient.confirmation_action(None);
    let act_expired = expired.confirmation_action(None);
    assert_eq!(act_checking, SpaceAction::Checking);
    assert_eq!(act_confirm, SpaceAction::Confirm(ok_cap));
    assert_eq!(act_readonly, SpaceAction::Recheck);
    assert_eq!(act_insufficient, SpaceAction::Recheck);
    assert_eq!(act_expired, SpaceAction::ExpiredRecheck);
    assert_ne!(act_confirm, act_readonly);
    assert_ne!(act_confirm, act_expired);

    // Invalid targets (ReadOnly / Insufficient) never dispatch on review_step.
    assert_eq!(review_step(false, Some(ok_cap.bytes), Some(&Err(StorageError::ReadOnly))), ReviewStep::Wait);
    assert_eq!(
        review_step(false, Some(ok_cap.bytes), Some(&Err(StorageError::Insufficient { required: 128 << 20, available: 64 << 20 }))),
        ReviewStep::Wait
    );
    assert_eq!(move_space_status(Some(&Err(StorageError::ReadOnly)), false), preflight_error_label(StorageError::ReadOnly));
    assert_eq!(
        move_refusal_toast(MoveTargetState::Storage(StorageError::ReadOnly)),
        Some(preflight_error_label(StorageError::ReadOnly))
    );
}

#[cfg(test)]
#[test]
fn w45_move_review_scroll_clamps_to_measured_body_without_carrying_stale_offset() {
    assert_eq!(move_review_offset(0.0, 450.0, 125.0, 80.0), 80.0);
    assert_eq!(move_review_offset(80.0, 450.0, 125.0, 500.0), 325.0);
    assert_eq!(move_review_offset(250.0, 450.0, 220.0, 0.0), 230.0);
    assert_eq!(move_review_offset(325.0, 450.0, 125.0, -500.0), 0.0);
    assert_eq!(move_review_offset(325.0, 120.0, 125.0, 0.0), 0.0);
    assert_eq!(move_review_offset(f32::NAN, 450.0, 125.0, f32::NAN), 0.0);
}

#[cfg(test)]
#[test]
fn properties_move_cannot_adopt_a_same_named_or_stale_copy() {
    let game = model::InstalledGame {
        app_id: 21, name: "Fixture".into(), library: "/primary/steam".into(),
        install_dir: "/primary/steam/steamapps/common/Fixture".into(), size_on_disk: 9,
        last_updated: Some(3), last_update_bytes: None, last_played: None,
        playtime_minutes: None, state: model::InstallState::Installed,
    };
    let stamp = ReviewedCopy::new(&game);
    assert!(stamp.still_current(&game));
    assert!(!stamp.still_current(&model::InstalledGame { library: "/other/steam".into(),
        install_dir: "/other/steam/steamapps/common/Fixture".into(), ..game.clone() }));
    assert!(!stamp.still_current(&model::InstalledGame { last_updated: Some(4), ..game.clone() }));
    assert!(!stamp.still_current(&model::InstalledGame { state: model::InstallState::Downloading, ..game }));
}


// The signed paint geometry already covers ordinal elision. Here a compact
// row can be completely visible while its source still lacks scan evidence.
#[cfg(test)]
#[test]
fn w52_m16l_compacted_or_cropped_unverified_source_cannot_open_review() {
    let source = Path::new("fixture/original");
    let destination = Path::new("fixture/other");
    let state = |incomplete: &[PathBuf], capture| {
        evaluate_move_target(
            false,
            false,
            complete_pair(incomplete, source, destination),
            false,
            false,
            capture,
        )
    };
    let verified = state(&[], Ok(()));
    let incomplete = state(&[source.to_owned()], Ok(()));
    let missing = state(&[], Err(StorageError::Unavailable));
    assert_eq!(verified, MoveTargetState::Ready);
    assert_eq!(incomplete, MoveTargetState::ScanIncomplete);
    assert_eq!(missing, MoveTargetState::Storage(StorageError::Unavailable));

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let scale = 1.5;
        let clip = Rect::from_min_size(pos2(15.0, 30.0), vec2(180.0, 128.0));
        let min_h = move_row_metrics(true, scale).0;
        let limit = move_target_height_limit(clip, min_h, scale);
        assert!(limit > 0.0 && limit >= min_h);
        let label = "Repeated synthetic destination ".repeat(32);
        let font = egui::FontId::proportional(16.0 * scale);
        let two_line_width = 115.0;
        let natural = move_row_galley(ui.painter(), &label, font.clone(), two_line_width);
        assert!(natural.size().y > limit);
        let compact = compact_move_target_caption(2, &label);
        let compact = compact_move_target_galley(ui.painter(), &compact, font, two_line_width);
        assert_eq!(compact.rows.len(), 1);
        assert!(compact.elided);

        let row = Rect::from_min_size(clip.min, vec2(clip.width(), min_h));
        let cropped = row.translate(vec2(0.0, clip.height() - row.height() * 0.5));
        assert!(clip.intersect(cropped).is_positive());
        for (rect, expected_visible) in [(row, true), (cropped, false)] {
            let visible = move_footer_target_visible(rect, clip);
            assert_eq!(visible, expected_visible);
            // The normal picker needs both the row activation and a Ready
            // selection; the missing-source path never enters that picker.
            let activated = target_interaction(true, visible, false, 0, true);
            assert_eq!(activated, expected_visible);
            assert_eq!(verified == MoveTargetState::Ready && activated, expected_visible);
            for unverified in [incomplete, missing] {
                assert!(!(unverified == MoveTargetState::Ready && activated));
            }
        }
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w53_m28w_move_same_mount_insufficient_removal_and_cancel_report_change() {
    fn volume(root: &str, mount: u64, mount_point: &str, inode: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root,
            "canonical": root,
            "boot": "fixture-boot",
            "mount": mount,
            "unique_mount": mount,
            "mount_point": mount_point,
            "device": mount,
            "root_inode": inode,
            "apps_inode": inode + 1,
            "apps_device": mount
        }))
        .unwrap()
    }

    // 1. Same-volume multiple libraries share rename domain but are distinct roots.
    let lib_a = volume("/fixture/shared/LibA", 42, "/fixture/shared", 10);
    let lib_b = volume("/fixture/shared/LibB", 42, "/fixture/shared", 20);
    let sd = volume("/fixture/sd/SteamLibrary", 99, "/fixture/sd", 30);
    assert!(!same_drive(
        Path::new("/fixture/shared/LibA"),
        Path::new("/fixture/shared/LibB"),
        Some(lib_a.canonical_root()),
        Some(lib_b.canonical_root()),
    ));
    assert!(targets_same_mount(Some(&lib_a), Some(&lib_b)));
    assert!(!targets_same_mount(Some(&lib_a), Some(&sd)));
    assert_eq!(
        validate_move_space(SAME_MOUNT_MARGIN - 1, 10 << 30, true),
        Err(StorageError::Insufficient {
            required: SAME_MOUNT_MARGIN,
            available: SAME_MOUNT_MARGIN - 1,
        })
    );
    assert_eq!(validate_move_space(SAME_MOUNT_MARGIN, 10 << 30, true), Ok(SAME_MOUNT_MARGIN));

    // 2. Insufficient space keeps capacity readout visible and Cancel/Recheck reachable at 100% & 150%.
    let insuf = Err(StorageError::Insufficient {
        required: SAME_MOUNT_MARGIN,
        available: SAME_MOUNT_MARGIN - 1,
    });
    let status = move_space_status(Some(&insuf), false);
    assert!(status.contains(&super::install::capacity_bound(SAME_MOUNT_MARGIN, true)));
    assert!(status.contains(&super::install::capacity_bound(SAME_MOUNT_MARGIN - 1, false)));
    assert!(move_space_action_readable(Some(&insuf), false));
    assert_eq!(review_step(false, Some(SAME_MOUNT_MARGIN), Some(&insuf)), ReviewStep::Wait);

    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for scale in [1.0_f32, 1.5] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0 * scale, 520.0 * scale));
            let wanted = [
                move_footer_label_width(ui, icons::X, t!("Cancel"), scale),
                move_footer_label_width(ui, icons::DRIVES, t!("Recheck storage"), scale),
            ];
            let (_, measure, _) = move_confirm_modal_layout(view, scale, wanted, 300.0 * scale);
            let space_rows = [
                move_review_row(
                    ui,
                    measure.width(),
                    move_review_required_line(4 << 30, true).unwrap(),
                    w::font(17.0 * scale),
                    egui::Color32::WHITE,
                ),
                move_review_row(
                    ui,
                    measure.width(),
                    status.clone(),
                    w::font_semibold(17.5 * scale),
                    egui::Color32::WHITE,
                ),
            ];
            let gap = 8.0 * scale;
            let space_h = move_review_rows_height(&space_rows, gap);
            let (card, body, [cancel_rect, recheck_rect]) =
                move_confirm_modal_layout_prioritized(view, scale, wanted, 240.0 * scale, 0.0);
            assert!(body.height() >= space_h);
            assert!(paint_move_review_priority(ui, body, &space_rows, gap));
            assert!(move_footer_label_visible(ui, cancel_rect, card, icons::X, t!("Cancel"), scale));
            assert!(move_footer_label_visible(
                ui,
                recheck_rect,
                card,
                icons::DRIVES,
                t!("Recheck storage"),
                scale,
            ));
        }
    });
    crate::test_textures::finish_frame(&ctx, &mut out);

    // 3. Device removal refuses dispatch and retires prior selection/return.
    assert_eq!(
        review_step(false, Some(SAME_MOUNT_MARGIN), Some(&Err(StorageError::Unavailable))),
        ReviewStep::Refuse(StorageError::Unavailable)
    );
    assert_eq!(
        review_step(false, Some(SAME_MOUNT_MARGIN), Some(&Err(StorageError::LibraryChanged))),
        ReviewStep::Refuse(StorageError::LibraryChanged)
    );

    // 4. Post-cancel file/size/inventory report change invalidates prior review & stop phase.
    let visit = w39_example_visit();
    let game = model::InstalledGame {
        app_id: 91,
        name: "Fixture".into(),
        library: "/fixture/shared/LibA".into(),
        install_dir: "/fixture/shared/LibA/steamapps/common/Fixture".into(),
        size_on_disk: 4096,
        last_updated: Some(10),
        last_update_bytes: None,
        last_played: None,
        playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let selection = Selection::selected(lib_a, lib_b).unwrap();
    let now = std::time::Instant::now();
    let cap = ReviewedSpace { bytes: SAME_MOUNT_MARGIN, valid_until: now + SPACE_REVIEW_TTL };
    let review = StartMoveReview {
        visit,
        inventory: 12,
        opened_frame: visit.frame,
        copy: ReviewedCopy::new(&game),
        destination: PathBuf::from("/fixture/shared/LibB"),
        selection,
        same_mount: true,
        space: SpaceProbe::Ready(Ok(cap)),
        shader_cache: ShaderProbe::default(),
        final_receipt: None, confirming: Some(cap),
        presented_space_action: None,
        presented_layout: None,
    };
    let next_visit = Visit { frame: visit.frame + 1, ..visit };
    assert!(review.follows_inventory(next_visit, &game, 12));
    // File count / size report changed after cancel:
    let resized = model::InstalledGame { size_on_disk: 8192, ..game.clone() };
    assert!(!review.follows_inventory(next_visit, &resized, 12));
    // Inventory revision bumped after cancel rescan:
    assert!(!review.follows_inventory(next_visit, &game, 13));
    // Phase advanced during stop confirmation:
    assert!(!stop_confirmed(true, false, 11, 10, MovePhase::Copying, MovePhase::CopiedSourceRetained));
    assert!(!stop_confirmed(true, false, 11, 10, MovePhase::CopiedSourceRetained, MovePhase::CancelledSourceRetained));
}

#[cfg(test)]
#[test]
fn w53_move_final_preflight_blocked_frame_keeps_cancel_live() {
    use std::sync::{Arc, mpsc};

    fn volume(path: &str, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": path, "canonical": path, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": path,
            "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    }
    fn selected(target_mount: u64) -> Selection {
        Selection::selected(volume("/fixture/source", 1), volume("/fixture/target", target_mount)).unwrap()
    }
    let game = model::InstalledGame {
        app_id: 91, name: "Fixture".into(), library: "/fixture/source".into(),
        install_dir: "/fixture/source/steamapps/common/Fixture".into(), size_on_disk: 4_096,
        last_updated: Some(10), last_update_bytes: None, last_played: None, playtime_minutes: None,
        state: model::InstallState::Installed,
    };
    let make = |visit: Visit| {
        let cap = ReviewedSpace { bytes: 5_000_000_000, valid_until: std::time::Instant::now() + SPACE_REVIEW_TTL };
        StartMoveReview { visit, inventory: 12, opened_frame: visit.frame, copy: ReviewedCopy::new(&game),
            destination: "/fixture/target".into(), selection: selected(2), same_mount: false,
            space: SpaceProbe::Ready(Ok(cap)), shader_cache: ShaderProbe::Unavailable,
            confirming: None, final_receipt: None, presented_space_action: None, presented_layout: None }
    };

    // Use the production modal, focus items, and checkout action. Only the
    // filesystem read and the irreversible transport are synthetic.
    fn paint(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        bp: &mut BigPicture, r: &mut StartMoveReview, game: &model::InstalledGame,
        screen: Rect, press: bool, focus_confirm: bool,
    ) -> D01ReviewAction {
        let mut action = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let visit = Visit { frame: ctx.cumulative_frame_nr(), ..r.visit };
            let view = screen.intersect(ui.clip_rect()).intersect(ctx.content_rect());
            if focus_confirm {
                let id = r.confirm_button(r.space.confirmation_action(r.confirming)).with(MoveReviewLayout::new(view, 1.0));
                bp.focus.current = Some(id);
            }
            bp.focus.begin(ui, None, press);
            let result = paint_d01_move_review(bp, ui, game, r, None, visit, screen, 1.0, 0.0,
                &[game.library.clone(), PathBuf::from("/fixture/target")]);
            if ctx.current_pass_index() == 0 && !ctx.will_discard() {
                assert!(bp.focus.exists(r.button("cancel")), "real Cancel row must still be registered");
                r.visit = visit;
                action = Some(result);
            }
        });
        textures.finish(&mut out);
        action.expect("live non-discarded modal paint")
    }

    for dpr in [1.0, 1.5] {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(dpr);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0/dpr, 1080.0/dpr));
        let visit = Visit { frame: 0, ..w39_example_visit() };
        let mut bp = BigPicture::default();
        bp.stack.push(Page::GameManage(game.app_id));
        bp.manage.app_id = Some(game.app_id);
        bp.page_since = visit.page;
        bp.page_focus_epoch = visit.epoch;
        let mut r = make(visit);
        for _ in 0..3 { assert!(matches!(paint(&ctx, &mut textures, &mut bp, &mut r, &game, screen, false, true), D01ReviewAction::Keep)); }
        assert!(matches!(paint(&ctx, &mut textures, &mut bp, &mut r, &game, screen, true, true), D01ReviewAction::Recheck));

        let (entered, wait_for_entry) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (completed, wait_for_result) = mpsc::channel();
        let foreground = std::thread::current().id();
        r.recheck_with(|_, proof| spawn_move_space_check(&ctx, move |alive| {
            let free = proof.as_ref().unwrap().0.bytes;
            let result = checked_move_space(|| Ok(free), proof, alive, || {
                assert_ne!(std::thread::current().id(), foreground);
                entered.send(()).unwrap();
                blocked.recv().unwrap();
                Ok(free)
            });
            completed.send(()).unwrap();
            result
        }));
        wait_for_entry.recv().expect("bounded worker entered injected final probe");
        let stale = Arc::downgrade(r.final_receipt.as_ref().unwrap());
        for _ in 0..3 {
            assert!(matches!(paint(&ctx, &mut textures, &mut bp, &mut r, &game, screen, false, true), D01ReviewAction::Keep));
            assert!(r.confirming.is_some() && r.final_receipt.as_ref().unwrap().get().is_none());
        }
        let origin = r.origin();
        bp.manage.review = Some(Review::Start(r));
        assert!(bp.cancel_move_review(), "the real controller Back handler wins while the disk is blocked");
        assert_eq!(bp.manage.next_focus, Some(origin));
        let new_visit = Visit { frame: ctx.cumulative_frame_nr(), epoch: visit.epoch + 1, ..visit };
        let mut fresh = make(new_visit);
        bp.page_focus_epoch = new_visit.epoch;
        release.send(()).unwrap();
        wait_for_result.recv().unwrap();
        assert!(stale.upgrade().is_none());
        assert!(matches!(paint(&ctx, &mut textures, &mut bp, &mut fresh, &game, screen, false, false), D01ReviewAction::Keep));
        assert!(fresh.confirming.is_none() && fresh.final_receipt.is_none());

        // A new visit requires a fresh displayed and activated choice. A
        // same-ticket full reply commits once; repeat has no mailbox.
        for _ in 0..2 { let _ = paint(&ctx, &mut textures, &mut bp, &mut fresh, &game, screen, false, true); }
        assert!(matches!(paint(&ctx, &mut textures, &mut bp, &mut fresh, &game, screen, true, true), D01ReviewAction::Recheck));
        let ready = |r: &mut StartMoveReview, capacity_drop: u64| {
            r.recheck_with(|_, proof| {
                let expected = proof.as_ref().unwrap().0;
                let free = checked_move_space(|| Ok(expected.bytes), proof, || true, || Ok(expected.bytes - capacity_drop)).unwrap();
                SpaceProbe::Ready(Ok(ReviewedSpace { bytes: free, ..expected }))
            });
        };
        ready(&mut fresh, 0);
        assert!(matches!(paint(&ctx, &mut textures, &mut bp, &mut fresh, &game, screen, false, true), D01ReviewAction::Dispatch));
        let current = fresh.visit;
        let count = std::cell::Cell::new(0);
        let send = |_: &StartMoveReview| { count.set(count.get()+1); true };
        assert!(consume_reviewed_move(&mut fresh, &game, current, 12, true, None, |_,_| Ok(selected(2)), send).is_ok());
        assert!(consume_reviewed_move(&mut fresh, &game, current, 12, true, None, |_,_| Ok(selected(2)), send).is_err());
        for (cap_drop, mount, expire, rev, login) in [
            (1, 2, false, 12, current.login_epoch), (0, 3, false, 12, current.login_epoch),
            (0, 2, true, 12, current.login_epoch), (0, 2, false, 13, current.login_epoch),
            (0, 2, false, 12, current.login_epoch + 1),
        ] {
            let mut changed = make(current);
            ready(&mut changed, cap_drop);
            if expire { changed.confirming.as_mut().unwrap().valid_until = std::time::Instant::now(); }
            assert!(consume_reviewed_move(&mut changed, &game, Visit { login_epoch: login, ..current },
                rev, true, None, |_,_| Ok(selected(mount)), send).is_err());
        }
        assert_eq!(count.get(), 1);
    }
}

#[cfg(test)]
#[test]
fn w53_m30w_compact_move_target_reveals_inline_margin_and_missing_source_full_path() {
    use super::super::focus::{Place, Scroller};
    use crate::bigpicture::steam_ui::game_menus::general_reveal_margin;

    struct Row {
        rect: Rect,
        response: Option<Rect>,
        focused: bool,
        activated: bool,
        note: Option<Rect>,
        after: f32,
    }

    let ctx = egui::Context::default();
    ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::MIN);
    let mut textures = crate::test_textures::FrameTextures::default();
    let long_dest = PathBuf::from(format!(
        "/run/media/deck/{}/SteamLibrary",
        "long_synthetic_external_volume_label_".repeat(8)
    ));
    let other_dest = PathBuf::from("/run/media/deck/second_volume/SteamLibrary");
    let clip = Rect::from_min_size(pos2(16.0, 24.0), vec2(280.0, 180.0));

    for scale in [1.0f32, 1.5f32] {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0 / scale, 720.0 / scale));
        let (h, gap) = move_row_metrics(true, scale);
        let mut sc = Scroller::default();
        let mut content_top = 0.0;
        for (app, other_app, selectable, status) in [
            (4201 as AppId, 4202 as AppId, true, t!("Ready")),
            (4202, 4201, false, t!("Original game library unavailable")),
        ] {
            let row_id = Id::unique(("bp-manage-move", app, &long_dest));
            let next_id = Id::unique(("bp-manage-move", app, &other_dest));
            let full = format!("{}\n{status}", t!("Move to {path}", path = long_dest.display()));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(row_id);

            // Return to the top on the other app's visit. Its missing-source row
            // begins at the measured end of the original ready + adjacent rows.
            sc.reveal(0.0, h, clip.height(), 0.0);
            sc.pos = sc.target;
            let mut draw = |offset: f32, events: Vec<egui::Event>, announce: bool| {
                let mut sample = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    ui.shrink_clip_rect(clip);
                    bp.focus.begin(ui, None, false);
                    let mut y = clip.top() + content_top - offset;
                    let mut row = |id, dest: &Path, first: bool| {
                        let rect = Rect::from_min_size(pos2(clip.left(), y), vec2(clip.width(), h));
                        let mut hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                        if first && announce && let Some(r) = &hit.response {
                            // A real FocusGained event exposes the decorator's WidgetInfo.
                            r.request_focus();
                        }
                        y = rect.bottom() + gap;
                        let note = decorate_compact_move_target_row(
                            ui, true, egui::Color32::GRAY, scale, app, &mut hit, rect,
                            dest, status, selectable, clip.left(), clip.width(), &mut y,
                        );
                        Row { rect, response: hit.response.as_ref().map(|r| r.rect),
                            focused: hit.focused, activated: hit.activated, note, after: y }
                    };
                    sample = Some((row(row_id, &long_dest, true), row(next_id, &other_dest, false),
                        general_reveal_margin(ui.ctx(), &Page::GameManage(app)),
                        general_reveal_margin(ui.ctx(), &Page::GameManage(other_app))));
                });
                textures.finish(&mut out);
                let (first, next, margin, foreign) = sample.expect("rendered compact rows");
                let note = first.note.expect("focused row must lay out its full path and reason");
                assert!(first.focused && !first.activated);
                assert!(note.top() >= first.rect.bottom() && note.height() > 0.0);
                assert!(first.after > note.bottom());
                assert_eq!(next.rect.top(), first.after, "note must precede the subsequent row");
                assert!(!next.focused && next.note.is_none());
                assert_eq!(next.after, next.rect.bottom() + gap, "unfocused row must not expand");
                let margin = margin.expect("current app/frame must publish the full note margin");
                assert!(margin >= note.bottom() - first.rect.bottom());
                assert!(foreign.is_none(), "do not reuse another app's or frame's margin");
                if announce {
                    assert_eq!(first.response, Some(first.rect));
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                        if shape.clip_rect == clip && t.galley.job.text == full && t.galley.rows.len() > 1)));
                    assert!(out.platform_output.events.iter().any(|event| matches!(event,
                        egui::output::OutputEvent::FocusGained(info) if info.role == egui::Role::Button
                            && info.label.as_deref() == Some(full.as_str()) && info.enabled == selectable)));
                }
                (first, next, margin)
            };

            let (first, next, margin) = draw(sc.pos, vec![], selectable);
            let target = if selectable {
                // Keep the first row focused and the same inline note expanded while
                // bringing the *unfocused* adjacent row into the fixed viewport.
                next.rect
            } else {
                // A complete layout still publishes its margin off screen. Even a
                // real pointer down/up at its logical center is not a clickable row.
                assert!(first.rect.top() >= clip.bottom() && first.response.is_none());
                for pressed in [true, false] {
                    let pos = first.rect.center();
                    let (clipped, _, _) = draw(sc.pos, vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                            pressed, modifiers: egui::Modifiers::NONE },
                    ], false);
                    assert!(clipped.focused && clipped.response.is_none() && !clipped.activated);
                }
                first.rect
            };
            let start = target.top() - clip.top() + sc.pos;
            let content_end = next.after - clip.top() + sc.pos;
            sc.reveal(start, start + target.height(), clip.height(), if selectable { gap } else { margin });
            sc.clamp(content_end, clip.height());
            assert!(sc.target > sc.pos, "fixture must require an actual scroll at {scale}x");
            sc.pos = sc.target; // Paint the calculated endpoint, not an arbitrary animation frame.
            let (shown, adjacent, _) = draw(sc.pos, vec![], !selectable);
            let revealed = if selectable { &adjacent } else { &shown };
            assert!(clip.contains_rect(revealed.rect));
            assert_eq!(revealed.response, Some(revealed.rect));
            content_top = content_end;
        }
    }
}

#[cfg(test)]
#[test]
fn m51o_cancelled_late_failure_cannot_authorize_other_app_or_remounted_target() {
    fn volume(path: &str, mount: u64) -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": path, "canonical": path, "boot": "fixture-boot", "mount": mount,
            "unique_mount": mount, "mount_point": path, "device": mount,
            "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    }
    let target = PathBuf::from("/fixture/target");
    let selected = |mount| Selection::selected(volume("/fixture/source", 1),
        volume("/fixture/target", mount)).unwrap();
    let game = model::InstalledGame {
        app_id: 91, name: "Same caption".into(), library: "/fixture/source".into(),
        install_dir: "/fixture/source/steamapps/common/First".into(), size_on_disk: 4096,
        last_updated: Some(10), last_update_bytes: None, last_played: None,
        playtime_minutes: None, state: model::InstallState::Installed,
    };
    let replacement = model::InstalledGame {
        app_id: 92, install_dir: "/fixture/source/steamapps/common/Second".into(), ..game.clone()
    };
    let old_visit = w39_example_visit();
    let new_visit = Visit { frame: old_visit.frame + 1, epoch: old_visit.epoch + 1, ..old_visit };
    let capacity = ReviewedSpace { bytes: 4 << 30, valid_until: std::time::Instant::now() + SPACE_REVIEW_TTL };
    let make = |g: &model::InstalledGame, visit, mount| StartMoveReview {
        visit, inventory: 12, opened_frame: visit.frame, copy: ReviewedCopy::new(g),
        destination: target.clone(), selection: selected(mount), same_mount: false,
        space: SpaceProbe::Ready(Ok(capacity)), shader_cache: ShaderProbe::Unavailable,
        confirming: None, final_receipt: None, presented_space_action: None, presented_layout: None,
    };
    let mut old = make(&game, old_visit, 2);
    let old_origin = old.origin();
    let old_return = MoveReturn { origin: old_origin, selection: old.selection.clone(),
        wake: old_visit.wake, inventory: 12 };
    let mut proof = None;
    old.recheck_with(|_, p| {
        proof = p;
        SpaceProbe::Checking { slot: SpaceSlot::default(),
            deadline: std::time::Instant::now() + PROBE_TIMEOUT }
    });
    let old_weak = proof.as_ref().unwrap().1.clone();
    assert!(old_weak.upgrade().unwrap().get().is_none());
    let mut old = Some(old);
    // Simulate cancellation occurring inside the formerly admitted worker
    // read; its late shortfall answer is not a result for the next review.
    let late = checked_move_space(|| Ok(capacity.bytes), proof, || true, || {
        drop(old.take());
        Err(MovePreflightError::InsufficientSpace { required_bytes: 9216, margin_bytes: 512, available_bytes: 4096 })
    });
    assert_eq!(late, Ok(capacity.bytes));
    assert!(old_weak.upgrade().is_none());
    let mut next = make(&replacement, new_visit, 3);
    assert_ne!(next.origin(), old_origin);
    assert!(!old_return.matches(next.origin(), new_visit.wake, 12, true, Some(&next.selection)));
    assert!(next.confirming.is_none() && next.final_receipt.is_none());
    let count = std::cell::Cell::new(0);
    let enqueue = |_: &StartMoveReview| { count.set(count.get() + 1); true };
    assert!(consume_reviewed_move(&mut next, &replacement, new_visit, 12, true, None,
        |_,_| Ok(selected(3)), enqueue).is_err());
    assert_eq!(count.get(), 0);
    let recheck = |r: &mut StartMoveReview| r.recheck_with(|_, proof| {
        let original = proof.as_ref().unwrap().0;
        let free = checked_move_space(|| Ok(original.bytes), proof, || true, || Ok(original.bytes)).unwrap();
        SpaceProbe::Ready(Ok(ReviewedSpace { bytes: free, ..original }))
    });
    recheck(&mut next);
    assert!(consume_reviewed_move(&mut next, &replacement, new_visit, 12, true, None,
        |_,_| Err(StorageError::Unavailable), enqueue).is_err());
    assert!(next.final_receipt.is_none());
    assert_eq!(count.get(), 0);
    recheck(&mut next);
    // Even a current positive capacity cannot admit an old/replacement
    // selection when the mount changed again during the review.
    assert!(consume_reviewed_move(&mut next, &replacement, new_visit, 12, true, None,
        |_,_| Ok(selected(4)), enqueue).is_err());
    assert!(next.final_receipt.is_none());
    assert!(consume_reviewed_move(&mut next, &replacement, new_visit, 12, true, None,
        |_,_| Ok(selected(3)), enqueue).is_err());
    assert_eq!(count.get(), 0);
    recheck(&mut next);
    assert!(consume_reviewed_move(&mut next, &replacement, new_visit, 12, true, None,
        |_,_| Ok(selected(3)), enqueue).is_ok());
    assert!(consume_reviewed_move(&mut next, &replacement, new_visit, 12, true, None,
        |_,_| Ok(selected(3)), enqueue).is_err());
    assert_eq!(count.get(), 1);
}

#[cfg(test)]
#[test]
fn m51o_shortfall_recheck_resize_cannot_inherit_a_ready_footer() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let cap = ReviewedSpace {
        bytes: 8192, valid_until: std::time::Instant::now() + SPACE_REVIEW_TTL,
    };
    let positive = SpaceProbe::Ready(Ok(cap));
    let mailbox = FinalSlot::default();
    let short = checked_move_space(|| Ok(cap.bytes),
        Some((cap, std::sync::Arc::downgrade(&mailbox))), || true,
        || Err(MovePreflightError::InsufficientSpace {
            required_bytes: 9216, margin_bytes: 512, available_bytes: 4096,
        }));
    assert_eq!(short, Err(StorageError::Insufficient { required: 9216, available: 4096 }));
    assert!(mailbox.get().is_none());
    assert_eq!(review_step(false, Some(cap.bytes), Some(&short)), ReviewStep::Wait);
    assert_eq!(review_step(true, Some(cap.bytes), Some(&short)), ReviewStep::Cancel);
    let error = SpaceProbe::Ready(Err(short.unwrap_err()));
    let fresh = SpaceProbe::Ready(Ok(ReviewedSpace {
        bytes: cap.bytes, valid_until: cap.valid_until + PROBE_TIMEOUT,
    }));
    let mut presented = None;
    for (frame, height, ready, expected) in [
        (1, 600.0, true, false), (2, 600.0, true, true),
        (3, 145.0, true, false), (4, 600.0, true, false),
        (5, 600.0, false, false), (6, 600.0, false, true), (7, 600.0, true, false),
        (8, 600.0, true, true),
    ] {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(560.0, height));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() { return; }
            let s = 1.5;
            let action = if !ready { error.confirmation_action(None) }
                else if frame >= 7 { fresh.confirmation_action(None) }
                else { positive.confirmation_action(None) };
            let probe = if ready { Ok(cap.bytes) } else { short };
            let caption = if ready { "Confirm move" } else { "Recheck storage" };
            let wanted = [move_footer_label_width(ui, icons::X, "Cancel", s),
                move_footer_label_width(ui, icons::DRIVES, caption, s)];
            let (_, measure, _) = move_confirm_modal_layout(view, s, wanted, 300.0);
            let rows = [
                move_review_row(ui, measure.width(), if ready { "Space required: 7168 bytes".into() } else { "Space required: 9216 bytes".into() },
                    w::font(17.0 * s), egui::Color32::WHITE),
                move_review_row(ui, measure.width(), if ready { "8192 bytes free".into() }
                    else { "4096 bytes free".into() }, w::font_semibold(17.5 * s), egui::Color32::WHITE),
            ];
            let gap = 8.0 * s;
            let space_h = move_review_rows_height(&rows, gap);
            let (card, body, [cancel, confirm]) = move_confirm_modal_layout_prioritized(
                view, s, wanted, 420.0, if ready { space_h + 1.0 } else { 0.0 });
            let clip = card.intersect(view);
            let reviewed = if frame == 4 { Rect::from_min_size(body.min, vec2(body.width(), space_h * 0.5)) } else { body };
            let pair = paint_move_review_priority(ui, reviewed, &rows, gap);
            let footer = move_footer_label_visible(ui, confirm, clip, icons::DRIVES, caption, s);
            let cancel_visible = move_footer_label_visible(ui, cancel, clip, icons::X, "Cancel", s);
            assert!(cancel_visible, "cancel remains available at large font");
            let visible = footer && move_space_action_readable(Some(&probe), pair);
            if frame == 3 || frame == 4 {
                assert!(!visible, "short viewport cannot expose unreviewed positive capacity consent");
            } else {
                assert!(visible, "full-size confirmed/recheck action is readable");
            }
            assert_eq!(observe_presented_space_action(&mut presented, action, frame, confirm, visible), expected);
        });
        textures.finish(&mut out);
    }
}

#[cfg(test)]
#[test]
fn w53_move_pending_note_and_confirm_gate_at_english_chinese_text_scales() {
    use client::MoveAdmissionDenial as Denial;
    use client::MoveAdmissionView as View;
    use super::super::focus::Place;
    for (lang, request_sent, waiting, rejected) in [
        (i18n::Lang::English, "Request sent.", "Waiting for confirmation",
            "Another operation is in progress. Please wait."),
        (i18n::Lang::SimplifiedChinese, "请求已发送。", "等待确认",
            "另一项操作正在进行中，请稍候。"),
    ] {
        for personal_scale in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 650.0));
            let target = Id::unique("pending-move-synthetic-target");
            let rect = Rect::from_min_size(pos2(80.0, 240.0), vec2(320.0, 56.0));
            for (view, expected, block) in [
                (View::Waiting, Some(format!("{request_sent} {waiting}")), true),
                (View::OtherSource, move_admission_text(View::OtherSource, lang), true),
                (View::Rejected(Denial::FileBusy), Some(rejected.to_owned()), false),
                (View::Clear, None, false),
            ] {
                let mut bp = BigPicture::default();
                bp.focus.current = Some(target);
                let mut performed = false;
                let mut y = 100.0;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, true);
                    // Same actual note and boolean that show() uses before
                    // target list construction; no fabricated worker rows.
                    let blocking = paint_move_admission_note(ui, view, lang, egui::Color32::WHITE,
                        personal_scale, &mut y, 60.0, 900.0);
                    assert_eq!(blocking, block);
                    if blocking {
                        finish_dispatched_move_focus(&mut bp, ui.ctx(), true, 42);
                        assert!(!bp.focus.take_press());
                    } else {
                        performed = bp.focus.item(ui, target, rect, screen, Place::Page).activated;
                    }
                });
                textures.finish(&mut out);
                let text = expected.as_ref().is_some_and(|expected| out.shapes.iter().any(|s|
                    matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == *expected)));
                assert_eq!(text, expected.is_some(), "{lang:?}/{personal_scale}/{view:?}");
                assert_eq!(performed, !block);
                assert_eq!(y > 100.0, expected.is_some());
                if block { assert!(bp.focus.current.is_none()); }
            }
        }
    }
}



#[cfg(test)]
#[test]
fn w53_m30w_steam_dispatch_reviewed_move_clears_focus_return_key_and_pauses_press() {
    use super::super::focus::Place;

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let app_id: AppId = 4203;
    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
    let volume = |path: &str, mount: u64| -> LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": path, "canonical": path, "boot": "fixture-boot",
            "mount": mount, "unique_mount": mount, "mount_point": path,
            "device": mount, "root_inode": 1, "apps_inode": 2, "apps_device": mount
        })).unwrap()
    };
    let selection = Selection::selected(
        volume("/fixture/source", 10), volume("/fixture/target", 20),
    ).unwrap();
    let visit = w39_example_visit();
    let origin = move_origin(visit, &w39_example_copy(), Path::new("/fixture/target"));
    let confirm_id = Id::unique(("bp-manage-move-confirm", app_id));
    let trailing_id = Id::unique(("bp-manage-after-dispatch", app_id));

    // SteamGameMode: must not jump to bp-manage-fav (absent on Installed Files),
    // must clear move_return_key, consume residual press, pause frame, and repaint.
    let key = move_return_key(&ctx);
    ctx.data_mut(|d| d.insert_temp(key, MoveReturn {
        origin, selection: selection.clone(), wake: visit.wake, inventory: 7,
    }));
    let mut bp = BigPicture::default();
    bp.focus.current = Some(confirm_id);
    bp.preferred = Some(confirm_id);
    bp.manage.next_focus = Some(origin);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        bp.focus.begin(ui, None, true);
        finish_dispatched_move_focus(&mut bp, ui.ctx(), true, app_id);
        assert_eq!(bp.focus.current, None, "SteamGameMode dispatch must not target bp-manage-fav");
        assert_eq!(bp.preferred, None);
        assert_eq!(bp.manage.next_focus, None);
        assert!(take_move_return(ui.ctx()).is_none(), "move_return_key must be cleared");
        assert!(!bp.focus.take_press(), "residual press must already be consumed");
        let trailing = bp.focus.item(
            ui, trailing_id, Rect::from_min_size(pos2(24.0, 120.0), vec2(320.0, 56.0)),
            screen, Place::Page,
        );
        assert!(!trailing.activated, "residual press must not activate a trailing row");
    });
    textures.finish(&mut out);
    assert_eq!(
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
        std::time::Duration::ZERO,
        "SteamGameMode dispatch must request immediate repaint"
    );

    // Aurora skin: retains bp-manage-fav focus while still clearing move_return_key and press.
    let key = move_return_key(&ctx);
    ctx.data_mut(|d| d.insert_temp(key, MoveReturn {
        origin, selection, wake: visit.wake, inventory: 8,
    }));
    let mut aurora_bp = BigPicture::default();
    aurora_bp.focus.current = Some(confirm_id);
    aurora_bp.manage.next_focus = Some(origin);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        aurora_bp.focus.begin(ui, None, true);
        finish_dispatched_move_focus(&mut aurora_bp, ui.ctx(), false, app_id);
        assert_eq!(aurora_bp.focus.current, Some(Id::unique(("bp-manage-fav", app_id))));
        assert!(take_move_return(ui.ctx()).is_none());
        assert!(!aurora_bp.focus.take_press());
    });
    textures.finish(&mut out);
}
