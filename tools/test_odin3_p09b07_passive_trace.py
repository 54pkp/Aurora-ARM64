import unittest

from odin3_p09b07_passive_trace import inspect_trace


def line(seq, phase, reason, counts=(0,0,0), *, view=42, generation=1,
         known=True, tail=0, capped=None):
    total, shape, during = counts
    b = lambda value: "true" if value else "false"
    if capped is None:
        capped = total == 32
    return (f'2026-12-24T00:00:00.000Z  INFO aurora::qa::p09b07: passive_prompt '
            f'view={view} generation={generation} seq={seq} phase="{phase}" reason="{reason}" '
            f'total={total} five_field_shape={shape} during_rpc={during} capped={b(capped)} '
            f'tail_known={b(known)} tail_unassigned={tail} gate_open=false ownership_proven=false')


A = line(1, "armed", "scope_start")
P = line(2, "prompt_discarded", "sample", (2,1,2))
T = line(3, "retired", "scope_end", (2,1,2))
def check(*lines):
    return inspect_trace("\n".join(lines),42,1)


class TraceTest(unittest.TestCase):
    def fail(self,*lines):
        report=check(*lines)
        self.assertFalse(report["record_consistent"], report)
        self.assertFalse(report["source_verified"])
        self.assertFalse(report["ownership_proven"])
        self.assertEqual(report["product"],"NO-GO")

    def test_valid_still_unverified(self):
        r=check(A,P,T)
        self.assertTrue(r["record_consistent"])
        self.assertEqual(r["sampled"],2)
        self.assertEqual(r["finding"],"structure-consistent-shape-only")
        self.assertFalse(r["source_verified"])
        self.assertFalse(r["ownership_proven"])
        self.assertEqual(r["product"],"NO-GO")

    def test_unquoted_logger_fields(self):
        self.assertTrue(check(A.replace('"',''),P.replace('"',''),T.replace('"',''))["record_consistent"])

    def test_zero_not_absence(self):
        r=check(A,line(2,"retired","scope_end"))
        self.assertEqual(r["finding"],"zero-sampled-not-absence")
        self.assertTrue(r["record_consistent"])
        self.fail()
        self.fail(A)
        self.fail(A,P)

    def test_tail_after_context_change_unassigned(self):
        r=check(A,P,line(3,"retired","context_changed",(2,1,2),tail=2))
        self.assertEqual(r["sampled"],2)
        self.assertEqual(r["tail_unassigned"],2)
        self.assertEqual(r["end_reason"],"context_changed")

    def test_unknown_failure_not_zero(self):
        for reason in ("session_lost","observer_lost","counter_fault"):
            r=check(A,P,line(3,"retired",reason,(2,1,2),known=False))
            self.assertTrue(r["record_consistent"])
            self.assertIsNone(r["tail_unassigned"])
            self.fail(A,P,line(3,"retired",reason,(2,1,2),known=True))
        self.fail(A,P,line(3,"retired","scope_end",(2,1,2),known=False,tail=2))

    def test_cap_is_lower_bound(self):
        r=check(A,line(2,"prompt_discarded","sample",(32,32,0)),
                line(3,"retired","scope_end",(32,32,0)))
        self.assertTrue(r["cap_reached"])
        self.fail(A,line(2,"prompt_discarded","sample",(33,32,0)))
        self.fail(A,P,line(3,"retired","scope_end",(2,1,2),tail=31))

    def test_duplicate_rearm_missing_sequence_after_terminal(self):
        for lines in ((A,A,P,T),(A,T),(A,P,P,T),(P,T),(A,P,T,T),(A,P,T,A)):
            self.fail(*lines)

    def test_wrong_generation_and_spliced_views(self):
        self.fail(A,P.replace("generation=1","generation=2"),T)
        self.fail(A,P.replace("view=42","view=43"),T)
        other=line(1,"armed","scope_start",view=43)
        self.assertTrue(check(other,A,P,T)["record_consistent"])

    def test_counter_regress_or_impossible_delta(self):
        for counts in ((1,1,1),(3,3,3),(3,0,3),(3,2,0),(2,2,2)):
            self.fail(A,P,line(3,"prompt_discarded","sample",counts))
        self.fail(A,P,line(3,"retired","scope_end",(3,2,2)))
        self.fail(A,P.replace("capped=false","capped=true"),T)

    def test_no_renderer_copy_or_extra_raw_fields(self):
        self.fail("2026-12-24T00:00:00Z INFO aurora::renderer: "+A)
        self.fail("renderer\u2028"+A+"\u2028"+P+"\u2028"+T)
        self.fail(A,P+' raw_request_id="private"',T)
        self.fail(A,P.replace("gate_open=false","gate_open=true"),T)
        self.fail(A,P.replace("ownership_proven=false","ownership_proven=true"),T)

    def test_invalid_input_and_phase(self):
        self.fail(A.replace("phase=\"armed\"","phase=\"other\""),P,T)
        self.fail(A,P,T.replace("reason=\"scope_end\"","reason=\"unexpected\""))
        self.assertFalse(inspect_trace(A,True,1)["record_consistent"])
        self.assertFalse(check("x"*1_048_577)["record_consistent"])


if __name__ == "__main__":
    unittest.main()
