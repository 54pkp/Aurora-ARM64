//! A launch-local projection of explicit digital swaps onto known SDL mappings.
//! No device discovery, virtual pads, IPC, writes or global SDL changes.
use std::collections::{BTreeMap, BTreeSet};
use vdf::controller::{Control, LayoutDocument, Output};

fn button(c: Control) -> Option<&'static str> {
    use Control::*;
    Some(match c {
        A => "a", B => "b", X => "x", Y => "y",
        LB => "leftshoulder", RB => "rightshoulder",
        L3 => "leftstick", R3 => "rightstick",
        Start => "start", Back => "back",
        Up => "dpup", Down => "dpdown", Left => "dpleft", Right => "dpright",
        _ => return None,
    })
}

type Permutation = BTreeMap<&'static str, &'static str>;

fn permutation(doc: &LayoutDocument) -> Option<Permutation> {
    let mut bindings = None;
    for (key, value) in doc.mappings().iter() {
        if key.eq_ignore_ascii_case("aurora_bindings") && bindings.is_none() {
            bindings = Some(value.as_obj()?);
        } else if !matches!(key, "title" | "description" | "version" | "controller_type" | "localization") {
            return None;
        }
    }
    // Do not silently drop unsupported entries through a partial parse.
    let mut map = BTreeMap::new();
    for (name, value) in bindings?.iter() {
        let raw = value.as_str()?;
        let Output::Pad(to) = Output::parse(raw)? else { return None };
        let from = button(Control::named(name)?)?;
        if raw.contains(',') || map.insert(from, button(to)?).is_some() {
            return None;
        }
    }
    if !map.keys().copied().eq(map.values().copied().collect::<BTreeSet<_>>()) {
        return None;
    }
    map.retain(|from, to| *from != *to);
    (!map.is_empty()).then_some(map)
}

// An env wrapper applies assignments after Command::get_envs(). Respect
// a user's config file even if it is only named in the wrapper argv.
pub(super) fn wrapper_sets(wrapper: &[String], key: &str) -> bool {
    wrapper.iter().any(|arg| arg.split_once('=').is_some_and(|(name, _)| name == key))
}

const SDL_MAPPING: &str = "SDL_GAMECONTROLLERCONFIG";
const SDL_MAPPING_FILE: &str = "SDL_GAMECONTROLLERCONFIG_FILE";

/// Called only by the ARM Aurora guest path, after launch options and
/// command wrappers have been applied. Never read or modify the user's
/// mapping file; its contents may include any controller.
pub(super) fn apply_guest_mapping_env(
    cmd: &mut std::process::Command,
    wrapper: &[String],
    mappings: &[String],
    inherited: impl Fn(&str) -> Option<std::ffi::OsString>,
) {
    apply_guest_mapping_env_with_evidence(cmd, wrapper, mappings, &[], inherited);
}

fn apply_guest_mapping_env_with_evidence(
    cmd: &mut std::process::Command,
    wrapper: &[String],
    mappings: &[String],
    evidence: &[crate::pads::SdlMappingEvidence],
    inherited: impl Fn(&str) -> Option<std::ffi::OsString>,
) {
    if mappings.is_empty() || (!evidence.is_empty() && evidence.len() != mappings.len())
        // Command tracks absence, set (including empty), and env_remove
        // separately. Any recorded operation is an explicit choice.
        || cmd.get_envs().any(|(key, _)| key == SDL_MAPPING || key == SDL_MAPPING_FILE)
        || super::odin_wrapper::wrapper_declares_env(wrapper, &[SDL_MAPPING, SDL_MAPPING_FILE])
        || inherited(SDL_MAPPING_FILE).is_some()
    {
        return;
    }
    let existing = inherited(SDL_MAPPING);
    if existing.as_ref().is_some_and(|value| value.is_empty()) {
        return;
    }
    if let Some(value) = merge_with_evidence(existing.unwrap_or_default().as_os_str(), mappings, evidence) {
        cmd.env(SDL_MAPPING, value);
    }
}

fn guid(line: &str) -> Option<String> {
    let mut fields = line.split(',');
    let id = fields.next()?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    fields.next()?; // Device name, not a binding.
    let mut id = id.to_ascii_lowercase();
    // SDL stores a nonzero CRC in bytes 2..4, little-endian. Mappings
    // exported with those bytes zero can carry the same CRC as metadata.
    let mut tags = fields.filter_map(|f| {
        let (name, value) = f.split_once(':')?;
        name.eq_ignore_ascii_case("crc").then_some(value)
    });
    if let Some(hex) = tags.next() {
        if tags.next().is_some() || hex.len() != 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let crc = u16::from_str_radix(hex, 16).ok()?;
        let embedded = format!("{:04x}", crc.swap_bytes());
        if &id[4..8] != "0000" && id[4..8] != embedded {
            return None;
        }
        id.replace_range(4..8, &embedded);
    }
    Some(id)
}

// Projection and the final merge must agree about every inherited
// record. Skipping an ambiguous key could append a second mapping for it.
fn inherited_guids(existing: &str) -> Option<BTreeSet<String>> {
    existing.lines().map(str::trim).filter(|s| !s.is_empty()).map(guid).collect()
}

/// A parseable inherited database protects its own devices. A different
/// connected controller may still use the layout chosen for this game.
/// Change only the caller's private copy of the launch inventory.
pub(super) fn may_project(
    inherited: Option<&std::ffi::OsStr>,
    summary: &mut crate::pads::ConnectedPadSummary,
) -> bool {
    let Some(value) = inherited else { return true };
    let Some(existing) = value.to_str() else { return false };
    let Some(protected) = inherited_guids(existing) else { return false };
    if protected.is_empty() || summary.sdl_mapping_families.len() != summary.sdl_mappings.len()
        || !summary.sdl_evidence_aligned()
    {
        return false;
    }
    // Inherited devices will never be appended by merge. Remove them
    // from this private snapshot before apply checks for duplicate GUIDs,
    // otherwise two variants of a protected pad cancel every other swap.
    for i in (0..summary.sdl_mappings.len()).rev() {
        let Some(key) = guid(&summary.sdl_mappings[i]) else { return false };
        if protected.contains(&key) {
            summary.sdl_mappings.remove(i);
            summary.sdl_mapping_families.remove(i);
            if !summary.sdl_mapping_evidence.is_empty() {
                summary.sdl_mapping_evidence.remove(i);
            }
        }
    }
    summary.sdl_mapping_families.iter().any(Option::is_some)
}

/// SDL replaces earlier records for the same GUID. Leave inherited records
/// intact and append only other detected devices to this child environment.
/// Enforces a fail-closed guard on every candidate line after repair: any line
/// still lacking all four stick axes or containing out-of-range/conflicting
/// indices is logged at `WARN` and dropped.
pub(super) fn merge(inherited: &std::ffi::OsStr, mappings: &[String]) -> Option<String> {
    merge_with_evidence(inherited, mappings, &[])
}

fn prepare_mapping<'a>(
    line: &'a str, evidence: Option<&crate::pads::SdlMappingEvidence>,
) -> Option<std::borrow::Cow<'a, str>> {
    match evidence {
        Some(proof) => proof.launch_line(line),
        // A legacy inventory lacks physical evidence, exactly like an explicit
        // default witness. Use the same private launch normalization without
        // fabricating a layout or changing the inventory evidence vector.
        None => crate::pads::SdlMappingEvidence::default().launch_line(line),
    }
}

fn merge_with_evidence(
    inherited: &std::ffi::OsStr, mappings: &[String], evidence: &[crate::pads::SdlMappingEvidence],
) -> Option<String> {
    if !evidence.is_empty() && evidence.len() != mappings.len() {
        return None;
    }
    let existing = inherited.to_str()?;
    let mut protected = inherited_guids(existing)?;
    let repaired: Vec<Option<std::borrow::Cow<'_, str>>> = mappings
        .iter().enumerate()
        .map(|(i, line)| prepare_mapping(line, evidence.get(i)))
        .collect();
    // Projection may have rolled back to the raw inventory. Do not give
    // whichever of two conflicting records happened to come last priority.
    let mut seen = BTreeMap::new();
    for (i, line) in repaired.iter().enumerate() {
        let Some(line) = line else {
            // Conflicting evidence is not missing evidence. Also protect any
            // other row with this GUID, so it cannot impersonate this device.
            if let Some(id) = guid(&mappings[i]) {
                protected.insert(id);
            }
            continue;
        };
        if let Some(id) = guid(line)
            && let Some(other) = seen.insert(id.clone(), (line.as_ref(), evidence.get(i)))
            && other != (line.as_ref(), evidence.get(i))
        {
            protected.insert(id);
        }
    }
    let mut value = existing.to_owned();
    let mut added = BTreeSet::new();
    for (i, line) in repaired.iter().enumerate() {
        let Some(line) = line else { continue };
        let line = line.as_ref();
        if line.chars().any(char::is_control) {
            tracing::warn!("dropping SDL_GAMECONTROLLERCONFIG candidate line with control characters");
            continue;
        }
        let Some(id) = guid(line) else {
            tracing::warn!("dropping SDL_GAMECONTROLLERCONFIG candidate line with invalid GUID");
            continue;
        };
        if protected.contains(&id) {
            continue;
        }
        let valid = super::validate_candidate_sdl_mapping(line).and_then(|()| {
            evidence.get(i).map_or(Ok(()), |proof| proof.validate_launch_line(line))
        });
        if let Err(reason) = valid {
            tracing::warn!(guid = %id, reason, "dropping malformed SDL_GAMECONTROLLERCONFIG candidate line (fail-closed)");
            continue;
        }
        if !added.insert(line) {
            continue;
        }
        if !value.is_empty() && !value.ends_with('\n') {
            value.push('\n');
        }
        value.push_str(line);
    }
    (!added.is_empty()).then_some(value)
}

