"""Synthetic contract rehearsal only. No Aurora imports, disk writes or I/O."""
from dataclasses import dataclass, replace
from typing import Optional
import unittest


@dataclass(frozen=True)
class Scope:
    owner: str = "fixture-owner"
    account: str = "fixture-account"
    view: str = "fixture-view"
    handle: int = 11
    declaration: str = "fixture-declaration"
    endpoint: str = "fixture-endpoint"
    protocol: str = "fixture-protocol"
    backend_identity: str = "fixture-process-start"
    action: str = "select_one_app"
    app_id: int = 7
    old_tool: Optional[str] = None
    new_tool: Optional[str] = "fixture-tool"
    tool_generation: int = 3
    selection_generation: int = 5
    context_generation: int = 9


@dataclass(frozen=True)
class NativeReview:
    scope: Scope
    nonce: str
    issued: int
    expiry: int


class Rehearsal:
    """A single in-memory prompt; acceptance is not dispatch, write, or PASS."""

    def __init__(self, review=None):
        self._pending = review
        self.simulated_selections = []

    def connection_review_or_page_task(self):
        return False

    def invalidate(self):
        self._pending = None

    def finish_native(self, current, nonce, now, *, approved,
                      connected=True, idle=True, existing_named_tool=True):
        # A native decision consumes the pending prompt even on stale context.
        review, self._pending = self._pending, None
        if (
            review is None
            or approved is not True
            or connected is not True
            or idle is not True
            or existing_named_tool is not True
            or nonce != review.nonce
            or not review.issued <= now < review.expiry
            or current != review.scope
            or current.action != "select_one_app"
            or type(current.app_id) is not int
            or not 0 < current.app_id < 2**32
            or not current.new_tool
            or current.new_tool == current.old_tool
        ):
            return False
        self.simulated_selections.append((current.app_id, current.new_tool))
        return True


class SingleAppConsent(unittest.TestCase):
    def setUp(self):
        self.scope = Scope()
        self.review = NativeReview(self.scope, "native-fixture-nonce", 100, 130)

    def finish(self, fixture, scope=None, nonce="native-fixture-nonce",
               now=110, **state):
        return fixture.finish_native(
            self.scope if scope is None else scope, nonce, now,
            **dict({"approved": True}, **state),
        )

    def assert_refused(self, fixture=None, **state):
        fixture = fixture if fixture is not None else Rehearsal(self.review)
        self.assertFalse(self.finish(fixture, **state))
        self.assertEqual(fixture.simulated_selections, [])
        self.assertFalse(self.finish(fixture))  # Invalid callback cannot be retried.

    def test_connection_review_and_page_requests_are_not_write_consent(self):
        fixture = Rehearsal()
        self.assertFalse(fixture.connection_review_or_page_task())
        self.assert_refused(fixture)
        fixture = Rehearsal(self.review)
        self.assertFalse(fixture.connection_review_or_page_task())
        self.assertEqual(fixture.simulated_selections, [])

    def test_cancel_consumes_the_prompt_even_if_callback_arrives_later(self):
        self.assert_refused(approved=False)
        fixture = Rehearsal(self.review)
        fixture.invalidate()
        self.assert_refused(fixture)

    def test_deadline_and_clock_edge_are_fail_closed(self):
        for now in (99, 130, 131):
            with self.subTest(now=now):
                self.assert_refused(now=now)

    def test_disconnect_or_busy_or_unverified_tool_cannot_write(self):
        for state in ({"connected": False}, {"idle": False}, {"idle": None},
                      {"existing_named_tool": False},
                      {"existing_named_tool": None}):
            with self.subTest(state=state):
                self.assert_refused(**state)

    def test_every_bound_field_is_checked_before_consumption(self):
        changed = Scope(
            owner="other-owner", account="other-account", view="other-view",
            handle=12, declaration="other-declaration", endpoint="other-endpoint",
            protocol="other-protocol", backend_identity="other-process-start",
            action="global_default", app_id=8, old_tool="other-old",
            new_tool="other-new", tool_generation=4, selection_generation=6,
            context_generation=10,
        )
        for field in Scope.__dataclass_fields__:
            with self.subTest(field=field):
                self.assert_refused(scope=replace(self.scope, **{
                    field: getattr(changed, field),
                }))
        self.assert_refused(nonce="other-nonce")

    def test_context_switch_and_return_cannot_resurrect_old_prompt(self):
        # The host-owned generation differs even when the visible account and
        # view are back to their original values.
        self.assert_refused(scope=replace(self.scope, context_generation=11))

    def test_matched_but_out_of_scope_prompt_is_still_denied(self):
        for fields in ({"action": "set_global"}, {"action": "install"},
                       {"action": "remove"}, {"app_id": 0}, {"app_id": True},
                       {"app_id": 2**32}, {"new_tool": None},
                       {"old_tool": self.scope.new_tool}):
            with self.subTest(fields=fields):
                changed = replace(self.scope, **fields)
                fixture = Rehearsal(replace(self.review, scope=changed))
                self.assert_refused(fixture, scope=changed)

    def test_exact_native_decision_only_records_one_simulated_selection(self):
        fixture = Rehearsal(self.review)
        self.assertTrue(self.finish(fixture, now=129))
        self.assertFalse(self.finish(fixture, now=129))
        self.assertEqual(fixture.simulated_selections, [(7, "fixture-tool")])


if __name__ == "__main__":
    unittest.main()
