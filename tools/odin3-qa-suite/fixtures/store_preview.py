"""In-memory Armada Store QA rehearsal; never opens the original plugin."""

import copy
import json
from itertools import count

from fixture_gate import FILES, SOURCE, GateError, sample
from mock_backend import MockBackend


# IDs are unique across concurrent in-process previews, not real service IDs.
_receipts = count(1)


def _receipt(kind):
    return f"agy-test-store-{kind}-{next(_receipts)}"


class StorePreview:
    """Preview inert catalog rows; only this instance's exact receipt can be removed."""

    def __init__(self):
        seed = sample()
        self._baseline = {name: seed[name[:-5]] for name in FILES}
        self._records = copy.deepcopy(self._baseline)
        self._view = 0
        self._visible = {}
        self._selected = None
        self._owned = None
        self._pending = None
        self._installed = None
        self._session = None
        self._check()

    def _check(self):
        state = self._records.get("state.json")
        store = state.get("store") if isinstance(state, dict) else None
        own_queue = [] if self._pending is None else [self._pending]
        if not isinstance(store, dict) or store.get("tasks") != own_queue:
            raise GateError("synthetic Store task queue is not known empty or exactly owned")
        expected = copy.deepcopy(self._baseline)
        expected_store = expected["state.json"]["store"]
        expected_store["tasks"] = own_queue
        if self._installed is not None:
            expected_store["installed"][self._installed["app"]] = self._installed["version"]
        if self._owned is not None:
            expected["shortcuts.json"].append(self._owned)
        if self._records != expected:
            raise GateError("synthetic Store snapshot changed; no action or cleanup")

    def read_json(self, name):
        # MockBackend.read returns copies; this adapter has no write method.
        if name not in FILES:
            raise GateError("unknown synthetic Store asset")
        return copy.deepcopy(self._records[name])

    def snapshot(self):
        return copy.deepcopy(self._records)

    def search(self, query):
        self._check()
        self._view = next(_receipts)
        self._selected = None
        self._visible = {}
        if not isinstance(query, str):
            raise GateError("invalid synthetic search term")
        response = MockBackend(self).read("store", "android-search", query)
        self._visible = {row["id"]: copy.deepcopy(row) for row in response["data"]}
        return {**response, "view": self._view}

    def select(self, view, app):
        self._check()
        self._selected = None
        if type(view) is not int or view != self._view or not isinstance(app, str) or app not in self._visible:
            raise GateError("selection is not in the current synthetic result")
        self._selected = self._visible[app]
        return copy.deepcopy(self._selected)

    def cancel(self):
        self._check()
        self._selected = None

    def _consume_selection(self, view):
        selected, self._selected = self._selected, None
        if type(view) is not int or view != self._view or selected is None:
            raise GateError("no current synthetic selection")
        return selected

    def begin_dummy_install(self, view, version):
        self._check()
        selected = self._consume_selection(view)
        store = self._records["state.json"]["store"]
        if self._pending is not None or self._installed is not None or self._owned is not None:
            raise GateError("finish or clean up the prior synthetic attempt first")
        if selected["id"] in store["installed"] or version not in selected["versions"]:
            raise GateError("not a new synthetic install of a catalog version")
        pending = {
            "id": _receipt("task"), "app": selected["id"], "version": version,
            "outcome": "pending",
        }
        self._pending = pending
        store["tasks"].append(copy.deepcopy(pending))
        self._check()
        return {**pending, "source": SOURCE, "device_qa": "not_run"}

    def settle_dummy_install(self, task_id, outcome):
        self._check()
        pending = self._pending
        if (
            pending is None or task_id != pending["id"]
            or outcome not in ("success", "failed", "cancelled")
        ):
            raise GateError("no matching pending synthetic task and terminal outcome")
        store = self._records["state.json"]["store"]
        if outcome == "success":
            self._installed = pending
            store["installed"][pending["app"]] = pending["version"]
        store["tasks"].clear()
        self._pending = None
        self._selected = None
        self._check()
        return {**pending, "outcome": outcome, "source": SOURCE, "device_qa": "not_run"}

    def record_dummy_shortcut(self, view):
        self._check()
        selected = self._consume_selection(view)
        if self._pending is not None or selected["id"] not in self._records["state.json"]["store"]["installed"]:
            raise GateError("synthetic shortcut requires a settled installed entry")
        if self._owned is not None:
            raise GateError("clean up the prior synthetic receipt first")
        identifier = "agy-test-shortcut-store-preview"
        if any(row["id"] == identifier for row in self._records["shortcuts.json"]):
            raise GateError("synthetic shortcut identifier already exists")
        row = {
            "id": identifier, "product": "store", "app": selected["id"],
            "name": selected["name"], "icon": selected["icon"],
            "origin": "qa-preview-fixture", "argv": [], "launchable": False,
            "receipt": _receipt("shortcut"),
        }
        self._records["shortcuts.json"].append(row)
        self._owned = copy.deepcopy(row)
        return copy.deepcopy(row)

    def start_dummy_session(self, shortcut_receipt):
        self._check()
        if (
            self._owned is None or shortcut_receipt != self._owned["receipt"]
            or self._session is not None or self._pending is not None
        ):
            raise GateError("no idle owned synthetic shortcut session")
        self._session = {"id": _receipt("session"), "app": self._owned["app"]}
        return {**self._session, "state": "simulated_active", "device_qa": "not_run"}

    def stop_dummy_session(self, session_id):
        self._check()
        if self._session is None or session_id != self._session["id"]:
            raise GateError("no matching active synthetic session")
        receipt, self._session = self._session, None
        return {**receipt, "state": "simulated_stopped", "device_qa": "not_run"}

    def cleanup(self):
        self._check()  # Whole snapshot plus the exact appended records must match.
        if self._pending is not None or self._session is not None:
            raise GateError("cannot clean up a pending synthetic task or active session")
        identifier = None
        if self._owned is not None:
            identifier = self._records["shortcuts.json"].pop()["id"]
            self._owned = None
        if self._installed is not None:
            del self._records["state.json"]["store"]["installed"][self._installed["app"]]
            self._installed = None
        self._selected = None
        self._check()
        return identifier


