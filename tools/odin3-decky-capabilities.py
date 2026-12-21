#!/usr/bin/env python3
"""Offline capability evidence, Python 3.9+. No source scans or calls.

No arguments prints the capability backlog. --audit consumes audit.py schema 1.
Optionally supply --preview and the exact --manifest used in that preview.
Preview IDs are positional, so the caller must preserve the original pairing.
Only audit positions and fixed vocabulary are emitted. No authorization implied.
"""
import argparse
import json
import re
import sys
from pathlib import Path


# Acceptance probes, ordered by dependency and risk. A probe is not a pass.
PROBES = {
    "D01": "inventory_unknown_duplicate_corrupt",
    "D02": "loader_busy_offline_timeout_auth",
    "D03": "running_viewed_shortcut_switch_dispose",
    "D05": "original_mount_frame_input_exit",
    "D06": "unknown_module_reopen_resources",
    "P06d": "layer_telemetry_freshness_native_vs_output",
    "P07": "accelerator_status_only",
    "P09a": "model_resolution_scope_pause_reset",
    "P05a": "preferences_vs_tool_transport_recovery",
    "P01a": "network_status_dashboard_revert",
    "P02a": "power_thermal_profile_restore",
    "P02b": "controller_display_calibration_cancel",
    "P03a": "emulator_catalog_install_cancel",
    "P04a": "catalog_import_retry_idempotence",
    "P08": "collection_preview_save_reload",
    "P06a": "frame_settings_launch_output",
    "P06e": "edit_cancel_confirm_restore",
    "P03b": "shortcut_create_run_remove",
    "P04b": "shortcut_ownership_reopen",
    "P05b": "tool_selection_process_protection",
    "D04": "management_version_rollback",
    "P01b": "subscription_backup_recovery",
    "P02c": "session_maintenance_cancel",
    "P06b": "cross_plugin_driver_restore",
    "P06c": "task_selection_cancel",
    "P09b": "power_conflict_migration_report",
    "P10": "combined_launch_switch_restore",
}


def checklist():
    for rank, (key, probe) in enumerate(PROBES.items(), 1):
        phase = "host" if key.startswith("D0") and key != "D04" else "read_first"
        if key in {"D04", "P01b", "P02c", "P06b", "P06c", "P09b", "P10"}:
            phase = "isolated_last"
        yield dict(id=key, rank=rank, capability=probe, phase=phase, live_read="unknown",
                   backend_write="prohibited" if key == "P07" else "unknown",
                   prior_ui={"D05": "documented_isolated_frames", "D06": "documented_synthetic_input"}.get(key, "unknown"))


def require(ok):
    if not ok:
        raise ValueError("invalid evidence")


def integer(n):
    return type(n) is int and 0 <= n <= 2**53 - 1


def digest(value):
    require(isinstance(value, str) and re.fullmatch("[a-fA-F0-9]{64}", value))
    return value.lower()