fn remap(line: &str, map: &Permutation) -> Option<String> {
    if line.chars().any(char::is_control) {
        return None;
    }
    let mut fields = line.split(',');
    let guid = fields.next()?;
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = format!("{guid},{}", fields.next()?);
    let mut seen = BTreeSet::new();
    let mut sources = BTreeSet::new();
    for field in fields {
        out.push(',');
        if let Some((name, physical)) = field.split_once(':')
            && let Some((logical, target)) = map.get_key_value(name.to_ascii_lowercase().as_str())
        {
            // Only change logical names. Physical inputs, GUID, platform,
            // metadata, axes and the order of all fields stay intact.
            let source = if let Some(n) = physical.strip_prefix('b') {
                if !n.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                format!("b{}", n.parse::<u16>().ok()?)
            } else if matches!(physical.as_bytes(), [b'h', b'0'..=b'9', b'.', b'1' | b'2' | b'4' | b'8']) {
                physical.to_owned()
            } else {
                return None;
            };
            if !seen.insert(*logical) || !sources.insert(source) {
                return None;
            }
            out.push_str(target);
            out.push(':');
            out.push_str(physical);
        } else {
            out.push_str(field);
        }
    }
    (seen.len() == map.len()).then_some(out)
}

/// Apply only to enabled families in this launch-local snapshot.
#[cfg(test)]
pub(super) fn apply(
    summary: &mut crate::pads::ConnectedPadSummary,
    mode: u8,
    families: &crate::pads::FamilyToggles,
    selected: impl FnOnce() -> Option<LayoutDocument>,
) {
    let _ = apply_tracking(summary, mode, families, selected);
}

/// Apply non-identity per-game digital swaps to enabled families in this
/// launch-local snapshot, returning a parallel flag vector indicating which
/// entries were actually remapped (non-identity).
pub(super) fn apply_tracking(
    summary: &mut crate::pads::ConnectedPadSummary,
    mode: u8,
    families: &crate::pads::FamilyToggles,
    selected: impl FnOnce() -> Option<LayoutDocument>,
) -> Vec<bool> {
    let none = vec![false; summary.sdl_mappings.len()];
    // Older snapshots may only contain family counts. Use their conservative
    // rule when the mapping-to-family association cannot be established.
    if !crate::pads::resolve_steam_input(mode, families).enabled
        || !summary.sdl_active || summary.sdl_mappings.is_empty() || summary.total == 0
        || !summary.sdl_evidence_aligned()
    {
        return none;
    }
    let typed = &summary.sdl_mapping_families;
    if typed.is_empty() {
        if summary.total != summary.xbox_enabled + summary.non_xbox_enabled
            || (summary.xbox_enabled != 0 && !families.xbox)
            || (summary.non_xbox_enabled != 0 && !(families.playstation && families.switch_pro && families.generic))
        {
            return none;
        }
    } else if typed.len() != summary.sdl_mappings.len() || !typed.iter().any(|f| f.is_some_and(|family| families.is_enabled(family))) {
        return none;
    }

    let Some(map) = selected().as_ref().and_then(permutation) else { return none };
    let mut guids = BTreeSet::new();
    let mut mapped = Vec::with_capacity(summary.sdl_mappings.len());
    let mut remapped = Vec::with_capacity(summary.sdl_mappings.len());
    for (i, line) in summary.sdl_mappings.iter().enumerate() {
        let Some(key) = guid(line) else { return none };
        if !guids.insert(key) {
            return none;
        }
        if let Some(family) = typed.get(i)
            && !family.is_some_and(|f| families.is_enabled(f))
        {
            mapped.push(line.clone());
            remapped.push(false);
            continue;
        }
        let Some(sanitized) = prepare_mapping(line, summary.sdl_mapping_evidence.get(i)) else { return none };
        let Some(next) = remap(&sanitized, &map) else { return none };
        let changed = next != sanitized.as_ref();
        mapped.push(next);
        remapped.push(changed);
    }
    summary.sdl_mappings = mapped;
    remapped
}

/// On-demand `SDL_GAMECONTROLLERCONFIG` emission policy (`RE-4 §4.1`):
/// emit a detected controller's mapping ONLY when:
/// - `odin_binding::apply_tracking` produced an actual non-identity key remap, OR
/// - the device is a non-standard generic gamepad (NOT standard first-party
///   `045e:*` / `054c:*` / `057e:*` / `28de:*`).
///
/// Un-remapped standard Xbox 360 / Xbox Series / DualSense / Switch Pro /
/// Steam Deck gamepads are omitted so in-game SDL2/SDL3 and Proton `winebus.sys`
/// read native kernel `evdev`/HIDAPI directly.
fn on_demand_indices<'a>(
    mappings: &'a [String], remapped: &'a [bool],
) -> impl Iterator<Item = usize> + 'a {
    mappings.iter().enumerate().filter_map(|(i, line)| {
        let is_remapped = remapped.get(i).copied().unwrap_or(false);
        (is_remapped || !super::is_standard_sdl_gamepad_line(line)).then_some(i)
    })
}

pub(super) fn select_on_demand_mappings(mappings: &[String], remapped: &[bool]) -> Vec<String> {
    on_demand_indices(mappings, remapped).map(|i| mappings[i].clone()).collect()
}