def rehearse():
    preview = StorePreview()
    before = preview.snapshot()
    first = preview.search("gallery")
    if [row["id"] for row in first["data"]] != ["agy-test-store-gallery"]:
        raise GateError("synthetic Android search did not return the expected row")
    preview.select(first["view"], first["data"][0]["id"])
    preview.cancel()
    if preview.snapshot() != before:
        raise GateError("synthetic cancellation changed records")

    selected = preview.search("invalid.agytest.notes")
    if [row["id"] for row in selected["data"]] != ["agy-test-store-notes"]:
        raise GateError("synthetic package search did not return the expected row")
    app = selected["data"][0]["id"]
    preview.select(selected["view"], app)
    failed = preview.begin_dummy_install(selected["view"], "1.0.0")
    preview.settle_dummy_install(failed["id"], "failed")
    if preview.snapshot() != before:
        raise GateError("synthetic failure changed records")

    preview.select(selected["view"], app)
    task = preview.begin_dummy_install(selected["view"], "1.0.0")
    preview.settle_dummy_install(task["id"], "success")
    try:
        preview.select(selected["view"], app)
        receipt = preview.record_dummy_shortcut(selected["view"])
        session = preview.start_dummy_session(receipt["receipt"])
        stopped = preview.stop_dummy_session(session["id"])
    finally:
        removed = preview.cleanup()
    if removed != receipt["id"] or stopped["app"] != app or preview.snapshot() != before:
        raise GateError("synthetic cleanup did not restore the snapshot")
    return {
        "source": SOURCE, "device_qa": "not_run",
        "search_selection_verified": True, "cancel_unchanged": True,
        "exact_shortcut_cleanup_verified": True, "in_memory_lifecycle_verified": True,
    }


def main():
    try:
        result = rehearse()
    except GateError as error:
        print(json.dumps({"source": SOURCE, "device_qa": "not_run", "blocked": str(error)}))
        return 2
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