def classify(row, index):
    evidence = row["first_line"]
    require(isinstance(evidence, dict))
    for key in ("api", "dfl", "steam", "runtime", "routes", "events", "lifecycle",
                "io", "rpc", "cross_plugin", "loader_routes", "unresolved"):
        require(isinstance(evidence[key], dict) and all(
            integer(n) and n > 0 for n in evidence[key].values()))
    tags = set()
    for key, tag in (("dfl", "controls"), ("routes", "navigation"), ("events", "subscriptions"),
                     ("rpc", "loader_rpc"), ("cross_plugin", "cross_plugin"),
                     ("loader_routes", "loader_route"), ("unresolved", "dynamic")):
        if evidence[key]:
            tags.add(tag)
    if "new WebSocket" in evidence["io"]:
        tags.add("independent_transport")
    if "fetch" in evidence["io"]:
        tags.add("network_reference")
    hints = set()
    host_reads = set()
    handlers = {
        "SteamClient.Apps.RegisterForAppDetails": "get_app_details",
        "appDetailsStore.RequestAppDetails": "get_app_details",
        "SteamClient.Apps.GetResolutionOverrideForApp": "get_resolution",
        "SteamClient.Apps.GetAvailableCompatTools": "get_compat_tools",
        "SteamClient.Settings.GetGlobalCompatTools": "get_compat_tools",
    }
    for path in list(evidence["steam"]) + list(evidence["dfl"]):
        if path in handlers:
            host_reads.add(handlers[path])
            hints.add("D03")
        if path.endswith((".SpecifyCompatTool", ".SetAppResolutionOverride", ".AddShortcut",
                          ".RemoveShortcut", ".SetShortcutName")):
            tags.add("possible_side_effect")
        if path.startswith(("Router.", "DFL.Router.", "SteamUIStore.", "appStore.", "appDetailsStore.")):
            tags.add("application_context")
            hints.add("D03")
        if path.startswith("collectionStore."):
            tags.add("collection")
            hints.add("P08")
        if path.endswith((".GetResolutionOverrideForApp", ".SetAppResolutionOverride")):
            tags.add("resolution")
            hints.update(("D03", "P09a"))
        if path.endswith((".GetAvailableCompatTools", ".GetGlobalCompatTools", ".SpecifyCompatTool")):
            tags.add("compat_tools")
            hints.update(("P05a", "P05b"))
        if path.endswith((".AddShortcut", ".RemoveShortcut", ".SetShortcutName")):
            tags.add("shortcut")
            hints.update(("P03b", "P04b"))
    if "independent_transport" in tags:
        hints.add("P05a")
    if "cross_plugin" in tags:
        hints.add("P10")
    rpc = evidence["rpc"]
    if "get_npu_status" in rpc:
        hints.add("P07")
    if "get_panel_state" in rpc:
        hints.add("P06d")
    if "list_tasks" in rpc:
        hints.add("P06c")
    info = row["inference"]
    reads = None
    if info is not None:
        for key in ("startup_read_candidates", "startup_caution", "conditional_effects",
                    "optional_preview", "other_rpc_needs_review"):
            require(isinstance(info[key], list) and all(x in rpc for x in info[key]))
        reads = len(info["startup_read_candidates"])
        if info["startup_caution"] or info["conditional_effects"]:
            tags.add("possible_side_effect")
    return dict(audit_index=index, static_signals=sorted(tags), candidate_reads=reads,
                host_read_candidates=sorted(host_reads),
                suggested_probes=[k for k in PROBES if k in hints], previews=[],
                ui="unknown", live_read="unknown", backend_write="unknown")


FIXTURE_STATES = {
    "app_resolution": {"default", "native", "dimensions", "no_override"},
    "clash_archive": {"empty_fixture_roundtrip", "nonempty_fixture_roundtrip"},
    "lsfg_global_model": {"off", "reported"}, "lsfg_app_model": {"off", "reported"},
    "lsfg_app_override": {"set", "not_set"}, "npu": {"status_only"},
    "vela_global_pause": {"paused", "not_paused"}, "vela_app_model": {"off", "reported"},
}


def npu_panel(name):
    # Match the ASCII token/camel-case boundaries used by the native Decky grant gate.
    return bool(re.search(r"(?<![A-Za-z])[Nn][Pp][Uu]|[Nn][Pp][Uu](?![A-Za-z])|"
                          r"(?<=[a-z])N[Pp][Uu]|Npu|[Nn][Pp]u(?=[A-Z])", name))


def scenario(row, name):
    # A caller-supplied report is not an attestation. Bind observations to the same
    # manifest subject and the fixed vocabulary; never carry through plugin text.
    state = row.get("fixture_state", {})
    require(isinstance(state, dict) and state.keys() <= FIXTURE_STATES.keys())
    categories = {"LSFG-VK + SGSR": {"lsfg_app_model", "lsfg_global_model", "lsfg_app_override"},
                  "Vela": {"vela_global_pause", "vela_app_model"}}
    permitted = categories.get(name, set()) | {"app_resolution"}
    if npu_panel(name):
        permitted = {"npu"}
    if name.strip().lower() in {"decky clash", "decky clash arm64", "decky-clash", "decky-clash-arm64"}:
        permitted = {"clash_archive"}
    require(state.keys() <= permitted and all(isinstance(v, str) and v in FIXTURE_STATES[k]
                                             for k, v in state.items()))
    require(type(row["registered"]) is bool and type(row["clean_exit"]) is bool)
    for key in ("frames", "steps", "call", "service", "warnings", "errors", "rejected"):
        require(integer(row[key]))
    requests = row["call"] + row["service"]
    require(row["rejected"] <= requests)
    if state:
        require(requests > row["rejected"])
        require("app_resolution" not in state or row["service"] > 0)
        require(not (state.keys() - {"app_resolution"}) or row["call"] > 0)
    seen = row["registered"] and row["frames"] > 0
    status = row["status"]
    require(status in {"ok", "failed", "timeout", "protocol_error", "exit_failed"})
    if status == "ok":
        require(seen and row["clean_exit"] and not row["errors"] and not row["rejected"])
    return dict(id=row["id"], status=status,
                registered=row["registered"], frames=row["frames"], errors=row["errors"],
                simulated_rpc=row["call"], simulated_service=row["service"],
                clean_exit=row["clean_exit"], input_steps=row["steps"],
                simulated_requests=requests, rejected=row["rejected"], warnings=row["warnings"],
                fixture_state=dict(state))


