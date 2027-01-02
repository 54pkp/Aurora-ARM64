"""Select real, exact libtest names for an Odin source revision pair.

This file lives on a CI control tree, not necessarily the source being tested.
Only local Git and the caller's actual --list inventory are used.
"""
from __future__ import annotations
import hashlib
import pathlib
import re
import subprocess
import sys
from collections import defaultdict
from typing import NamedTuple

PADDLE = "bigpicture::steam_ui::controller::tests::ui_w06_paddle_card_and_gear_have_distinct_targets_without_fake_gyro"
PADDLE_TEST = PADDLE
HISTORICAL = (
    "bigpicture::steam_ui::controller::tests::ui_w06_paddle_card_and_gear_have_distinct_targets_without_fake_gyro",
    "bigpicture::cloud_conflict::tests::w44_conflict_rows_keep_wrapped_path_and_known_version_sides",
    "bigpicture::input::menu_chords::tests::m27a_recording_capture_reports_system_conflicts_and_distinguishes_modifiers",
    "bigpicture::manage::runtime_ui::tests::tool_choices_filter_reserved_duplicates_and_platformless_installs",
    "bigpicture::menu::power_tests::w26_menu_right_column_refuses_full_row_while_scrolling_or_changing_session",
    "bigpicture::perf_hud_layout::tests::m27r_managed_hud_drawer_turnover_restores_the_panel_and_never_owns_touch",
    "bigpicture::quick_access::m27u_notice_host_scope_requires_visible_original_id_and_complete_read_cohort",
    "bigpicture::quick_access::steam_offline_switch::tests::w20_offline_switch_deadline_wins_even_when_target_first_appears_on_reopen",
    "bigpicture::screens::controller_layout::tests::ui_w27_catalog_search_only_filters_local_display_fields_and_cancels_draft",
    "bigpicture::screens::download_queue::tests::w43_review_metrics_never_reuse_wire_time_or_announce_completion_after_pause",
    "bigpicture::screens::media::tests::m27y_media_grid_list_mixed_rescan_pending_thumb_and_empty_selection_stay_consistent",
    "bigpicture::screens::workshop::tests::observed_subscription_and_transfer_are_independent",
    "bigpicture::settings::network_details::tests::w52_wifi_hot_refresh_keeps_scaled_ssid_focus_without_old_signal_or_routes",
    "bigpicture::settings::osk_position_dropdown::tests::w52_m26a_short_dropdown_zoom_retires_confirm_on_same_fitted_geometry",
    "bigpicture::settings::osk_position_dropdown::tests::w52_position_cjk_batch_retires_selection_without_losing_parent_at_narrow_scales",
    "bigpicture::steam_ui::chrome::tests::m27z_properties_footer_touch_follows_live_tab_and_never_enters_a_cover",
    "bigpicture::steam_ui::chrome::tests::w52_m27e_launcher_chrome_scale_switch_and_focus_hits_stay_aligned_across_ppp",
    "bigpicture::steam_ui::controller::tests::m27i_rear_overview_initial_saved_and_preview_use_values_with_only_qualified_actions",
)
RESUME_HISTORY = (
    "odin_resume::input::tests::w52_m27r_consecutive_second_suspend_blocks_prepare_and_admits_first_real_wake2_sample",
)
SHA = re.compile(r"[0-9a-fA-F]{40}\Z")
RUST_FN = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:\(|<)")
CODE = {".rs", ".c", ".cc", ".cpp", ".h", ".toml", ".lock", ".wgsl", ".glsl", ".vert", ".frag"}
GLOBAL = ("Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", ".cargo/",
          ".github/workflows/ci.yml", ".github/workflows/build.yml")
# Real paths imported by the independent projects, including their shared inputs.
DECKY = ("tools/odin3-decky-host-check/", "tools/odin3-decky-", "apps/desktop/src/bigpicture/quick_access/decky",
         "apps/desktop/src/bigpicture/quick_access/framegen_status", "apps/desktop/src/bigpicture/system/process_guard",
         "crates/model/", "crates/i18n/", "crates/plugins/", ".github/workflows/odin3-decky-webkit.yml")
