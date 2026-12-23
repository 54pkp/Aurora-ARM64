"""One S4-3 QA preflight: local synthetic fault trace and optional pinned native gate.

No product endpoints, device/network configuration, host data roots or custom
commands. The two stages are separate evidence; neither establishes product QA.
"""
import argparse
import json
import re

import s4_3_network_rehearsal as loopback
import s4_3_product_fixtures as native

PIN_ARGS = ("client", "client_sha256", "depot", "depot_sha256")


def plan():
    return {
        "schema": "agy.s4-3.preflight.v1",
        "scope": "local_synthetic_and_pinned_native_fixtures_only",
        "preflight_result": "not_run",
        "device_qa": "not_run",
        "rows": {row: {"product_status": "not_run"} for row in loopback.ROWS},
        "native": native.plan(),
        "loopback": loopback.plan(),
    }


def require(ok, reason):
    if not ok:
        raise native.Blocked(reason)


def verify_native(report, client_sha, depot_sha):
    require(report["schema"] == native.plan()["schema"] and report["fixture_status"] == "passed"
            and report["device_qa"] == "not_run" and set(report["rows"]) == set(native.TESTS)
            and report.get("artifacts") == {"client_sha256": client_sha, "depot_sha256": depot_sha},
            "native receipt/pin mismatch")
    for row, tests in native.TESTS.items():
        results = report["rows"][row]
        require(results["product_status"] == "not_run", "native receipt promoted product")
        entries = results["fixture_results"]
        require([entry["test"] for entry in entries] == [name for _, name, _ in tests],
                "incomplete or reordered native tests")
        for entry in entries:
            ids = entry.get("namespace_ids", {})
            require(entry.get("fixture_status") == "passed" and entry.get("exit") == 0
                    and set(ids) == set(native.REQUIRED_NAMESPACES)
                    and all(type(value) is int and value > 0 for value in ids.values()),
                    "native exact test or namespace witness missing")


def valid_sha(digest):
    return isinstance(digest, str) and re.fullmatch(r"[0-9a-f]{64}", digest) is not None


