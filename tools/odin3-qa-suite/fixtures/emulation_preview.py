"""Emulation-only inert shortcut and launch-intent rehearsal. No device adapter."""
from copy import deepcopy

from fixture_gate import FixtureGate, GateError, ID, SOURCE


class EmulationPreview:
    """Accept only an owned fixture run; never resolve binaries or launch anything."""

    def __init__(self, gate):
        if type(gate) is not FixtureGate:
            raise GateError("an owned synthetic run is required")
        self._gate = gate
        self._receipt = None

    def _entry(self, app):
        if not isinstance(app, str) or not ID.fullmatch(app):
            raise GateError("not a synthetic emulator id")
        rows = self._gate.read_json("catalog.json")["emulation"]
        matches = [row for row in rows if row["id"] == app]
        state = self._gate.read_json("state.json")["emulation"]
        version = state["installed"].get(app)
        if len(matches) != 1 or version not in matches[0]["versions"]:
            raise GateError("synthetic emulator is not installed")
        tasks = [task for task in state["tasks"] if task["app"] == app]
        if any(task["outcome"] == "pending" for task in tasks):
            raise GateError("synthetic emulator has a pending task")
        return matches[0], (version, tasks)

    def create_shortcut(self, app):
        entry, binding = self._entry(app)
        row = {
            "id": "agy-test-shortcut-preview-" + app,
            "product": "emulation", "app": app, "name": entry["name"],
            "icon": entry["icon"], "origin": "plugin", "argv": [], "launchable": False,
        }
        rows = self._gate.read_json("shortcuts.json")
        matches = [existing for existing in rows if existing["id"] == row["id"]]
        if self._receipt is not None:
            if self._receipt == (row, binding) and matches == [row] and matches[0]["launchable"] is False:
                return deepcopy(row)
            raise GateError("synthetic shortcut receipt changed; no write")
        if matches:
            raise GateError("synthetic shortcut already exists without this receipt")
        self._gate.write_json("shortcuts.json", [*rows, row])
        self._receipt = deepcopy((row, binding))
        return deepcopy(row)

    def launch_preview(self, shortcut_id):
        if type(shortcut_id) is not str or self._receipt is None or shortcut_id != self._receipt[0]["id"]:
            raise GateError("no owned synthetic shortcut receipt")
        row, expected = self._receipt
        _, current = self._entry(row["app"])
        matches = [item for item in self._gate.read_json("shortcuts.json") if item["id"] == shortcut_id]
        if current != expected or matches != [row] or matches[0]["launchable"] is not False:
            raise GateError("synthetic shortcut or emulator binding changed")
        return {
            "source": SOURCE, "device_qa": "not_run", "shortcut_id": shortcut_id,
            "app": row["app"], "version": current[0], "launchable": False,
            "result": "intent_only_no_process",
        }