# The isolated resume stub re-exports real_client::{Event, State}; on Linux
# ARM64 the real client also compiles download::lepton. Track the full local
# client Cargo dependency closure (including manifests, build inputs and
# non-Rust assets), not merely the source spans copied into the stub.
# test_odin3_resume.py also copies test_textures and extracts root-scale logic
# from bigpicture/mod.rs. Keep unrelated desktop UI and crates out.
RESUME = ("tools/test_odin3_resume.py", "tools/odin3-resume", "apps/desktop/src/odin_resume",
          "apps/desktop/src/main.rs", "apps/desktop/src/test_textures.rs",
          "apps/desktop/src/odin_sway/output_mode/internal",
          "apps/desktop/src/bigpicture/system", "apps/desktop/src/bigpicture/mod.rs",
          "crates/client/", "crates/auth/", "crates/depot/", "crates/local/", "crates/net/",
          "crates/proto/", "crates/vdf/", "crates/voice/", "crates/model/", "crates/i18n/",
          "vendor/epaint")
HEADLESS = ("tools/steam-ui-headless/", "apps/desktop/src/bigpicture", "apps/desktop/src/app",
            "apps/desktop/src/shell.rs", "apps/desktop/src/builtin/", "apps/desktop/src/overlay",
            "apps/desktop/Cargo.toml", "crates/client/", "crates/model/", "crates/i18n/",
            "crates/store/", "crates/ui/", "vendor/egui", "vendor/epaint")
# The official app_strings() scan in f7fc0525e:crates/i18n/src/lib.rs
# reads every .rs file under these roots. Conservatively follow the same
# paths rather than trying to parse Rust macro literals in Git hunks.
CATALOG_ROOTS = ("apps/desktop/src/", "apps/installer/src/", "crates/ui/src/", "crates/video/src/")
CATALOG_TESTS = (
    "tests::every_language_covers_all_strings",
    "tests::w91_every_catalog_entry_is_non_empty_and_balanced",
)
# crates/ui/src/lib.rs compiles the desktop helper with #[path] for tests.
# The four other modules use its shared texture owner in their real tests.
UI_TEXTURE_CONSUMERS = ("test_textures", "native_style", "steam_text", "theme", "widgets")