def verify_loopback(report, rows=None, *, abort=False):
    selected = loopback.selected_rows(rows)
    require(type(abort) is bool and (not abort or len(selected) == 1), "invalid abort receipt scope")
    expected_result = "abort_recovered_no_commit" if abort else "passed"
    require(report["schema"] == loopback.plan()["schema"] and report["fixture_result"] == expected_result
            and report["device_qa"] == "not_run" and set(report["rows"]) == set(selected)
            and report.get("fixture_cleanup") == "baseline_verified_and_root_removed"
            and report.get("restore_receipt", {}).get("baseline") == report.get("restore_receipt", {}).get("restored")
            and set(report.get("restore_receipt", {}).get("baseline", {})) == {"catalog.json", "state.json", "shortcuts.json"}
            and re.fullmatch(r"[0-9a-f]{32}", report.get("fixture_run_id", "")) is not None,
            "loopback fixture or rollback receipt incomplete")
    for digest in report["restore_receipt"]["baseline"].values():
        require(type(digest.get("bytes")) is int and 0 < digest["bytes"] <= 64 * 1024
                and valid_sha(digest.get("sha256")), "invalid fixture restore digest or size")
    for row in selected:
        expected_target = loopback.FAULT_TARGETS[row]
        evidence = report["rows"][row]
        require(evidence["product_status"] == "not_run", "loopback receipt promoted product")
        detail = evidence["fixture_evidence"]
        trace = detail["fault_trace"]
        expected_history = loopback.EXPECTED_ABORT_HISTORY if abort else loopback.EXPECTED_HISTORY
        require(detail.get("request_history") == expected_history[row],
                "missing or unexpected fixture request history")
        if abort:
            require(detail.get("intentional_abort_observed") is True
                    and detail.get("faults_released") is True
                    and detail.get("prepared_state_unchanged") is True
                    and detail.get("application_commit") is False,
                    "abort without no-commit recovery witness")
        elif row == "L08.11":
            require(detail["committed_before_fault"] == 1 and detail["resumed_chunks"] == 2
                    and detail["verified_prefix_requested_once"] is True
                    and detail["whole_sha256"] == loopback.sha(b"".join(loopback.CHUNKS.values())),
                    "download prefix or final hash witness missing")
        elif row == "L11.08":
            require(detail["before_revision"] == 1 and detail["after_revision"] == 2
                    and detail["old_retained_on_failure"] is True
                    and detail["old_sha256"] == loopback.sha(loopback.OLD)
                    and detail["new_sha256"] == loopback.sha(loopback.NEW),
                    "Workshop revision or publication witness missing")
        else:
            require(detail["local_save_unchanged"] is True
                    and detail["content_service_alive_during_cloud_fault"] is True
                    and detail["local_save_sha256"] == loopback.sha(loopback.LOCAL_SAVE)
                    and detail["remote_save_sha256"] == loopback.sha(loopback.CLOUD_SAVE),
                    "Cloud fixture identity or save witness missing")
        final_phase = "transport_restored_no_commit" if abort else "recovered"
        require(trace["target"] == expected_target
                and [phase["phase"] for phase in trace["phases"]] == ["baseline", "interrupted", final_phase],
                "loopback phase/target mismatch")
        before, during, after = trace["phases"]
        require(all(valid_sha(phase["state_sha256"]) for phase in trace["phases"])
                and before["state_sha256"] == during["state_sha256"]
                and ((before["state_sha256"] == after["state_sha256"]) == abort),
                "synthetic failure changed state or recovery was unobserved")
        require(all(phase["controls"] == loopback.CONTROL_DIGESTS for phase in trace["phases"]),
                "independent control receipt mismatch")
        expected_bytes = len(loopback.ROUTES[expected_target["service"]][expected_target["route"]])
        expected_partial = expected_bytes // 2 if expected_target["mode"] == "cut" else 0
        require(during.get("received_partial_bytes") == expected_partial
                and during.get("expected_complete_bytes") == expected_bytes
                and after.get("recovered_complete_sha256") == loopback.sha(
                    loopback.ROUTES[expected_target["service"]][expected_target["route"]]),
                "cut or recovered bytes not verified")


def execute(action, args):
    report = plan()
    stage = "arguments"
    try:
        values = [getattr(args, key) for key in PIN_ARGS]
        if action == "run":
            require(all(values), "both staged artifacts and SHA-256 pins required")
            require(all(re.fullmatch(r"[0-9a-f]{64}", value) for value in (values[1], values[3])),
                    "artifact SHA-256 required")
            # Fail closed before the synthetic stage when the native gate is
            # unavailable. No path-based, unpinned, or unisolated fallback.
            stage = "native"
            result = native.run(*values)
            verify_native(result, values[1], values[3])
            report["native"] = result
        else:
            require(not any(value is not None for value in values), "artifact options require run")
        if action in ("run", "rehearse"):
            stage = "loopback"
            result = loopback.rehearse()
            verify_loopback(result)
            report["loopback"] = result
            report["preflight_result"] = ("both_fixture_stages_passed" if action == "run"
                                          else "synthetic_only_passed")
        return report, 0
    except Exception as error:
        report["preflight_result"] = "blocked"
        report["blocked_stage"] = stage
        # No filesystem paths, endpoint inputs, exception messages or raw
        # libtest stdout/stderr are copied into the QA receipt.
        report["error_type"] = type(error).__name__
        # Our own fixed gate reasons contain no paths, credentials or user
        # inputs. Other exception text is never copied.
        if isinstance(error, (native.Blocked, loopback.FixtureError)) and re.fullmatch(
                r"[A-Za-z0-9 _-]{1,120}", str(error)):
            report["blocked_reason"] = str(error)
        if stage == "native":
            report["native"]["fixture_status"] = "blocked"
        elif stage == "loopback":
            report["loopback"]["fixture_result"] = "blocked"
        return report, 2


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", nargs="?", choices=("plan", "rehearse", "run"), default="plan")
    for key in PIN_ARGS:
        parser.add_argument("--" + key.replace("_", "-"))
    args = parser.parse_args(argv)
    report, code = execute(args.action, args)
    print(json.dumps(report, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
