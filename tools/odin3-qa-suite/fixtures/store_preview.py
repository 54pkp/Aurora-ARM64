"""In-memory Armada Store QA rehearsal; never opens the original plugin."""

import copy
import json

from fixture_gate import FILES, SOURCE, GateError, sample
from mock_backend import MockBackend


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
        self._check()

    def _check(self):
        state = self._records.get("state.json")
        store = state.get("store") if isinstance(state, dict) else None
        if not isinstance(store, dict) or store.get("tasks") != []:
            raise GateError("synthetic Store task queue is not known empty")
        expected = copy.deepcopy(self._baseline)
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
        response = MockBackend(self).read("store", "android-search", query)
        self._view += 1
        self._selected = None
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

    def record_dummy_shortcut(self, view):
        self._check()
        selected, self._selected = self._selected, None
        if type(view) is not int or view != self._view or selected is None:
            raise GateError("no current synthetic selection")
        if self._owned is not None:
            raise GateError("clean up the prior synthetic receipt first")
        identifier = "agy-test-shortcut-store-preview"
        if any(row["id"] == identifier for row in self._records["shortcuts.json"]):
            raise GateError("synthetic shortcut identifier already exists")
        row = {
            "id": identifier, "product": "store", "app": selected["id"],
            "name": selected["name"], "icon": selected["icon"],
            "origin": "qa-preview-fixture", "argv": [], "launchable": False,
        }
        self._records["shortcuts.json"].append(row)
        self._owned = copy.deepcopy(row)
        return copy.deepcopy(row)

    def cleanup(self):
        self._check()  # Whole snapshot plus the exact appended record must match.
        if self._owned is None:
            return None
        identifier = self._records["shortcuts.json"].pop()["id"]
        self._owned = None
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

    selected = preview.search("invalid.agytest.gallery")
    if [row["id"] for row in selected["data"]] != ["agy-test-store-gallery"]:
        raise GateError("synthetic package search did not return the expected row")
    preview.select(selected["view"], selected["data"][0]["id"])
    try:
        receipt = preview.record_dummy_shortcut(selected["view"])
    finally:
        removed = preview.cleanup()
    if removed != receipt["id"] or preview.snapshot() != before:
        raise GateError("synthetic cleanup did not restore the snapshot")
    return {
        "source": SOURCE, "device_qa": "not_run",
        "search_selection_verified": True, "cancel_unchanged": True,
        "exact_shortcut_cleanup_verified": True,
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
