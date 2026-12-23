import copy
import json
import unittest

from odin3_p09b07_fixture_receipt import EXPECTED, PREFIX, check_stdout


class ReceiptTest(unittest.TestCase):
    def record(self, **changes):
        obj = copy.deepcopy(EXPECTED)
        obj.update(changes)
        return PREFIX + json.dumps(obj) + "\n"

    def reject(self, stdout):
        with self.assertRaises(ValueError):
            check_stdout(stdout)

    def test_consistent_fixture_not_product_pass(self):
        result = check_stdout("running 1 test\n" + self.record() + "ok\n")
        self.assertEqual(result, {"fixture_record": "consistent",
                                  "source_verified": False,
                                  "synthetic_only": True, "product": "NO-GO"})

    def test_no_receipt_or_twice_rejected(self):
        self.reject("B returned to page")
        self.reject(self.record() + self.record())

    def test_navigation_does_not_count(self):
        self.reject(self.record(modal_was_active=False))
        self.reject(self.record(b_consumed=False))
        self.reject(self.record(modal_retired=False))
        self.reject(self.record(input="Back"))

    def test_cancel_binding(self):
        self.reject(self.record(view=7002))
        self.reject(self.record(generation=4))
        self.reject(self.record(request_id="other"))
        self.reject(self.record(request={"type":0,"id":19,
                                        "route":"utilities/cancel_plugin_install","args":["wrong"]}))
        self.reject(self.record(receipt={"type":1,"id":20,"result":None}))

    def test_ack_type_exact_null(self):
        for receipt in (None, {"type":1,"id":19}, {"type":1,"id":19,"result":True},
                        {"type":-1,"id":19,"result":None}, {"type":1,"id":19,"result":0}):
            self.reject(self.record(receipt=receipt))

    def test_no_writes_or_extra_requests(self):
        for key in ("install_calls", "confirm_calls", "filesystem_writes"):
            self.reject(self.record(**{key:1}))
        for n in (0, 2, True, "1"):
            self.reject(self.record(cancel_calls=n))

    def test_negative_controls_mandatory(self):
        for key in ("negative_no_modal", "negative_teardown", "negative_wrong_binding", "negative_repeat"):
            self.reject(self.record(**{key:False}))

    def test_fail_closed_and_no_forged_product_status(self):
        self.reject(self.record(gate_open=True))
        self.reject(self.record(synthetic_only=False))
        self.reject(self.record(product="PASS"))
        self.reject(self.record(owner="unexpected"))

    def test_duplicate_key_and_oversize(self):
        self.reject(PREFIX+'{"synthetic_only":true,'+json.dumps(EXPECTED)[1:])
        self.reject("x"*1_048_577)


if __name__ == "__main__":
    unittest.main()