/// Unified ARM64 launch-time `SDL_GAMECONTROLLERCONFIG` pipeline shared by both
/// `spawn()` and `spawn_with_steamclient()`.
///
/// Enforces:
/// 1. Explicit user launch options / wrapper / inherited `SDL_GAMECONTROLLERCONFIG*`
///    always win (never clobbered).
/// 2. `may_project` + `apply_tracking` run on the caller's private snapshot.
/// 3. On-demand filtering drops un-remapped standard `045e:*` / `054c:*` /
///    `057e:*` / `28de:*` gamepads while keeping remapped devices and
///    non-standard generic gamepads.
/// 4. `apply_guest_mapping_env` (`merge`) repairs and runs the fail-closed
///    validator, logging `WARN` and dropping any malformed candidate line.
pub(super) fn apply_launch_mapping_env(
    cmd: &mut std::process::Command,
    opts: &super::UserOptions,
    mut summary: crate::pads::ConnectedPadSummary,
    mode: u8,
    families: &crate::pads::FamilyToggles,
    selected: impl FnOnce() -> Option<LayoutDocument>,
    inherited: impl Fn(&str) -> Option<std::ffi::OsString>,
) {
    if summary.sdl_mappings.is_empty() || !summary.sdl_evidence_aligned()
        || cmd.get_envs().any(|(key, _)| key == SDL_MAPPING || key == SDL_MAPPING_FILE)
        || opts.env.iter().any(|(name, _)| name == SDL_MAPPING || name == SDL_MAPPING_FILE)
        || super::odin_wrapper::wrapper_declares_env(&opts.wrapper, &[SDL_MAPPING, SDL_MAPPING_FILE])
        || wrapper_sets(&opts.wrapper, SDL_MAPPING)
        || wrapper_sets(&opts.wrapper, SDL_MAPPING_FILE)
        || inherited(SDL_MAPPING_FILE).is_some()
    {
        return;
    }
    let existing = inherited(SDL_MAPPING);
    if existing.as_ref().is_some_and(|value| value.is_empty()) {
        return;
    }
    let remapped = if may_project(existing.as_deref(), &mut summary) {
        apply_tracking(&mut summary, mode, families, selected)
    } else {
        vec![false; summary.sdl_mappings.len()]
    };
    let mut on_demand = Vec::new();
    let mut evidence = Vec::new();
    for i in on_demand_indices(&summary.sdl_mappings, &remapped) {
        on_demand.push(summary.sdl_mappings[i].clone());
        if let Some(proof) = summary.sdl_mapping_evidence.get(i) {
            evidence.push(proof.clone());
        }
    }
    apply_guest_mapping_env_with_evidence(cmd, &opts.wrapper, &on_demand, &evidence, inherited);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_m27a_actual_wrapper_reservations_reach_final_profile_exporter() {
        use crate::perf_profile::{apply_profile_to_command_recording_limit, FpsLimit,
            PerformanceProfile, ScalingFilter, ScalingMode, SCALING_MODE_HINT, HALF_RATE_HINT};
        let profile = PerformanceProfile { fps_limit: FpsLimit::Fps60,
            scaling_filter: ScalingFilter::Fsr, sharpness: 4,
            scaling_mode: ScalingMode::Fill, half_rate_shading: true,
            ..Default::default() };
        // Same real predicate as launch.rs after opts.wrap_for_game and
        // odin_scope; the final Command snapshot need not expose nested env
        // operands. No process or actual hardware is started here.
        let wrapper = ["mangohud", "env", "-u", "DXVK_FRAME_RATE",
            "--unset=WINE_FULLSCREEN_FSR", "AURORA_PERF_SCALING_MODE=fit",
            "AURORA_PERF_HALF_RATE_SHADING=0"].map(String::from);
        for key in ["DXVK_FRAME_RATE", "WINE_FULLSCREEN_FSR", SCALING_MODE_HINT, HALF_RATE_HINT] {
            assert!(super::super::wrapper_touches_env_key(&wrapper, key), "{key}");
        }
        let mut cmd = std::process::Command::new("synthetic-outer");
        cmd.arg("synthetic-never-spawned");
        let receipt = apply_profile_to_command_recording_limit(&mut cmd, &profile,
            &Default::default(), &[], None, |key| super::super::wrapper_touches_env_key(&wrapper, key));
        assert_eq!((receipt.dxvk, receipt.mangohud), (None, None));
        for key in ["DXVK_FRAME_RATE", "WINE_FULLSCREEN_FSR", "WINE_FULLSCREEN_FSR_STRENGTH",
            "WINE_FULLSCREEN_INTEGER_SCALING", SCALING_MODE_HINT, HALF_RATE_HINT] {
            assert_eq!(command_value(&cmd, key), None, "{key}");
        }
        assert_eq!(command_value(&cmd, "AURORA_PERF_FPS_LIMIT").flatten().and_then(std::ffi::OsStr::to_str),
            Some("60")); // selected intent, not applied cap
    }

    #[test]
    fn explicit_wrapper_file_prevents_a_second_layout() {
        let key = "SDL_GAMECONTROLLERCONFIG_FILE";
        let wrapper = ["/usr/bin/env".into(), "--".into(), format!("{key}=a=b")];
        assert!(wrapper_sets(&wrapper, key));
        assert!(!wrapper_sets(&wrapper, "SDL_GAMECONTROLLERCONFIG"));
        assert!(!wrapper_sets(&[format!("OTHER={key}=ignored")], key));
    }

    use Control::*;

    const LINE: &str = "03000000000000000000000000000000,Demo,a:b1,b:b0,x:b2,leftx:a0,guide:b8,platform:Linux,";

    fn command_value<'a>(
        cmd: &'a std::process::Command, key: &str,
    ) -> Option<Option<&'a std::ffi::OsStr>> {
        cmd.get_envs().find(|(name, _)| *name == key).map(|(_, value)| value)
    }

    #[test]
    fn guest_mapping_respects_final_wrapped_explicit_value_empty_file_and_removal() {
        use super::super::UserOptions;
        use std::{ffi::OsStr, process::Command};
        let mappings = [LINE.to_string()];
        let explicit = LINE.replace("a:b1", "a:b8");
        for (key, value) in [
            (SDL_MAPPING, explicit.as_str()),
            (SDL_MAPPING, ""),
            (SDL_MAPPING_FILE, "/synthetic/not-opened.txt"),
            (SDL_MAPPING_FILE, ""),
        ] {
            let raw = format!("{key}='{value}' /usr/bin/env -- LANG=fixture %command%");
            let opts = UserOptions::parse(&raw);
            let mut cmd = opts.wrap(Command::new("/inert/game"));
            assert_eq!(command_value(&cmd, key), Some(Some(OsStr::new(value))));
            apply_guest_mapping_env(&mut cmd, &opts.wrapper, &mappings, |_| panic!("explicit choice"));
            assert_eq!(command_value(&cmd, key), Some(Some(OsStr::new(value))));
            if key == SDL_MAPPING_FILE {
                assert_eq!(command_value(&cmd, SDL_MAPPING), None, "FILE is the explicit provider");
            }
        }

        for key in [SDL_MAPPING, SDL_MAPPING_FILE] {
            let opts = UserOptions::parse("/usr/bin/env -- LANG=fixture %command%");
            let mut base = Command::new("/inert/game");
            base.env_remove(key).env("SDL_GAMECONTROLLER_IGNORE_DEVICES", "synthetic");
            let mut cmd = opts.wrap(base);
            assert_eq!(command_value(&cmd, key), Some(None));
            apply_guest_mapping_env(&mut cmd, &opts.wrapper, &mappings, |_| panic!("explicit removal"));
            assert_eq!(command_value(&cmd, key), Some(None));
            assert_eq!(command_value(&cmd, "SDL_GAMECONTROLLER_IGNORE_DEVICES"), Some(Some(OsStr::new("synthetic"))));
            if key == SDL_MAPPING_FILE {
                assert_eq!(command_value(&cmd, SDL_MAPPING), None);
            }
        }

        // Reproduce the old path using its actual post-wrap helper and a
        // synthetic ambient value. No environment mutation or process spawn.
        let opts = UserOptions::parse(&format!("{SDL_MAPPING}='{explicit}' %command%"));
        let mut overwritten = opts.wrap(Command::new("/inert/game"));
        super::super::apply_legacy_sdl_mapping_env(&mut overwritten, &mappings, || None);
        assert_eq!(command_value(&overwritten, SDL_MAPPING), Some(Some(OsStr::new(LINE))));
        assert_ne!(command_value(&overwritten, SDL_MAPPING), Some(Some(OsStr::new(&explicit))));
        let mut removed = Command::new("/inert/game");
        removed.env_remove(SDL_MAPPING);
        let mut resurrected = UserOptions::default().wrap(removed);
        super::super::apply_legacy_sdl_mapping_env(&mut resurrected, &mappings, || None);
        assert_eq!(command_value(&resurrected, SDL_MAPPING), Some(Some(OsStr::new(LINE))));
    }

    #[test]
    fn guest_mapping_keeps_defaults_through_the_existing_canonical_launch_wrappers() {
        use super::super::{UserOptions, odin_wrapper};
        use std::{ffi::{OsStr, OsString}, process::Command};
        let mappings = [LINE.to_string()];
        for (options, program) in [
            ("armada-run %command%", "/usr/bin/armada-run"),
            ("gamemoderun %command%", "/usr/bin/gamemoderun"),
            ("odin3-npu-run %command%", "/usr/bin/odin3-npu-run"),
            ("npu-run %command%", "/usr/bin/npu-run"),
            ("lsfg-vk %command%", "/usr/bin/lsfg-vk"),
            ("vela %command%", "/usr/bin/vela"),
            ("vela-run %command%", "/usr/bin/vela-run"),
            ("vela-launch %command%", "/usr/bin/vela-launch"),
            ("mangohud --dlsym %command%", "/usr/bin/mangohud"),
            ("GAME_FIXTURE=1 armada-run gamemoderun env -- LANG=fixture %command% SDL_GAMECONTROLLERCONFIG=game-argv", "/usr/bin/armada-run"),
        ] {
            let opts = odin_wrapper::check(UserOptions::parse(options), |_| true, || false)
                .expect("the existing ARM policy must accept and canonicalize this wrapper");
            let mut cmd = opts.wrap(Command::new("/inert/game"));
            assert_eq!(cmd.get_program(), OsStr::new(program));
            let argv: Vec<_> = cmd.get_args().map(OsStr::to_os_string).collect();
            assert_eq!(command_value(&cmd, SDL_MAPPING), None);
            apply_guest_mapping_env(&mut cmd, &opts.wrapper, &mappings, |_| None);
            assert_eq!(command_value(&cmd, SDL_MAPPING), Some(Some(OsStr::new(LINE))), "{options}");
            assert!(cmd.get_args().eq(argv.iter().map(OsString::as_os_str)));
        }
    }

    #[test]
    fn guest_mapping_leaves_explicit_wrapper_assignments_and_environment_unsets_untouched() {
        use super::super::{UserOptions, odin_wrapper};
        use std::{ffi::{OsStr, OsString}, process::Command};
        let mappings = [LINE.to_string()];
        for options in [
            format!("/usr/bin/env -- {SDL_MAPPING}='' %command%"),
            format!("gamemoderun env -- {SDL_MAPPING_FILE}=/synthetic/no-read %command%"),
        ] {
            let opts = odin_wrapper::check(UserOptions::parse(&options), |_| true, || false).unwrap();
            let mut cmd = opts.wrap(Command::new("/inert/game"));
            let argv: Vec<_> = cmd.get_args().map(OsStr::to_os_string).collect();
            apply_guest_mapping_env(&mut cmd, &opts.wrapper, &mappings, |_| panic!("wrapper override"));
            assert_eq!(command_value(&cmd, SDL_MAPPING), None);
            assert_eq!(command_value(&cmd, SDL_MAPPING_FILE), None);
            assert!(cmd.get_args().eq(argv.iter().map(OsString::as_os_str)));
        }

        // The current saved ARM wrapper policy still rejects env options
        // other than --. Probe the mapping helper on the actual raw
        // UserOptions::wrap result without accepting or executing the prefix.
        for options in [
            format!("/usr/bin/env -u {SDL_MAPPING} %command%"),
            format!("env -u{SDL_MAPPING} %command%"),
            format!("armada-run /usr/bin/env --unset {SDL_MAPPING} %command%"),
            format!("/usr/bin/env --unset={SDL_MAPPING_FILE} %command%"),
            "/usr/bin/env -i %command%".into(),
            "/usr/bin/env --ignore-environment %command%".into(),
            "/usr/bin/env - %command%".into(),
        ] {
            assert!(odin_wrapper::check(UserOptions::parse(&options), |_| true, || false).is_err(), "{options}");
            let opts = UserOptions::parse(&options);
            let mut cmd = opts.wrap(Command::new("/inert/game"));
            let argv: Vec<_> = cmd.get_args().map(OsStr::to_os_string).collect();
            apply_guest_mapping_env(&mut cmd, &opts.wrapper, &mappings, |_| panic!("explicit clear/unset"));
            assert_eq!(command_value(&cmd, SDL_MAPPING), None);
            assert_eq!(command_value(&cmd, SDL_MAPPING_FILE), None);
            assert!(cmd.get_args().eq(argv.iter().map(OsString::as_os_str)));
        }

        let opts = UserOptions::parse("/usr/bin/env -u FIXTURE_ONLY -- LANG=fixture /usr/bin/gamemoderun %command%");
        let mut cmd = opts.wrap(Command::new("/inert/game"));
        apply_guest_mapping_env(&mut cmd, &opts.wrapper, &mappings, |_| None);
        assert_eq!(command_value(&cmd, SDL_MAPPING), Some(Some(OsStr::new(LINE))));

        let opts = UserOptions::parse("/usr/bin/env -- LANG=fixture %command%");
        for value in ["", "/synthetic/no-read"] {
            let mut cmd = opts.wrap(Command::new("/inert/game"));
            apply_guest_mapping_env(&mut cmd, &opts.wrapper, &mappings, |key| {
                assert_eq!(key, SDL_MAPPING_FILE, "don't inspect mappings once FILE is present");
                Some(OsString::from(value))
            });
            assert_eq!(command_value(&cmd, SDL_MAPPING), None);
        }
    }

    #[test]
    fn guest_mapping_appends_only_unambiguous_guids_after_inherited_mapping() {
        use super::super::UserOptions;
        use std::{ffi::{OsStr, OsString}, process::Command};
        let exact = "03000000a11100000122000001000000,Twin,a:b4,b:b1,crc:1234,";
        let same = exact.replace("03000000", "03003412").replace("crc:1234,", "").replace("a:b4", "a:b5");
        let other = LINE.replacen("0300", "03bf", 1);
        let conflict = LINE.replacen("0300", "03af", 1);
        let defaults = [same.clone(), conflict.clone(), conflict.replace("a:b1", "a:b8"), other.clone(), other.clone()];
        let opts = UserOptions::parse("/usr/bin/env -- LANG=fixture %command% -novid");
        let baseline = |key: &str| (key == SDL_MAPPING).then(|| OsString::from(exact));
        let mut old = opts.wrap(Command::new("/inert/game"));
        super::super::apply_legacy_sdl_mapping_env(&mut old, &defaults, || Some(exact.to_string()));
        let old = command_value(&old, SDL_MAPPING).flatten().unwrap().to_str().unwrap();
        assert!(old.lines().any(|line| line == same), "old append lets the second CRC-equivalent row win");

        let mut candidate = opts.wrap(Command::new("/inert/game"));
        apply_guest_mapping_env(&mut candidate, &opts.wrapper, &defaults, baseline);
        let expected = format!("{exact}\n{other}");
        assert_eq!(command_value(&candidate, SDL_MAPPING), Some(Some(OsStr::new(&expected))));
        apply_guest_mapping_env(&mut candidate, &opts.wrapper, &defaults, |_| panic!("no duplicate on re-entry"));
        assert_eq!(command_value(&candidate, SDL_MAPPING), Some(Some(OsStr::new(&expected))));

        for inherited in ["", "unparseable synthetic mapping"] {
            let mut candidate = Command::new("/inert/game");
            apply_guest_mapping_env(&mut candidate, &[], &defaults, |key| {
                (key == SDL_MAPPING).then(|| OsString::from(inherited))
            });
            assert_eq!(command_value(&candidate, SDL_MAPPING), None, "leave that inherited value in place");
        }
        let mut without_parent = Command::new("/inert/game");
        apply_guest_mapping_env(&mut without_parent, &[], &[other.clone()], |_| None);
        assert_eq!(command_value(&without_parent, SDL_MAPPING), Some(Some(OsStr::new(&other))));
    }

    #[test]
    fn digital_cycles_are_simultaneous_and_preserve_metadata() {
        let mut doc = LayoutDocument::automatic();
        for (from, to) in [(A, B), (B, X), (X, A)] {
            doc.set_binding(from, &Output::Pad(to));
        }
        let map = permutation(&LayoutDocument::parse(&doc.write()).unwrap()).unwrap();
        assert_eq!(remap(LINE, &map), Some(LINE.replace("a:b1,b:b0,x:b2", "b:b1,x:b0,a:b2")));
        for malformed in [LINE.replace("a:b1,", ""), LINE.replace("b:b0", "b:b0,b:b1"), format!("{LINE}\n{LINE}")] {
            assert!(remap(&malformed, &map).is_none());
        }
    }

    #[test]
    fn no_partial_keyboard_gyro_or_ambiguous_mapping() {
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        assert!(permutation(&doc).is_none());
        doc.set_binding(B, &Output::Pad(A));
        for output in [Output::MouseMove, Output::Unassigned, Output::Key(32), Output::Pad(A)] {
            doc.set_binding(X, &output);
            assert!(permutation(&doc).is_none());
        }
        for text in [
            include_str!("../input_config/templates/gamepad.vdf"),
            include_str!("../input_config/templates/camera.vdf"),
            include_str!("../input_config/templates/keyboard.vdf"),
            include_str!("../input_config/templates/precision.vdf"),
        ] {
            assert!(permutation(&LayoutDocument::parse(text).unwrap()).is_none());
        }
    }

    #[test]
    fn per_game_disable_and_mixed_inventory_do_not_load_layouts() {
        use crate::pads::{ConnectedPadSummary, FamilyToggles};
        let mut summary = ConnectedPadSummary {
            total: 1, xbox_enabled: 1, sdl_active: true, sdl_mappings: vec![LINE.into()], ..Default::default()
        };
        let families = FamilyToggles::default();
        apply(&mut summary, 2, &families, || panic!("disabled"));
        summary.total = 2;
        apply(&mut summary, 1, &families, || panic!("mixed inventory"));
        assert_eq!(summary.sdl_mappings, [LINE]);
    }

    #[test]
    fn a_failed_device_or_duplicate_guid_rolls_back_the_whole_projection() {
        use crate::pads::{ConnectedPadSummary, FamilyToggles};
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        for second in [LINE.replace("Demo", "Other"), LINE.replace("0300", "0400").replace("b:b0,", "")] {
            let mut summary = ConnectedPadSummary {
                total: 2, xbox_enabled: 2, sdl_active: true, sdl_mappings: vec![LINE.into(), second], ..Default::default()
            };
            let original = summary.clone();
            apply(&mut summary, 1, &FamilyToggles::default(), || Some(doc.clone()));
            assert_eq!(summary, original);
        }
    }

    #[test]
    fn two_distinct_devices_use_their_own_physical_buttons() {
        use crate::pads::{ConnectedPadSummary, FamilyToggles};
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        let second = LINE.replace("0300", "0500").replace("a:b1,b:b0", "a:b7,b:b9");
        let mut summary = ConnectedPadSummary {
            total: 2, xbox_enabled: 1, non_xbox_enabled: 1, sdl_active: true,
            sdl_mappings: vec![LINE.into(), second], ..Default::default()
        };
        apply(&mut summary, 0, &FamilyToggles::default(), || Some(doc));
        assert!(summary.sdl_mappings[0].contains("b:b1,a:b0"));
        assert!(summary.sdl_mappings[1].contains("b:b7,a:b9"));
    }

    #[test]
    fn unsupported_entries_cannot_turn_into_a_partial_swap() {
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        let text = doc.write();
        let with_extra = text.replacen("\"aurora_bindings\"", "\"preset\" { \"id\" \"0\" } \"aurora_bindings\"", 1);
        assert!(permutation(&LayoutDocument::parse(&with_extra).unwrap()).is_none());
        let map = permutation(&doc).unwrap();
        for invalid in ["a:a1", "a:b", "a:b0", "a:b+1", "a:h0.3"] {
            assert!(remap(&LINE.replace("a:b1", invalid), &map).is_none());
        }
        assert!(remap(&LINE.replace("a:b1", "a:h0.2"), &map).unwrap().contains("b:h0.2"));
    }

    #[test]
    fn explicit_guid_wins_and_reimport_is_idempotent() {
        let first = LINE.replacen("0300", "03af", 1);
        let other = LINE.replacen("0300", "03bf", 1);
        let custom = first.replace("03af", "03AF").replace("a:b1", "a:b7");
        let injected = format!("{first}\n{other}");
        let inputs = [first, other.clone(), other.clone(), injected];
        let value = merge(custom.as_ref(), &inputs).unwrap();
        assert_eq!(value, format!("{custom}\n{other}"));
        assert!(merge(value.as_ref(), &inputs).is_none());
    }

    #[test]
    fn sdl_button_case_and_numeric_aliases_do_not_hide_duplicates() {
        let map = BTreeMap::from([("a", "b"), ("b", "a")]);
        let upper = LINE.replace("a:b1", "A:b1");
        assert_eq!(remap(&upper, &map), Some(LINE.replace("a:b1,b:b0", "b:b1,a:b0")));
        for ambiguous in ["a:b1,A:b3", "a:b00", "a:b999999999999999"] {
            assert!(remap(&LINE.replace("a:b1", ambiguous), &map).is_none());
        }
    }

    #[test]
    fn crc_keys_protect_user_overrides_without_collapsing_versions() {
        let base = "03000000a11100000122000001000000";
        let tagged = format!("{base},Twin,a:b4,b:b1,crc:1234,");
        let embedded = tagged.replace("03000000", "03003412").replace("crc:1234,", "");
        assert_eq!(guid(&tagged), guid(&embedded));
        assert_ne!(guid(&tagged), guid(&tagged.replace("1234", "4321")));
        assert_ne!(guid(&tagged), guid(&tagged.replace("01000000,", "02000000,")));
        assert!(merge(tagged.as_ref(), &[embedded.replace("a:b4", "a:b5")]).is_none());
    }

    #[test]
    fn raw_inventory_conflicts_do_not_reach_the_child_in_either_order() {
        let duplicate = LINE.replace("a:b1", "a:b7");
        let unrelated = LINE.replacen("0300", "0400", 1);
        let mut rows = vec![LINE.to_owned(), unrelated.clone(), duplicate, LINE.to_owned()];
        for _ in 0..2 {
            assert_eq!(merge("".as_ref(), &rows), Some(unrelated.clone()));
            rows.reverse();
        }
        let a = LINE.replace("Demo", "Demo,crc:1234");
        let b = LINE.replacen("03000000", "03003412", 1).replace("a:b1", "a:b7");
        assert_eq!(merge("".as_ref(), &[a, b]), None);
        assert_eq!(merge("".as_ref(), &[LINE.into(), LINE.into()]).as_deref(), Some(LINE));
    }

    #[test]
    fn inherited_assignment_only_blocks_its_own_controller() {
        use crate::pads::{ConnectedPadSummary, ControllerFamily, FamilyToggles};
        let other = LINE.replacen("0300", "0400", 1);
        let custom = LINE.replace("a:b1", "a:b8");
        let mut summary = ConnectedPadSummary {
            total: 2, sdl_active: true, xbox_enabled: 2,
            sdl_mappings: vec![LINE.into(), other.clone()],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox); 2],
            ..Default::default()
        };
        let original = summary.clone();
        assert!(may_project(Some(custom.as_ref()), &mut summary));
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        apply(&mut summary, 1, &FamilyToggles::default(), || Some(doc));
        let swapped = other.replace("a:b1,b:b0", "b:b1,a:b0");
        assert_eq!(merge(custom.as_ref(), &summary.sdl_mappings), Some(format!("{custom}\n{swapped}")));
        for value in ["", "unrecognized", &format!("{custom}\n{other}")] {
            assert!(!may_project(Some(value.as_ref()), &mut original.clone()));
        }
    }

    #[test]
    fn hotplug_conflict_on_inherited_guid_does_not_cancel_another_layout() {
        use crate::pads::{ConnectedPadSummary, ControllerFamily, FamilyToggles};
        let custom = LINE.replace("a:b1", "a:b8");
        let other = LINE.replacen("0300", "0400", 1);
        let live = ConnectedPadSummary {
            total: 3, sdl_active: true, xbox_enabled: 3,
            sdl_mappings: vec![LINE.into(), other.clone(), LINE.replace("a:b1", "a:b4")],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox); 3],
            ..Default::default()
        };
        let launch = |mode| {
            let mut snapshot = live.clone();
            assert!(may_project(Some(custom.as_ref()), &mut snapshot));
            apply(&mut snapshot, mode, &FamilyToggles::default(), || {
                let mut doc = LayoutDocument::automatic();
                doc.set_binding(A, &Output::Pad(B));
                doc.set_binding(B, &Output::Pad(A));
                Some(doc)
            });
            merge(custom.as_ref(), &snapshot.sdl_mappings).unwrap()
        };
        let swapped = other.replace("a:b1,b:b0", "b:b1,a:b0");
        assert_eq!(launch(1), format!("{custom}\n{swapped}"));
        assert_eq!(launch(2), format!("{custom}\n{other}"));
    }

    #[test]
    fn same_model_different_crc_respects_each_family() {
        use crate::pads::{ConnectedPadSummary, ControllerFamily, FamilyToggles};
        let a = "03000000a11100000122000001000000,Twin,a:b1,b:b0,crc:1234,";
        let b = a.replace("1234", "4321");
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        let mut summary = ConnectedPadSummary {
            total: 2, sdl_active: true, xbox_enabled: 1,
            sdl_mappings: vec![a.into(), b.clone()],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox), Some(ControllerFamily::Generic)],
            ..Default::default()
        };
        let cfg = FamilyToggles { generic: false, ..Default::default() };
        apply(&mut summary, 0, &cfg, || Some(doc));
        assert_eq!(summary.sdl_mappings, [a.replace("a:b1,b:b0", "b:b1,a:b0"), b]);
    }

    #[test]
    fn ambiguous_inherited_identity_never_gets_a_second_mapping() {
        use crate::pads::{ConnectedPadSummary, ControllerFamily};
        let id = LINE.replacen("03000000", "03003412", 1);
        for custom in [
            format!("{LINE}crc:1234,crc:4321,"),
            format!("{id}crc:4321,"),
            format!("{id}crc:1234,CRC:1234,"),
            format!("{id}crc:zzzz,"),
        ] {
            let mut summary = ConnectedPadSummary {
                sdl_mappings: vec![LINE.into(), LINE.replacen("0300", "0400", 1)],
                sdl_mapping_families: vec![Some(ControllerFamily::Xbox); 2],
                ..Default::default()
            };
            assert!(!may_project(Some(custom.as_ref()), &mut summary));
            assert_eq!(merge(custom.as_ref(), &summary.sdl_mappings), None);
        }
    }

    #[test]
    fn crc_alias_keeps_the_users_binding_after_a_device_change() {
        let embedded = LINE.replacen("03000000", "03003412", 1);
        let custom = format!("{}CRC:1234,", LINE.replace("a:b1", "a:b7"));
        assert_eq!(guid(&custom), guid(&embedded));
        assert_eq!(guid(&format!("{embedded}crc:1234,")), guid(&embedded));
        assert_eq!(merge(custom.as_ref(), &[embedded.clone()]), None);
        let replacement = embedded.replacen("3412", "7856", 1);
        for inventory in [
            vec![embedded.clone(), replacement.clone()],
            vec![replacement.clone(), embedded],
        ] {
            assert_eq!(merge(custom.as_ref(), &inventory), Some(format!("{custom}\n{replacement}")));
        }
    }

    #[test]
    fn xb360_launch_injection_repairs_missing_axes_and_hat_dpad_never_emits_dpup_b9_b12() {
        use crate::pads::{ConnectedPadSummary, ControllerFamily, FamilyToggles};
        use std::process::Command;

        let broken_xb360 = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,back:b6,dpdown:b10,dpleft:b11,dpright:b12,dpup:b9,guide:b8,leftshoulder:b4,rightshoulder:b5,start:b7,x:b2,y:b3,platform:Linux,";

        // 1. Direct ARM guest launch env injection via `apply_guest_mapping_env`
        let mut cmd = Command::new("/inert/game");
        apply_guest_mapping_env(&mut cmd, &[], &[broken_xb360.to_owned()], |_| None);
        let injected = command_value(&cmd, SDL_MAPPING)
            .flatten()
            .and_then(|v| v.to_str())
            .expect("SDL_GAMECONTROLLERCONFIG injected");
        for required in [
            "a:b0", "b:b1", "x:b2", "y:b3",
            "back:b6", "guide:b8", "start:b7",
            "leftshoulder:b4", "rightshoulder:b5",
            "leftstick:b9", "rightstick:b10",
            "dpup:h0.1", "dpdown:h0.4", "dpleft:h0.8", "dpright:h0.2",
            "leftx:a0", "lefty:a1", "rightx:a3", "righty:a4",
            "lefttrigger:a2", "righttrigger:a5",
            "platform:Linux",
        ] {
            assert!(injected.contains(required), "missing {required} in {injected}");
        }
        for forbidden in ["dpup:b9", "dpdown:b10", "dpleft:b11", "dpright:b12"] {
            assert!(!injected.contains(forbidden), "unexpected {forbidden} in {injected}");
        }

        // 2. Per-game digital swap (A<->B + Up<->Down) repairs broken 045e:028e
        //    first and preserves all 6 axes, stick clicks, and swapped hat D-pad.
        let mut summary = ConnectedPadSummary {
            total: 1,
            xbox_enabled: 1,
            sdl_active: true,
            sdl_mappings: vec![broken_xb360.to_owned()],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox)],
            ..Default::default()
        };
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        doc.set_binding(Up, &Output::Pad(Down));
        doc.set_binding(Down, &Output::Pad(Up));
        apply(&mut summary, 1, &FamilyToggles::default(), || Some(doc));
        let merged = merge("".as_ref(), &summary.sdl_mappings).expect("merged xb360 mapping");
        assert!(merged.contains("b:b0") && merged.contains("a:b1"), "{merged}");
        assert!(merged.contains("dpdown:h0.1") && merged.contains("dpup:h0.4"), "{merged}");
        assert!(merged.contains("dpleft:h0.8") && merged.contains("dpright:h0.2"), "{merged}");
        assert!(merged.contains("leftstick:b9") && merged.contains("rightstick:b10"), "{merged}");
        for axis in ["leftx:a0", "lefty:a1", "rightx:a3", "righty:a4", "lefttrigger:a2", "righttrigger:a5"] {
            assert!(merged.contains(axis), "missing {axis} after swap in {merged}");
        }
        assert!(!merged.contains("dpup:b9") && !merged.contains("dpdown:b10"), "{merged}");

        // 3. Explicit inherited override for the same 045e:028e GUID still wins.
        let custom_inherited = "030093c45e0400008e02000001000000,Custom 360,a:b1,b:b0,leftx:a0,platform:Linux,";
        assert_eq!(merge(custom_inherited.as_ref(), &[broken_xb360.to_owned()]), None);

        // 4. Legacy launch route (`apply_legacy_sdl_mapping_env`) also repairs broken 045e:028e.
        let mut legacy = Command::new("/inert/game");
        super::super::apply_legacy_sdl_mapping_env(&mut legacy, &[broken_xb360.to_owned()], || None);
        let legacy_val = command_value(&legacy, SDL_MAPPING)
            .flatten()
            .and_then(|v| v.to_str())
            .expect("legacy SDL_GAMECONTROLLERCONFIG");
        assert!(legacy_val.contains("leftx:a0") && legacy_val.contains("righttrigger:a5"), "{legacy_val}");
        assert!(legacy_val.contains("dpup:h0.1") && legacy_val.contains("dpright:h0.2"), "{legacy_val}");
        assert!(!legacy_val.contains("dpup:b9") && !legacy_val.contains("dpright:b12"), "{legacy_val}");
    }

    #[test]
    fn re4_on_demand_omits_unremapped_standard_gamepads_and_emits_remapped_or_generic() {
        use super::super::UserOptions;
        use crate::pads::{ConnectedPadSummary, ControllerFamily, FamilyToggles};
        use std::{ffi::OsString, process::Command};

        let xb360 = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,x:b2,y:b3,back:b6,guide:b8,start:b7,leftstick:b9,rightstick:b10,leftshoulder:b4,rightshoulder:b5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let ds5 = "030000004c050000e60c000011810000,DualSense,a:b0,b:b1,x:b3,y:b2,back:b8,start:b9,guide:b10,leftstick:b11,rightstick:b12,leftshoulder:b4,rightshoulder:b5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let switch_pro = "030000007e0500000920000011810000,Switch Pro,a:b0,b:b1,x:b2,y:b3,back:b8,start:b9,guide:b10,leftstick:b11,rightstick:b12,leftshoulder:b4,rightshoulder:b5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let deck = "03000000de280000f012000011010000,Steam Deck,a:b0,b:b1,x:b2,y:b3,back:b6,start:b7,guide:b8,leftstick:b9,rightstick:b10,leftshoulder:b4,rightshoulder:b5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let generic = "03000000790000000600000010010000,Generic USB Pad,a:b0,b:b1,x:b2,y:b3,leftx:a0,lefty:a1,rightx:a2,righty:a3,platform:Linux,";

        // 1. Un-remapped standard pads (Xbox 360, DualSense, Switch Pro, Steam Deck) -> NEVER injected!
        let standard_only = ConnectedPadSummary {
            total: 4,
            sdl_active: true,
            xbox_enabled: 2,
            non_xbox_enabled: 2,
            sdl_mappings: vec![xb360.into(), ds5.into(), switch_pro.into(), deck.into()],
            sdl_mapping_families: vec![
                Some(ControllerFamily::Xbox),
                Some(ControllerFamily::PlayStation),
                Some(ControllerFamily::SwitchPro),
                Some(ControllerFamily::Xbox),
            ],
            ..Default::default()
        };
        let mut cmd = Command::new("/inert/game");
        apply_launch_mapping_env(
            &mut cmd,
            &UserOptions::default(),
            standard_only.clone(),
            1,
            &FamilyToggles::default(),
            || None,
            |_| None,
        );
        assert_eq!(command_value(&cmd, SDL_MAPPING), None);

        // 2. Mixed inventory (un-remapped standard Xbox 360 + non-standard generic):
        //    ONLY the generic pad is emitted!
        let mixed = ConnectedPadSummary {
            total: 2,
            sdl_active: true,
            xbox_enabled: 1,
            non_xbox_enabled: 1,
            sdl_mappings: vec![xb360.into(), generic.into()],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox), Some(ControllerFamily::Generic)],
            ..Default::default()
        };
        let mut cmd = Command::new("/inert/game");
        apply_launch_mapping_env(
            &mut cmd,
            &UserOptions::default(),
            mixed,
            1,
            &FamilyToggles::default(),
            || None,
            |_| None,
        );
        let injected = command_value(&cmd, SDL_MAPPING)
            .flatten()
            .and_then(|v| v.to_str())
            .expect("generic pad emitted");
        assert_eq!(injected, generic);

        // 3. Broken 045e:028e WITH an active non-identity remap (A<->B):
        //    repaired via EvdevGamepadLayout FIRST, remapped, and emitted!
        let broken_xb360 = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,back:b6,dpdown:b10,dpleft:b11,dpright:b12,dpup:b9,guide:b8,leftshoulder:b4,rightshoulder:b5,start:b7,x:b2,y:b3,platform:Linux,";
        let broken_summary = ConnectedPadSummary {
            total: 1,
            sdl_active: true,
            xbox_enabled: 1,
            sdl_mappings: vec![broken_xb360.into()],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox)],
            ..Default::default()
        };
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        let mut cmd = Command::new("/inert/game");
        apply_launch_mapping_env(
            &mut cmd,
            &UserOptions::default(),
            broken_summary,
            1,
            &FamilyToggles::default(),
            || Some(doc),
            |_| None,
        );
        let remapped_val = command_value(&cmd, SDL_MAPPING)
            .flatten()
            .and_then(|v| v.to_str())
            .expect("remapped xb360 emitted");
        assert!(remapped_val.contains("b:b0") && remapped_val.contains("a:b1"), "{remapped_val}");
        assert!(remapped_val.contains("leftx:a0") && remapped_val.contains("righty:a4"), "{remapped_val}");
        assert!(remapped_val.contains("dpup:h0.1") && !remapped_val.contains("dpup:b9"), "{remapped_val}");

        // 4. User explicit Launch Options / inherited env is NEVER clobbered.
        let explicit_opts = UserOptions::parse(&format!("{SDL_MAPPING}='{generic}' %command%"));
        let mut cmd = explicit_opts.wrap(Command::new("/inert/game"));
        apply_launch_mapping_env(
            &mut cmd,
            &explicit_opts,
            standard_only,
            1,
            &FamilyToggles::default(),
            || panic!("explicit user SDL_GAMECONTROLLERCONFIG must short-circuit"),
            |_| panic!("explicit user SDL_GAMECONTROLLERCONFIG must not inspect inherited env"),
        );
        assert_eq!(
            command_value(&cmd, SDL_MAPPING).flatten().and_then(|v| v.to_str()),
            Some(generic)
        );

        // Inherited user config is preserved untouched when only un-remapped standard pad is present.
        let mut cmd = Command::new("/inert/game");
        let inherited_custom = "03000000112200003344000001000000,User Pad,a:b0,leftx:a0,platform:Linux,";
        let std_one = ConnectedPadSummary {
            total: 1,
            sdl_active: true,
            xbox_enabled: 1,
            sdl_mappings: vec![xb360.into()],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox)],
            ..Default::default()
        };
        apply_launch_mapping_env(
            &mut cmd,
            &UserOptions::default(),
            std_one,
            1,
            &FamilyToggles::default(),
            || None,
            |key| (key == SDL_MAPPING).then(|| OsString::from(inherited_custom)),
        );
        // No override written to Command, so child cleanly inherits parent's SDL_GAMECONTROLLERCONFIG.
        assert_eq!(command_value(&cmd, SDL_MAPPING), None);
    }

    #[test]
    fn re4_fail_closed_drops_malformed_candidates_lacking_axes_or_with_conflicts() {
        use std::process::Command;

        let missing_all_sticks = "03000000dead0000beef000001000000,Broken Generic,a:b0,b:b1,x:b2,y:b3,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,";
        let conflicting_btn = "03000000dead0000beef000002000000,Conflict Pad,a:b0,b:b1,dpup:b9,leftstick:b9,leftx:a0,lefty:a1,rightx:a3,righty:a4,platform:Linux,";
        let out_of_range_axis = "03000000dead0000beef000003000000,OOB Pad,a:b0,b:b1,leftx:a99,lefty:a1,rightx:a3,righty:a4,platform:Linux,";
        let healthy_generic = "03000000790000000600000010010000,Healthy Generic,a:b0,b:b1,leftx:a0,lefty:a1,rightx:a2,righty:a3,platform:Linux,";

        // 1. All malformed candidates -> dropped fail-closed, SDL_GAMECONTROLLERCONFIG stays unset.
        let all_bad = vec![
            missing_all_sticks.to_owned(),
            conflicting_btn.to_owned(),
            out_of_range_axis.to_owned(),
        ];
        assert_eq!(merge("".as_ref(), &all_bad), None);

        let mut guest_cmd = Command::new("/inert/game");
        apply_guest_mapping_env(&mut guest_cmd, &[], &all_bad, |_| None);
        assert_eq!(command_value(&guest_cmd, SDL_MAPPING), None);

        let filtered_bad = super::super::filter_and_validate_on_demand_mappings(&all_bad);
        assert!(filtered_bad.is_empty());

        // 2. Mixed bad + healthy candidates -> only healthy candidate survives!
        let mut mixed = all_bad;
        mixed.push(healthy_generic.to_owned());
        assert_eq!(merge("".as_ref(), &mixed).as_deref(), Some(healthy_generic));

        let filtered_mixed = super::super::filter_and_validate_on_demand_mappings(&mixed);
        assert_eq!(filtered_mixed, vec![healthy_generic.to_owned()]);

        // Standard un-remapped Xbox 360 is also filtered out by on-demand guard.
        let std_xb360 = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,x:b2,y:b3,back:b6,guide:b8,start:b7,leftstick:b9,rightstick:b10,leftshoulder:b4,rightshoulder:b5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let mut mixed_with_std = mixed;
        mixed_with_std.push(std_xb360.to_owned());
        assert_eq!(
            super::super::filter_and_validate_on_demand_mappings(&mixed_with_std),
            vec![healthy_generic.to_owned()]
        );
    }

    fn m53f_pad_summary(
        guid: &str, caps: Option<&str>, raw_fields: &str,
    ) -> crate::pads::ConnectedPadSummary {
        use crate::pads::{ConnectedPadSummary, ControllerFamily, EvdevGamepadLayout, sanitize_observed_sdl_mapping};
        let layout = caps.map(|caps| EvdevGamepadLayout::from_sysfs_caps(
            "7cdb000000000000 0 0 0 0", caps, 0x045e, 0x028e, "Synthetic Xpad").unwrap());
        let (line, _, proof) = sanitize_observed_sdl_mapping(
            Some(format!("{guid},Synthetic Xpad,{raw_fields},platform:Linux,")), layout);
        let mut s = ConnectedPadSummary {
            total: 1, xbox_enabled: 1, sdl_active: true, ..Default::default()
        };
        s.record_sdl_linux_mapping(&line.unwrap(), ControllerFamily::Xbox, &proof);
        s
    }

    const M53F_GUID: &str = "030000005e0400008e02000014010000";
    const M53F_LIMITED: &str = "a:b1,b:b0,x:b3,y:b2,leftx:a0,lefty:a1,rightx:-a2~,righty:a3,lefttrigger:a4,righttrigger:-a5~,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2";
    const M53F_FULL: &str = "a:b1,b:b0,x:b3,y:b2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:-a5~,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2";

    fn m53f_swap() -> LayoutDocument {
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(A, &Output::Pad(B));
        doc.set_binding(B, &Output::Pad(A));
        doc
    }

    fn m53f_child_value(s: crate::pads::ConnectedPadSummary, inherited: Option<&str>, doc: Option<LayoutDocument>) -> Option<String> {
        // Pure Command environment object; no spawn(), hardware or user env.
        let mut cmd = std::process::Command::new("m53f-synthetic-never-spawned");
        apply_launch_mapping_env(&mut cmd, &super::super::UserOptions::default(), s, 1,
            &crate::pads::FamilyToggles::default(), || doc,
            |key| (key == SDL_MAPPING).then(|| inherited.map(std::ffi::OsString::from)).flatten());
        command_value(&cmd, SDL_MAPPING).flatten().and_then(std::ffi::OsStr::to_str).map(str::to_owned)
    }

    #[test]
    fn m53f_actual_launch_remap_keeps_real_missing_hat_trigger_capabilities() {
        // Physical four stick axes exist (ABS_X/Y/RX/RY); no triggers or hats.
        // Compact right axes are 2/3, not the GUID canonical 3/4/5.
        let summary = m53f_pad_summary(M53F_GUID, Some("1b"), M53F_LIMITED);
        let sanitized = &summary.sdl_mappings[0];
        assert!(sanitized.contains("rightx:-a2~") && sanitized.contains("righty:a3"));
        for key in ["lefttrigger:", "righttrigger:", "dpup:", "dpdown:", "dpleft:", "dpright:"] {
            assert!(!sanitized.contains(key), "{key} was proven absent at open");
        }
        assert_eq!(m53f_child_value(summary.clone(), None, None), None,
            "unremapped standard devices must still use native default routing");
        let launch = m53f_child_value(summary.clone(), None, Some(m53f_swap())).expect("legitimate remapped four-stick pad");
        assert!(launch.contains("b:b1") && launch.contains("a:b0"), "{launch}");
        assert!(launch.contains("rightx:-a2~") && launch.contains("righty:a3"));
        for key in ["lefttrigger:", "righttrigger:", "dpup:", "dpdown:", "dpleft:", "dpright:"] {
            assert!(!launch.contains(key), "GUID-only launch fallback reintroduced {key}: {launch}");
        }
        assert!(summary.sdl_mapping_evidence[0].validate_launch_line(&launch).is_ok());

        // A later opened controller with the SAME GUID and full physical layout
        // must independently retain its actual triggers/directions and remap.
        let full = m53f_pad_summary(M53F_GUID, Some("3003f"), M53F_FULL);
        let next = m53f_child_value(full.clone(), None, Some(m53f_swap())).unwrap();
        assert!(next.contains("lefttrigger:a2") && next.contains("righttrigger:-a5~"));
        assert!(next.contains("dpup:h0.1") && next.contains("dpright:h0.2"));
        assert!(next.contains("b:b1") && next.contains("a:b0"));
        assert!(full.sdl_mapping_evidence[0].validate_launch_line(&next).is_ok());
        assert_eq!(m53f_child_value(summary, None, Some(m53f_swap())).as_deref(), Some(launch.as_str()),
            "a later same-GUID controller must not rewrite a previous private inventory");
    }

    #[test]
    fn m53f_two_axis_grounded_line_is_dropped_not_fabricated_and_unknown_keeps_legacy() {
        let tiny = m53f_pad_summary(M53F_GUID, Some("3"), M53F_LIMITED);
        assert!(!tiny.sdl_mappings[0].contains("righttrigger:"));
        assert!(m53f_child_value(tiny, None, Some(m53f_swap())).is_none(),
            "real two-axis xpad cannot pass existing four-stick launch guard");
        let unknown = m53f_pad_summary(M53F_GUID, None, M53F_FULL);
        let mut legacy = unknown.clone();
        legacy.sdl_mapping_evidence.clear();
        let unknown_val = m53f_child_value(unknown, None, Some(m53f_swap())).unwrap();
        assert_eq!(m53f_child_value(legacy, None, Some(m53f_swap())).as_deref(), Some(unknown_val.as_str()));
        assert!(unknown_val.contains("righttrigger:-a5~") && unknown_val.contains("dpup:h0.1"));
    }

    #[test]
    fn m53f_inherited_guid_removal_and_on_demand_keep_the_matching_proof() {
        use crate::pads::ControllerFamily;
        let mut summary = m53f_pad_summary(M53F_GUID, Some("3003f"), M53F_FULL);
        let other_guid = "030000005e0400008e02000015010000";
        let limited = m53f_pad_summary(other_guid, Some("1b"), M53F_LIMITED);
        summary.total += 1; summary.xbox_enabled += 1;
        summary.record_sdl_linux_mapping(&limited.sdl_mappings[0], ControllerFamily::Xbox, &limited.sdl_mapping_evidence[0]);
        let inherited = format!("{M53F_GUID},Manual inherited,a:b9,platform:Linux,");
        let output = m53f_child_value(summary.clone(), Some(&inherited), Some(m53f_swap())).unwrap();
        let mut lines = output.lines();
        assert_eq!(lines.next(), Some(inherited.as_str()));
        let remapped = lines.next().unwrap();
        assert_eq!(lines.next(), None);
        assert!(remapped.starts_with(other_guid));
        assert!(remapped.contains("b:b1") && remapped.contains("a:b0"));
        assert!(!remapped.contains("righttrigger:") && !remapped.contains("dpup:"));
        assert!(limited.sdl_mapping_evidence[0].validate_launch_line(remapped).is_ok());

        // Explicit child env, including a user mapping for this GPIO-like
        // synthetic ID, takes precedence without consulting the layout provider.
        let mut cmd = std::process::Command::new("m53f-synthetic-never-spawned");
        cmd.env(SDL_MAPPING, &inherited);
        apply_launch_mapping_env(&mut cmd, &super::super::UserOptions::default(), summary, 1,
            &crate::pads::FamilyToggles::default(), || panic!("explicit mapping"), |_| panic!("explicit mapping"));
        assert_eq!(command_value(&cmd, SDL_MAPPING).flatten().and_then(std::ffi::OsStr::to_str), Some(inherited.as_str()));
    }

    #[test]
    fn m53f_conflicting_same_line_or_misaligned_evidence_cannot_fall_back_to_guid() {
        use crate::pads::{ControllerFamily, SdlMappingEvidence};
        // Different actual axis inventories can legitimately sanitize to the same
        // current line (ABS code 6 is not one of our standard logical outputs).
        let raw = "a:b1,b:b0,x:b3,y:b2,leftx:a0,lefty:a1,rightx:-a2~,righty:a3";
        let mut summary = m53f_pad_summary(M53F_GUID, Some("1b"), raw);
        let other = m53f_pad_summary(M53F_GUID, Some("5b"), raw);
        assert_eq!(summary.sdl_mappings, other.sdl_mappings);
        assert_ne!(summary.sdl_mapping_evidence, other.sdl_mapping_evidence);
        // Two matching rows with the same actual proof deduplicate normally.
        let identical = summary.sdl_mapping_evidence[0].clone();
        let line = summary.sdl_mappings[0].clone();
        summary.record_sdl_linux_mapping(&line, ControllerFamily::Xbox, &identical);
        assert_eq!(summary.sdl_mapping_evidence, [identical]);
        summary.record_sdl_linux_mapping(&other.sdl_mappings[0], ControllerFamily::Xbox, &other.sdl_mapping_evidence[0]);
        assert_eq!(summary.sdl_mappings.len(), 1);
        assert!(summary.sdl_mapping_evidence[0].launch_line(&summary.sdl_mappings[0]).is_none());
        assert!(m53f_child_value(summary.clone(), None, Some(m53f_swap())).is_none());
        let different_same_guid = m53f_pad_summary(M53F_GUID, Some("3003f"), M53F_FULL);
        let rows = [summary.sdl_mappings[0].clone(), different_same_guid.sdl_mappings[0].clone()];
        let evidence = [summary.sdl_mapping_evidence[0].clone(), SdlMappingEvidence::default()];
        assert!(merge_with_evidence("".as_ref(), &rows, &evidence).is_none());
        let same = [different_same_guid.sdl_mappings[0].clone(), different_same_guid.sdl_mappings[0].clone()];
        let different_proofs = [different_same_guid.sdl_mapping_evidence[0].clone(), SdlMappingEvidence::default()];
        assert!(merge_with_evidence("".as_ref(), &same, &different_proofs).is_none(),
            "identical text after repair must not hide differing live capability evidence");
        let mut invalid = different_same_guid;
        invalid.sdl_mapping_evidence.push(SdlMappingEvidence::default());
        let mut cmd = std::process::Command::new("m53f-synthetic-never-spawned");
        apply_launch_mapping_env(&mut cmd, &super::super::UserOptions::default(), invalid, 1,
            &crate::pads::FamilyToggles::default(), || panic!("misaligned evidence"), |_| panic!("misaligned evidence"));
        assert_eq!(command_value(&cmd, SDL_MAPPING), None);
    }

    #[test]
    fn m53f_final_filter_selects_proof_by_original_index_and_rejects_invalid_physical_source() {
        use crate::pads::ControllerFamily;
        let mut summary = m53f_pad_summary(M53F_GUID, Some("1b"), M53F_LIMITED);
        // This other device is not a standard vendor GUID; its mapping remains
        // eligible even without a per-game remap. The first row must not donate
        // its limited layout to the second row when on-demand removes it.
        let other = m53f_pad_summary("03000000790000000600000014010000", Some("3003f"), M53F_FULL);
        summary.total += 1; summary.non_xbox_enabled += 1;
        summary.record_sdl_linux_mapping(&other.sdl_mappings[0], ControllerFamily::Generic, &other.sdl_mapping_evidence[0]);
        let emitted = m53f_child_value(summary.clone(), None, None).unwrap();
        assert_eq!(emitted, other.sdl_mappings[0]);
        assert!(emitted.contains("righttrigger:-a5~") && emitted.contains("dpup:h0.1"));
        let limited = &summary.sdl_mappings[0];
        let fabricated = limited.replace("platform:Linux,", "righttrigger:a5,dpup:h0.1,platform:Linux,");
        // Generic launch syntax alone would accept both canonical-looking
        // fields. The independent actual-capability guard must reject them.
        assert!(super::super::validate_candidate_sdl_mapping(&fabricated).is_ok());
        assert!(merge_with_evidence("".as_ref(), &[fabricated], &summary.sdl_mapping_evidence[..1]).is_none());
    }


    #[test]
    fn m58k_legacy_positional_aliases_match_unknown_default_evidence_in_final_child() {
        use crate::pads::{ConnectedPadSummary, ControllerFamily, FamilyToggles, SdlMappingEvidence};
        let raw = "03000000790000000600000010010000,Synthetic Twin,south:b6,east:b7,west:b8,north:b9,leftshoulder:b5,rightshoulder:b4,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:-a5~,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,";
        let other = "03000000790000000700000010010000,Synthetic Twin,SOUTH:b0,EAST:b1,WEST:b2,NORTH:b3,leftshoulder:b4,rightshoulder:b5,leftx:a0,lefty:a1,rightx:a2,righty:a3,platform:Linux,";
        let expected_a = raw.replace("south:b6,east:b7,west:b8,north:b9", "b:b6,a:b7,x:b8,y:b9");
        let expected_b = other.replace("SOUTH:b0,EAST:b1,WEST:b2,NORTH:b3", "b:b0,a:b1,x:b2,y:b3");
        let original = ConnectedPadSummary {
            total: 2, non_xbox_enabled: 2, sdl_active: true,
            sdl_mappings: vec![raw.into(), other.into()],
            sdl_mapping_families: vec![Some(ControllerFamily::Generic), Some(ControllerFamily::Generic)],
            ..Default::default()
        };
        let expected = format!("{expected_a}\n{expected_b}");
        let mut legacy = original.clone();
        let flags = apply_tracking(&mut legacy, 1, &FamilyToggles::default(), || Some(m53f_swap()));
        assert_eq!(flags, vec![true, true], "a missing proof is not permission to ignore explicit manual aliases");
        assert_eq!(legacy.sdl_mappings, [expected_a.clone(), expected_b.clone()]);
        assert!(legacy.sdl_mapping_evidence.is_empty(), "normalization must not mint physical evidence");
        assert_eq!(original.sdl_mappings, [raw, other], "the caller's inventory remains raw");
        let mut unknown = original.clone();
        unknown.sdl_mapping_evidence = vec![SdlMappingEvidence::default(), SdlMappingEvidence::default()];
        assert_eq!(m53f_child_value(unknown.clone(), None, Some(m53f_swap())), Some(expected.clone()));
        assert_eq!(m53f_child_value(original.clone(), None, Some(m53f_swap())), Some(expected));
        // With no explicit permutation the legacy generic path still uses the
        // identical launch-local normalized line, not an invented native route.
        let default_a = raw.replace("south:b6,east:b7,west:b8,north:b9", "a:b6,b:b7,x:b8,y:b9");
        let default_b = other.replace("SOUTH:b0,EAST:b1,WEST:b2,NORTH:b3", "a:b0,b:b1,x:b2,y:b3");
        let default_value = format!("{default_a}\n{default_b}");
        assert_eq!(m53f_child_value(original.clone(), None, None), Some(default_value.clone()));
        assert_eq!(m53f_child_value(unknown, None, None), Some(default_value));

        let inherited = "03000000790000000600000010010000,User override,a:b9,leftx:a0,platform:Linux,";
        assert_eq!(m53f_child_value(original.clone(), Some(inherited), Some(m53f_swap())),
            Some(format!("{inherited}\n{expected_b}")), "preserve user's matching GUID bytes");
        for mode in [0u8, 1u8] {
            let mut cmd = std::process::Command::new("m58k-synthetic-never-spawned");
            cmd.env(SDL_MAPPING_FILE, "/synthetic/unread");
            apply_launch_mapping_env(&mut cmd, &super::super::UserOptions::default(), original.clone(),
                mode, &FamilyToggles::default(), || panic!("explicit user file"), |_| panic!("explicit user file"));
            assert_eq!(command_value(&cmd, SDL_MAPPING), None);
            assert_eq!(command_value(&cmd, SDL_MAPPING_FILE).flatten().and_then(std::ffi::OsStr::to_str), Some("/synthetic/unread"));
        }

        // Unknown evidence does not relax malformed, duplicate logical or
        // conflicting source rejection, in either branch and either order.
        let duplicate = raw.replace("south:b6", "south:b6,a:b0");
        let collision = raw.replace("east:b7", "east:b6");
        let malformed = raw.replace("east:b7", "east");
        for bad in [duplicate, collision, malformed] {
            let one = vec![bad.clone()];
            assert!(merge_with_evidence("".as_ref(), &one, &[]).is_none());
            assert!(merge_with_evidence("".as_ref(), &one, &[SdlMappingEvidence::default()]).is_none());
            let same_id = vec![bad.clone(), raw.to_owned()];
            assert!(merge_with_evidence("".as_ref(), &same_id, &[]).is_none());
            let both = vec![raw.to_owned(), bad];
            assert!(merge_with_evidence("".as_ref(), &both, &[SdlMappingEvidence::default(), SdlMappingEvidence::default()]).is_none());
        }
    }


    #[test]
    fn m58k_standard_alias_mapping_is_only_emitted_for_an_explicit_remap() {
        use crate::pads::{ConnectedPadSummary, ControllerFamily, SdlMappingEvidence};
        let raw = "030000005e0400008e02000014010000,Synthetic Xpad,east:b0,south:b1,west:b3,north:b2,back:b6,start:b7,guide:b8,leftstick:b9,rightstick:b10,leftshoulder:b5,rightshoulder:b4,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let expected = raw.replace("east:b0,south:b1,west:b3,north:b2", "a:b0,b:b1,x:b3,y:b2");
        let legacy = ConnectedPadSummary {
            total: 1, xbox_enabled: 1, sdl_active: true, sdl_mappings: vec![raw.into()],
            sdl_mapping_families: vec![Some(ControllerFamily::Xbox)],
            ..Default::default()
        };
        let mut unknown = legacy.clone();
        unknown.sdl_mapping_evidence = vec![SdlMappingEvidence::default()];
        assert_eq!(m53f_child_value(legacy.clone(), None, None), None,
            "missing evidence must not inject an unremapped first-party mapping");
        assert_eq!(m53f_child_value(unknown.clone(), None, None), None);
        assert_eq!(m53f_child_value(legacy.clone(), None, Some(m53f_swap())), Some(expected.clone()));
        assert_eq!(m53f_child_value(unknown, None, Some(m53f_swap())), Some(expected));
        assert_eq!(legacy.sdl_mappings, [raw]);
        assert!(legacy.sdl_mapping_evidence.is_empty());
    }

}
