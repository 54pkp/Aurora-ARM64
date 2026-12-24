"""Unit tests for real Aurora / Decky Loader 3.3.1 / Vela P09b.06/.07/.08 verification paths.

Strictly verifies:
  1. Zero `shutil` imports or `shutil.*` mock shortcuts exist in `p09b_vela_update_cancel.py`.
  2. Real Decky Loader v3.3.1 JSON-RPC & event wire protocol (`RealDeckyLoaderClient`,
     `InstallPromptTicket`, `read_loader_snapshot`, `decide_install_prompt`, `reload_plugin`,
     `verify_live_update_cancel_flow`).
  3. Fail-closed real Aurora/Loader/Vela evidence verification (`verify_real_aurora_vela_run`)
     for P09b.06 (Migration), P09b.07 (Update Cancel), and P09b.08 (Rollback), including
     strict rejection of Python `shutil`/loopback mocks, cancel-before-confirm state
     preservation, rollback integrity, telemetry bounds, and NPU redline enforcement.
"""

import ast
import contextlib
import copy
import io
import json
from pathlib import Path
import tempfile
from typing import Any, Callable, Dict, List, Optional
import unittest
from unittest import mock

import p09b_vela_update_cancel as p09b
from p09b_vela_update_cancel import (
    INSTALL_PROMPT_DEADLINE_MS,
    INSTALL_TYPE_UPDATE,
    NEW_VERSION,
    OLD_VERSION,
    PLUGIN_NAME,
    InstallPromptTicket,
    RealDeckyLoaderClient,
    VelaFixtureError,
    is_supported_loader_version,
    main,
    validate_loopback_endpoint,
    verify_real_aurora_vela_run,
)


SHA_A = "a" * 64
SHA_B = "b" * 64
SHA_C = "c" * 64
SHA_D = "d" * 64
SHA_E = "e" * 64
SHA_F = "f" * 64
SHA_1 = "1" * 64
SHA_2 = "2" * 64
COMMIT_40 = "74ecfd7e" + "0" * 32


class InMemoryLoaderWireTransport:
    """Deterministic in-memory Decky Loader 3.3.1 wire transport (zero sockets)."""

    def __init__(
        self,
        *,
        responder: Callable[[Dict[str, Any], List[Dict[str, Any]]], None],
        queued_incoming: Optional[List[Dict[str, Any]]] = None,
    ) -> None:
        self._responder = responder
        self._incoming: List[Dict[str, Any]] = list(queued_incoming or [])
        self.sent: List[Dict[str, Any]] = []
        self.closed = False

    def enqueue(self, frame: Dict[str, Any]) -> None:
        self._incoming.append(copy.deepcopy(frame))

    def send_frame(self, payload: Dict[str, Any]) -> None:
        self.sent.append(copy.deepcopy(payload))
        self._responder(payload, self._incoming)

    def recv_frame(self, timeout_s: Optional[float] = None) -> Dict[str, Any]:
        _ = timeout_s
        if not self._incoming:
            raise VelaFixtureError("RpcTimeout", "no queued wire frame")
        return self._incoming.pop(0)

    def close(self) -> None:
        self.closed = True


def _make_loader_health(
    *,
    version: str = "v3.3.1",
    inconsistent_count: int = 0,
    backend_health_verified: bool = False,
) -> Dict[str, Any]:
    return {
        "connected": True,
        "loader_version": version,
        "version_supported": True,
        "total_plugins": 8,
        "enabled_plugins": 7,
        "disabled_plugins": 1,
        "hidden_plugins": 0,
        "inconsistent_count": inconsistent_count,
        "quarantined_count": 0,
        "backend_health_verified": backend_health_verified,
    }


