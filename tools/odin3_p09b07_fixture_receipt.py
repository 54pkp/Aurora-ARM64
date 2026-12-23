#!/usr/bin/env python3
"""Read-only checker for the TEST-ONLY native B fixture's captured stdout.

This validates a record's shape, not its origin. It is incapable of contacting
a Loader, reading real plugin files, or promoting P09b.07 to a product PASS.
"""
import argparse
import json
import sys

PREFIX = "P09B07_FIXTURE "
EXPECTED = {
    "synthetic_only": True, "gate_open": False, "view": 7001, "generation": 3,
    "request_id": "fixture-p09b07-prompt", "rpc_id": 19, "input": "B",
    "modal_was_active": True, "b_consumed": True, "modal_retired": True,
    "outcome": "Cancelled", "cancel_calls": 1,
    "request": {"type": 0, "id": 19, "route": "utilities/cancel_plugin_install",
                "args": ["fixture-p09b07-prompt"]},
    "receipt": {"type": 1, "id": 19, "result": None},
    "negative_no_modal": True, "negative_teardown": True,
    "negative_wrong_binding": True, "negative_repeat": True,
    "confirm_calls": 0, "install_calls": 0, "filesystem_writes": 0,
    "product": "NO-GO",
}
MAX_STDOUT = 1_048_576


def strict_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON field")
        result[key] = value
    return result


def same_type_value(value, expected):
    if type(value) is not type(expected):
        return False
    if isinstance(expected, dict):
        return value.keys() == expected.keys() and all(
            same_type_value(value[k], v) for k, v in expected.items()
        )
    if isinstance(expected, list):
        return len(value) == len(expected) and all(
            same_type_value(a, b) for a, b in zip(value, expected)
        )
    return value == expected


def check_stdout(stdout):
    """Require one exact fixture record with no missing/extra field."""
    if not isinstance(stdout, str) or len(stdout) > MAX_STDOUT:
        raise ValueError("invalid or oversized fixture stdout")
    records = [line[len(PREFIX):] for line in stdout.splitlines()
               if line.startswith(PREFIX)]
    if len(records) != 1:
        raise ValueError("expected exactly one fixture receipt record")
    record = json.loads(records[0], object_pairs_hook=strict_object)
    if not same_type_value(record, EXPECTED):
        raise ValueError("invalid binding, cancellation, receipt or negative evidence")
    return {"fixture_record": "consistent", "source_verified": False,
            "synthetic_only": True, "product": "NO-GO"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    try:
        data = sys.stdin.read(MAX_STDOUT + 1)
        print(json.dumps(check_stdout(data), sort_keys=True))
    except (ValueError, UnicodeError):
        print("fixture receipt rejected; product NO-GO", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
