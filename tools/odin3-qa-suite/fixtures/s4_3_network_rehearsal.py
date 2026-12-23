"""S4-3 loopback fault rehearsal. Not a Steam/Workshop/Cloud implementation."""
import argparse
from contextlib import contextmanager
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler
import json
import secrets
import socket
import socketserver
import threading

from fixture_gate import FixtureGate

HOST = "127.0.0.1"
TIMEOUT = 2
MAX_REQUESTS = 64
CHUNKS = {
    "/chunks/a": b"agy-s4-first-verified-chunk" * 31,
    "/chunks/b": b"agy-s4-interrupted-chunk" * 47,
    "/chunks/c": b"agy-s4-last-chunk" * 25,
}
OLD = b"agy-s4-workshop-complete-revision-one"
NEW = b"agy-s4-workshop-complete-revision-two"
LOCAL_SAVE = b"agy-s4-local-synthetic-save"
CLOUD_SAVE = b"agy-s4-remote-synthetic-save"
OWNER = "agy-test-owner"
ITEM = "agy-test-workshop-item"
ROUTES = {
    "content": {**CHUNKS, "/update/v2": NEW, "/control": b"content-alive"},
    "cloud": {"/cloud/save": CLOUD_SAVE, "/status": b"cloud-alive"},
}
FAULT_TARGETS = {
    "L08.11": {"service": "content", "route": "/chunks/b", "mode": "cut"},
    "L11.08": {"service": "content", "route": "/update/v2", "mode": "cut"},
    "G01c.06": {"service": "cloud", "route": "/cloud/save", "mode": "disconnect"},
}
# Exact per-case accepted GET ledger, in order, including both controls.
# A route that failed without reaching its owned fixture cannot count as a cut.
EXPECTED_HISTORY = {
    "L08.11": {"content": [["/chunks/a", "full"], ["/control", "full"],
                           ["/chunks/b", "cut"], ["/control", "full"],
                           ["/chunks/b", "full"], ["/chunks/c", "full"], ["/control", "full"]],
               "cloud": [["/status", "full"]] * 3},
    "L11.08": {"content": [["/control", "full"], ["/update/v2", "cut"], ["/control", "full"],
                           ["/update/v2", "full"], ["/control", "full"]],
               "cloud": [["/status", "full"]] * 3},
    "G01c.06": {"content": [["/control", "full"]] * 3,
                "cloud": [["/status", "full"], ["/cloud/save", "disconnect"], ["/status", "full"],
                          ["/cloud/save", "full"], ["/status", "full"]]},
}
# An intentional abort releases the fault and checks restored transport,
# but never commits the recovered body or requests the next chunk.
EXPECTED_ABORT_HISTORY = {
    "L08.11": {"content": [["/chunks/a", "full"], ["/control", "full"], ["/chunks/b", "cut"],
                           ["/control", "full"], ["/chunks/b", "full"], ["/control", "full"]],
               "cloud": [["/status", "full"]] * 3},
    "L11.08": EXPECTED_HISTORY["L11.08"],
    "G01c.06": EXPECTED_HISTORY["G01c.06"],
}
ROWS = {
    "L08.11": {
        "fixture": "verified chunk prefix; cut body; resume from last committed chunk",
        "required": ["owned isolated download worker and disposable library",
                     "scoped transport fault and independent recovery proved",
                     "typed link/generation/ticket receipts and final content hashes"],
    },
    "L11.08": {
        "fixture": "existing v1 survives failed v2 fetch; complete v2 replaces only after verification",
        "required": ["complete old private Workshop revision and genuine newer revision",
                     "actual update receipt, installed revision/content readback and rollback",
                     "no official VDF writes, no subscription changes"],
    },
    "G01c.06": {
        "fixture": "cloud socket disconnect while content service stays reachable; exact pending save witness",
        "required": ["disposable account/AppID/save root and independent Cloud transport",
                     "cloud-only fault, no CM/download interruption or save edits during loss",
                     "current pending identity, verified retry or conflict, and rollback of fixture saves"],
    },
}


class FixtureError(RuntimeError):
    pass


