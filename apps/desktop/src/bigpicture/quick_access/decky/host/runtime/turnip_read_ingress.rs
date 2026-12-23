//! Ingress reservation only. This module cannot issue native approval, run
//! the selector read or forward to Loader. The release latch is not a user,
//! renderer, environment, session, or persistent setting.

use super::{ARMADA_PLUGIN, ContextFence, LSFG_PLUGIN, lsfg_active_game};
use serde_json::Value;

const RESERVE_TURNIP_READ_FOR_REVIEW: bool = false;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ingress {
    Unchanged,
    Denied,
    AwaitingVerifiedNativeProof,
}

pub(super) fn ingress(
    allow_all: bool,
    source: &str,
    envelope: &Value,
    fence: &ContextFence,
) -> Ingress {
    classify(RESERVE_TURNIP_READ_FOR_REVIEW, allow_all, source, envelope, fence)
}

#[cfg(test)]
pub(super) fn ingress_for_review_fixture(
    allow_all: bool, source: &str, envelope: &Value, fence: &ContextFence,
) -> Ingress {
    // Exercise the existing reservation classifier in native tests, without
    // changing the release switch or routing an actual request to the broker.
    classify(true, allow_all, source, envelope, fence)
}

fn classify(
    reserved: bool,
    allow_all: bool,
    source: &str,
    envelope: &Value,
    fence: &ContextFence,
) -> Ingress {
    // Do not touch strict mode or an unrelated request. The displayed source
    // name identifies the reservation family, not a trusted incarnation.
    if !reserved || !allow_all || source != LSFG_PLUGIN
        || envelope.get("plugin").and_then(Value::as_str) != Some(ARMADA_PLUGIN)
        || envelope.get("method").and_then(Value::as_str) != Some("patch_tweaks")
    {
        return Ingress::Unchanged;
    }

    // Recognize the reserved family *before* normalizing args, including
    // malformed envelopes, so a claimed reservation never falls through.
    let game = fence.target();
    if !is_exact_read(envelope) || !fence.is_live(fence.generation())
        || fence.owner.is_none() || game.running != Some(true)
        || lsfg_active_game(game).is_none()
    {
        return Ingress::Denied;
    }

    // These live host values are necessary, not sufficient. No proof source
    // exists here for both verified incarnations or the native one-shot.
    Ingress::AwaitingVerifiedNativeProof
}

pub(super) fn is_exact_read(envelope: &Value) -> bool {
    let Some(obj) = envelope.as_object() else {
        return false;
    };
    obj.len() == 4
        && obj.get("plugin").and_then(Value::as_str) == Some(ARMADA_PLUGIN)
        && obj.get("method").and_then(Value::as_str) == Some("patch_tweaks")
        && obj.get("legacy").and_then(Value::as_bool) == Some(false)
        && matches!(
            obj.get("args").and_then(Value::as_array).map(Vec::as_slice),
            Some([Value::Array(ops)]) if ops.is_empty()
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read() -> Value {
        json!({"plugin": ARMADA_PLUGIN, "method": "patch_tweaks", "legacy": false, "args": [[]]})
    }

    fn fence(running: Value, viewed: Value, owner: Option<u64>) -> ContextFence {
        ContextFence::with_owner(
            &json!({"game": {"appid": 42}, "viewedAppId": viewed, "runtime": {"running": running}}),
            owner,
        )
    }

    #[test]
    fn turnip_ingress_release_is_unchanged_even_for_exact_read() {
        let live = fence(json!(true), json!(42), Some(7));
        assert_eq!(ingress(true, LSFG_PLUGIN, &read(), &live), Ingress::Unchanged);
        assert_eq!(classify(true, false, LSFG_PLUGIN, &read(), &live), Ingress::Unchanged);
        assert_eq!(classify(true, true, "Different plugin", &read(), &live), Ingress::Unchanged);
        let mut other = read();
        other["plugin"] = json!("Different plugin");
        assert_eq!(classify(true, true, LSFG_PLUGIN, &other, &live), Ingress::Unchanged);
    }

    #[test]
    fn turnip_ingress_reservation_never_normalizes_a_write_or_missing_metadata() {
        let live = fence(json!(true), json!(42), Some(7));
        assert_eq!(
            classify(true, true, LSFG_PLUGIN, &read(), &live),
            Ingress::AwaitingVerifiedNativeProof,
        );
        for (field, value) in [
            ("args", json!([[{"remove": true}]])),
            ("args", json!([])),
            ("args", Value::Null),
            ("legacy", json!(true)),
            ("appid", json!(42)),
        ] {
            let mut bad = read();
            bad[field] = value;
            assert_eq!(classify(true, true, LSFG_PLUGIN, &bad, &live), Ingress::Denied);
        }
        for field in ["args", "legacy"] {
            let mut bad = read();
            bad.as_object_mut().unwrap().remove(field);
            assert_eq!(classify(true, true, LSFG_PLUGIN, &bad, &live), Ingress::Denied);
        }
    }

    #[test]
    fn turnip_ingress_reservation_requires_live_owner_and_matching_running_and_viewed_game() {
        let mut closed = fence(json!(true), json!(42), Some(7));
        let _ = closed.close();
        for bad in [
            closed,
            fence(json!(true), json!(42), None),
            fence(json!(true), json!(42), Some(0)),
            fence(json!(true), json!(43), Some(7)),
            fence(json!(true), Value::Null, Some(7)),
            fence(json!(false), json!(42), Some(7)),
            fence(Value::Null, json!(42), Some(7)),
        ] {
            assert_eq!(classify(true, true, LSFG_PLUGIN, &read(), &bad), Ingress::Denied);
        }
    }
}