def matrix(audit=None, manifest=None, preview=None):
    result = dict(schema=1, evidence="offline_only", probes=list(checklist()), subjects=[],
                  preview_binding="none", next_checks=[])
    result["contracts"] = dict(host_read="validated_snapshot_only",
                               resolution="per_app_override_or_unknown",
                               resolution_reset="explicit_null_with_target_app_only",
                               clash_restore="fixture_only_in_memory_comparison",
                               shortcut_owner="verified_plugin_and_account_local_store_only",
                               lsfg_scope="matching_panel_app_id_only",
                               vela_pause="reported_paused_all_not_runtime_liveness",
                               backend_reset="not_proven_by_fixture",
                               npu="status_only_no_arguments",
                               independent_transport="not_proven_by_loader_rpc")
    require((manifest is None) == (preview is None))
    if audit is None:
        require(preview is None)
        return result
    require(type(audit["schema"]) is int and audit["schema"] == 1 and audit["mode"] == "static")
    plugins = audit["plugins"]
    require(isinstance(plugins, list) and 0 < len(plugins) <= 4096)
    lookup = {}
    for index, item in enumerate(plugins):
        key = digest(item["sha256"])
        require(key not in lookup)
        lookup[key] = index
        result["subjects"].append(classify(item, index))
    if preview is not None:
        require(isinstance(manifest, list) and 0 < len(manifest) <= 64)
        order = []
        for entry in manifest:
            if isinstance(entry, list):
                require(len(entry) == 5)
                sha, name = entry[1:3]
            else:
                sha, name = entry["sha256"], entry["name"]
            index = lookup[digest(sha)]
            require(isinstance(name, str) and name and name == plugins[index]["name"])
            order.append(index)
        result["preview_binding"] = "caller_supplied_manifest_order"
        if preview["status"] == "checked":
            require(integer(preview["count"]) and preview["count"] == len(order) and "results" not in preview)
            result["preview_binding"] = "preflight_only"
        else:
            rows = preview["results"]
            require(isinstance(rows, list) and len(rows) == len(order))
            require(all(integer(r["id"]) for r in rows))
            require(sorted(r["id"] for r in rows) == list(range(len(order))))
            ok = all(r["status"] == "ok" for r in rows)
            require(preview["status"] == ("ok" if ok else "failed"))
            for row in sorted(rows, key=lambda r: r["id"]):
                index = order[row["id"]]
                result["subjects"][index]["previews"].append(scenario(row, plugins[index]["name"]))
    for item in result["subjects"]:
        runs = item["previews"]
        flags = set(item["static_signals"])
        if runs:
            item["ui"] = "isolated_frames" if all(r["status"] == "ok" for r in runs) else "review_failed_run"
        if item["ui"] == "review_failed_run":
            priority, reason = 0, "resolve_preview_failure"
        elif flags & {"possible_side_effect", "dynamic", "cross_plugin", "loader_route",
                      "independent_transport", "network_reference"}:
            priority, reason = 1, "isolate_and_review_boundary"
        elif not runs:
            priority, reason = 2, "obtain_isolated_preview"
        elif item["candidate_reads"] is None or any(r["warnings"] for r in runs):
            priority, reason = 3, "review_unknown_contract"
        else:
            priority, reason = 4, "verify_data_source_without_writes"
        result["next_checks"].append(dict(priority=priority, audit_index=item["audit_index"], reason=reason))
    result["next_checks"].sort(key=lambda x: x["priority"])
    return result


def unique(pairs):
    data = dict(pairs)
    require(len(data) == len(pairs))
    return data


def read(path):
    require(path.is_file() and not path.is_symlink())
    with path.open("rb") as stream:
        raw = stream.read(8388609)
    require(len(raw) <= 8388608)
    value = json.loads(raw.decode("utf-8-sig"), object_pairs_hook=unique,
                       parse_constant=lambda _: require(False))
    require(value is not None)
    return value


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise ValueError("invalid arguments")


def main(argv=None):
    parser = Parser(description=__doc__, allow_abbrev=False)
    for key in ("audit", "manifest", "preview"):
        parser.add_argument("--" + key, type=Path)
    try:
        args = parser.parse_args(argv)
        result = matrix(**{key: read(path) for key, path in vars(args).items() if path is not None})
    except (OSError, ValueError, TypeError, KeyError, RecursionError, IndexError):
        print("Invalid or inconsistent offline evidence", file=sys.stderr)
        return 2
    print(json.dumps(result, sort_keys=True, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