class _AbortAfterFault(Exception):
    """Private deliberate fixture exception, never a process signal."""
    def __init__(self, row, before, phases):
        super().__init__("intentional synthetic abort after observed fault")
        self.row = row
        self.before = before
        self.phases = phases


class TransportLost(FixtureError):
    def __init__(self, partial_size=0):
        super().__init__("fixture transport interrupted")
        self.partial_size = partial_size


def ensure(condition, reason):
    if not condition:
        raise FixtureError(reason)


def sha(data):
    return hashlib.sha256(data).hexdigest()


CONTROL_DIGESTS = {"content": sha(ROUTES["content"]["/control"]),
                   "cloud": sha(ROUTES["cloud"]["/status"])}


class _LocalHTTP(http.client.HTTPConnection):
    """Literal IPv4 connect; never call DNS or honor proxy environment."""
    def connect(self):
        ensure(self.host == HOST, "non-loopback client")
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            sock.settimeout(TIMEOUT)
            sock.connect((HOST, self.port))
        except BaseException:
            sock.close()
            raise
        self.sock = sock


class _Handler(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(TIMEOUT)
        super().setup()

    def log_message(self, *args):
        pass

    def _empty(self, status):
        self.send_response(status)
        self.send_header("Content-Length", "0")
        self.send_header("Connection", "close")
        self.end_headers()

    def do_GET(self):
        fixture = self.server.fixture
        route = self.path
        if (self.client_address[0] != HOST
                or self.headers.get("X-AGY-Fixture") != fixture.token
                or route not in fixture.routes):
            self._empty(404)
            return
        with fixture.lock:
            if len(fixture.history) >= MAX_REQUESTS:
                self._empty(429)
                return
            fault = fixture.faults.get(route)
            fixture.history.append((route, fault or "full"))
            body = fixture.routes[route]
        if fault == "disconnect":
            self.close_connection = True
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        if fault == "cut":
            # Advertise the exact complete size, then close only this socket
            # after a controlled short body. No host or interface action.
            self.wfile.write(body[:len(body) // 2])
        else:
            self.wfile.write(body)
        self.wfile.flush()
        self.close_connection = True


class _TCPServer(socketserver.TCPServer):
    address_family = socket.AF_INET
    allow_reuse_address = False

    def handle_error(self, request, client_address):
        # Do not emit addresses or arbitrary client input in evidence.
        pass


class LocalService:
    """Owned, ephemeral listener. Only fixed fixture routes, GET, no upstream."""
    def __init__(self, name):
        ensure(name in ROUTES, "unknown fixture service")
        self.routes = ROUTES[name].copy()
        self.token = secrets.token_hex(16)
        self.lock = threading.Lock()
        self.faults = {}
        self.history = []
        self.server = None
        self.thread = None

    def __enter__(self):
        ensure(self.server is None, "service already started")
        # TCPServer.server_bind does not call HTTPServer's getfqdn/reverse DNS.
        self.server = _TCPServer((HOST, 0), _Handler)
        try:
            ensure(self.server.server_address[0] == HOST, "wrong listener")
            self.server.fixture = self
            self.thread = threading.Thread(
                target=self.server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True
            )
            self.thread.start()
        except BaseException:
            self.server.server_close()
            self.server = None
            raise
        return self

    def __exit__(self, exc_type, exc_value, traceback):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(TIMEOUT)
        ensure(not self.thread.is_alive(), "listener did not stop")
        self.server = None

    @contextmanager
    def fault(self, route, mode):
        ensure(self.server is not None and route in self.routes and mode in ("cut", "disconnect"),
               "invalid local fault")
        with self.lock:
            ensure(route not in self.faults, "nested fault refused")
            self.faults[route] = mode
        try:
            yield
        finally:
            with self.lock:
                self.faults.pop(route)

    def fetch(self, route):
        ensure(self.server is not None and route in self.routes, "unknown fixture route")
        expected = self.routes[route]
        conn = _LocalHTTP(HOST, self.server.server_address[1], timeout=TIMEOUT)
        try:
            conn.request("GET", route, headers={"X-AGY-Fixture": self.token})
            response = conn.getresponse()
            ensure(response.status == 200 and response.getheader("Content-Length") == str(len(expected)),
                   "unexpected fixture response")
            # Length is fixed and verified before read. A short body must raise
            # IncompleteRead, never be treated as a committed chunk/update/save.
            got = response.read()
            ensure(got == expected, "fixture content mismatch")
            return got
        except http.client.IncompleteRead as error:
            raise TransportLost(len(error.partial)) from None
        except (http.client.RemoteDisconnected, OSError):
            raise TransportLost() from None
        finally:
            conn.close()

    def count(self, route, result):
        with self.lock:
            return self.history.count((route, result))

    def history_snapshot(self):
        with self.lock:
            return [list(entry) for entry in self.history]

    def fault_snapshot(self):
        with self.lock:
            return self.faults.copy()


def write_state(run, **values):
    state = run.read_json("state.json")
    state["network_rehearsal"].update(values)
    # FixtureGate owns the fresh synthetic directory and atomically replaces
    # only its known state.json; no caller path, actual ACF or actual save file.
    run.write_json("state.json", state)


def read_state(run):
    return run.read_json("state.json")["network_rehearsal"]


def expect_loss(service, route, partial_size):
    try:
        service.fetch(route)
    except TransportLost as error:
        ensure(error.partial_size == partial_size, "wrong cut boundary")
        return error.partial_size
    else:
        raise FixtureError("expected interruption was not observed")


def observe_phase(run, content, cloud, phase, **evidence):
    # Both private route probes run in every phase, including inside the
    # targeted cut context. This is not a host/SSH health assertion.
    controls = {"content": sha(content.fetch("/control")),
                "cloud": sha(cloud.fetch("/status"))}
    ensure(controls == CONTROL_DIGESTS, "independent fixture control failed")
    state = json.dumps(read_state(run), sort_keys=True, separators=(",", ":")).encode("ascii")
    return {"phase": phase, "state_sha256": sha(state), "controls": controls, **evidence}


def abort_if_requested(abort, row, run, service, before, phases, fault_observer=None):
    if not abort and fault_observer is None:
        return
    target = FAULT_TARGETS[row]
    ensure(service.fault_snapshot() == {target["route"]: target["mode"]}
           and read_state(run) == before, "held fault boundary not observed")
    if fault_observer is not None:
        # Trusted sibling harness may acknowledge a separate loopback
        # probe while the fault context is actually held. No public callback
        # input, endpoint or command; no application write during the barrier.
        fault_observer(row, phases[-1])
        ensure(service.fault_snapshot() == {target["route"]: target["mode"]}
               and read_state(run) == before, "held fault witness altered fixture state")
    if abort:
        # Raised INSIDE LocalService.fault(), exercising finally on unwind.
        raise _AbortAfterFault(row, before, phases)


def finish_abort(row, run, content, cloud, error):
    ensure(error.row == row and content.fault_snapshot() == {} and cloud.fault_snapshot() == {}
           and read_state(run) == error.before, "abort did not release the fault or preserve prepared state")
    target = FAULT_TARGETS[row]
    service = content if target["service"] == "content" else cloud
    recovered = service.fetch(target["route"])  # Read-only availability proof.
    ensure(recovered == ROUTES[target["service"]][target["route"]]
           and read_state(run) == error.before, "abort recovery read changed prepared state")
    error.phases.append(observe_phase(run, content, cloud, "transport_restored_no_commit",
                                      recovered_complete_sha256=sha(recovered)))
    return {"intentional_abort_observed": True, "faults_released": True,
            "prepared_state_unchanged": True, "application_commit": False,
            "fault_trace": {"target": target.copy(), "phases": error.phases}}


def resume_download(run, content, cloud, abort=False, fault_observer=None):
    routes = list(CHUNKS)
    a, b, c = routes
    first = content.fetch(a)
    write_state(run, chunks=[sha(first)])
    before = read_state(run)
    phases = [observe_phase(run, content, cloud, "baseline")]
    with content.fault(b, "cut"):
        received = expect_loss(content, b, len(CHUNKS[b]) // 2)
        ensure(read_state(run) == before, "partial chunk changed verified state")
        phases.append(observe_phase(run, content, cloud, "interrupted",
                                   received_partial_bytes=received, expected_complete_bytes=len(CHUNKS[b])))
        abort_if_requested(abort, "L08.11", run, content, before, phases, fault_observer)
    second = content.fetch(b)
    write_state(run, chunks=[sha(first), sha(second)])
    third = content.fetch(c)
    write_state(run, chunks=[sha(first), sha(second), sha(third)])
    ensure(content.count(a, "full") == 1 and content.count(b, "cut") == 1
           and content.count(b, "full") == 1 and content.count(c, "full") == 1,
           "wrong resumed requests")
    ensure(read_state(run)["chunks"] == [sha(CHUNKS[r]) for r in routes], "bad verified chunks")
    phases.append(observe_phase(run, content, cloud, "recovered",
                               recovered_complete_sha256=sha(second)))
    return {"committed_before_fault": 1, "resumed_chunks": 2,
            "verified_prefix_requested_once": True,
            "whole_sha256": sha(first + second + third),
            "fault_trace": {"target": FAULT_TARGETS["L08.11"].copy(), "phases": phases}}


def update_workshop(run, content, cloud, abort=False, fault_observer=None):
    before = read_state(run)
    ensure(before["installed"] == {"item": ITEM, "revision": 1, "sha256": sha(OLD)}
           and sha(bytes.fromhex(before["installed_bytes"])) == sha(OLD),
           "no verified old revision")
    phases = [observe_phase(run, content, cloud, "baseline")]
    with content.fault("/update/v2", "cut"):
        received = expect_loss(content, "/update/v2", len(NEW) // 2)
        ensure(read_state(run) == before, "failed update altered prior version")
        phases.append(observe_phase(run, content, cloud, "interrupted",
                                   received_partial_bytes=received, expected_complete_bytes=len(NEW)))
        abort_if_requested(abort, "L11.08", run, content, before, phases, fault_observer)
    candidate = content.fetch("/update/v2")
    ensure(sha(candidate) == sha(NEW) and sha(candidate) != sha(OLD), "not a genuine fixture replacement")
    write_state(run, installed={"item": ITEM, "revision": 2, "sha256": sha(candidate)},
                installed_bytes=candidate.hex())
    after = read_state(run)
    ensure(bytes.fromhex(after["installed_bytes"]) == NEW
           and after["installed"]["revision"] == 2 and after["local_save"] == before["local_save"],
           "fixture publication or local-save isolation failed")
    ensure(content.count("/update/v2", "cut") == 1 and content.count("/update/v2", "full") == 1,
           "update replay")
    phases.append(observe_phase(run, content, cloud, "recovered",
                               recovered_complete_sha256=sha(candidate)))
    return {"before_revision": 1, "after_revision": 2,
            "old_sha256": sha(OLD), "new_sha256": sha(candidate),
            "old_retained_on_failure": True,
            "fault_trace": {"target": FAULT_TARGETS["L11.08"].copy(), "phases": phases}}


def cloud_reconnect(run, content, cloud, abort=False, fault_observer=None):
    baseline = read_state(run)
    ensure(baseline["local_save"] == LOCAL_SAVE.hex(), "unexpected local fixture")
    pending = {"owner": OWNER, "app": ITEM, "generation": 1, "local_sha256": sha(LOCAL_SAVE)}
    write_state(run, pending=pending)
    before = read_state(run)
    phases = [observe_phase(run, content, cloud, "baseline")]
    with cloud.fault("/cloud/save", "disconnect"):
        received = expect_loss(cloud, "/cloud/save", 0)
        ensure(read_state(run) == before, "cloud failure changed local or pending state")
        phases.append(observe_phase(run, content, cloud, "interrupted",
                                   received_partial_bytes=received, expected_complete_bytes=len(CLOUD_SAVE)))
        abort_if_requested(abort, "G01c.06", run, cloud, before, phases, fault_observer)
    # A fixture-only explicit review of this exact witness. No real upload,
    # real saves, automatic conflict choice, or production reconnect claim.
    ensure(read_state(run)["pending"] == pending and
           sha(bytes.fromhex(read_state(run)["local_save"])) == pending["local_sha256"],
           "pending identity changed")
    remote = cloud.fetch("/cloud/save")
    ensure(remote == CLOUD_SAVE, "different fixture remote")
    write_state(run, pending=None, observed_remote_sha256=sha(remote))
    after = read_state(run)
    ensure(after["local_save"] == baseline["local_save"] and after["pending"] is None,
           "fixture observation changed local save")
    ensure(cloud.count("/cloud/save", "disconnect") == 1
           and cloud.count("/cloud/save", "full") == 1, "cloud retry replay")
    phases.append(observe_phase(run, content, cloud, "recovered",
                               recovered_complete_sha256=sha(remote)))
    return {"content_service_alive_during_cloud_fault": True,
            "local_save_sha256": sha(LOCAL_SAVE), "remote_save_sha256": sha(remote),
            "local_save_unchanged": True,
            "fault_trace": {"target": FAULT_TARGETS["G01c.06"].copy(), "phases": phases}}


def selected_rows(rows=None):
    selected = tuple(ROWS) if rows is None else tuple(rows)
    ensure(selected == tuple(ROWS) or (len(selected) == 1 and selected[0] in ROWS),
           "unknown or repeated fixture case")
    return selected


def plan(rows=None):
    selected = selected_rows(rows)
    return {"schema": "agy.s4-3.loopback.v1", "scope": "synthetic_fixture_only",
            "device_qa": "not_run", "fixture_result": "not_run",
            "rows": {row: {"product_status": "not_run", **ROWS[row]} for row in selected}}


def rehearse(rows=None, *, abort=False, fault_observer=None):
    selected = selected_rows(rows)
    ensure(type(abort) is bool and (not abort or len(selected) == 1),
           "abort requires one fixed fixture case")
    ensure(fault_observer is None or (len(selected) == 1 and callable(fault_observer)),
           "held fault observer requires one fixed fixture case")
    report = plan(selected)
    with FixtureGate() as run:
        root = run.root
        baseline = run.verify()
        state = run.read_json("state.json")
        state["network_rehearsal"] = {
            "chunks": [], "installed": {"item": ITEM, "revision": 1, "sha256": sha(OLD)},
            "installed_bytes": OLD.hex(), "local_save": LOCAL_SAVE.hex(), "pending": None,
        }
        run.write_json("state.json", state)
        # Independent loopback listeners, independent in-memory transient faults.
        with LocalService("content") as content, LocalService("cloud") as cloud:
            ensure(content.server.server_address != cloud.server.server_address, "services not independent")
            cases = {"L08.11": resume_download, "L11.08": update_workshop, "G01c.06": cloud_reconnect}
            for row in selected:
                start_content = len(content.history_snapshot())
                start_cloud = len(cloud.history_snapshot())
                try:
                    evidence = cases[row](run, content, cloud, abort=abort, fault_observer=fault_observer)
                except _AbortAfterFault as error:
                    ensure(abort, "unexpected abort in normal rehearsal")
                    evidence = finish_abort(row, run, content, cloud, error)
                else:
                    ensure(not abort, "requested abort did not exercise exception unwind")
                history = {"content": content.history_snapshot()[start_content:],
                           "cloud": cloud.history_snapshot()[start_cloud:]}
                expected = EXPECTED_ABORT_HISTORY if abort else EXPECTED_HISTORY
                ensure(history == expected[row], "unexpected fixture request history")
                evidence["request_history"] = history
                report["rows"][row]["fixture_evidence"] = evidence
        ensure(content.server is None and cloud.server is None, "listeners not closed")
        restored = run.restore()
        ensure(restored == baseline, "baseline restore mismatch")
    ensure(not root.exists(), "fixture root not cleaned")
    report["fixture_run_id"] = secrets.token_hex(16)  # Noncredential observation ID.
    report["restore_receipt"] = {"baseline": baseline, "restored": restored}
    report["fixture_result"] = "abort_recovered_no_commit" if abort else "passed"
    report["fixture_cleanup"] = "baseline_verified_and_root_removed"
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", nargs="?", choices=("plan", "rehearse"), default="plan")
    args = parser.parse_args(argv)
    try:
        result = plan() if args.action == "plan" else rehearse()
        rc = 0
    except Exception as exc:
        result = plan()
        result["fixture_result"] = "blocked"
        result["error_type"] = type(exc).__name__
        rc = 2
    print(json.dumps(result, ensure_ascii=True, indent=2, sort_keys=True))
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