def _make_management_telemetry(operation: str, outcome_notice: str) -> Dict[str, Any]:
    lh = _make_loader_health()
    return {
        "baseline": {
            "open": True,
            "route": "catalog_list",
            "notice": None,
            "stage_operation": None,
            "stage_synced": False,
            "pending_upgrade_reconcile": False,
            "loader_health": copy.deepcopy(lh),
        },
        "review-cancel": {
            "open": True,
            "route": "stage_review",
            "notice": "ready",
            "stage_operation": operation,
            "stage_synced": False,
            "pending_upgrade_reconcile": False,
            "loader_health": copy.deepcopy(lh),
        },
        "cancelled": {
            "open": True,
            "route": "plugin_detail",
            "notice": "cancelled",
            "stage_operation": None,
            "stage_synced": False,
            "pending_upgrade_reconcile": False,
            "loader_health": copy.deepcopy(lh),
        },
        "review-confirm": {
            "open": True,
            "route": "stage_review",
            "notice": "ready",
            "stage_operation": operation,
            "stage_synced": False,
            "pending_upgrade_reconcile": False,
            "loader_health": copy.deepcopy(lh),
        },
        "outcome": {
            "open": True,
            "route": "plugin_detail",
            "notice": outcome_notice,
            "stage_operation": None,
            "stage_synced": False,
            "pending_upgrade_reconcile": False,
            "loader_health": copy.deepcopy(lh),
        },
        "refreshed": {
            "open": True,
            "route": "catalog_list",
            "notice": None,
            "stage_operation": None,
            "stage_synced": False,
            "pending_upgrade_reconcile": False,
            "loader_health": copy.deepcopy(lh),
        },
    }


def _make_redlines() -> Dict[str, Any]:
    return {
        "npu_plugin_sha256_before": SHA_1,
        "npu_plugin_sha256_after": SHA_1,
        "npu_power_writes": 0,
        "npu_updater_procs": 0,
        "sibling_plugins_sha256_before": SHA_2,
        "sibling_plugins_sha256_after": SHA_2,
    }


def _make_valid_p09b06_evidence() -> Dict[str, Any]:
    baseline = {
        "version": OLD_VERSION,
        "plugin_sha256": SHA_A,
        "settings_sha256": SHA_C,
        "transition_count": 1,
        "grant_epoch": 1,
        "loader_plugin_version": OLD_VERSION,
    }
    return {
        "row": "P09b.06",
        "execution_mode": "real_aurora_loader",
        "aurora_pid": 1886512,
        "binary_sha256": SHA_F,
        "commit": COMMIT_40,
        "loader_rpc_trace": [
            {"id": 1, "route": "loader/get_plugins", "args": [], "origin": "aurora_manage"},
            {"id": 2, "route": "loader/reload_plugin", "args": [PLUGIN_NAME], "origin": "aurora_manage"},
            {"id": 3, "route": "loader/get_plugins", "args": [], "origin": "aurora_manage"},
        ],
        "decky_management": _make_management_telemetry("upgrade", "ready"),
        "cancel_writes": {"live_package": 0, "settings": 0, "saved_grants": 0, "loader": 0},
        "baseline": copy.deepcopy(baseline),
        "cancelled": copy.deepcopy(baseline),
        "upgraded": {
            "version": NEW_VERSION,
            "plugin_sha256": SHA_B,
            "settings_sha256": SHA_D,
            "transition_count": 2,
            "grant_epoch": 2,
            "loader_plugin_version": NEW_VERSION,
        },
        "migration": {
            "from_schema": 1,
            "to_schema": 2,
            "user_prefs_preserved": True,
            "per_game_configs_preserved": True,
        },
        "redlines": _make_redlines(),
    }


