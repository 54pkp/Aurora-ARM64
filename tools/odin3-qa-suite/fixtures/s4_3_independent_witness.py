"""S4-3 independent parent-process loopback witness (never device QA)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import re
import secrets
import subprocess
import sys
import threading
import time

import s4_3_network_rehearsal as loopback
import s4_3_rehearsal_matrix as matrix
from s4_3_isolation_preflight import require, valid_sha, verify_loopback

DIR = Path(__file__).resolve().parent
EVENT_LIMIT = 4096
TIMEOUT = 30
CASES = tuple((mode, row) for mode in matrix.MODES for row in matrix.CASE_IDS)
BOOTSTRAP = ("import sys; sys.path.insert(0, sys.argv[1]); "
             "from s4_3_independent_witness import worker_main; "
             "raise SystemExit(worker_main(sys.argv[2:]))")
PARENT_CONTROL = loopback.CONTROL_DIGESTS["content"]


def plan():
    return {"schema": "agy.s4-3.independent-witness.v1", "scope": "independent_parent_loopback_only",
            "witness_result": "not_run", "external_management_status": "not_run",
            "native_status": "not_run", "device_qa": "not_run",
            "cases": [{"mode": mode, "row": row, "fixture_status": "not_run",
                       "product_status": "not_run"} for mode, row in CASES]}


def fixed_request(row, nonce, mode):
    require((mode, row) in CASES and re.fullmatch(r"[0-9a-f]{32}", nonce) is not None,
            "invalid fixed witness worker")


def encoded(record):
    return (json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")


def decode_event(line):
    require(0 < len(line) <= EVENT_LIMIT and line.endswith(b"\n"), "invalid bounded witness event")
    return json.loads(line.decode("ascii"), object_pairs_hook=matrix.strict_object)


def digest(line):
    return hashlib.sha256(line).hexdigest()


def validate_boundary(line, row, nonce, mode, pid):
    fixed_request(row, nonce, mode)
    event = decode_event(line)
    require(set(event) == {"row", "mode", "nonce", "pid", "observation"}
            and event["row"] == row and event["mode"] == mode and event["nonce"] == nonce
            and type(event["pid"]) is int and event["pid"] == pid and pid != os.getpid() and pid > 0,
            "witness event identity mismatch")
    detail = event["observation"]
    target = loopback.FAULT_TARGETS[row]
    size = len(loopback.ROUTES[target["service"]][target["route"]])
    expected = size // 2 if target["mode"] == "cut" else 0
    require(detail.get("phase") == "interrupted" and valid_sha(detail.get("state_sha256"))
            and detail.get("controls") == loopback.CONTROL_DIGESTS
            and detail.get("received_partial_bytes") == expected
            and detail.get("expected_complete_bytes") == size,
            "no observed scoped fault witness")
    return event


def ack(nonce, event_digest, control_hash):
    return {"nonce": nonce, "event_sha256": event_digest, "control_sha256": control_hash}


def worker_main(argv):
    require(len(argv) == 3, "invalid witness worker arguments")
    row, nonce, mode = argv
    fixed_request(row, nonce, mode)
    completed = []

    def observe(bound_row, phase):
        require(bound_row == row and not completed, "duplicate witness event")
        line = encoded({"row": row, "nonce": nonce, "mode": mode,
                        "pid": os.getpid(), "observation": phase})
        sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()
        # The caller cannot release this in-fault barrier with an unrelated
        # control result or stale ACK. Only exact parent acknowledgement.
        response = decode_event(sys.stdin.buffer.readline(EVENT_LIMIT + 1))
        event_digest = digest(line)
        require(response == ack(nonce, event_digest, PARENT_CONTROL), "wrong parent control acknowledgement")
        completed.append(event_digest)

    try:
        receipt = loopback.rehearse((row,), abort=mode == "abort", fault_observer=observe)
        verify_loopback(receipt, (row,), abort=mode == "abort")
        require(len(completed) == 1, "witness handshake not completed")
        receipt["witness_event_sha256"] = completed[0]
    except Exception:
        return 2
    sys.stdout.buffer.write(encoded({"row": row, "worker_nonce": nonce, "worker_pid": os.getpid(),
                                    "mode": mode, "receipt": receipt}))
    sys.stdout.buffer.flush()
    return 0


def command(row, nonce, mode):
    fixed_request(row, nonce, mode)
    return [str(Path(sys.executable).resolve()), "-I", "-S", "-B", "-c", BOOTSTRAP, str(DIR), row, nonce, mode]


def probe(service):
    observed = loopback.sha(service.fetch("/control"))
    require(observed == PARENT_CONTROL, "independent parent loopback control failed")
    return observed


def read_boundary(child):
    # One bounded line. A daemon only reads our child's pipe; no external
    # process, polling service or network credential is involved.
    result = queue.Queue(maxsize=1)

    def reader():
        try:
            result.put(child.stdout.readline(EVENT_LIMIT + 1))
        except Exception:
            result.put(None)

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()
    return result, thread


def verify_followthrough(stdout, row, nonce, mode, pid, event, event_digest):
    receipt = matrix.validate_worker(stdout, row, nonce, pid, mode)
    require(receipt.get("witness_event_sha256") == event_digest
            and receipt["rows"][row]["fixture_evidence"]["fault_trace"]["phases"][1] == event["observation"],
            "final fixture receipt did not bind held fault witness")
    return receipt


def close_failed_barrier(child, reader):
    # Prefer EOF on the private ACK pipe, letting the fixture unwind and
    # clean itself. If the bounded wait fails, stop only our own child.
    try:
        if reader.is_alive():
            child.stdin.close()
            child.wait(timeout=3)
        else:
            child.communicate(timeout=3)
    except (OSError, ValueError, subprocess.TimeoutExpired):
        if child.poll() is None:
            child.kill()
        child.wait(timeout=3)
    finally:
        reader.join(2)


def run_case(mode, row):
    nonce = secrets.token_hex(16)
    # The parent owns a separate process-external synthetic listener. Its
    # address and marker are never passed to the child.
    with loopback.LocalService("content") as independent:
        checkpoints = {"before": probe(independent)}
        with subprocess.Popen(command(row, nonce, mode), cwd=DIR, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, close_fds=True,
                              shell=False) as child:
            deadline = time.monotonic() + TIMEOUT
            result, reader = read_boundary(child)
            try:
                line = result.get(timeout=max(0.01, deadline - time.monotonic()))
                reader.join(1)
                require(line is not None and not reader.is_alive(), "witness event unavailable")
                event = validate_boundary(line, row, nonce, mode, child.pid)
                # The child is blocked reading an ACK; the target's local
                # fault context is intact throughout this independent GET.
                checkpoints["during"] = probe(independent)
                event_digest = digest(line)
                child.stdin.write(encoded(ack(nonce, event_digest, checkpoints["during"])))
                child.stdin.flush()
                stdout, stderr = child.communicate(timeout=max(0.01, deadline - time.monotonic()))
                require(child.returncode == 0 and stderr == b"", "witness worker failed")
                receipt = verify_followthrough(stdout, row, nonce, mode, child.pid, event, event_digest)
            except Exception:
                # Any worker cleanup without its validated success receipt
                # remains unproven, even after graceful EOF unwind.
                close_failed_barrier(child, reader)
                raise
        checkpoints["after"] = probe(independent)
        require(independent.history_snapshot() == [["/control", "full"]] * 3,
                "unexpected parent control request ledger")
        history = independent.history_snapshot()
    require(independent.server is None, "independent listener not closed")
    return {"checkpoints_sha256": checkpoints, "control_history": history,
            "held_fault_event_sha256": event_digest, "worker_exit": 0, "receipt": receipt}


def run(*, selection=None):
    report = plan()
    if selection is not None:
        require(selection in CASES, "invalid fixed witness selection")
        mode, row = selection
        report.update(schema="agy.s4-3.scoped-independent-witness.v1",
                      scope="one_fixed_independent_parent_loopback_only",
                      selection={"mode": mode, "row": row})
    ids = set()
    for entry in report["cases"]:
        mode, row = entry["mode"], entry["row"]
        if selection is not None and (mode, row) != selection:
            continue
        try:
            matrix.require_no_leftover()
            evidence = run_case(mode, row)
            matrix.require_no_leftover()
            unique = evidence["receipt"]["fixture_run_id"]
            require(unique not in ids, "duplicate fixture run ID")
            ids.add(unique)
        except Exception as error:
            report["witness_result"] = "blocked"
            entry.update(fixture_status="blocked", cleanup="unproven", error_type=type(error).__name__)
            return report, 2
        entry.update(fixture_status="passed", cleanup=evidence["receipt"]["fixture_cleanup"],
                     parent_loopback_witness=evidence)
    report["witness_result"] = ("scoped_independent_loopback_witness_passed" if selection is not None
                                else "independent_loopback_witness_passed")
    return report, 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("action", nargs="?", choices=("plan", "run", "run-one"), default="plan")
    parser.add_argument("--row", choices=matrix.CASE_IDS)
    parser.add_argument("--mode", choices=matrix.MODES)
    args = parser.parse_args(argv)
    if args.action == "run-one":
        if args.row is None or args.mode is None:
            parser.error("run-one requires both --row and --mode")
        result, code = run(selection=(args.mode, args.row))
    else:
        if args.row is not None or args.mode is not None:
            parser.error("--row and --mode require run-one")
        result, code = run() if args.action == "run" else (plan(), 0)
    print(json.dumps(result, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
