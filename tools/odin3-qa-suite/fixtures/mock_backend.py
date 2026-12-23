"""In-process fixture backend. No sockets, processes, real handlers or VDF."""
import copy

from fixture_gate import GateError, PRODUCTS, SOURCE


class MockBackend:
    def __init__(self, gate):
        self.gate = gate

    def read(self, product, operation, query=""):
        if product not in PRODUCTS:
            raise GateError("unknown fixture product")
        catalog = self.gate.read_json("catalog.json")[product]
        if operation == "catalog":
            data = catalog
        elif operation == "status":
            data = self.gate.read_json("state.json")[product]
        elif operation == "shortcuts" and product in ("emulation", "store"):
            data = [row for row in self.gate.read_json("shortcuts.json") if row["product"] == product]
        elif operation == "android-search" and product == "store":
            term = query.strip().casefold()
            data = [row for row in catalog if term and (
                term in row["name"].casefold() or term in row["android_package"]
            )]
        elif operation == "compat-state" and product == "wine":
            # Offline sample shape only; never connect to the product socket.
            data = {"type": "UpdateState", "available_compat_tools": catalog,
                    "state": self.gate.read_json("state.json")["wine"]}
        else:
            raise GateError("unsupported fixture read")
        return {"source": SOURCE, "device_qa": "not_run", "data": data}

    def begin(self, product, app, operation, version=None):
        if product not in PRODUCTS or operation not in ("install", "update", "replace", "remove"):
            raise GateError("unsupported fixture task")
        catalog = {row["id"]: row["versions"] for row in self.gate.read_json("catalog.json")[product]}
        if app not in catalog or (operation != "remove" and version not in catalog[app]) or (
            operation == "remove" and version is not None
        ):
            raise GateError("not a catalog fixture/version")
        state = self.gate.read_json("state.json")
        item = state[product]
        for task in item["tasks"]:
            if task["app"] == app and task["outcome"] == "pending":
                if (task["operation"], task["version"]) == (operation, version):
                    return copy.deepcopy(task)
                raise GateError("another fixture task already pending for this entry")
        current = item["installed"].get(app)
        if operation == "install" and current is not None:
            raise GateError("fixture already installed")
        if operation != "install" and current is None:
            raise GateError("fixture not installed")
        if operation == "remove" and app in item.get("in_use", []):
            raise GateError("fixture is in use")
        seq = 1 + sum(len(item_state["tasks"]) for item_state in state.values())
        task = {"id": f"agy-test-task-{seq}", "app": app, "operation": operation, "version": version,
                "outcome": "pending"}
        item["tasks"].append(task)
        self.gate.write_json("state.json", state)
        return copy.deepcopy(task)

    def settle(self, product, task_id, outcome):
        if product not in PRODUCTS or outcome not in ("success", "failed", "cancelled"):
            raise GateError("unsupported fixture result")
        state = self.gate.read_json("state.json")
        item = state[product]
        for task in item["tasks"]:
            if task["id"] != task_id:
                continue
            if task["outcome"] != "pending":
                return copy.deepcopy(task)
            if outcome == "success":
                app = task["app"]
                if task["operation"] == "remove":
                    if app in item.get("in_use", []):
                        raise GateError("fixture is in use")
                    shortcuts = self.gate.read_json("shortcuts.json")
                    remaining = [row for row in shortcuts if not (
                        row["product"] == product and row["app"] == app and row["origin"] == "plugin"
                    )]
                    if remaining != shortcuts:
                        self.gate.write_json("shortcuts.json", remaining)
                    del item["installed"][app]
                else:
                    item["installed"][app] = task["version"]
            task["outcome"] = outcome
            self.gate.write_json("state.json", state)
            return copy.deepcopy(task)
        raise GateError("unknown fixture task")