def _make_valid_p09b07_evidence() -> Dict[str, Any]:
    snap = {
        "version": OLD_VERSION,
        "plugin_sha256": SHA_A,
        "settings_sha256": SHA_C,
        "update_json_sha256": SHA_E,
    }
    return {
        "row": "P09b.07",
        "execution_mode": "real_aurora_loader",
        "aurora_pid": 1878501,
        "binary_sha256": SHA_F,
        "commit": COMMIT_40,
        "loader_rpc_trace": [
            {"id": 1, "route": "loader/get_plugins", "args": [], "origin": "aurora_session"},
            {
                "id": 19,
                "route": "utilities/cancel_plugin_install",
                "args": ["req-vela-0321"],
                "origin": "aurora_native_modal",
                "reply": {"type": 1, "id": 19, "result": None},
            },
        ],
        "install_prompt": {
            "artifact": PLUGIN_NAME,
            "version": NEW_VERSION,
            "request_id": "req-vela-0321",
            "install_type": INSTALL_TYPE_UPDATE,
            "default_focus": "Cancel",
            "toast_text": "已取消",
        },
        "baseline": copy.deepcopy(snap),
        "after_cancel": copy.deepcopy(snap),
        "redlines": _make_redlines(),
    }


def _make_valid_p09b08_evidence() -> Dict[str, Any]:
    upgraded_snap = {
        "version": NEW_VERSION,
        "plugin_sha256": SHA_B,
        "settings_sha256": SHA_D,
        "transition_count": 2,
        "grant_epoch": 2,
        "loader_plugin_version": NEW_VERSION,
    }
    return {
        "row": "P09b.08",
        "execution_mode": "real_aurora_loader",
        "aurora_pid": 1886512,
        "binary_sha256": SHA_F,
        "commit": COMMIT_40,
        "loader_rpc_trace": [
            {"id": 1, "route": "loader/get_plugins", "args": [], "origin": "aurora_manage"},
            {"id": 2, "route": "loader/reload_plugin", "args": [PLUGIN_NAME], "origin": "aurora_manage"},
            {"id": 3, "route": "loader/get_plugins", "args": [], "origin": "aurora_manage"},
        ],
        "decky_management": _make_management_telemetry("rollback", "disk_restored"),
        "cancel_writes": {"live_package": 0, "settings": 0, "saved_grants": 0, "loader": 0},
        "pre_upgrade_baseline": {
            "version": OLD_VERSION,
            "plugin_sha256": SHA_A,
            "settings_sha256": SHA_C,
            "transition_count": 1,
            "grant_epoch": 1,
        },
        "baseline": copy.deepcopy(upgraded_snap),
        "cancelled": copy.deepcopy(upgraded_snap),
        "native_result": "disk_restored",
        "rolled_back": {
            "version": OLD_VERSION,
            "plugin_sha256": SHA_A,
            "settings_sha256": SHA_C,
            "transition_count": 3,
            "grant_epoch": 3,
            "loader_plugin_version": OLD_VERSION,
        },
        "redlines": _make_redlines(),
    }


