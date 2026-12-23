"""Execute three fixed synthetic fault cases in separate bounded Python workers."""
import argparse
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys

import s4_3_network_rehearsal as loopback
from s4_3_isolation_preflight import verify_loopback, require

DIR = Path(__file__).resolve().parent
TIMEOUT = 30
RECEIPT_LIMIT = 32 * 1024
CASE_IDS = tuple(loopback.ROWS)
# Isolated interpreter with only the trusted sibling fixture path explicitly
# added. No shell, PYTHONPATH, site/user startup, arbitrary command or endpoint.
BOOTSTRAP = ("import sys; sys.path.insert(0, sys.argv[1]); "
             "from s4_3_rehearsal_matrix import worker_main; "
             "raise SystemExit(worker_main(sys.argv[2:]))")


def plan():
    return {"schema": "agy.s4-3.rehearsal-matrix.v1", "scope": "synthetic_loopback_worker_per_case",
            "matrix_result": "not_run", "device_qa": "not_run", "native_status": "not_run",
            "worker_timeout_seconds": TIMEOUT,
            "rows": {row: {"product_status": "not_run", "worker_status": "not_run"} for row in CASE_IDS}}


def worker_main(argv):
    # Private entry point, also validated if invoked manually.
    require(len(argv) == 2 and argv[0] in CASE_IDS
            and re.fullmatch(r"[0-9a-f]{32}", argv[1]) is not None, "invalid fixed worker request")
    row, nonce = argv
    try:
        report = loopback.rehearse((row,))
        verify_loopback(report, (row,))
    except Exception:
        # Never claim cleanup if an unexpected worker exception occurs.
        return 2
    print(json.dumps({"row": row, "worker_nonce": nonce, "worker_pid": os.getpid(),
                      "receipt": report}, sort_keys=True))
    return 0


def command(row, nonce):
    require(row in CASE_IDS and re.fullmatch(r"[0-9a-f]{32}", nonce) is not None,
            "invalid fixed worker request")
    return [str(Path(sys.executable).resolve()), "-I", "-S", "-B", "-c", BOOTSTRAP, str(DIR), row, nonce]


def strict_object(items):
    result = {}
    for key, value in items:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def validate_worker(stdout, row, nonce, pid):
    require(0 < len(stdout) <= RECEIPT_LIMIT, "invalid worker receipt size")
    envelope = json.loads(stdout.decode("utf-8"), object_pairs_hook=strict_object)
    require(set(envelope) == {"row", "worker_nonce", "worker_pid", "receipt"}
            and envelope["row"] == row and envelope["worker_nonce"] == nonce
            and type(envelope["worker_pid"]) is int and envelope["worker_pid"] == pid
            and pid > 0 and pid != os.getpid(), "worker receipt identity mismatch")
    report = envelope["receipt"]
    verify_loopback(report, (row,))
    return report


def run_worker(row):
    nonce = secrets.token_hex(16)
    # Launch exactly our child with known synthetic code. The worker may
    # create only threads/listeners and FixtureGate's own fresh directory.
    with subprocess.Popen(command(row, nonce), cwd=DIR, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          close_fds=True, shell=False) as child:
        try:
            stdout, stderr = child.communicate(timeout=TIMEOUT)
        except subprocess.TimeoutExpired:
            # Stop ONLY this child we created; never signal any external
            # process. FixtureGate cleanup in the killed child is unproven.
            child.kill()
            child.communicate()
            raise RuntimeError("owned worker timeout") from None
        require(child.returncode == 0 and stderr == b"", "worker failed or emitted unexpected stderr")
        return validate_worker(stdout, row, nonce, child.pid)


def require_no_leftover():
    # Check names only in our fixed fixture-source directory. Do not follow
    # links, read unknown markers or delete anything; an unfinished run
    # blocks new workers until explicit, separately authorized QA review.
    require(not any(entry.name.startswith("agy-test-run-") for entry in DIR.iterdir()),
            "unverified fixture root remains")


def run():
    report = plan()
    ids = set()
    for row in CASE_IDS:
        try:
            require_no_leftover()
            receipt = run_worker(row)
            require_no_leftover()
            run_id = receipt["fixture_run_id"]
            require(run_id not in ids, "duplicate case fixture run ID")
            ids.add(run_id)
        except Exception as error:
            report["matrix_result"] = "blocked"
            report["blocked_case"] = row
            report["rows"][row].update(worker_status="blocked", cleanup="unproven",
                                       error_type=type(error).__name__)
            if str(error) == "unverified fixture root remains":
                report["rows"][row]["blocked_reason"] = "unverified fixture root remains"
            # Do not read/delete an unproven worker directory; do not run
            # other cases, and do not emit arbitrary process output.
            return report, 2
        report["rows"][row].update(worker_status="completed", cleanup=receipt["fixture_cleanup"],
                                   worker_identity_verified=True, worker_exit=0, receipt=receipt)
    report["matrix_result"] = "synthetic_workers_passed"
    return report, 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", nargs="?", choices=("plan", "run"), default="plan")
    args = parser.parse_args(argv)
    report, code = run() if args.action == "run" else (plan(), 0)
    print(json.dumps(report, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
