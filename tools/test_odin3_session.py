"""Synthetic CSV only. Never run the desktop benchmark or read process state."""

import unittest

if __package__:
    from .odin3_compare.session import HEADER, desktop_csv
else:
    from odin3_compare.session import HEADER, desktop_csv


def audit(*rows):
    return desktop_csv([",".join(HEADER), *rows, "done"])["clients"]


class SessionTest(unittest.TestCase):
    def test_main_timeout_cannot_win_or_anchor_idle(self):
        a = audit("aurora,0,1,18,200,3,2", "aurora,1,1,0.00,800,4,70",
                  "aurora,2,1,2,150,1,0.40")["aurora"]
        self.assertEqual(a["runs"], 2)
        r = a["reported"]
        self.assertEqual(r["first_signal_s"]["n"], 2)
        self.assertEqual(r["main_signal_s"], {"n": 1, "median": 2})
        self.assertEqual(r["reported_pss_mib"], {"n": 1, "median": 150})
        self.assertEqual(r["reported_cpu_one_core_pct"]["median"], 0.4)
        self.assertIsNone(a["cold_start_s"])
        self.assertIsNone(a["first_present_s"])
        self.assertIsNone(a["wakeups"])

    def test_missing_or_uncertain_values_stay_unknown(self):
        for row in ("steam,1,timeout,0.00,99,2,12", "steam,1,5,4,99,2,12",
                    "steam,1,2,4,0,2,0.00", "steam,1,2,4,99,0,12",
                    "steam,1,2,4,,2,-3", "steam,1,2,4,,2,nan"):
            with self.subTest(row=row):
                r = audit(row)["steam"]["reported"]
                for key in ("reported_pss_mib", "reported_cpu_one_core_pct"):
                    self.assertEqual(r[key], {"n": 0, "median": None})

    def test_separate_clients_and_independent_counts(self):
        result = audit("steam,1,timeout,122,1700,28,14.2", "aurora,1,1,2,,1,0.2")
        self.assertNotEqual(result["steam"]["signal"], result["aurora"]["signal"])
        self.assertEqual(result["steam"]["reported"]["first_signal_s"]["n"], 0)
        self.assertEqual(result["steam"]["reported"]["main_signal_s"]["n"], 1)
        self.assertEqual(result["aurora"]["reported"]["reported_cpu_one_core_pct"]["n"], 1)
        self.assertIsNone(result["steam"]["session_pss_mib"])

    def test_no_duplicate_or_joined_batches(self):
        row = "steam,1,1,3,880,21,4"
        for records in ((row, row), (row, "done", row), ("steam,0,1,3,880,21,4",)):
            with self.assertRaises(ValueError):
                audit(*records)


if __name__ == "__main__":
    unittest.main()