# Cross-boundary routes are triggered by source path, but each emitted case
# must match a real module scope (or exact changed function leaf) in --list.
RISK = (
    (r"^crates/(?:model|client)/src/lib\.rs$",
     {"aurora": ("bigpicture::identity", "bigpicture::screens::library_ready_projection",
                 "bigpicture::manage", "bigpicture::steam_ui::detail", "bigpicture::quick_access"),
      "client": ("state", "session", "launch", "download", "cloud", "family", "input_config"),
      "store": ("points",), "model": ("",)}),
    (r"controller|menu_chords|input_config|action_set|pads[/.]|/input[/.]|gyro|haptic|stick|trigger",
     {"aurora": ("bigpicture::steam_ui::controller", "bigpicture::screens::controller_layout",
                 "bigpicture::settings::controller", "bigpicture::settings::pad_test",
                 "bigpicture::input", "bigpicture::steam_ui::chrome"),
      "client": ("input_config", "pads")}),
    (r"display|color_pass|magnifier|hud|chrome|screen_saver|/osk|keyboard|pinyin|/menu\.rs|dropdown|modal|content_transition",
     {"aurora": ("bigpicture::steam_ui::chrome", "bigpicture::perf_hud_layout", "bigpicture::menu",
                 "bigpicture::settings::display", "bigpicture::settings::osk_position_dropdown",
                 "bigpicture::osk", "bigpicture::magnifier", "bigpicture::steam_ui::content_transition"),
      "client": ("perf_profile",)}),
    (r"cloud|download|/manage/|storage|/launch|lepton|runtime_config|runtime_ui|workshop",
     {"aurora": ("bigpicture::cloud_conflict", "bigpicture::screens::download_queue",
                 "bigpicture::manage", "bigpicture::screens::workshop", "bigpicture::settings::cloud_readout"),
      "client": ("cloud", "download", "launch", "workshop", "session::cloud_policy"),
      "local": ("storage_breakdown",)}),
    (r"decky|framegen|perf_profile|frame_pac|odin_sway|odin_boot|offline|net_diag|network|refresh|wake|sleep|suspend|/odin_resume|/odin[/.]",
     {"aurora": ("bigpicture::quick_access::decky", "bigpicture::quick_access::framegen_status",
                 "bigpicture::quick_access::steam_offline_switch", "bigpicture::settings::network_details",
                 "bigpicture::odin", "odin_sway", "bigpicture::system::panel_refresh", "bigpicture::settings::power"),
      "client": ("perf_profile", "launch::odin_binding", "offline", "session"),
      "vk_overlay": ("frame_pacing", "half_rate")}),
    (r"voice|audio|recording|replay|/media|clip_export|soundtrack|local_playback",
     {"aurora": ("bigpicture::screens::media", "bigpicture::screens::friends_voice",
                 "bigpicture::screens::group_voice", "bigpicture::quick_access::voice",
                 "bigpicture::system::recording", "bigpicture::system::audio_mixer",
                 "bigpicture::steam_ui::properties_recording"),
      "client": ("voice",), "voice": ("audio", "engine", "input_processing", "mix", "local_monitor", "ptt"),
      "video": ("local_playback",)}),
    (r"chat|friend|invite|family|notification|notify|/profile|identity|account_privacy|login|/session/",
     {"aurora": ("bigpicture::screens::chat_history", "bigpicture::screens::chat_invites",
                 "bigpicture::screens::friend_categories", "bigpicture::screens::account_privacy",
                 "bigpicture::manage::family_copy", "bigpicture::settings::family_readout",
                 "bigpicture::quick_access::lobby_invites", "bigpicture::settings::notifications"),
      "client": ("chat_delivery", "chat_policy", "friend_groups", "invite_receipt", "family",
                 "notify", "session", "profile_edit")}),
    (r"library|search|collections|store|community_news|/hub/|/steam_ui/home|/i18n/",
     {"aurora": ("bigpicture::screens::library_search_entry", "bigpicture::screens::library_search_projection",
                 "bigpicture::search_rank", "bigpicture::steam_ui::library", "bigpicture::steam_ui::home",
                 "bigpicture::collections", "bigpicture::screens::store_shelf"),
      "client": ("discovery", "hub", "workshop"), "store": ("points",), "i18n": ("",)}),
)


class ImpactError(ValueError):
    """Selection failure; verified partial cases may still be replayed."""
    def __init__(self, message, selected=None):
        super().__init__(message)
        self.selected = selected or {}