class P09bVelaRealProtocolAndAntiMockTests(unittest.TestCase):
    def setUp(self) -> None:
        for name in ("socket.socket", "subprocess.Popen", "os.system"):
            patcher = mock.patch(name, side_effect=AssertionError("forbidden live action: " + name))
            patcher.start()
            self.addCleanup(patcher.stop)

    # --- 1. Zero shutil mock shortcuts AST & runtime verification ---

    def test_module_contains_zero_shutil_imports_or_calls(self) -> None:
        src_path = Path(p09b.__file__).resolve()
        tree = ast.parse(src_path.read_text(encoding="utf-8"), filename=str(src_path))
        self.assertFalse(hasattr(p09b, "shutil"), "p09b_vela_update_cancel must not import shutil")

        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    self.assertNotEqual(alias.name.split(".")[0], "shutil")
            elif isinstance(node, ast.ImportFrom):
                self.assertNotEqual((node.module or "").split(".")[0], "shutil")
            elif isinstance(node, ast.Attribute):
                if isinstance(node.value, ast.Name) and node.value.id == "shutil":
                    self.fail(f"forbidden shutil.{node.attr} reference at line {node.lineno}")
            elif isinstance(node, ast.Call):
                if isinstance(node.func, ast.Name) and node.func.id == "__import__":
                    if node.args and isinstance(node.args[0], ast.Constant) and node.args[0].value == "shutil":
                        self.fail("forbidden dynamic __import__('shutil')")

    # --- 2. Real Decky Loader 3.3.1 wire protocol verification ---

    def test_loader_version_and_loopback_guards(self) -> None:
        for ok in ("v3.3.1", "3.3.1", "3.3.2", "v3.4.0", "3.10.0-pre1"):
            self.assertTrue(is_supported_loader_version(ok), ok)
        for bad in ("v2.9.9", "3.3.0", "v4.0.0", "3.3", "", "/etc/passwd", "v3.3.1\n", 331, None):
            self.assertFalse(is_supported_loader_version(bad), repr(bad))

        self.assertEqual(validate_loopback_endpoint("127.0.0.1", 1337), ("127.0.0.1", 1337))
        self.assertEqual(validate_loopback_endpoint("localhost", 1337), ("localhost", 1337))
        for bad_host in ("0.0.0.0", "192.168.1.5", "example.com", ""):
            with self.assertRaises(VelaFixtureError) as ctx:
                validate_loopback_endpoint(bad_host, 1337)
            self.assertEqual(ctx.exception.code, "ForbiddenHost")
        for bad_port in (0, -1, 65536, "1337"):
            with self.assertRaises(VelaFixtureError) as ctx:
                validate_loopback_endpoint("127.0.0.1", bad_port)  # type: ignore[arg-type]
            self.assertEqual(ctx.exception.code, "InvalidInput")

    def test_real_loader_update_cancel_protocol_flow_preserves_catalog_and_npu(self) -> None:
        catalog = [
            {"name": PLUGIN_NAME, "version": OLD_VERSION, "disabled": False},
            {"name": "Armada Control", "version": "0.14.0", "disabled": False},
            {"name": "Odin3 NPU Power", "version": "0.1.1", "disabled": False},
        ]
        settings_map = {
            "pluginOrder": [PLUGIN_NAME, "Armada Control", "Odin3 NPU Power"],
            "hiddenPlugins": [],
            "disabled_plugins": [],
            "sortPlugins": False,
        }
        prompt_sent = False

        def responder(req: Dict[str, Any], out: List[Dict[str, Any]]) -> None:
            nonlocal prompt_sent
            route = req["route"]
            rpc_id = req["id"]
            if route == "utilities/get_version":
                out.append({"type": 1, "id": rpc_id, "result": "v3.3.1"})
            elif route == "loader/get_plugins":
                out.append({"type": 1, "id": rpc_id, "result": copy.deepcopy(catalog)})
            elif route == "utilities/settings/get":
                key = req["args"][0]
                out.append({"type": 1, "id": rpc_id, "result": copy.deepcopy(settings_map[key])})
                # After the final baseline settings read, Decky Loader broadcasts the Vela update prompt.
                if key == "sortPlugins" and not prompt_sent:
                    prompt_sent = True
                    out.append({"type": 3, "event": "loader/some_noise", "args": []})
                    out.append({
                        "type": 3,
                        "event": "loader/add_plugin_install_prompt",
                        "args": [PLUGIN_NAME, NEW_VERSION, "req-vela-0321", SHA_B, INSTALL_TYPE_UPDATE],
                    })
            elif route == "utilities/cancel_plugin_install":
                # Interleaved event before exact null ACK must be handled cleanly.
                out.append({"type": 3, "event": "loader/heartbeat", "args": []})
                out.append({"type": 1, "id": rpc_id, "result": None})
            else:
                raise AssertionError(f"unexpected route dispatched: {route}")

        transport = InMemoryLoaderWireTransport(responder=responder)
        client = RealDeckyLoaderClient(transport, session_id=7)
        report = client.verify_live_update_cancel_flow()

        self.assertEqual(report["row"], "P09b.07")
        self.assertEqual(report["execution_mode"], "real_aurora_loader")
        self.assertEqual(report["loader_version"], "v3.3.1")
        self.assertEqual(report["cancel_calls"], 1)
        self.assertEqual(report["confirm_calls"], 0)
        self.assertEqual(report["install_calls"], 0)
        self.assertTrue(report["catalog_unchanged"])
        self.assertFalse(report["backend_health_verified"])
        self.assertEqual(report["cancel_receipt"]["outcome"], "Cancelled")
        self.assertEqual(report["cancel_receipt"]["toast_text"], "Cancelled")
        self.assertTrue(report["cancel_receipt"]["rpc_ack_only"])
        self.assertEqual(
            report["cancel_receipt"]["request"]["route"],
            "utilities/cancel_plugin_install",
        )
        self.assertEqual(
            report["cancel_receipt"]["request"]["args"],
            ["req-vela-0321"],
        )
        self.assertEqual(report["cancel_receipt"]["receipt"]["result"], None)

    def test_real_loader_ticket_single_use_deadline_session_bad_ack_and_npu_lock(self) -> None:
        # 1. NPU-locked install prompt refused at parse time.
        with self.assertRaises(VelaFixtureError) as ctx:
            InstallPromptTicket.from_broadcast_frame(
                {
                    "type": 3,
                    "event": "loader/add_plugin_install_prompt",
                    "args": ["Odin3 NPU Power", "0.2.0", "req-npu", SHA_1, INSTALL_TYPE_UPDATE],
                },
                session_id=1,
            )
        self.assertEqual(ctx.exception.code, "ReadOnlyLocked")

        # 2. Single-use enforcement: second cancel sends 0 additional RPCs.
        def ok_cancel(req: Dict[str, Any], out: List[Dict[str, Any]]) -> None:
            out.append({"type": 1, "id": req["id"], "result": None})

        tr = InMemoryLoaderWireTransport(responder=ok_cancel)
        client = RealDeckyLoaderClient(tr, session_id=3)
        ticket = InstallPromptTicket.from_broadcast_frame(
            {
                "type": 3,
                "event": "loader/add_plugin_install_prompt",
                "args": [PLUGIN_NAME, NEW_VERSION, "req-single", SHA_B, INSTALL_TYPE_UPDATE],
            },
            session_id=3,
            received_ms=100,
        )
        client.decide_install_prompt(ticket, "cancel", now_ms=1500)
        with self.assertRaises(VelaFixtureError) as ctx:
            client.decide_install_prompt(ticket, "cancel", now_ms=1600)
        self.assertEqual(ctx.exception.code, "TicketAlreadyConsumed")
        self.assertEqual(client.cancel_calls, 1)

        # 3. Session mismatch sends 0 RPCs.
        other_ticket = InstallPromptTicket(
            session_id=99,
            artifact=PLUGIN_NAME,
            version=NEW_VERSION,
            request_id="req-other",
            sha256_hash=SHA_B,
            install_type=INSTALL_TYPE_UPDATE,
            received_ms=0,
        )
        with self.assertRaises(VelaFixtureError) as ctx:
            client.decide_install_prompt(other_ticket, "cancel", now_ms=500)
        self.assertEqual(ctx.exception.code, "SessionMismatch")
        self.assertEqual(client.cancel_calls, 1)

        # 4. 30s deadline expiration sends 0 RPCs.
        expiring = InstallPromptTicket(
            session_id=3,
            artifact=PLUGIN_NAME,
            version=NEW_VERSION,
            request_id="req-exp",
            sha256_hash=SHA_B,
            install_type=INSTALL_TYPE_UPDATE,
            received_ms=100,
        )
        with self.assertRaises(VelaFixtureError) as ctx:
            client.decide_install_prompt(expiring, "cancel", now_ms=100 + INSTALL_PROMPT_DEADLINE_MS)
        self.assertEqual(ctx.exception.code, "DeadlineExpired")
        self.assertEqual(client.cancel_calls, 1)

        # 5. Non-null ACK and RPC error fail closed.
        for bad_reply, expected_code in (
            ({"type": 1, "id": 1, "result": True}, "InvalidAck"),
            ({"type": 1, "id": 999, "result": None}, "InvalidAck"),
            ({"type": 2, "id": 1, "exception": "denied"}, "RpcError"),
        ):
            with self.subTest(bad_reply=bad_reply):
                bad_tr = InMemoryLoaderWireTransport(
                    responder=lambda _req, out, r=bad_reply: out.append(copy.deepcopy(r))
                )
                bad_client = RealDeckyLoaderClient(bad_tr, session_id=1)
                t = InstallPromptTicket(
                    session_id=1,
                    artifact=PLUGIN_NAME,
                    version=NEW_VERSION,
                    request_id="req-bad",
                    sha256_hash=SHA_B,
                    install_type=INSTALL_TYPE_UPDATE,
                    received_ms=0,
                )
                with self.assertRaises(VelaFixtureError) as err_ctx:
                    bad_client.decide_install_prompt(t, "cancel", now_ms=100)
                self.assertEqual(err_ctx.exception.code, expected_code)

    def test_real_loader_reload_distinguishes_verified_import_queued_and_blocks_npu(self) -> None:
        # 1. Reload with matching loader/import_plugin -> verified (still backend_health_verified=False).
        def verified_reload(req: Dict[str, Any], out: List[Dict[str, Any]]) -> None:
            out.append({"type": 1, "id": req["id"], "result": None})
            out.append({"type": 3, "event": "loader/import_plugin", "args": [PLUGIN_NAME, NEW_VERSION]})

        c1 = RealDeckyLoaderClient(InMemoryLoaderWireTransport(responder=verified_reload))
        r1 = c1.reload_plugin(PLUGIN_NAME, expected_version=NEW_VERSION)
        self.assertEqual(r1["outcome"], "verified")
        self.assertTrue(r1["import_observed"])
        self.assertFalse(r1["backend_health_verified"])

        # 2. Reload with null ACK only (no import event) -> queued_unverified.
        def queued_reload(req: Dict[str, Any], out: List[Dict[str, Any]]) -> None:
            out.append({"type": 1, "id": req["id"], "result": None})

        c2 = RealDeckyLoaderClient(InMemoryLoaderWireTransport(responder=queued_reload))
        r2 = c2.reload_plugin(PLUGIN_NAME, expected_version=NEW_VERSION)
        self.assertEqual(r2["outcome"], "queued_unverified")
        self.assertFalse(r2["import_observed"])
        self.assertFalse(r2["backend_health_verified"])

        # 3. Reloading Odin3 NPU Power or /run/vela-npu/power is permanently locked.
        for forbidden in ("Odin3 NPU Power", "npu-helper", "/run/vela-npu/power/mode"):
            with self.assertRaises(VelaFixtureError) as ctx:
                c2.reload_plugin(forbidden)
            self.assertIn(ctx.exception.code, ("ReadOnlyLocked", "InvalidInput"))

        # 4. Snapshot detects memory vs saved disabled_plugins inconsistency.
        def inconsistent_snap(req: Dict[str, Any], out: List[Dict[str, Any]]) -> None:
            route = req["route"]
            if route == "utilities/get_version":
                out.append({"type": 1, "id": req["id"], "result": "v3.3.1"})
            elif route == "loader/get_plugins":
                out.append({"type": 1, "id": req["id"], "result": [
                    {"name": PLUGIN_NAME, "version": OLD_VERSION, "disabled": False},
                ]})
            elif route == "utilities/settings/get":
                key = req["args"][0]
                val = [PLUGIN_NAME] if key == "disabled_plugins" else ([] if key != "sortPlugins" else False)
                out.append({"type": 1, "id": req["id"], "result": val})

        c3 = RealDeckyLoaderClient(InMemoryLoaderWireTransport(responder=inconsistent_snap))
        snap = c3.read_loader_snapshot()
        self.assertEqual(snap["loader_health"]["inconsistent_count"], 1)
        self.assertEqual(snap["loader_health"]["inconsistent_plugins"], [PLUGIN_NAME])
        self.assertFalse(snap["loader_health"]["backend_health_verified"])

    # --- 3. Real Aurora/Loader/Vela evidence verification & C5-W92 anti-mock gates ---

    def test_verify_real_aurora_vela_accepts_complete_real_p09b06_07_08_bundles(self) -> None:
        for builder, expected_row in (
            (_make_valid_p09b06_evidence, "P09b.06"),
            (_make_valid_p09b07_evidence, "P09b.07"),
            (_make_valid_p09b08_evidence, "P09b.08"),
        ):
            with self.subTest(row=expected_row):
                res = verify_real_aurora_vela_run(builder())
                self.assertEqual(res["row"], expected_row)
                self.assertEqual(res["verdict"], "REVIEW_READY", res["problems"])
                self.assertFalse(res["pass"])  # Checker never self-promotes SSoT.
                self.assertFalse(res["mock_shortcuts_detected"])
                self.assertEqual(res["problems"], [])

    def test_verify_real_rejects_shutil_and_loopback_mock_shortcuts_fail_closed(self) -> None:
        # 1. C5-W92 pattern: Python script using shutil.copytree / loopback_mock.
        for bad_patch in (
            {"notes": "copied via shutil.copytree(iso_backup, rb_stage)"},
            {"execution_mode": "sandbox_offline"},
            {"synthetic_only": True},
            {"loader_rpc_trace": []},
            {"notes": "used _LoopbackMockReleaseServer loopback_mock"},
        ):
            with self.subTest(bad_patch=bad_patch):
                ev = _make_valid_p09b06_evidence()
                ev.update(bad_patch)
                res = verify_real_aurora_vela_run(ev)
                self.assertEqual(res["verdict"], "NO_GO")
                self.assertTrue(res["mock_shortcuts_detected"])
                self.assertEqual(res["device_qa"], "rejected_mock")

        # 2. P09b.06 with only get_plugins and NO reload/upgrade RPC -> MockShortcutRejected.
        ev06 = _make_valid_p09b06_evidence()
        ev06["loader_rpc_trace"] = [{"id": 1, "route": "loader/get_plugins", "args": []}]
        r06 = verify_real_aurora_vela_run(ev06)
        self.assertEqual(r06["verdict"], "NO_GO")
        self.assertTrue(r06["mock_shortcuts_detected"])

    def test_verify_real_rejects_cancel_writes_rollback_drift_telemetry_and_redline_faults(self) -> None:
        # 1. Cancel-at-review mutated disk or state on P09b.06.
        ev06 = _make_valid_p09b06_evidence()
        ev06["cancel_writes"]["live_package"] = 1
        self.assertEqual(verify_real_aurora_vela_run(ev06)["verdict"], "NO_GO")

        # 2. Rollback did not restore exact 0.25.1 plugin SHA-256 or v1 settings SHA-256.
        ev08_bad_hash = _make_valid_p09b08_evidence()
        ev08_bad_hash["rolled_back"]["settings_sha256"] = SHA_D
        self.assertEqual(verify_real_aurora_vela_run(ev08_bad_hash)["verdict"], "NO_GO")

        # 3. Rollback transition_count did not strictly advance beyond upgraded generation.
        ev08_stale_epoch = _make_valid_p09b08_evidence()
        ev08_stale_epoch["rolled_back"]["transition_count"] = 2
        self.assertEqual(verify_real_aurora_vela_run(ev08_stale_epoch)["verdict"], "NO_GO")

        # 4. Telemetry falsely claimed backend_health_verified=True from Loader metadata.
        ev08_false_health = _make_valid_p09b08_evidence()
        ev08_false_health["decky_management"]["refreshed"]["loader_health"]["backend_health_verified"] = True
        self.assertEqual(verify_real_aurora_vela_run(ev08_false_health)["verdict"], "NO_GO")

        # 5. P09b.07 cancel emitted confirm_plugin_install or drifted update.json SHA-256.
        ev07_confirm = _make_valid_p09b07_evidence()
        ev07_confirm["loader_rpc_trace"].append(
            {"id": 20, "route": "utilities/confirm_plugin_install", "args": ["req-vela-0321"]}
        )
        self.assertEqual(verify_real_aurora_vela_run(ev07_confirm)["verdict"], "NO_GO")

        ev07_drift = _make_valid_p09b07_evidence()
        ev07_drift["after_cancel"]["update_json_sha256"] = SHA_D
        self.assertEqual(verify_real_aurora_vela_run(ev07_drift)["verdict"], "NO_GO")

        # 6. Unbound plugin bridge attempted utilities/install_plugin.
        ev07_unbound = _make_valid_p09b07_evidence()
        ev07_unbound["loader_rpc_trace"].append(
            {"id": 21, "route": "utilities/install_plugin", "args": ["Vela"], "origin": "generic_plugin_bridge"}
        )
        self.assertEqual(verify_real_aurora_vela_run(ev07_unbound)["verdict"], "NO_GO")

        # 7. NPU redline violation (power write or Odin3 NPU Power plugin hash change).
        ev08_npu = _make_valid_p09b08_evidence()
        ev08_npu["redlines"]["npu_power_writes"] = 1
        self.assertEqual(verify_real_aurora_vela_run(ev08_npu)["verdict"], "NO_GO")

        ev08_npu_tree = _make_valid_p09b08_evidence()
        ev08_npu_tree["redlines"]["npu_plugin_sha256_after"] = SHA_D
        self.assertEqual(verify_real_aurora_vela_run(ev08_npu_tree)["verdict"], "NO_GO")

    def test_cli_verify_real_subcommand_accepts_valid_and_rejects_mock_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ok_file = Path(tmp) / "p09b08-real.json"
            ok_file.write_text(json.dumps(_make_valid_p09b08_evidence()), encoding="utf-8")

            out_ok = io.StringIO()
            with contextlib.redirect_stdout(out_ok):
                rc_ok = main(["verify-real", "--evidence", str(ok_file)])
            self.assertEqual(rc_ok, 0)
            parsed_ok = json.loads(out_ok.getvalue())
            self.assertEqual(parsed_ok["verdict"], "REVIEW_READY")
            self.assertFalse(parsed_ok["mock_shortcuts_detected"])

            mock_ev = _make_valid_p09b08_evidence()
            mock_ev["notes"] = "simulated via shutil.copytree"
            bad_file = Path(tmp) / "p09b08-mock.json"
            bad_file.write_text(json.dumps(mock_ev), encoding="utf-8")

            out_bad = io.StringIO()
            with contextlib.redirect_stdout(out_bad):
                rc_bad = main(["verify-real", "--evidence", str(bad_file)])
            self.assertEqual(rc_bad, 1)
            parsed_bad = json.loads(out_bad.getvalue())
            self.assertEqual(parsed_bad["verdict"], "NO_GO")
            self.assertTrue(parsed_bad["mock_shortcuts_detected"])

        out_missing = io.StringIO()
        with contextlib.redirect_stdout(out_missing):
            rc_missing = main(["verify-real"])
        self.assertEqual(rc_missing, 2)
        self.assertEqual(json.loads(out_missing.getvalue())["fixture_status"], "blocked")


if __name__ == "__main__":
    unittest.main()