def _git(root, *args):
    try:
        p = subprocess.run(["git", "--no-optional-locks", "-C", str(root), *args],
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise ImpactError("local Git unavailable: " + str(exc)) from exc
    if p.returncode:
        raise ImpactError("Git failed: " + p.stderr.decode("utf-8", "replace").strip()[:500])
    return p.stdout


def _pair(root, base, head):
    try:
        root = pathlib.Path(root).resolve(strict=True)
    except (TypeError, OSError) as exc:
        raise ImpactError("source root unavailable") from exc
    if not root.is_dir() or not all(isinstance(s, str) and SHA.fullmatch(s) for s in (base, head)):
        raise ImpactError("source root and exact 40-digit Git commit IDs required")
    actual = pathlib.Path(_git(root, "rev-parse", "--show-toplevel").decode("utf-8").strip()).resolve()
    if actual != root:
        raise ImpactError("source root must be the Git worktree root")
    base, head = base.lower(), head.lower()
    for commit in (base, head):
        if _git(root, "rev-parse", "--verify", commit + "^{commit}").decode().strip() != commit:
            raise ImpactError("revision is not the exact commit")
    return root, base, head


def _changes(root, base, head):
    # No rename inference: a move affects both old and new namespaces.
    raw = _git(root, "diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--name-only", "-z", base, head, "--")
    if raw and not raw.endswith(b"\0"):
        raise ImpactError("invalid Git path framing")
    try:
        return sorted(set(raw.decode("utf-8").split("\0")[:-1]))
    except UnicodeDecodeError as exc:
        raise ImpactError("non-UTF-8 Git path cannot be classified") from exc


def _functions(root, base, head):
    # One bounded diff instead of one process per path. Hunk headings and
    # changed declarations are candidates only; they are never a test list.
    raw = _git(root, "diff", "--no-ext-diff", "--no-textconv", "--no-color", "--no-renames",
               "--unified=0", base, head, "--", "*.rs").decode("utf-8", "replace")
    result = defaultdict(set)
    path = ""
    for line in raw.splitlines():
        if line.startswith("diff --git "):
            path = ""
        elif line.startswith("+++ b/"):
            path = line[6:]
        elif path.endswith(".rs") and (line.startswith("@@") or line.startswith("+")):
            result[path].update(RUST_FN.findall(line))
    return result


def _under(path, stem):
    return (path == stem or (stem.endswith(("/", "-")) and path.startswith(stem)) or
            path.startswith(stem + "/") or path.startswith(stem + "."))


def _any(path, stems):
    return any(_under(path, s) for s in stems)


def _independent(paths):
    global_change = any(_any(p, GLOBAL) for p in paths)
    return [suite for suite, prefixes in (("decky", DECKY), ("resume", RESUME), ("headless", HEADLESS))
            if global_change or any(_any(p, prefixes) for p in paths)]


def independent(root: pathlib.Path, base: str, head: str) -> list[str]:
    """Affected independent projects in stable order; platform gate is caller's."""
    root, base, head = _pair(root, base, head)
    return _independent(_changes(root, base, head))


def _inventory(available):
    if not isinstance(available, dict):
        raise ImpactError("available must be exact suite-to-case lists")
    out = {}
    for suite, names in available.items():
        if not isinstance(suite, str) or not suite or not isinstance(names, list):
            raise ImpactError("malformed suite inventory")
        if any(not isinstance(n, str) or not n or n != n.strip() or
               "\n" in n or "\r" in n or "\0" in n or n.endswith(": test") for n in names):
            raise ImpactError("provide exact case names, not raw --list lines")
        out[suite] = list(dict.fromkeys(names))
    return out


# Observed in ARM run 52847565375 and Windows job 163633920019.
# Both Git revisions must attribute the marker and test declaration to the
# same original lines. Neither a source grep nor an aggregate count is an
# observed outcome. Keep this entirely separate from select() and audit().
_ISOLATION_ANCHORS = (
    "25c8f601920ab3dd19d51fcfbbe99e0d39d27e0f",
    "323ccab4895d9a7561db2554b60cf069bc8072e4",
)


class IsolatedTest(NamedTuple):
    source: str
    prerequisite: str
    dedicated_run: str


# The full suite is part of the key; an identically named case in another
# executable is not covered. These strings describe opt-in routes for QA:
# the classifier never starts a process other than local Git.
def _dedicated(suite, name, source, prerequisite, runner=None):
    if runner is None:
        target = "--bin aurora" if suite == "aurora" else "-p " + suite + " --lib"
        runner = "cargo test --offline --locked " + target + " -- " + name + " --exact --ignored"
    return (suite, name), IsolatedTest(source, prerequisite, runner)


_ISOLATED = dict((
    _dedicated("client", "launch::tests::windows_drm_controller_launch",
               "crates/client/src/launch.rs",
               "Explicit Windows controller, Steam installation and isolated launcher fixtures "
               "with AURORA_TEST_CONNECTED_PAD set by the test owner"),
    _dedicated("client", "cloud::tests::s4_3_mock_cloud_list_failure_and_recovery_preserve_fixture_save",
               "crates/client/src/cloud.rs", "Linux ARM64; approved hash-pinned test binaries and "
               "S4-3 private tmpfs/bwrap runner (no home, real saves or network)",
               "tools/odin3-qa-suite/fixtures/s4_3_product_fixtures.py run (G01c.06; see S4-3-NETWORK-QA.md)"),
    _dedicated("client", "hub::real_pages", "crates/client/src/hub.rs",
               "HUB_HTML containing authorized local forums.html, thread.html and guide.html snapshots"),
    _dedicated("client", "launch::colon::mono_game_starts_from_a_colon_path",
               "crates/client/src/launch_colon.rs", "Unix display and isolated colon-path native Cities "
               "installation (AURORA_TEST_MONO_GAME); launches and may terminate its fixture process group"),
    _dedicated("client", "launch::dry_run::dry_run", "crates/client/src/launch.rs",
               "Non-Windows; controlled HOME, Steam/tool layout and STEAMINRUST_DRY_APP/_EXE/_DIR; "
               "prints the launch command, does not launch the game"),
    _dedicated("client", "launch::tests::waits_through_a_launcher_hand_off", "crates/client/src/launch.rs",
               "Non-Windows display and isolated Cities/dowser installation (AURORA_TEST_DOWSER); "
               "starts and terminates its launcher process group"),
    _dedicated("client", "session::pics_refresh_tests::large_preview_survives_sixty_seconds_without_a_catalog_receipt",
               "crates/client/src/session.rs", "Explicit 60-second offline catalog soak; allow its full deadline"),
    _dedicated("video", "live::tests::ffmpeg_broadcast_handles_audio_and_silent_feeds", "crates/video/src/live.rs",
               "Unix, local FFmpeg and two offline HLS fixtures (AURORA_TEST_HLS_AV / AURORA_TEST_HLS_SILENT)"),
    _dedicated("aurora", "bigpicture::quick_access::decky::renderer::tests::pipes::packaged_isolated_webkit_with_synthetic_module",
               "apps/desktop/src/bigpicture/quick_access/decky/renderer.rs",
               "Packaged isolated WebKit environment; libexec/decky/start-host adjacent to the test "
               "binary; synthetic module only",
               "Packaged aurora libtest binary --exact --ignored "
               "bigpicture::quick_access::decky::renderer::tests::pipes::packaged_isolated_webkit_with_synthetic_module"),
))


# Newly observed Linux 164570162795 & Windows 164570163064 groups reached
# these opt-in checks. Keep their exact markers and bodies bound to both
# historical anchors as well as the tested source. A changed opt-in is unknown.
_DEVICE_OR_LIVE = dict((
    _dedicated("local", "compat::tests::lists_installed_tools",
               "crates/local/src/compat.rs",
               "An explicitly provisioned Steam installation with compatibility tools"),
    _dedicated("local", "shortcuts::tests::real_shortcuts",
               "crates/local/src/shortcuts.rs",
               "An isolated Steam profile with an authorized non-Steam shortcuts fixture"),
    _dedicated("client", "reviews::tests::live_review_feed",
               "crates/client/src/reviews.rs",
               "Explicit network access to a live, paginated public Steam review feed"),
))
_EXTERNAL_DIGEST = {
    ("local", "compat::tests::lists_installed_tools"):
        "29bca8f8070033e0c695468aa136fcda7df3a1cc508c215ee73221039d1d429a",
    ("local", "shortcuts::tests::real_shortcuts"):
        "00fd05690b0a98d65d67bf9a4193ce2af5fbd7c41d2e34ad6737d0cc2d8f2aaa",
    ("client", "reviews::tests::live_review_feed"):
        "f7bcd8a774aac77bb9bb6b312fd6db44d49991f80e70ac977249886823c901d6",
}


def _matches_external(root, rev, path, leaf, expected):
    """Exact historical test through its closing brace. Ambiguity fails closed."""
    lines = _git(root, "cat-file", "blob", rev + ":" + path).decode("utf-8").splitlines()
    hits = [i for i, line in enumerate(lines) if line == "    fn " + leaf + "() {"]
    if len(hits) != 1 or hits[0] < 2:
        return False
    start = hits[0]
    try:
        end = lines.index("    }", start + 1)
    except ValueError:
        return False
    raw = "\n".join(lines[start - 2:end + 1]).encode("utf-8")
    return hashlib.sha256(raw).hexdigest() == expected


class IgnoredReview(NamedTuple):
    known_unexecuted: dict[str, IsolatedTest]
    unexpected_ignored: list[str]
    missing: list[str]
    failed: list[str]


def _ignore_origin(root, rev, path, leaf):
    """Prove the actual ignore + declaration pair, not a nearby attribute."""
    if not _git(root, "ls-tree", "-z", rev, "--", path):
        return None
    lines = _git(root, "cat-file", "blob", rev + ":" + path).decode("utf-8").splitlines()
    declaration = re.compile(r"^\s*(?:async\s+)?fn\s+" + re.escape(leaf) + r"\s*\(")
    matches = [i for i, line in enumerate(lines) if declaration.match(line)]
    if len(matches) != 1:
        return None
    i = matches[0]
    if (i < 2 or lines[i - 2].strip() not in ("#[test]", "#[tokio::test]") or
            not re.fullmatch(r'#\[ignore(?:\s*=\s*"[^"]*")?\]', lines[i - 1].strip())):
        return None
    # i is the zero-based declaration index and one-based marker line.
    raw = _git(root, "blame", "--line-porcelain", "-L", f"{i},{i + 1}", rev, "--", path)
    # Bounded blame includes the original commit + original line + original
    # filename per line. Reject ambiguity, including file or function moves.
    origins = re.findall(rb"^([0-9a-f]{40}) ([0-9]+) [0-9]+(?: [0-9]+)?$", raw, re.M)
    filenames = re.findall(rb"^filename (.+)$", raw, re.M)
    if len(origins) != 2 or filenames != [path.encode(), path.encode()]:
        return None
    return origins


def classify_ignored(root, head: str, suite: str, selected: list[str],
                     outcomes: dict[str, str]) -> IgnoredReview:
    """Annotate reconciled exact per-name libtest outcomes at the tested commit.

    Pass the complete selected group unchanged and its actual observations
    ('ok', 'FAILED', 'ignored'; absent means missing). Never infer an ignored
    name from totals, remove names before execution, or add unrun cases to
    passed. The caller retains audit errors, return codes, timeouts and
    counts; this annotation is not a success verdict. A missing Git object
    is an ImpactError, not permission to ignore the test.
    """
    names = _inventory({suite: selected})[suite]
    expected = set(names)
    if (len(names) != len(selected) or not isinstance(outcomes, dict) or
            any(n not in expected or s not in ("ok", "FAILED", "ignored")
                for n, s in outcomes.items())):
        raise ImpactError("expected distinct selected names and exact observed libtest outcomes")
    known, unexpected, missing, failed = {}, [], [], []
    checked = None
    for n in names:
        status = outcomes.get(n)
        if status is None:
            missing.append(n)
        elif status == "FAILED":
            failed.append(n)
        elif status == "ignored":
            key = suite, n
            row = _ISOLATED.get(key) or _DEVICE_OR_LIVE.get(key)
            if row is not None:
                if checked is None:
                    checked, _, head = _pair(root, _ISOLATION_ANCHORS[0], head)
                leaf = n.rsplit("::", 1)[-1]
                proofs = {rev: _ignore_origin(checked, rev, row.source, leaf)
                          for rev in dict.fromkeys((*_ISOLATION_ANCHORS, head))}
                first = proofs[_ISOLATION_ANCHORS[0]]
                if first is not None and all(p == first for p in proofs.values()):
                    if key in _DEVICE_OR_LIVE and not all(
                            _matches_external(checked, rev, row.source, leaf, _EXTERNAL_DIGEST[key])
                            for rev in proofs):
                        unexpected.append(n)
                        continue
                    known[n] = row
                    continue
            unexpected.append(n)
    return IgnoredReview(known, unexpected, missing, failed)


# Literal, module-scope include! fragments in the desktop executable. Their
# Rust tests are listed under the including module, not the fragment filename.
# Keep the table exact: no candidate-controlled includes, paths, or execution.
_DESKTOP_INCLUDE_OWNERS = {
    "apps/desktop/src/bigpicture/steam_ui/capsule_fallback_paint.rs": "bigpicture::steam_ui::primitives",
    "apps/desktop/src/bigpicture/steam_ui/chrome_geometry.rs": "bigpicture::steam_ui::primitives",
    "apps/desktop/src/bigpicture/steam_ui/chrome_paint.rs": "bigpicture::steam_ui::chrome",
    "apps/desktop/src/bigpicture/steam_ui/glyph_paint.rs": "bigpicture::steam_ui::glyphs",
    "apps/desktop/src/bigpicture/steam_ui/home_recents_paint.rs": "bigpicture::steam_ui::home",
}


def _module(path, available):
    if path in _DESKTOP_INCLUDE_OWNERS:
        return "aurora", _DESKTOP_INCLUDE_OWNERS[path]
    parts = pathlib.PurePosixPath(path).parts
    if parts[:3] == ("apps", "desktop", "src") and len(parts) > 3:
        suite, rest = "aurora", parts[3:]
    elif len(parts) > 3 and parts[0] == "crates" and parts[2] == "src":
        suite, rest = parts[1], parts[3:]
    elif len(parts) > 2 and parts[0] == "crates" and parts[2] in ("Cargo.toml", "Cargo.lock"):
        suite, rest = parts[1], ()
    elif parts[:2] == ("apps", "desktop") and parts[-1] in ("Cargo.toml", "Cargo.lock"):
        suite, rest = "aurora", ()
    elif len(parts) > 3 and parts[0] == "crates" and parts[2] in ("tests", "examples"):
        leaf = pathlib.PurePosixPath(path).stem
        return (leaf, "") if leaf in available else (parts[1], leaf)
    elif parts[:3] == ("crates", "i18n", "locales"):
        return "i18n", ""
    else:
        return None
    if suite not in available and suite.replace("-", "_") in available:
        suite = suite.replace("-", "_")
    if suite == "vk_overlay" and suite not in available and "VkLayer_aurora_overlay" in available:
        suite = "VkLayer_aurora_overlay"
    if not rest:
        return suite, ""
    leaf = pathlib.PurePosixPath(rest[-1]).stem
    names = (*rest[:-1], leaf) if leaf not in ("mod", "main", "lib") else rest[:-1]
    return suite, "::".join(names)


def _prefix(name, scope):
    return not scope or name == scope or name.startswith(scope + "::")


def _direct_test(name, scope):
    """Container/parent fixtures, not every descendant test in a root module."""
    if not _prefix(name, scope):
        return False
    tail = name[len(scope) + 2:] if scope and name != scope else ("" if scope else name)
    parts = tail.split("::")
    return bool(tail) and (len(parts) == 1 or
                           (len(parts) == 2 and (parts[0] == "tests" or parts[0].endswith("_tests"))))


def _resume(name):
    return name.startswith("odin_resume::") or name in RESUME_HISTORY


def _note(text):
    print("Odin impact: " + text, file=sys.stderr)


def select(root: pathlib.Path, base: str, head: str, available: dict[str, list[str]]) -> dict[str, list[str]]:
    """Return exact deduped selections; historical timeout is first in aurora.

    The replay runner must isolate PADDLE in its own process and preserve its
    failure. Absence is reported, not replaced by fuzzy names or counted as pass.
    """
    available = _inventory(available)
    root, base, head = _pair(root, base, head)
    paths, functions = _changes(root, base, head), _functions(root, base, head)
    selected = {}
    exact = {suite: set(names) for suite, names in available.items()}
    independent_suites = {"decky", "resume", "headless", "odin3-host-check", "odin3-resume-probe"}
    uncertain = []
    production = matched = 0

    def add(suite, name):
        if suite not in independent_suites and name in exact.get(suite, ()) and not _resume(name):
            selected.setdefault(suite, {})[name] = None

    missing = []
    for name in HISTORICAL:
        if name in available.get("aurora", ()):
            add("aurora", name)
        else:
            missing.append(name)
    if missing:
        _note("historical desktop cases unavailable (not run): " + ", ".join(missing))

    catalog_paths = {path for path in paths if path.endswith(".rs") and path.startswith(CATALOG_ROOTS)}
    catalog_missing = []
    catalog_matched = False
    if catalog_paths:
        for name in CATALOG_TESTS:
            if name in exact.get("i18n", ()):
                add("i18n", name)
                catalog_matched = True
            else:
                catalog_missing.append(name)
        if catalog_missing:
            _note("catalog guards unavailable (not run): " + ", ".join(catalog_missing))

    for path in paths:
        if _any(path, ("apps/desktop/src/odin_resume", "tools/test_odin3_resume.py",
                       "tools/odin3-resume", "tools/odin3-decky-host-check/", "tools/steam-ui-headless/")):
            continue
        scope = _module(path, available)
        global_change = _any(path, GLOBAL)
        catalog = path in catalog_paths
        if not global_change and not catalog and (scope is None or pathlib.PurePosixPath(path).suffix not in CODE):
            if pathlib.PurePosixPath(path).suffix in CODE and not _independent([path]):
                uncertain.append(path)
            continue
        production += 1
        candidates = defaultdict(set)
        direct = defaultdict(set)
        if global_change:
            for suite in available:
                candidates[suite].add("")
        if scope is not None:
            suite, module = scope
            # A root mod/lib/main edit is not automatically every descendant
            # test. Direct fixture tests and specific consumers still qualify.
            is_container = pathlib.PurePosixPath(path).name in ("mod.rs", "lib.rs", "main.rs")
            if is_container and module:
                direct[suite].add(module)
            elif is_container and suite in ("client", "aurora"):
                direct[suite].add(module)
            else:
                candidates[suite].add(module)
            if "::" in module and not any(_prefix(n, module) for n in available.get(suite, ())):
                direct[suite].add(module.rsplit("::", 1)[0])
            candidates.setdefault(suite, set())
        for pattern, related in RISK:
            if re.search(pattern, path):
                for suite, prefixes in related.items():
                    if suite == "vk_overlay" and suite not in available and "VkLayer_aurora_overlay" in available:
                        suite = "VkLayer_aurora_overlay"
                    candidates[suite].update(prefixes)
        if path == "crates/ui/src/widgets.rs":
            # Inline stickers exercise the shared widget animation clock.
            candidates["ui"].add("steam_text")
        elif path == "apps/desktop/src/test_textures.rs":
            candidates["ui"].update(UI_TEXTURE_CONSUMERS)
        hit = catalog and catalog_matched
        for suite, prefixes in candidates.items():
            if suite in independent_suites:
                continue
            relevant = [name for name in available.get(suite, ()) if not _resume(name) and
                        (any(_prefix(name, pre) for pre in prefixes) or
                         any(_direct_test(name, pre) for pre in direct.get(suite, ())))]
            if scope is not None and suite == scope[0]:
                # Prioritize changed function names only *within* matched
                # module/consumer scopes. Identical leaves under unrelated
                # modules never become matches merely by spelling.
                changed = functions.get(path, ())
                relevant.sort(key=lambda name: name.rsplit("::", 1)[-1] not in changed)
            for name in relevant:
                add(suite, name)
                hit = True
        if hit:
            matched += 1
        else:
            uncertain.append(path)
    result = {suite: list(names) for suite, names in selected.items() if names}
    if uncertain:
        _note("no matching primary test for changed paths (unverified): " + ", ".join(sorted(set(uncertain))))
    # Legacy desktop-only inventories can still replay their actual cases.
    # If the caller supplied the i18n suite, partial names must not hide a
    # missing guard; preserve every verified selection for the replay.
    if catalog_missing and "i18n" in available:
        raise ImpactError("missing exact i18n catalog guards: " + ", ".join(catalog_missing), result)
    if production and not matched:
        raise ImpactError("changed source has no primary test match in exact inventory", result)
    if not result:
        raise ImpactError("zero exact selections; replay cannot be reported green")
    return result
