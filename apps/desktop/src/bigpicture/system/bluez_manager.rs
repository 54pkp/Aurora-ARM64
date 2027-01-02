//! BlueZ (`org.bluez`, `bluetooth.service`) Bluetooth device manager and
//! SSH-safe radio guard for Big Picture / Steam Deck Game Mode on Odin 3.
//!
//! Verified Odin 3 hardware topology:
//! - `rfkill0` / `hci0`: Bluetooth controller (`org.bluez`)
//! - `rfkill1` / `phy0`: Wi-Fi 7 controller (`ath12k_wifi7_pci`)
//!
//! Safety redline:
//! - Bluetooth radio commands MUST ONLY ever address Bluetooth (`hci0` / `bluetooth`).
//! - NEVER block/unblock `rfkill1` (`phy0` / Wi-Fi) or `all`, so active Wi-Fi and
//!   SSH sessions are never disrupted.

#[cfg(any(test, target_os = "linux"))]
use std::cmp::Ordering;
#[cfg(any(test, target_os = "linux"))]
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

/// Default BlueZ HCI adapter name on Odin 3.
pub const DEFAULT_ADAPTER: &str = "hci0";
/// Strict upper bound for a Bluetooth discovery scan session (15 seconds).
pub const SCAN_TIMEOUT_SECS: u64 = 15;

/// Display-only category from the same BlueZ device observation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BluetoothDeviceKind {
    #[default]
    Generic,
    Controller,
    Keyboard,
    Mouse,
    Audio,
    Computer,
    Phone,
}

// Recognize only defined icon names and unambiguous Class/Appearance values.
// Missing, unsupported, or contradictory evidence cannot create a type.
// This never inspects an Alias/name or participates in a write witness.
#[cfg(any(test, target_os = "linux"))]
fn bluetooth_device_kind(icon: Option<&str>, class: Option<u32>, appearance: Option<u16>) -> BluetoothDeviceKind {
    use BluetoothDeviceKind::*;
    let icon_kind = match icon {
        Some("input-gaming") => Controller,
        Some("input-keyboard") => Keyboard,
        Some("input-mouse") => Mouse,
        Some("audio-headset" | "audio-headphones" | "audio-speakers" | "audio-card") => Audio,
        Some("computer" | "computer-laptop" | "computer-desktop") => Computer,
        Some("phone" | "phone-mobile") => Phone,
        _ => Generic,
    };
    let class_kind = class.filter(|c| *c <= 0x00ff_ffff && *c & 3 == 0).map_or(Generic, |c| {
        // Class of Device: major bits 8..12, minor bits 2..7.
        match ((c >> 8) & 0x1f, (c >> 2) & 0x3f) {
            (1, _) => Computer,
            (2, _) => Phone,
            (4, 1 | 2 | 4 | 5 | 6 | 7 | 8) => Audio,
            (5, 1 | 2) => Controller,
            (5, 0x10) => Keyboard,
            (5, 0x20) => Mouse,
            _ => Generic,
        }
    });
    let appearance_kind = match appearance {
        Some(0x0040) => Phone,   // Generic phone
        Some(0x0080) => Computer, // Generic computer
        Some(0x03c1) => Keyboard,
        Some(0x03c2) => Mouse,
        Some(0x03c3 | 0x03c4) => Controller,
        _ => Generic,
    };
    let mut recognized = [icon_kind, class_kind, appearance_kind].into_iter().filter(|kind| *kind != Generic);
    let Some(first) = recognized.next() else { return Generic; };
    if recognized.all(|kind| kind == first) { first } else { Generic }
}

/// Read-only snapshot of a Bluetooth device parsed from BlueZ / `bluetoothctl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothDeviceInfo {
    /// Canonical uppercase MAC address (`AA:BB:CC:DD:EE:FF`).
    pub mac: String,
    /// Human-readable device name (falls back to `Alias` or `mac`).
    pub name: String,
    pub kind: BluetoothDeviceKind,
    pub paired: bool,
    pub connected: bool,
    /// Received Signal Strength Indicator in dBm (negative values; closer to 0 is stronger).
    #[cfg(any(test, target_os = "linux"))]
    pub rssi: Option<i16>,
    /// Reported battery charge percentage (`0..=100`).
    pub battery_pct: Option<u8>,
}

/// Exact BlueZ object observation for a settings action. A well-known bus
/// name or reusable MAC alone cannot authorize a delayed write.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BtDeviceWitness {
    pub(crate) owner: String,
    pub(crate) adapter: String,
    pub(crate) adapter_address: String,
    pub(crate) path: String,
    pub(crate) mac: String,
    pub(crate) address_type: String,
    pub(crate) paired: bool,
    pub(crate) connected: bool,
}

impl BtDeviceWitness {
    pub(crate) fn same_object(&self, other: &Self) -> bool {
        self.owner == other.owner && self.adapter == other.adapter
            && self.adapter_address == other.adapter_address && self.path == other.path
            && self.mac == other.mac && self.address_type == other.address_type
    }

    #[cfg(any(target_os = "linux", test))]
    fn select_current(&self, witnesses: Vec<Self>, exact_state: bool) -> Option<Self> {
        let mut matching = witnesses.into_iter().filter(|w| {
            w.mac.eq_ignore_ascii_case(&self.mac) || w.path == self.path
        });
        let current = matching.next()?;
        (matching.next().is_none() && self.same_object(&current)
            && (!exact_state || current == *self)).then_some(current)
    }
}

#[cfg(test)]
#[test]
fn w34_device_witness_admits_only_exact_prewrite_and_same_object_readback() {
    let before = BtDeviceWitness {
        owner: ":1.7".into(), adapter: "hci0".into(), adapter_address: "02:00:00:00:00:01".into(),
        path: "/org/bluez/hci0/dev_02_00_00_00_00_02".into(), mac: "02:00:00:00:00:02".into(),
        address_type: "public".into(), paired: true, connected: false,
    };
    assert_eq!(before.select_current(vec![before.clone()], true), Some(before.clone()));
    assert!(before.select_current(vec![], true).is_none());
    assert!(before.select_current(vec![before.clone(), before.clone()], true).is_none());
    let mut after = before.clone();
    after.connected = true;
    assert!(before.select_current(vec![after.clone()], true).is_none());
    assert_eq!(before.select_current(vec![after.clone()], false), Some(after.clone()));
    after.owner = ":1.8".into();
    assert!(before.select_current(vec![after.clone()], false).is_none());
    after.owner = before.owner.clone();
    after.adapter_address = "02:00:00:00:00:03".into();
    assert!(before.select_current(vec![after], false).is_none());
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy)]
enum BtDeviceReadback {
    Pair,
    Connection(bool),
}

/// Read back the selected device after the sole mutation. An unsettled flag on
/// the same object is retryable; loss of its witness is not.
#[cfg(any(test, target_os = "linux"))]
async fn confirm_bound_device_state<O, F>(
    expected: &BtDeviceWitness,
    readback: BtDeviceReadback,
    mut observe: O,
) -> Result<BtDeviceWitness, BtNativeFailure>
where
    O: FnMut() -> F,
    F: std::future::Future<Output = Result<BtDeviceWitness, BtNativeFailure>>,
{
    for attempt in 0..4 {
        let current = observe().await?;
        if !expected.same_object(&current) {
            return Err(BtNativeFailure::TargetChanged);
        }
        let confirmed = match readback {
            BtDeviceReadback::Pair => current.paired,
            BtDeviceReadback::Connection(want) if current.paired == expected.paired => {
                current.connected == want
            }
            BtDeviceReadback::Connection(_) => return Err(BtNativeFailure::TargetChanged),
        };
        if confirmed {
            return Ok(current);
        }
        if attempt < 3 {
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }
    Err(BtNativeFailure::Unconfirmed)
}

#[cfg(any(test, target_os = "linux"))]
enum BtDeviceScopeEvent<'a> {
    Removed { path: &'a str, adapter: bool, device: bool },
    AdapterPowerUnavailable,
    OwnerChanged { service: &'a str, current: &'a str },
    Unreadable,
}

/// Some BlueZ lifetimes reuse the same owner, adapter address, MAC and path.
/// Once an event ends this lifetime, matching a later snapshot cannot revive it.
#[cfg(any(test, target_os = "linux"))]
fn ends_bt_device_scope(
    expected: &BtDeviceWitness,
    adapter: &str,
    event: BtDeviceScopeEvent<'_>,
) -> bool {
    match event {
        BtDeviceScopeEvent::Removed { path, adapter: removed_adapter, device } => {
            (removed_adapter && path == adapter) || (device && path == expected.path)
        }
        BtDeviceScopeEvent::OwnerChanged { service, current } => {
            service == "org.bluez" && current != expected.owner
        }
        BtDeviceScopeEvent::AdapterPowerUnavailable | BtDeviceScopeEvent::Unreadable => true,
    }
}

#[cfg(any(test, target_os = "linux"))]
fn ends_bt_forget_scope(expected: &BtDeviceWitness, adapter: &str,
    event: BtDeviceScopeEvent<'_>, remove_acknowledged: bool) -> bool {
    // Only our affirmative RemoveDevice reply can retire the selected object
    // intentionally. A target removal in flight is ambiguous; fail closed.
    if remove_acknowledged && matches!(&event,
        BtDeviceScopeEvent::Removed { path, adapter: false, device: true }
            if *path == expected.path.as_str()) {
        return false;
    }
    ends_bt_device_scope(expected, adapter, event)
}

// An observed adapter's address and power are immutable authority for this
// operation. A malformed changed value is different from an absent key.
#[cfg(any(test, target_os = "linux"))]
fn adapter_scope_changed(expected_address: &str, powered: Option<Option<bool>>,
    address: Option<Option<&str>>, invalidated: &[String]) -> bool {
    powered.is_some_and(|value| value != Some(true))
        || address.is_some_and(|value| value.and_then(|mac| normalize_mac(mac).ok()).as_deref()
            != Some(expected_address))
        || invalidated.iter().any(|key| key == "Powered" || key == "Address")
}

// A Disconnect click refers to the connection we observed, not any
// later connection on the same Device1. A ready snapshot alone cannot
// distinguish a down/up transition while the pre-write read is pending.
#[cfg(any(test, target_os = "linux"))]
fn disconnect_link_lost(connected: Option<Option<bool>>, invalidated: &[String]) -> bool {
    connected.is_some_and(|value| value != Some(true))
        || invalidated.iter().any(|key| key == "Connected")
}

#[cfg(any(test, target_os = "linux"))]
async fn while_bt_device_scope<T>(
    loss: impl std::future::Future<Output = ()>,
    operation: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = loss => None,
        result = operation => Some(result),
    }
}

#[cfg(test)]
mod w52_bound_device_state_tests {
    use super::*;
    use std::{cell::Cell, future::ready};

    fn witness(connected: bool) -> BtDeviceWitness {
        BtDeviceWitness {
            owner: ":1.7".into(),
            adapter: "hci0".into(),
            adapter_address: "02:00:00:00:00:01".into(),
            path: "/org/bluez/hci0/dev_02_00_00_00_00_02".into(),
            mac: "02:00:00:00:00:02".into(),
            address_type: "public".into(),
            paired: true,
            connected,
        }
    }

    #[tokio::test]
    async fn w53_bt_pair_connect_cancel_aborts_pending_connect_without_holding_job() {
        use BtNativeFailure::*;
        struct RpcDrop<'a>(&'a Cell<bool>);
        impl Drop for RpcDrop<'_> { fn drop(&mut self) { self.0.set(true); } }
        let selected = witness(false);
        let session = BtPairSession::new(selected.mac.clone(), "Synthetic selected peer".into());
        assert!(session.finish_pair());
        let local_writer = tokio::sync::Mutex::new(());
        let dropped = Cell::new(false);
        let (sent, in_flight) = tokio::sync::oneshot::channel();
        let worker = async {
            let _guard = local_writer.try_lock().expect("same local writer RAII pattern");
            while_bt_device_scope(std::future::pending(), while_live_pair(Some(session.as_ref()), async {
                let _drop = RpcDrop(&dropped);
                sent.send(()).unwrap();
                // A synthetic exact-bound Connect has sent its call; no reply.
                std::future::pending::<Result<(), BtNativeFailure>>().await
            })).await.expect("scope itself stayed live")
        };
        let cancel = async {
            in_flight.await.unwrap();
            assert!(local_writer.try_lock().is_err(), "writer remains held during Connect");
            session.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(worker, cancel)
        }).await.expect("cancel must wake blocked Connect, not wait for outer job timeout");
        assert_eq!(result, Err(Cancelled));
        assert!(dropped.get(), "pending local RPC wait dropped");
        assert!(local_writer.try_lock().is_ok(), "caller RAII writer released immediately");
        assert_eq!(session.accept_live_sample(Some(true), Instant::now()), Err(Cancelled),
            "late remote success cannot revive retired local request");
        assert!(!session.target_retired(), "user cancellation is not a fabricated target loss");
        let pre = BtPairSession::new(selected.mac.clone(), "Pre-cancel fixture".into());
        pre.cancel();
        let never_polled = Cell::new(false);
        assert_eq!(while_live_pair(Some(pre.as_ref()), async {
            never_polled.set(true);
            Ok::<(), BtNativeFailure>(())
        }).await, Err(Cancelled));
        assert!(!never_polled.get(), "cancel-before-subscribe must never poll Connect");
        let raced = BtPairSession::new(selected.mac.clone(), "Reply race".into());
        assert_eq!(while_live_pair(Some(raced.as_ref()), async {
            // The RPC future itself becomes ready after terminal publication;
            // the final live check must still reject this late success.
            raced.cancel();
            Ok(())
        }).await, Err(Cancelled));
        let expired = BtPairSession::new(selected.mac, "Abandoned view".into());
        expired.locked().visible_at = Instant::now() - PAIR_VIEW_LEASE + Duration::from_millis(20);
        assert_eq!(tokio::time::timeout(Duration::from_secs(1), while_live_pair(
            Some(expired.as_ref()), std::future::pending::<Result<(), BtNativeFailure>>(),
        )).await.expect("unrenewed view lease must wake blocked Connect"), Err(TargetChanged));
    }

    #[tokio::test]
    async fn w53_bt_pair_cancel_wakes_pending_connected_read_and_sleep() {
        use BtNativeFailure::*;
        use std::future::pending;
        // Same wait as Device1.Pair, no bus or real device. Signal only once
        // the Connected read is entered, and also after a read succeeded.
        for read_blocks in [true, false] {
            let selected = witness(false);
            let session = BtPairSession::new(selected.mac.clone(), "Synthetic pair".into());
            let (entered, started) = tokio::sync::oneshot::channel();
            let mut entered = Some(entered);
            let calls = Cell::new(0);
            struct PairDrop<'a>(&'a Cell<bool>);
            impl Drop for PairDrop<'_> { fn drop(&mut self) { self.0.set(true); } }
            let pair_dropped = Cell::new(false);
            let wait = wait_pair_outcome(session.as_ref(), async {
                let _drop = PairDrop(&pair_dropped);
                pending().await
            }, || {
                calls.set(calls.get() + 1);
                let entered = entered.take();
                async move {
                    if let Some(entered) = entered { entered.send(()).unwrap(); }
                    if read_blocks { pending::<Result<bool, BtNativeFailure>>().await }
                    else { Ok(false) }
                }
            });
            let cancel = async {
                started.await.unwrap();
                session.cancel();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_millis(250), async {
                tokio::join!(wait, cancel)
            }).await.expect("Pair must wake without waiting 300ms/1s");
            assert_eq!(result, Err(Cancelled));
            assert_eq!(calls.get(), 1);
            assert!(pair_dropped.get(), "outstanding Pair wait must be dropped");
            assert_eq!(session.failure(), Some(Cancelled));
            assert!(!session.target_retired());
        }
        let selected = witness(false);
        let session = BtPairSession::new(selected.mac.clone(), "Already cancelled".into());
        session.cancel();
        let polled = Cell::new(false);
        assert_eq!(wait_pair_outcome(session.as_ref(), async {
            polled.set(true);
            Ok(())
        }, || ready(Ok(false))).await, Err(Cancelled));
        assert!(!polled.get(), "terminal wins over ready Pair reply");
    }

    #[tokio::test]
    async fn m42d_cancel_post_pair_read_releases_writer_for_current_same_name_peer() {
        use BtNativeFailure::{Cancelled, TargetChanged};
        let mut first = witness(false);
        first.paired = false;
        let mut second = first.clone();
        second.mac = "02:00:00:00:00:03".into();
        second.path = "/org/bluez/hci0/dev_02_00_00_00_00_03".into();

        for blocked_read in [true, false] {
            let original = BtPairSession::new(first.mac.clone(), "Twin".into());
            let a = PairBinding { owner: first.owner.clone(), device: first.path.clone() };
            let mut answer = a.request(Some(&first.owner), &first.path, &original,
                BtPairPromptKind::AuthorizeJustWorks).unwrap();
            let old_id = original.visible_prompt().unwrap().id;
            assert!(original.answer(old_id, BtPairDecision::Confirm));
            assert_eq!(answer.try_recv(), Ok(BtPairDecision::Confirm));
            assert!(original.finish_pair());

            let writer = tokio::sync::Mutex::new(());
            let reads = Cell::new(0);
            let wait = async {
                let _writer = writer.try_lock().unwrap();
                original.confirm_paired(&first, || {
                    reads.set(reads.get() + 1);
                    let unpaired = first.clone();
                    async move {
                        if blocked_read { std::future::pending().await } else { Ok(unpaired) }
                    }
                }).await
            };
            tokio::pin!(wait);
            tokio::select! {
                biased;
                result = &mut wait => panic!("unexpected early readback: {result:?}"),
                _ = ready(()) => {}
            }
            assert_eq!(reads.get(), 1);
            assert!(writer.try_lock().is_err());
            original.cancel();
            // Poll once, without advancing time or unblocking the inventory.
            // Both a parked read and the settling timer must be dropped now.
            let cancelled = tokio::select! {
                biased;
                result = &mut wait => result,
                _ = ready(()) => panic!("cancel left the old read holding the writer"),
            };
            assert_eq!(cancelled, Err(Cancelled));
            assert_eq!(reads.get(), 1);
            assert!(!original.target_retired());
            assert_eq!(original.accept_live_sample(Some(true), Instant::now()), Err(Cancelled));

            let _next_writer = writer.try_lock().expect("fresh explicit operation can enter");
            let current = BtPairSession::new(second.mac.clone(), "Twin".into());
            assert!(a.request(Some(&first.owner), &first.path, &current,
                BtPairPromptKind::AuthorizeJustWorks).is_none());
            let b = PairBinding { owner: second.owner.clone(), device: second.path.clone() };
            let mut response = b.request(Some(&second.owner), &second.path, &current,
                BtPairPromptKind::AuthorizeJustWorks).unwrap();
            let new_prompt = current.visible_prompt().unwrap();
            assert_ne!(new_prompt.id, old_id);
            assert_eq!(new_prompt.mac, second.mac);
            assert!(!current.answer(old_id, BtPairDecision::Confirm));
            assert!(current.answer(new_prompt.id, BtPairDecision::Confirm));
            assert_eq!(response.try_recv(), Ok(BtPairDecision::Confirm));
            assert!(current.finish_pair());
            let mut late_first = first.clone();
            late_first.paired = true;
            late_first.connected = false;
            let mut live_second = second.clone();
            live_second.paired = true;
            live_second.connected = true;
            let reads = Cell::new(0);
            let verified = current.confirm_paired(&second, || {
                reads.set(reads.get() + 1);
                ready(second.select_current(vec![late_first.clone(), live_second.clone()], false)
                    .ok_or(TargetChanged))
            }).await;
            assert_eq!(verified, Ok(live_second));
            assert_eq!(reads.get(), 1);
            assert!(current.visible_prompt().is_none());
        }
    }

    #[tokio::test]
    async fn w53_bt_pair_cancel_preflight_classifies_without_reviving_or_retargeting() {
        use BtNativeFailure::*;
        let mut expected = witness(false);
        expected.paired = false;
        for reason in [TimedOut, Failed, Cancelled, PermissionDenied,
            classify_bt_error_name("org.freedesktop.DBus.Error.UnknownObject"), DaemonNotRunning] {
            let session = BtPairSession::new(expected.mac.clone(), "Synthetic cancelled pair".into());
            session.cancel();
            let mut dispatch = PairDispatch::default();
            dispatch.begin();
            assert!(!claim_pair_cancel(&mut dispatch, &expected, session.as_ref(),
                ready(Err(reason))).await, "read failure is never authority");
            assert!(!dispatch.outstanding);
            assert_eq!(session.failure(), Some(Cancelled));
            assert_eq!(session.target_retired(), matches!(reason, TargetChanged | DaemonNotRunning));
        }
        let session = BtPairSession::new(expected.mac.clone(), "Synthetic preflight timeout".into());
        session.cancel();
        let mut dispatch = PairDispatch::default();
        dispatch.begin();
        assert!(!claim_pair_cancel(&mut dispatch, &expected, session.as_ref(),
            std::future::pending()).await, "actual preflight timer must be fail-closed");
        assert!(!dispatch.outstanding);
        assert_eq!(session.failure(), Some(Cancelled));
        assert!(!session.target_retired());

        for reason in [TimedOut, Failed, Cancelled, TargetChanged] {
            let session = BtPairSession::new(expected.mac.clone(), "Synthetic live poll".into());
            assert_eq!(wait_pair_outcome(session.as_ref(), std::future::pending(),
                || ready(Err(reason))).await, Err(reason));
            assert_eq!(session.failure(), Some(reason));
            assert_eq!(session.target_retired(), reason == TargetChanged);
        }
        let session = BtPairSession::new(expected.mac.clone(), "Synthetic known target".into());
        session.cancel();
        let mut dispatch = PairDispatch::default();
        dispatch.begin();
        assert!(claim_pair_cancel(&mut dispatch, &expected, session.as_ref(),
            ready(Ok(expected.clone()))).await);
        assert!(!claim_pair_cancel(&mut dispatch, &expected, session.as_ref(),
            ready(Ok(expected.clone()))).await, "only one outstanding Pair");
        assert_eq!(session.failure(), Some(Cancelled));
        assert!(!session.target_retired());

        let mut twin = expected.clone();
        twin.owner = ":1.8".into();
        let mut dispatch = PairDispatch::default();
        dispatch.begin();
        // Real owner loss is handled by the outer scope monitor before any
        // replacement read can reauthorize a write.
        let loss = ends_bt_device_scope(&expected, "/org/bluez/hci0",
            BtDeviceScopeEvent::OwnerChanged { service: "org.bluez", current: &twin.owner });
        assert!(while_bt_device_scope(async { assert!(loss); },
            claim_pair_cancel(&mut dispatch, &expected, session.as_ref(),
                ready(Ok(twin.clone())))).await.is_none());
        session.retire_target();
        assert!(session.target_retired());
        assert_eq!(session.failure(), Some(Cancelled));
        assert!(!claim_pair_cancel(&mut dispatch, &expected, session.as_ref(),
            ready(Ok(expected.clone()))).await);
    }

    #[test]
    fn m26a_pair_post_readback_does_not_revive_terminal_session() {
        use BtNativeFailure::*;
        let original = witness(false);
        let session = BtPairSession::new(original.mac, "Synthetic twin".into());
        let now = session.locked().visible_at;
        assert_eq!(session.accept_live_sample(Some(false), now), Ok(()));
        assert_eq!(session.accept_live_sample(Some(true), now), Ok(()));
        assert_eq!(session.accept_live_sample(Some(false), now), Err(TargetChanged));
        assert_eq!(session.accept_live_sample(Some(true), now), Err(TargetChanged));
        assert!(!session.target_retired()); // Same-device fallback still owns its row.

        let pending = BtPairSession::new(witness(false).mac, "Synthetic twin".into());
        let _waiter = pending.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let deadline = {
            let state = pending.locked();
            state.pending.as_ref().unwrap().0.requested_at + PAIR_PROMPT_TIMEOUT
        };
        pending.locked().visible_at = deadline;
        assert_eq!(pending.accept_live_sample(Some(true), deadline), Err(PromptExpired));
        pending.retire_target();
        assert!(pending.target_retired());
        assert_eq!(pending.accept_live_sample(Some(true), deadline), Err(PromptExpired));

        let cancelled = BtPairSession::new(witness(false).mac, "Synthetic twin".into());
        cancelled.cancel();
        assert_eq!(cancelled.accept_live_sample(Some(true), Instant::now()), Err(Cancelled));
    }

    #[tokio::test]
    async fn m26a_pair_connect_drains_previous_scope_before_ready_reply() {
        use BtDeviceScopeEvent::Removed;
        let original = witness(false);
        let mut twin = original.clone();
        twin.mac = "02:00:00:00:00:03".into();
        twin.path = "/org/bluez/hci0/dev_02_00_00_00_00_03".into();
        fn removed(path: &str) -> BtDeviceScopeEvent<'_> {
            Removed { path, adapter: false, device: true }
        }
        assert!(!ends_bt_device_scope(&original, "/org/bluez/hci0", removed(&twin.path)));

        let ready_old_reply = Cell::new(0);
        let receipt = while_bt_device_scope(async {
            assert!(ends_bt_device_scope(&original, "/org/bluez/hci0", removed(&original.path)));
        }, async {
            ready_old_reply.set(1);
            original.clone() // A replacement can look identical in a new snapshot.
        }).await;
        assert!(receipt.is_none());
        assert_eq!(ready_old_reply.get(), 0);
    }

    #[test]
    fn w52_lifecycle_events_follow_the_exact_object_not_the_display_name() {
        use BtDeviceScopeEvent::*;
        let selected = witness(false);
        let adapter = "/org/bluez/hci0";
        let same_name_other_path = "/org/bluez/hci0/dev_02_00_00_00_00_03";
        for ignored in [
            Removed { path: same_name_other_path, adapter: false, device: true },
            Removed { path: &selected.path, adapter: false, device: false }, // e.g. Battery1
            Removed { path: "/org/bluez/hci1", adapter: true, device: false },
            OwnerChanged { service: "other.name", current: "" },
            OwnerChanged { service: "org.bluez", current: &selected.owner },
        ] {
            assert!(!ends_bt_device_scope(&selected, adapter, ignored));
        }
        for lost in [
            Removed { path: &selected.path, adapter: false, device: true },
            Removed { path: adapter, adapter: true, device: false },
            AdapterPowerUnavailable,
            OwnerChanged { service: "org.bluez", current: "" },
            OwnerChanged { service: "org.bluez", current: ":1.8" },
            Unreadable,
        ] {
            assert!(ends_bt_device_scope(&selected, adapter, lost));
        }
    }

    #[tokio::test]
    async fn w52_lifecycle_loss_beats_a_late_reply_from_an_identical_witness() {
        let expected = witness(false);
        let mut replacement = expected.clone();
        replacement.connected = true;
        assert!(expected.same_object(&replacement));
        let completed = Cell::new(0);
        let observation = async {
            completed.set(completed.get() + 1);
            replacement
        };
        let loss = async {
            assert!(ends_bt_device_scope(
                &expected, "/org/bluez/hci0",
                BtDeviceScopeEvent::Removed { path: "/org/bluez/hci0", adapter: true, device: false },
            ));
        };
        assert_eq!(while_bt_device_scope(loss, observation).await, None);
        assert_eq!(completed.get(), 0);
        assert!(while_bt_device_scope(std::future::pending(), ready(expected)).await.is_some());
    }

    #[tokio::test]
    async fn m48r_disconnect_does_not_inherit_a_reopened_same_object_link() {
        use BtNativeFailure::TargetChanged;
        let before = witness(true);
        // The replacement connection has identical Device1 identity and
        // final flags. Only the preceding Connected transition tells it apart.
        let returned = before.select_current(vec![before.clone()], true).unwrap();
        for (changed, invalidated) in [
            (Some(Some(false)), vec![]),
            (Some(None), vec![]),
            (None, vec!["Connected".into()]),
        ] {
            let (reported, mut report) = tokio::sync::mpsc::unbounded_channel();
            reported.send((changed, invalidated)).unwrap();
            reported.send((Some(Some(true)), vec![])).unwrap();
            let checked = while_bt_device_scope(async {
                while let Some((changed, invalidated)) = report.recv().await {
                    if disconnect_link_lost(changed, &invalidated) { return; }
                }
            }, ready(returned.clone())).await.ok_or(TargetChanged);
            assert_eq!(checked, Err(TargetChanged));
        }

        // Unrelated invalidation or a duplicate true property does not block
        // this exact preflight. The expected post-write false still confirms.
        let (reported, mut report) = tokio::sync::mpsc::unbounded_channel();
        reported.send((None, vec!["RSSI".into()])).unwrap();
        reported.send((Some(Some(true)), vec![])).unwrap();
        let allowed = while_bt_device_scope(async {
            while let Some((changed, invalidated)) = report.recv().await {
                if disconnect_link_lost(changed, &invalidated) { return; }
            }
        }, ready(returned)).await;
        assert_eq!(allowed, Some(before.clone()));
        let after = witness(false);
        assert_eq!(confirm_bound_device_state(&before, BtDeviceReadback::Connection(false),
            || ready(Ok(after.clone()))).await, Ok(after));
    }


    #[tokio::test]
    async fn m49u_connect_readback_after_cancel_does_not_settle_same_name_peer() {
        use BtNativeFailure::{Cancelled, TargetChanged, Unconfirmed};
        let selected = witness(false);
        let mut peer = selected.clone();
        peer.mac = "02:00:00:00:00:03".into();
        peer.path = "/org/bluez/hci0/dev_02_00_00_00_00_03".into();
        let mut linked_selected = selected.clone();
        linked_selected.connected = true;
        let mut linked_peer = peer.clone();
        linked_peer.connected = true;

        let writer = tokio::sync::Mutex::new(());
        let original = BtPairSession::new(selected.mac.clone(), "Twin".into());
        assert!(original.finish_pair());
        let reads = Cell::new(0);
        let wait = async {
            let _writer = writer.try_lock().unwrap();
            // The actual connection readback returns a positive observation in
            // the same poll as Cancel, not merely an abstract successful RPC.
            while_bt_device_scope(std::future::pending(), while_live_pair(Some(&original),
                confirm_bound_device_state(&selected, BtDeviceReadback::Connection(true), || {
                    reads.set(reads.get() + 1);
                    original.cancel();
                    ready(selected.select_current(
                        vec![peer.clone(), linked_selected.clone()], false,
                    ).ok_or(TargetChanged))
                })
            )).await.unwrap()
        };
        assert_eq!(wait.await, Err(Cancelled));
        assert_eq!(reads.get(), 1);
        assert_eq!(original.failure(), Some(Cancelled));
        assert!(writer.try_lock().is_ok());

        // Independently exercise the ordinary Connect path: loss of the exact
        // object beats a late successful full readback on the same identity.
        let old_reads = Cell::new(0);
        let (events, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        events.send(BtDeviceScopeEvent::Removed {
            path: &selected.path, adapter: false, device: true,
        }).unwrap();
        let retired = while_bt_device_scope(async {
            while let Some(event) = incoming.recv().await {
                if ends_bt_device_scope(&selected, "/org/bluez/hci0", event) { return; }
            }
        }, confirm_bound_device_state(&selected, BtDeviceReadback::Connection(true), || {
            old_reads.set(old_reads.get() + 1);
            ready(Ok(linked_selected.clone()))
        })).await;
        assert_eq!(retired, None);
        assert_eq!(old_reads.get(), 0);

        // A fresh operation on B now owns the writer. Repeated late success
        // for A, even with the same display name, cannot confirm B's link.
        let _next_writer = writer.try_lock().unwrap();
        let reads = Cell::new(0);
        let result = while_bt_device_scope(std::future::pending(), while_live_pair(None,
            confirm_bound_device_state(&peer, BtDeviceReadback::Connection(true), || {
                reads.set(reads.get() + 1);
                // Reverse enumeration order across refreshes; identity, not
                // row index, must decide the result.
                let inventory = if reads.get() % 2 == 0 {
                    vec![peer.clone(), linked_selected.clone()]
                } else {
                    vec![linked_selected.clone(), peer.clone()]
                };
                ready(peer.select_current(inventory, false).ok_or(TargetChanged))
            })
        )).await.unwrap();
        assert_eq!(result, Err(Unconfirmed));
        assert_eq!(reads.get(), 4);
        assert_eq!(original.accept_live_sample(Some(true), Instant::now()), Err(Cancelled));

        // A later explicitly selected B really connected: this is the
        // positive control, not a reusable success receipt from A.
        let verified = confirm_bound_device_state(&peer, BtDeviceReadback::Connection(true), || {
            ready(peer.select_current(vec![linked_selected.clone(), linked_peer.clone()], false)
                .ok_or(TargetChanged))
        }).await;
        assert_eq!(verified, Ok(linked_peer));
    }

    #[tokio::test]
    async fn waits_for_the_selected_device_not_its_neighbor() {
        for connected in [true, false] {
            let expected = witness(!connected);
            let mut neighbor = witness(connected);
            neighbor.mac = "02:00:00:00:00:03".into();
            neighbor.path = "/org/bluez/hci0/dev_02_00_00_00_00_03".into();
            let mut readings = [
                vec![neighbor.clone(), expected.clone()],
                vec![witness(connected), neighbor],
            ].into_iter();

            assert!(confirm_bound_device_state(&expected, BtDeviceReadback::Connection(connected), || {
                ready(expected.select_current(readings.next().unwrap(), false)
                    .ok_or_else(|| "Missing synthesized device".into()))
            }).await.is_ok());
            assert!(readings.next().is_none());
        }
    }

    #[tokio::test]
    async fn pairing_returns_the_latest_matching_connected_state() {
        for connected in [true, false] {
            let mut expected = witness(false);
            expected.paired = false;
            let paired = witness(connected);
            let mut readings = [expected.clone(), paired.clone()].into_iter();
            let current = confirm_bound_device_state(&expected, BtDeviceReadback::Pair, || {
                ready(Ok(readings.next().unwrap()))
            }).await;
            assert_eq!(current, Ok(paired));
        }
    }

    #[tokio::test]
    async fn immediately_rejects_replacement_removal_and_pairing_loss() {
        let expected = witness(false);
        let mut replacement = witness(true);
        replacement.owner = ":1.8".into();
        let mut unpaired = witness(true);
        unpaired.paired = false;
        for result in [
            Ok(replacement),
            Err("Missing synthesized device".into()),
            Ok(unpaired),
        ] {
            let observed = Cell::new(0);
            assert!(confirm_bound_device_state(&expected, BtDeviceReadback::Connection(true), || {
                observed.set(observed.get() + 1);
                ready(result.clone())
            }).await.is_err());
            assert_eq!(observed.get(), 1);
        }
    }

    #[tokio::test]
    async fn does_not_accept_an_unsettled_selected_device() {
        let expected = witness(false);
        let observed = Cell::new(0);
        assert!(confirm_bound_device_state(&expected, BtDeviceReadback::Connection(true), || {
            observed.set(observed.get() + 1);
            ready(Ok(expected.clone()))
        }).await.is_err());
        assert_eq!(observed.get(), 4);
    }
}

/// One ObjectManager observation from the currently owned BlueZ service. A
/// partial list can still be useful to draw rows, but cannot prove removal.
#[cfg(any(test, target_os = "linux"))]
struct BtForgetObservation {
    owner: String,
    adapter: String,
    adapter_address: Option<String>,
    powered: bool,
    complete: bool,
    target_path_present: bool,
    witnesses: Vec<BtDeviceWitness>,
}

#[cfg(any(test, target_os = "linux"))]
impl BtForgetObservation {
    fn scan_controller(&self) -> Option<ScanController> {
        // Device1 metadata completeness is only relevant to paired-device removal, not to the controller itself.
        if !self.powered || !self.owner.starts_with(':') || self.adapter != DEFAULT_ADAPTER { return None; }
        Some(ScanController { owner: self.owner.clone(), path: format!("/org/bluez/{}", self.adapter),
            address: normalize_mac(self.adapter_address.as_deref()?).ok()? })
    }

    fn same_complete_controller(&self, expected: &BtDeviceWitness) -> bool {
        self.complete && self.powered && self.owner == expected.owner
            && self.adapter == expected.adapter
            && self.adapter_address.as_deref() == Some(expected.adapter_address.as_str())
    }

    fn permits_remove(&self, expected: &BtDeviceWitness) -> bool {
        let mut matching = self.witnesses.iter().filter(|w| {
            w.mac.eq_ignore_ascii_case(&expected.mac) || w.path == expected.path
        });
        expected.paired && self.same_complete_controller(expected) && self.target_path_present
            && matching.next() == Some(expected) && matching.next().is_none()
    }

    fn confirms_remove(&self, expected: &BtDeviceWitness) -> bool {
        self.same_complete_controller(expected) && !self.target_path_present
            && !self.witnesses.iter().any(|w| {
                w.path == expected.path || w.mac.eq_ignore_ascii_case(&expected.mac)
            })
    }
}

/// Before and after observations are made on the same pinned connection.
/// An ambiguous write/readback has no fallback sender or second mutation.
#[cfg(any(test, target_os = "linux"))]
async fn drive_bound_forget<O, OF, W, WF>(
    expected: &BtDeviceWitness,
    expires: Instant,
    acknowledged: &AtomicBool,
    mut observe: O,
    remove: W,
) -> Result<(), BtNativeFailure>
where
    O: FnMut() -> OF,
    OF: std::future::Future<Output = Result<BtForgetObservation, BtNativeFailure>>,
    W: FnOnce() -> WF,
    WF: std::future::Future<Output = Result<(), BtNativeFailure>>,
{
    let before = observe().await?;
    if Instant::now() >= expires || !before.permits_remove(expected) {
        return Err(BtNativeFailure::TargetChanged);
    }
    remove().await?;
    // Only this exact successful reply qualifies its subsequent removal event;
    // no permission to issue a second write or act on a replacement.
    acknowledged.store(true, AtomicOrdering::Release);
    let after = observe().await?;
    if after.owner != expected.owner || after.adapter != expected.adapter || !after.powered
        || after.adapter_address.as_deref().is_some_and(|address| address != expected.adapter_address.as_str()) {
        return Err(BtNativeFailure::TargetChanged);
    }
    if !after.confirms_remove(expected) {
        return Err(BtNativeFailure::Unconfirmed);
    }
    Ok(())
}

#[cfg(any(test, target_os = "linux"))]
async fn drive_scoped_forget<O, OF, W, WF>(expected: &BtDeviceWitness, expires: Instant,
    acknowledged: &AtomicBool, loss: impl std::future::Future<Output = ()>,
    observe: O, remove: W) -> Result<(), BtNativeFailure>
where
    O: FnMut() -> OF,
    OF: std::future::Future<Output = Result<BtForgetObservation, BtNativeFailure>>,
    W: FnOnce() -> WF,
    WF: std::future::Future<Output = Result<(), BtNativeFailure>>,
{
    while_bt_device_scope(loss, drive_bound_forget(expected, expires, acknowledged, observe, remove))
        .await.ok_or(BtNativeFailure::TargetChanged)?
}

#[cfg(test)]
mod w41_bound_forget_tests {
    use super::*;
    use std::{cell::Cell, future::ready};

    fn device() -> BtDeviceWitness {
        BtDeviceWitness {
            owner: ":1.7".into(),
            adapter: "hci0".into(),
            adapter_address: "02:00:00:00:00:01".into(),
            path: "/org/bluez/hci0/dev_02_00_00_00_00_02".into(),
            mac: "02:00:00:00:00:02".into(),
            address_type: "public".into(),
            paired: true,
            connected: false,
        }
    }

    fn sample(target: &BtDeviceWitness, present: bool) -> BtForgetObservation {
        BtForgetObservation {
            owner: target.owner.clone(),
            adapter: target.adapter.clone(),
            adapter_address: Some(target.adapter_address.clone()),
            powered: true,
            complete: true,
            target_path_present: present,
            witnesses: present.then(|| target.clone()).into_iter().collect(),
        }
    }

    #[tokio::test]
    async fn w53_bt_bound_forget_scope_loss_aborts_inflight_remove_and_scan_detects_address_swap() {
        use BtNativeFailure::*;
        use BtDeviceScopeEvent::*;
        struct RpcDrop<'a>(&'a Cell<bool>);
        impl Drop for RpcDrop<'_> { fn drop(&mut self) { self.0.set(true); } }
        let expected = device();
        let adapter = "/org/bluez/hci0";
        // Distinct lifecycle observations use the same classifier and scoped
        // drive as the production signal watcher; no actual D-Bus connection.
        for kind in 0..5 {
            let acknowledged = AtomicBool::new(false);
            let dispatched = Cell::new(0);
            let reads = Cell::new(0);
            let dropped = Cell::new(false);
            let (sent, in_flight) = tokio::sync::oneshot::channel();
            let loss = async {
                in_flight.await.unwrap();
                assert!(!acknowledged.load(AtomicOrdering::Acquire));
                let event = match kind {
                    0 => Removed { path: adapter, adapter: true, device: false },
                    1 => Removed { path: &expected.path, adapter: false, device: true },
                    2 => OwnerChanged { service: "org.bluez", current: ":1.8" },
                    3 => {
                        assert!(adapter_scope_changed(&expected.adapter_address, None,
                            Some(Some("02:00:00:00:00:99")), &[]));
                        AdapterPowerUnavailable
                    }
                    _ => {
                        assert!(adapter_scope_changed(&expected.adapter_address, None, None,
                            &["Address".into()]));
                        AdapterPowerUnavailable
                    }
                };
                assert!(ends_bt_forget_scope(&expected, adapter, event,
                    acknowledged.load(AtomicOrdering::Acquire)));
            };
            let result = tokio::time::timeout(Duration::from_secs(1), drive_scoped_forget(
                &expected, Instant::now() + Duration::from_secs(2), &acknowledged, loss,
                || { reads.set(reads.get()+1); ready(Ok(sample(&expected, true))) },
                || async {
                    dispatched.set(dispatched.get()+1);
                    let _drop = RpcDrop(&dropped);
                    sent.send(()).unwrap();
                    std::future::pending::<Result<(), BtNativeFailure>>().await
                },
            )).await.expect("scope loss must wake the pending RemoveDevice");
            assert_eq!(result, Err(TargetChanged));
            assert_eq!((reads.get(), dispatched.get()), (1,1), "no retry or false readback after loss");
            assert!(dropped.get());
            assert!(!acknowledged.load(AtomicOrdering::Acquire));
        }
        // A normal affirmative reply followed by complete absence is the
        // sole success. If the intended Device1 removal is then observed it
        // is not confused with an adapter/owner/address loss.
        let ack = AtomicBool::new(false);
        let reads = Cell::new(0);
        assert_eq!(drive_scoped_forget(&expected, Instant::now()+Duration::from_secs(2), &ack,
            std::future::pending(), || {
                let before = reads.get() == 0;
                reads.set(reads.get()+1);
                assert_eq!(ack.load(AtomicOrdering::Acquire), !before);
                ready(Ok(sample(&expected, before)))
            }, || ready(Ok(()))).await, Ok(()));
        assert!(!ends_bt_forget_scope(&expected, adapter,
            Removed { path: &expected.path, adapter: false, device: true }, true));
        assert!(ends_bt_forget_scope(&expected, adapter,
            Removed { path: adapter, adapter: true, device: false }, true));
        assert!(ends_bt_forget_scope(&expected, adapter,
            OwnerChanged { service: "org.bluez", current: ":1.8" }, true));
        assert!(ends_bt_forget_scope(&expected, adapter, AdapterPowerUnavailable, true));
        let typed_ack = AtomicBool::new(false);
        assert_eq!(drive_scoped_forget(&expected, Instant::now()+Duration::from_secs(2), &typed_ack,
            std::future::pending(), || ready(Ok(sample(&expected,true))),
            || ready(Err(PermissionDenied))).await, Err(PermissionDenied));
        assert!(!typed_ack.load(AtomicOrdering::Acquire));
        let after_ack = AtomicBool::new(false);
        let reads = Cell::new(0);
        assert_eq!(drive_scoped_forget(&expected, Instant::now()+Duration::from_secs(2), &after_ack,
            std::future::pending(), || {
                let n = reads.get(); reads.set(n+1);
                ready(if n == 0 { Ok(sample(&expected,true)) } else { Err(DaemonNotRunning) })
            }, || ready(Ok(()))).await, Err(DaemonNotRunning));
        assert!(after_ack.load(AtomicOrdering::Acquire));
        assert_eq!(reads.get(), 2, "successful write without same-scope readback is not success");

        // Same exact normalized address is harmless; unknown/changed values
        // and invalidated properties end the scan. Test both preflight and
        // an actually started synthetic discovery's scoped select.
        let address = "02:AA:00:00:00:01";
        assert!(!adapter_scope_changed(address, Some(Some(true)), Some(Some("02:aa:00:00:00:01")), &[]));
        assert!(!adapter_scope_changed(address, None, None, &["Discovering".into()]));
        for (power, changed_address, invalid) in [
            (None, Some(Some("02:AA:00:00:00:99")), vec![]),
            (None, Some(None), vec![]),
            (None, Some(Some("invalid")), vec![]),
            (None, None, vec!["Address".into()]),
            (Some(Some(false)), None, vec![]),
            (Some(None), None, vec![]),
            (None, None, vec!["Powered".into()]),
        ] {
            assert!(adapter_scope_changed(address, power, changed_address, &invalid));
        }
        let scan = BluetoothScanSession::new(Duration::from_secs(10));
        let request = scan.0.as_ref();
        let binding = DiscoveryBinding { generation: request.generation, adapter: adapter.into(),
            adapter_address: address.into(), owner: ":1.7".into(), connection: ":1.99".into() };
        assert!(request.bind(binding.clone()));
        let mut replacement = binding.clone();
        replacement.adapter_address = "02:AA:00:00:00:99".into();
        assert!(!request.can_start(&replacement));
        let (sent, started) = tokio::sync::oneshot::channel();
        let stopping = AtomicBool::new(false);
        let outcome = tokio::time::timeout(Duration::from_secs(1), drive_scoped_discovery(
            request, &binding, async {
                started.await.unwrap();
                assert!(adapter_scope_changed(&binding.adapter_address, None,
                    Some(Some(replacement.adapter_address.as_str())), &[]));
            }, async { sent.send(()).unwrap(); true },
            async { stopping.store(true,AtomicOrdering::Release); true }, || {},
        )).await.expect("adapter address swap must wake scan immediately");
        assert_eq!(outcome, DiscoveryOutcome::AdapterChanged);
        assert!(!stopping.load(AtomicOrdering::Acquire), "never send Stop to replacement");
        request.finish(outcome);
        assert_eq!(request.status_at(Instant::now()), DiscoveryStatus::Terminal(DiscoveryOutcome::AdapterChanged));
    }

    #[tokio::test]
    async fn w41_forget_foreign_reused_or_stale_target_never_sends_remove() {
        let expected = device();
        let mut wrong_owner = sample(&expected, true);
        wrong_owner.owner = ":1.8".into();
        let mut wrong_adapter = sample(&expected, true);
        wrong_adapter.adapter_address = Some("02:00:00:00:00:03".into());
        let mut wrong_path = sample(&expected, true);
        wrong_path.witnesses[0].path = "/org/bluez/hci0/dev_OTHER".into();
        let mut reused_mac = sample(&expected, true);
        reused_mac.witnesses[0].address_type = "random".into();
        let mut different_state = sample(&expected, true);
        different_state.witnesses[0].connected = true;
        let mut unpaired = sample(&expected, true);
        unpaired.witnesses[0].paired = false;
        let mut duplicate = sample(&expected, true);
        duplicate.witnesses.push(expected.clone());
        let mut incomplete = sample(&expected, true);
        incomplete.complete = false;

        for first in [wrong_owner, wrong_adapter, wrong_path, reused_mac, different_state,
            unpaired, duplicate, incomplete, sample(&expected, false)] {
            let mut before = Some(first);
            assert!(drive_bound_forget(&expected, Instant::now() + Duration::from_secs(2), &AtomicBool::new(false),
                || ready(Ok(before.take().expect("preflight only"))),
                || -> std::future::Ready<Result<(), BtNativeFailure>> { panic!("uncertain target must not send RemoveDevice") },
            ).await.is_err());
        }
        let mut before = Some(sample(&expected, true));
        assert!(drive_bound_forget(&expected, Instant::now(), &AtomicBool::new(false),
            || ready(Ok(before.take().expect("preflight only"))),
            || -> std::future::Ready<Result<(), BtNativeFailure>> { panic!("expired target must not send RemoveDevice") },
        ).await.is_err());
    }

    #[tokio::test]
    async fn w41_forget_only_ack_and_complete_same_owner_original_absence_succeed() {
        let expected = device();
        let mut foreign = sample(&expected, false);
        foreign.owner = ":1.8".into();
        let mut replaced_adapter = sample(&expected, false);
        replaced_adapter.adapter_address = Some("02:00:00:00:00:03".into());
        let mut read_failed = sample(&expected, false);
        read_failed.complete = false;
        let mut path_without_interface = sample(&expected, false);
        path_without_interface.target_path_present = true;
        let mut powered_off = sample(&expected, false);
        powered_off.powered = false;
        let mut stale_mapped_mac = sample(&expected, false);
        stale_mapped_mac.witnesses.push(expected.clone());
        for (after, write_ok, success, observations) in [
            (Ok(sample(&expected, false)), true, true, 2),
            (Ok(sample(&expected, false)), false, false, 1),
            (Ok(sample(&expected, true)), true, false, 2),
            (Ok(foreign), true, false, 2),
            (Ok(replaced_adapter), true, false, 2),
            (Ok(read_failed), true, false, 2),
            (Ok(path_without_interface), true, false, 2),
            (Ok(powered_off), true, false, 2),
            (Ok(stale_mapped_mac), true, false, 2),
            (Err(BtNativeFailure::PermissionDenied), true, false, 2),
        ] {
            let mut before = Some(sample(&expected, true));
            let mut after = Some(after);
            let reads = Cell::new(0);
            let writes = Cell::new(0);
            let result = drive_bound_forget(&expected, Instant::now() + Duration::from_secs(2), &AtomicBool::new(false),
                || {
                    reads.set(reads.get() + 1);
                    ready(before.take().map(Ok).unwrap_or_else(|| after.take().expect("no retry")))
                },
                || {
                    writes.set(writes.get() + 1);
                    ready(if write_ok { Ok(()) } else { Err(BtNativeFailure::Rejected) })
                },
            ).await;
            assert_eq!(result.is_ok(), success);
            assert_eq!((reads.get(), writes.get()), (observations, 1));
        }
    }
}

/// Read-only snapshot of the local Bluetooth adapter (`hci0`) and its rfkill state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BluetoothAdapterState {
    pub powered: bool,
    #[cfg(any(test, target_os = "linux"))]
    pub soft_blocked: bool,
    pub hard_blocked: bool,
}

#[cfg(any(test, target_os = "linux"))]
impl BluetoothAdapterState {
    /// Returns `true` if either soft or hard rfkill is active on the Bluetooth adapter.
    pub const fn is_blocked(&self) -> bool {
        self.soft_blocked || self.hard_blocked
    }
}

/// Radio device class reported by `rfkill list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RfkillKind {
    Bluetooth,
    #[cfg(any(test, target_os = "linux"))]
    Wifi,
    #[cfg(any(test, target_os = "linux"))]
    Other,
}

/// Single entry parsed from `rfkill list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RfkillEntry {
    pub index: u32,
    pub name: String,
    pub raw_type: String,
    pub kind: RfkillKind,
    pub soft_blocked: bool,
    pub hard_blocked: bool,
}

/// Argv-only command descriptor (never passed through a shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgvCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl ArgvCommand {
    pub fn new(program: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }
}

/// Native observation/operation outcomes. Classification uses typed D-Bus
/// names or an exact local lifecycle event, never raw error-message text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BtNativeFailure {
    Failed, Rejected, Cancelled, PromptExpired, TimedOut, PermissionDenied,
    TargetChanged, DaemonNotRunning, ControllerMissing, Unconfirmed,
}
impl fmt::Display for BtNativeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Failed => "Bluetooth operation failed",
            Self::Rejected => "Bluetooth pairing rejected",
            Self::Cancelled => "Bluetooth operation cancelled",
            Self::PromptExpired => "Bluetooth pairing prompt expired",
            Self::TimedOut => "Bluetooth operation timed out",
            Self::PermissionDenied => "Bluetooth permission denied",
            Self::TargetChanged => "Bluetooth target changed or unavailable",
            Self::DaemonNotRunning => "Bluetooth service is not running",
            Self::ControllerMissing => "Bluetooth controller not found",
            Self::Unconfirmed => "Could not confirm device state",
        })
    }
}
impl std::error::Error for BtNativeFailure {}
// Compatibility helpers return strings. Their untyped failures remain unknown;
// do not infer permission, cancellation or timeout from wording.
impl From<String> for BtNativeFailure { fn from(_: String) -> Self { Self::Failed } }
impl From<&str> for BtNativeFailure { fn from(_: &str) -> Self { Self::Failed } }

#[cfg(any(test, target_os = "linux"))]
fn classify_bt_error_name(name: &str) -> BtNativeFailure {
    use BtNativeFailure::*;
    match name {
        "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.DBus.Error.AuthFailed"
        | "org.bluez.Error.NotAuthorized" | "org.bluez.Error.NotPermitted" => PermissionDenied,
        "org.freedesktop.DBus.Error.NameHasNoOwner" | "org.freedesktop.DBus.Error.ServiceUnknown" => DaemonNotRunning,
        "org.freedesktop.DBus.Error.UnknownObject" | "org.bluez.Error.DoesNotExist" => TargetChanged,
        "org.freedesktop.DBus.Error.NoReply" | "org.freedesktop.DBus.Error.Timeout"
        | "org.freedesktop.DBus.Error.TimedOut" | "org.bluez.Error.AuthenticationTimeout" => TimedOut,
        "org.bluez.Error.AuthenticationRejected" | "org.bluez.Error.Rejected" => Rejected,
        "org.bluez.Error.AuthenticationCanceled" | "org.bluez.Error.Canceled" => Cancelled,
        _ => Failed,
    }
}

/// Errors produced by MAC validation, BlueZ adapter checks, or the SSH-safe radio guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BluezError {
    InvalidMac(String),
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    InvalidAdapter(String),
    HardBlocked,
    UnsafeRadioCommand(String),
    UnsafeRfkillTarget(String),
}

impl fmt::Display for BluezError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMac(raw) => write!(f, "invalid Bluetooth MAC address: {raw:?}"),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::InvalidAdapter(raw) => write!(f, "invalid BlueZ adapter name: {raw:?}"),
            Self::HardBlocked => write!(f, "Bluetooth adapter is hard-blocked by a hardware switch"),
            Self::UnsafeRadioCommand(reason) => write!(f, "blocked unsafe radio command: {reason}"),
            Self::UnsafeRfkillTarget(target) => {
                write!(f, "refused rfkill target {target:?}: only Bluetooth (hci*) is permitted")
            }
        }
    }
}

impl std::error::Error for BluezError {}

// ---------------------------------------------------------------------------
// Strict MAC address validation & HCI adapter checks
// ---------------------------------------------------------------------------

/// Strictly validates a Bluetooth MAC address in `XX:XX:XX:XX:XX:XX` format.
///
/// Rejects leading/trailing whitespace, non-hex characters, wrong separators,
/// shell metacharacters, NUL/control bytes, and path-traversal payloads.
pub fn is_valid_mac(mac: &str) -> bool {
    let bytes = mac.as_bytes();
    if bytes.len() != 17 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if idx % 3 == 2 {
            if b != b':' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Validates and normalizes a Bluetooth MAC address to uppercase `AA:BB:CC:DD:EE:FF`.
pub fn normalize_mac(mac: &str) -> Result<String, BluezError> {
    if !is_valid_mac(mac) {
        return Err(BluezError::InvalidMac(mac.to_owned()));
    }
    Ok(mac.to_ascii_uppercase())
}

/// Checks that a BlueZ operation targets this handheld's onboard controller (`hci0`).
/// Rejects Wi-Fi names (`phy0`), path traversal (`../`), or injection strings.
pub fn is_valid_hci_adapter(adapter: &str) -> bool {
    adapter == DEFAULT_ADAPTER
}

// ---------------------------------------------------------------------------
// Read-only parsers: bluetoothctl & rfkill
// ---------------------------------------------------------------------------

/// Strips ANSI CSI escape sequences (e.g. `\x1b[0;94m`) that `bluetoothctl`
/// may emit when attached to a PTY.
#[cfg(any(test, target_os = "linux"))]
fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for seq_c in chars.by_ref() {
                    if ('@'..='~').contains(&seq_c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(any(test, target_os = "linux"))]
fn parse_yes_no(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Parses a `bluetoothctl info` RSSI value such as `0xffffffc6 (-58)`, `-58`,
/// or `0xffffffc6 (-58 dBm)`.
#[cfg(any(test, target_os = "linux"))]
fn parse_rssi_value(raw: &str) -> Option<i16> {
    fn strip_dbm(s: &str) -> &str {
        let t = s.trim();
        t.strip_suffix("dBm")
            .or_else(|| t.strip_suffix("dbm"))
            .or_else(|| t.strip_suffix("DBM"))
            .unwrap_or(t)
            .trim()
    }
    let trimmed = strip_dbm(raw);
    if let Some(start) = trimmed.rfind('(')
        && let Some(end_rel) = trimmed[start + 1..].find(')')
    {
        let inner = strip_dbm(&trimmed[start + 1..start + 1 + end_rel]);
        if let Ok(val) = inner.parse::<i16>() {
            return Some(val);
        }
    }
    if let Ok(val) = trimmed.parse::<i16>() {
        return Some(val);
    }
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"))
        && let Ok(bits) = u32::from_str_radix(hex, 16)
    {
        let signed = bits as i32;
        if let Ok(narrow) = i16::try_from(signed) {
            return Some(narrow);
        }
    }
    None
}

/// Parses a `bluetoothctl info` Battery Percentage value such as `0x64 (100)`,
/// `0x55 (85)`, `0x55 (85%)`, `85%`, `85`, or `0x55`. Values above 100 are rejected.
#[cfg(any(test, target_os = "linux"))]
fn parse_battery_pct_value(raw: &str) -> Option<u8> {
    fn strip_pct(s: &str) -> &str {
        s.trim().trim_end_matches('%').trim()
    }
    let trimmed = raw.trim();
    if let Some(start) = trimmed.rfind('(')
        && let Some(end_rel) = trimmed[start + 1..].find(')')
    {
        let inner = strip_pct(&trimmed[start + 1..start + 1 + end_rel]);
        if let Ok(val) = inner.parse::<u8>() {
            return (val <= 100).then_some(val);
        }
    }
    if let Ok(val) = strip_pct(trimmed).parse::<u8>() {
        return (val <= 100).then_some(val);
    }
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"))
        && let Ok(val) = u8::from_str_radix(hex, 16)
    {
        return (val <= 100).then_some(val);
    }
    None
}

/// Parses read-only output of `bluetoothctl devices` (or `devices Paired` / `Connected`
/// and interactive `[NEW] Device ...` discovery output).
#[cfg(any(test, target_os = "linux"))]
pub fn parse_bluetoothctl_devices(output: &str) -> Vec<BluetoothDeviceInfo> {
    let cleaned = strip_ansi_escapes(output);
    let mut devices: Vec<BluetoothDeviceInfo> = Vec::new();
    let mut index_by_mac: HashMap<String, usize> = HashMap::new();

    for raw_line in cleaned.lines() {
        let mut line = raw_line.trim();
        if let Some(after_prompt) = line.strip_prefix("[bluetooth]#") {
            line = after_prompt.trim_start();
        }
        // Reconnection streams interleave discovery, changes and removal.
        // Only update an already observed address; never recreate a row (or
        // carry its connection/RSSI fields forward) after deletion.
        if let Some(rest) = line.strip_prefix("[DEL] Device ") {
            if let Some(mac) = rest.split_whitespace().next().and_then(|s| normalize_mac(s).ok())
                && let Some(i) = index_by_mac.remove(&mac)
            {
                devices.remove(i);
                for index in index_by_mac.values_mut() {
                    if *index > i { *index -= 1; }
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("[CHG] Device ") {
            if let Some((addr, property)) = rest.split_once(char::is_whitespace)
                && let Some(&i) = normalize_mac(addr).ok().and_then(|mac| index_by_mac.get(&mac))
                && let Some((key, value)) = property.trim().split_once(':')
            {
                let dev = &mut devices[i];
                match key {
                    "Connected" => if let Some(v) = parse_yes_no(value) { dev.connected = v; },
                    "Paired" => if let Some(v) = parse_yes_no(value) { dev.paired = v; },
                    "RSSI" => { dev.rssi = parse_rssi_value(value); }
                    _ => {}
                }
            }
            continue;
        }
        if let Some(after_new) = line.strip_prefix("[NEW]") {
            line = after_new.trim_start();
        }
        let Some(rest) = line.strip_prefix("Device ") else {
            continue;
        };
        let rest = rest.trim_start();
        let (mac_token, name_raw) = match rest.find(char::is_whitespace) {
            Some(pos) => (&rest[..pos], rest[pos..].trim()),
            None => (rest, ""),
        };
        let Ok(mac) = normalize_mac(mac_token) else {
            continue;
        };
        let clean_name: String = name_raw.chars().filter(|c| !c.is_control()).collect();
        let name_part = clean_name.trim();
        let name = if name_part.is_empty() {
            mac.clone()
        } else {
            name_part.to_owned()
        };

        if let Some(&existing_idx) = index_by_mac.get(&mac) {
            if !name_part.is_empty() && devices[existing_idx].name == mac {
                devices[existing_idx].name = name;
            }
            continue;
        }

        index_by_mac.insert(mac.clone(), devices.len());
        devices.push(BluetoothDeviceInfo {
            mac,
            name,
            kind: BluetoothDeviceKind::Generic,
            paired: false,
            connected: false,
            rssi: None,
            battery_pct: None,
        });
    }

    devices
}

/// Parses read-only output of `bluetoothctl info <MAC>`.
#[cfg(any(test, target_os = "linux"))]
pub fn parse_bluetoothctl_info(output: &str) -> Option<BluetoothDeviceInfo> {
    let cleaned = strip_ansi_escapes(output);
    let mut mac: Option<String> = None;
    let mut name: Option<String> = None;
    let mut alias: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut class = None;
    let mut appearance = None;
    let property_number = |raw: &str| -> Option<u32> {
        let number = raw.split_ascii_whitespace().next()?;
        if let Some(hex) = number.strip_prefix("0x").or_else(|| number.strip_prefix("0X")) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            number.parse().ok()
        }
    };
    let mut paired = false;
    let mut connected = false;
    let mut rssi: Option<i16> = None;
    let mut battery_pct: Option<u8> = None;

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if mac.is_none()
            && let Some(rest) = trimmed.strip_prefix("Device ")
        {
            if let Some(token) = rest.split_whitespace().next() {
                mac = normalize_mac(token).ok();
            }
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Name" if !val.is_empty() => name = Some(val.to_owned()),
            "Alias" if !val.is_empty() => alias = Some(val.to_owned()),
            "Icon" => icon = Some(val.to_owned()),
            "Class" => class = property_number(val),
            "Appearance" => appearance = property_number(val).and_then(|n| u16::try_from(n).ok()),
            "Paired" => {
                if let Some(b) = parse_yes_no(val) {
                    paired = b;
                }
            }
            "Connected" => {
                if let Some(b) = parse_yes_no(val) {
                    connected = b;
                }
            }
            "RSSI" => {
                if let Some(v) = parse_rssi_value(val) {
                    rssi = Some(v);
                }
            }
            "Battery Percentage" => {
                if let Some(v) = parse_battery_pct_value(val) {
                    battery_pct = Some(v);
                }
            }
            _ => {}
        }
    }

    let mac = mac?;
    let resolved_name = name.or(alias).unwrap_or_else(|| mac.clone());

    Some(BluetoothDeviceInfo {
        mac,
        name: resolved_name,
        kind: bluetooth_device_kind(icon.as_deref(), class, appearance),
        paired,
        connected,
        rssi,
        battery_pct,
    })
}

/// Parses read-only output of `bluetoothctl show` for `Powered`.
/// Leaves `soft_blocked` / `hard_blocked` as `false` until merged with `rfkill list`.
#[cfg(any(test, target_os = "linux"))]
pub fn parse_bluetoothctl_show(output: &str) -> Option<BluetoothAdapterState> {
    let cleaned = strip_ansi_escapes(output);
    let mut saw_controller = false;
    let mut state = BluetoothAdapterState::default();

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("Controller ") {
            saw_controller = true;
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        if key.trim() == "Powered"
            && let Some(b) = parse_yes_no(val)
        {
            state.powered = b;
        }
    }

    saw_controller.then_some(state)
}

#[cfg(any(test, target_os = "linux"))]
fn classify_rfkill_entry(name: &str, raw_type: &str) -> RfkillKind {
    let ty = raw_type.trim().to_ascii_lowercase();
    let nm = name.trim().to_ascii_lowercase();
    // An hci-looking name cannot override an explicit Wireless LAN type.
    if ty == "bluetooth" {
        RfkillKind::Bluetooth
    } else if ty == "wireless lan"
        || ty == "wlan"
        || ty == "wifi"
        || nm.starts_with("phy")
        || nm.starts_with("wlan")
        || nm.starts_with("ath")
    {
        RfkillKind::Wifi
    } else {
        RfkillKind::Other
    }
}

/// Parses read-only output of `rfkill list`, distinguishing Bluetooth (`hci0`) from
/// Wi-Fi (`phy0` / `Wireless LAN`).
#[cfg(any(test, target_os = "linux"))]
pub fn parse_rfkill_list(output: &str) -> Vec<RfkillEntry> {
    // An interrupted listing can end halfway through a card. Never silently
    // turn a missing, malformed or conflicting block flag into "not blocked".
    type Sample = (RfkillEntry, Option<bool>, Option<bool>, bool);
    fn finish(out: &mut Vec<RfkillEntry>, sample: Option<Sample>) {
        if let Some((mut entry, Some(soft), Some(hard), true)) = sample {
            entry.soft_blocked = soft;
            entry.hard_blocked = hard;
            out.push(entry);
        }
    }
    let mut entries: Vec<RfkillEntry> = Vec::new();
    let mut sample: Option<Sample> = None;
    let mut indices = HashMap::<u32, usize>::new();

    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Header line: "<index>: <name>: <type>"
        if !raw_line.starts_with(char::is_whitespace) {
            finish(&mut entries, sample.take());
            let mut parts = trimmed.splitn(3, ':');
            if let (Some(idx_s), Some(name_s), Some(type_s)) =
                (parts.next(), parts.next(), parts.next())
                && let Ok(index) = idx_s.trim().parse::<u32>()
            {
                let name = name_s.trim().to_owned();
                let raw_type = type_s.trim().to_owned();
                let kind = classify_rfkill_entry(&name, &raw_type);
                *indices.entry(index).or_default() += 1;
                sample = Some((RfkillEntry {
                    index, name, raw_type, kind, soft_blocked: false, hard_blocked: false,
                }, None, None, true));
            }
            continue;
        }

        if let Some((_, soft, hard, valid)) = sample.as_mut()
            && let Some((key, val)) = trimmed.split_once(':')
        {
            let field = match key.trim().to_ascii_lowercase().as_str() {
                "soft blocked" => soft,
                "hard blocked" => hard,
                _ => continue,
            };
            let next = parse_yes_no(val);
            if next.is_none() || (field.is_some() && *field != next) { *valid = false; }
            *field = next;
        }
    }
    finish(&mut entries, sample);
    entries.retain(|entry| indices.get(&entry.index) == Some(&1));
    entries
}

/// Only the positively identified onboard rfkill0/hci0 can authorize a write.
/// Missing, duplicate, contradictory or other-controller rows are not substitutes.
pub fn find_bluetooth_rfkill(entries: &[RfkillEntry]) -> Option<&RfkillEntry> {
    let mut rows = entries.iter().filter(|e| e.index == 0 || e.name == DEFAULT_ADAPTER);
    let e = rows.next()?;
    (rows.next().is_none() && e.index == 0 && e.name == DEFAULT_ADAPTER
        && e.kind == RfkillKind::Bluetooth && e.raw_type.eq_ignore_ascii_case("bluetooth")).then_some(e)
}

/// Merges Bluetooth-only rfkill state into [`BluetoothAdapterState`], strictly
/// ignoring Wi-Fi (`phy0`) and other radio entries.
#[cfg(any(test, target_os = "linux"))]
pub fn apply_bluetooth_rfkill(state: &mut BluetoothAdapterState, entries: &[RfkillEntry]) {
    if let Some(bt) = find_bluetooth_rfkill(entries) {
        state.soft_blocked = bt.soft_blocked;
        state.hard_blocked = bt.hard_blocked;
        if state.is_blocked() {
            state.powered = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Safe ArgvCommand builders & SSH-Safe Radio Guard
// ---------------------------------------------------------------------------

/// Verifies that an [`ArgvCommand`] obeys the SSH-safe Bluetooth radio guard:
/// - Only allowlisted non-shell binaries (`bluetoothctl`, `rfkill`).
/// - `rfkill` commands may ONLY target the numeric onboard index 0 explicitly
///   classified as [`RfkillKind::Bluetooth`] in `rfkill_entries` — NEVER `"all"`,
///   `"wifi"`, `"wlan"`, `phy0`, or an unknown index.
/// - `bluetoothctl` commands must not contain control characters and any device-targeted
///   verb must carry a strictly validated MAC address.
pub fn validate_safe_radio_command(
    cmd: &ArgvCommand,
    rfkill_entries: &[RfkillEntry],
) -> Result<(), BluezError> {
    if cmd.args.iter().any(|a| a.chars().any(char::is_control)) {
        return Err(BluezError::UnsafeRadioCommand(
            "control characters are forbidden in argv".into(),
        ));
    }

    match cmd.program.as_str() {
        "rfkill" => {
            if cmd.args.len() == 1 && cmd.args[0] == "list" {
                return Ok(());
            }
            if cmd.args.len() != 2 {
                return Err(BluezError::UnsafeRadioCommand(format!(
                    "unexpected rfkill argument count: {:?}",
                    cmd.args
                )));
            }
            let action = cmd.args[0].as_str();
            if action != "block" && action != "unblock" {
                return Err(BluezError::UnsafeRadioCommand(format!(
                    "unsupported rfkill action: {action:?}"
                )));
            }
            let target = cmd.args[1].as_str();
            if target == "0" && let Some(entry) = find_bluetooth_rfkill(rfkill_entries) {
                if action == "unblock" && entry.hard_blocked { return Err(BluezError::HardBlocked); }
                return Ok(());
            }
            Err(BluezError::UnsafeRfkillTarget(target.to_owned()))
        }
        "bluetoothctl" => {
            let Some(verb) = cmd.args.first().map(String::as_str) else {
                return Err(BluezError::UnsafeRadioCommand("empty bluetoothctl argv".into()));
            };
            match verb {
                "pair" | "connect" | "disconnect" | "remove" | "info" | "trust" | "untrust" => {
                    if cmd.args.len() != 2 || !is_valid_mac(&cmd.args[1]) {
                        return Err(BluezError::UnsafeRadioCommand(format!(
                            "bluetoothctl {verb} requires a single valid MAC address"
                        )));
                    }
                    Ok(())
                }
                "power" | "scan" => {
                    if cmd.args.len() != 2
                        || (cmd.args[1] != "on" && cmd.args[1] != "off")
                    {
                        return Err(BluezError::UnsafeRadioCommand(format!(
                            "bluetoothctl {verb} requires 'on' or 'off'"
                        )));
                    }
                    Ok(())
                }
                "devices" => {
                    if cmd.args.len() == 1
                        || (cmd.args.len() == 2
                            && matches!(
                                cmd.args[1].as_str(),
                                "Paired" | "Bonded" | "Trusted" | "Connected"
                            ))
                    {
                        Ok(())
                    } else {
                        Err(BluezError::UnsafeRadioCommand(format!(
                            "disallowed bluetoothctl devices arguments: {:?}",
                            cmd.args
                        )))
                    }
                }
                "show" => {
                    if cmd.args.len() == 1 || (cmd.args.len() == 2 && is_valid_mac(&cmd.args[1])) {
                        Ok(())
                    } else {
                        Err(BluezError::UnsafeRadioCommand(format!(
                            "disallowed bluetoothctl show arguments: {:?}",
                            cmd.args
                        )))
                    }
                }
                other => Err(BluezError::UnsafeRadioCommand(format!(
                    "disallowed bluetoothctl subcommand: {other:?}"
                ))),
            }
        }
        other => Err(BluezError::UnsafeRadioCommand(format!(
            "disallowed program {other:?} (only 'bluetoothctl' and 'rfkill' are permitted)"
        ))),
    }
}

/// Builds a safe `bluetoothctl connect <MAC>` command.
pub fn build_connect_cmd(mac: &str) -> Result<ArgvCommand, BluezError> {
    let mac = normalize_mac(mac)?;
    Ok(ArgvCommand::new("bluetoothctl", ["connect", mac.as_str()]))
}

/// Builds a safe `bluetoothctl disconnect <MAC>` command.
pub fn build_disconnect_cmd(mac: &str) -> Result<ArgvCommand, BluezError> {
    let mac = normalize_mac(mac)?;
    Ok(ArgvCommand::new("bluetoothctl", ["disconnect", mac.as_str()]))
}

/// Builds a safe `bluetoothctl remove <MAC>` (forget device) command.
pub fn build_remove_forget_cmd(mac: &str) -> Result<ArgvCommand, BluezError> {
    let mac = normalize_mac(mac)?;
    Ok(ArgvCommand::new("bluetoothctl", ["remove", mac.as_str()]))
}

/// Builds a safe `bluetoothctl scan on|off` command (strictly Bluetooth-only).
#[cfg(any(test, target_os = "linux"))]
pub fn build_scan_cmd(enable: bool) -> ArgvCommand {
    ArgvCommand::new("bluetoothctl", ["scan", if enable { "on" } else { "off" }])
}

/// Builds the ordered `pair` + `connect` argv sequence for a strictly
/// validated Bluetooth MAC address. Never touches Wi-Fi or rfkill.
pub fn build_pair_and_connect_cmds(mac: &str) -> Result<Vec<ArgvCommand>, BluezError> {
    let mac = normalize_mac(mac)?;
    let cmds = vec![
        ArgvCommand::new("bluetoothctl", ["pair", mac.as_str()]),
        ArgvCommand::new("bluetoothctl", ["connect", mac.as_str()]),
    ];
    for cmd in &cmds {
        validate_safe_radio_command(cmd, &[])?;
    }
    Ok(cmds)
}

/// A request belongs to exactly one locally initiated pairing session.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BtPairPromptKind {
    RequestPasskey,
    RequestPinCode,
    ConfirmPasskey(u32),
    AuthorizeJustWorks,
    DisplayPasskey { passkey: u32, entered: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BtPasskeyPrompt {
    pub id: u64,
    pub mac: String,
    pub device_name: String,
    pub kind: BtPairPromptKind,
    pub requested_at: Instant,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum BtPairDecision { Confirm, Reject, Cancel, SubmitPasskey(u32), SubmitPin(String) }

// Never print authentication material through receipts, Debug assertions, or tracing.
impl fmt::Debug for BtPairPromptKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::RequestPasskey => "RequestPasskey", Self::RequestPinCode => "RequestPinCode",
            Self::ConfirmPasskey(_) => "ConfirmPasskey(redacted)", Self::AuthorizeJustWorks => "AuthorizeJustWorks",
            Self::DisplayPasskey { .. } => "DisplayPasskey(redacted)",
        })
    }
}
impl fmt::Debug for BtPairDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Confirm => "Confirm", Self::Reject => "Reject", Self::Cancel => "Cancel",
            Self::SubmitPasskey(_) => "SubmitPasskey(redacted)", Self::SubmitPin(_) => "SubmitPin(redacted)",
        })
    }
}

impl BtPairPromptKind {
    pub(crate) fn input(self) -> bool { matches!(self, Self::RequestPasskey | Self::RequestPinCode) }

    pub(crate) fn permits_draft(self, text: &str) -> bool {
        match self {
            Self::RequestPasskey => text.len() <= 6 && text.bytes().all(|b| b.is_ascii_digit()),
            Self::RequestPinCode => text.len() <= 16 && text.bytes().all(|b| (b' '..=b'~').contains(&b)),
            _ => false,
        }
    }

    pub(crate) fn accepts_text(self, text: &str) -> bool {
        self.permits_draft(text) && !text.is_empty() && (self != Self::RequestPasskey || text.len() == 6)
    }

    pub(crate) fn submit(self, text: String) -> Option<BtPairDecision> {
        if !self.accepts_text(&text) { return None; }
        match self {
            Self::RequestPasskey => text.parse().ok().map(BtPairDecision::SubmitPasskey),
            Self::RequestPinCode => Some(BtPairDecision::SubmitPin(text)),
            _ => None,
        }
    }

    fn accepts(self, decision: &BtPairDecision) -> bool {
        use BtPairDecision::*;
        match decision {
            Reject | Cancel => true,
            Confirm => matches!(self, Self::ConfirmPasskey(_) | Self::AuthorizeJustWorks),
            SubmitPasskey(key) => self == Self::RequestPasskey && *key <= 999_999,
            SubmitPin(pin) => self == Self::RequestPinCode && self.accepts_text(pin),
        }
    }
}

#[derive(Default)]
pub(crate) struct PairEntry {
    pub(crate) text: String,
    pub(crate) editing: bool,
}

pub(crate) fn format_passkey_six_digits(key: u32) -> String {
    format!("{:03} {:03}", key / 1000, key % 1000)
}

type PairAnswer = tokio::sync::oneshot::Sender<BtPairDecision>;
#[cfg(any(target_os = "linux", test))]
type PairResponse = tokio::sync::oneshot::Receiver<BtPairDecision>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PairPhase { Ready, Decision, Keyboard, Finished }

struct PairState {
    active: bool,
    saw_connection: bool,
    target_retired: bool,
    terminal: Option<BtNativeFailure>,
    // Sticky even if the user cancels before the worker subscribes. Every
    // terminal transition is published while holding the same PairState lock.
    terminal_wake: tokio::sync::watch::Sender<bool>,
    visible_at: Instant,
    phase: PairPhase,
    entry: Option<PairEntry>,
    // Track the exact DisplayPasskey prompt ID so a user Cancel racing with
    // daemon dismissal or Pair completion still cancels this session.
    keyboard_prompt_id: Option<u64>,
    // DisplayPasskey is a notification, never a request the UI can approve.
    pending: Option<(BtPasskeyPrompt, Option<PairAnswer>)>,
}

impl PairState {
    #[cfg(any(test, target_os = "linux"))]
    fn record_connection(&mut self, connected: Option<bool>) {
        match connected {
            Some(true) => self.saw_connection = true,
            Some(false) if !self.saw_connection => {}
            Some(false) => self.cancel_with(BtNativeFailure::TargetChanged),
            None => {
                self.target_retired = true;
                self.cancel_with(BtNativeFailure::TargetChanged);
            }
        }
    }

    fn cancel_with(&mut self, reason: BtNativeFailure) {
        self.terminal.get_or_insert(reason);
        self.active = false;
        self.entry = None;
        self.keyboard_prompt_id = None;
        if let Some((_, Some(tx))) = self.pending.take() { let _ = tx.send(BtPairDecision::Cancel); }
        self.terminal_wake.send_replace(true);
    }
}

pub(crate) struct BtPairSession {
    pub mac: String,
    device_name: String,
    state: std::sync::Mutex<PairState>,
    // Keep the original signal subscription alive between Pair and Connect.
    // It uses a different sender from the private pairing agent.
    #[cfg(target_os = "linux")]
    scope_for_connect: std::sync::Mutex<Option<(BtDeviceWitness, native::DeviceScopeMonitor)>>,
}

const PAIR_PROMPT_TIMEOUT: Duration = Duration::from_secs(30);
const PAIR_VIEW_LEASE: Duration = Duration::from_secs(2);
impl BtPairSession {
    pub(crate) fn new(mac: String, device_name: String) -> Arc<Self> {
        let mac = normalize_mac(&mac).unwrap_or(mac);
        let clean_name: String = device_name.chars().filter(|c| !c.is_control()).collect();
        let trimmed = clean_name.trim();
        let device_name = if trimmed.is_empty() { mac.clone() } else { trimmed.to_owned() };
        Arc::new(Self {
            mac, device_name,
            state: std::sync::Mutex::new(PairState {
                active: true, saw_connection: false, target_retired: false, terminal: None,
                terminal_wake: tokio::sync::watch::channel(false).0,
                visible_at: Instant::now(), phase: PairPhase::Ready, entry: None,
                keyboard_prompt_id: None, pending: None,
            }),
            #[cfg(target_os = "linux")]
            scope_for_connect: std::sync::Mutex::new(None),
        })
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, PairState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn expire(state: &mut PairState, now: Instant) {
        let view_lost = now.saturating_duration_since(state.visible_at) >= PAIR_VIEW_LEASE;
        let exceeded = state.pending.as_ref().is_some_and(|(p, _)|
            now.saturating_duration_since(p.requested_at) >= PAIR_PROMPT_TIMEOUT);
        let closed = state.pending.as_ref().is_some_and(|(_, tx)| tx.as_ref().is_some_and(|tx| tx.is_closed()));
        if exceeded { state.cancel_with(BtNativeFailure::PromptExpired); }
        else if view_lost { state.cancel_with(BtNativeFailure::TargetChanged); }
        else if closed { state.cancel_with(BtNativeFailure::Failed); }
    }

    pub(crate) fn active(&self) -> bool {
        let mut s = self.locked();
        Self::expire(&mut s, Instant::now());
        s.active
    }

    /// Only the owning Settings pane renews this lease. An abandoned UI fails closed.
    pub(crate) fn visible_prompt(&self) -> Option<BtPasskeyPrompt> {
        let now = Instant::now();
        let mut s = self.locked();
        Self::expire(&mut s, now);
        if !s.active { return None; }
        s.visible_at = now;
        s.pending.as_ref().map(|(p, _)| p.clone())
    }

    #[cfg(any(target_os = "linux", test))]
    fn prompt(&self, kind: BtPairPromptKind, now: Instant) -> BtPasskeyPrompt {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        BtPasskeyPrompt { id: NEXT.fetch_add(1, AtomicOrdering::Relaxed), mac: self.mac.clone(),
            device_name: self.device_name.clone(), kind, requested_at: now }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn request(&self, kind: BtPairPromptKind) -> Option<PairResponse> {
        use BtPairPromptKind::{AuthorizeJustWorks, ConfirmPasskey, RequestPasskey, RequestPinCode};
        if !matches!(kind, RequestPasskey | RequestPinCode | AuthorizeJustWorks | ConfirmPasskey(0..=999_999)) { return None; }
        let now = Instant::now();
        let mut s = self.locked();
        Self::expire(&mut s, now);
        if !s.active || s.phase != PairPhase::Ready { return None; }
        let (tx, rx) = tokio::sync::oneshot::channel();
        s.phase = PairPhase::Decision;
        s.entry = kind.input().then(PairEntry::default);
        s.pending = Some((self.prompt(kind, now), Some(tx)));
        Some(rx)
    }

    #[cfg(any(target_os = "linux", test))]
    fn display(&self, passkey: u32, entered: u16) -> bool {
        use BtPairPromptKind::DisplayPasskey;
        if passkey > 999_999 || entered > 6 { return false; }
        let now = Instant::now();
        let mut s = self.locked();
        Self::expire(&mut s, now);
        if !s.active { return false; }
        let kind = DisplayPasskey { passkey, entered };
        if let Some((prompt, None)) = &mut s.pending {
            if matches!(prompt.kind, DisplayPasskey { passkey: key, .. } if key == passkey) {
                // Backspace/clear can decrease the count. Keep the original id and deadline.
                prompt.kind = kind;
                return true;
            }
        }
        if s.phase != PairPhase::Ready { return false; }
        let prompt = self.prompt(kind, now);
        s.phase = PairPhase::Keyboard;
        s.keyboard_prompt_id = Some(prompt.id);
        s.pending = Some((prompt, None));
        true
    }

    // The UI borrows the draft for one frame; a cancel/timeout during painting
    // invalidates its ID and discards the returned draft instead of reviving it.
    pub(crate) fn take_entry(&self, id: u64) -> Option<PairEntry> {
        let mut s = self.locked();
        Self::expire(&mut s, Instant::now());
        if !s.active || !s.pending.as_ref().is_some_and(|(p, _)| p.id == id && p.kind.input()) { return None; }
        s.entry.take()
    }

    pub(crate) fn return_entry(&self, id: u64, entry: PairEntry) -> bool {
        let mut s = self.locked();
        Self::expire(&mut s, Instant::now());
        if !s.active || s.entry.is_some() || !s.pending.as_ref().is_some_and(|(p, _)| p.id == id && p.kind.input()) { return false; }
        s.entry = Some(entry);
        true
    }

    pub(crate) fn answer(&self, id: u64, choice: BtPairDecision) -> bool {
        self.answer_with_reason(id, choice, None)
    }

    // Existing Cancel/Back sends BlueZ the same negative reply as before;
    // the owning UI knows it was a cancellation, not a remote rejection.
    pub(crate) fn answer_cancelled(&self, id: u64) -> bool {
        self.answer_with_reason(id, BtPairDecision::Reject, Some(BtNativeFailure::Cancelled))
    }
    pub(crate) fn answer_unavailable(&self, id: u64) -> bool {
        self.answer_with_reason(id, BtPairDecision::Reject, Some(BtNativeFailure::TargetChanged))
    }
    fn answer_with_reason(&self, id: u64, choice: BtPairDecision, reason: Option<BtNativeFailure>) -> bool {
        let mut s = self.locked();
        Self::expire(&mut s, Instant::now());
        if !s.active { return false; }
        if s.pending.is_none() {
            // If BlueZ dismissed a DisplayPasskey (or finished Pair) right as
            // the user pressed Cancel/Back on that exact prompt, honor cancel.
            if s.keyboard_prompt_id == Some(id)
                && matches!(choice, BtPairDecision::Reject | BtPairDecision::Cancel)
            {
                let terminal = reason.unwrap_or(if matches!(choice, BtPairDecision::Reject) {
                    BtNativeFailure::Rejected
                } else {
                    BtNativeFailure::Cancelled
                });
                s.cancel_with(terminal);
                return true;
            }
            return false;
        }
        if !s.pending.as_ref().is_some_and(|(p, tx)|
            p.id == id && p.kind.accepts(&choice) && (tx.is_some() || matches!(choice, BtPairDecision::Reject | BtPairDecision::Cancel))) { return false; }
        let (_, tx) = s.pending.take().expect("checked above under lock");
        s.entry = None;
        if matches!(choice, BtPairDecision::Reject | BtPairDecision::Cancel) {
            s.cancel_with(reason.unwrap_or(if matches!(choice, BtPairDecision::Reject) {
                BtNativeFailure::Rejected
            } else { BtNativeFailure::Cancelled }));
        }
        if tx.is_some_and(|tx| tx.send(choice).is_err()) { s.cancel_with(BtNativeFailure::Failed); return false; }
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn daemon_cancel(&self) {
        let mut s = self.locked();
        // Agent1.Cancel also means "stop displaying this keyboard passkey".
        // It is not a success receipt; Device1.Pair and Paired remain authoritative.
        Self::expire(&mut s, Instant::now());
        match s.phase {
            PairPhase::Keyboard => s.pending = None,
            PairPhase::Finished => (),
            _ => s.cancel_with(BtNativeFailure::Cancelled),
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn finish_pair(&self) -> bool {
        let mut s = self.locked();
        Self::expire(&mut s, Instant::now());
        if !s.active || matches!(&s.pending, Some((_, Some(_)))) { return false; }
        s.phase = PairPhase::Finished;
        s.pending = None;
        true
    }

    // Pair starts from an ordinarily disconnected device. A witnessed falling
    // edge (or loss of this specific BlueZ object) invalidates its UI and waiter.
    #[cfg(test)]
    fn observe_connection(&self, connected: Option<bool>) {
        self.locked().record_connection(connected);
    }

    // Once Pair has replied there is no outstanding Pair to cancel. The
    // final Paired read (including its settling delay) still holds BT_JOB;
    // Back must drop that wait without issuing another device operation.
    #[cfg(any(test, target_os = "linux"))]
    async fn confirm_paired<O, F>(&self, expected: &BtDeviceWitness, observe: O)
        -> Result<BtDeviceWitness, BtNativeFailure>
    where
        O: FnMut() -> F,
        F: std::future::Future<Output = Result<BtDeviceWitness, BtNativeFailure>>,
    {
        while_live_pair(Some(self),
            confirm_bound_device_state(expected, BtDeviceReadback::Pair, observe)).await
    }

    // A remote reply is not permission to revive a timed-out or cancelled
    // session. Also carry the observed Connected falling edge across stages.
    #[cfg(any(test, target_os = "linux"))]
    fn accept_live_sample(&self, connected: Option<bool>, now: Instant) -> Result<(), BtNativeFailure> {
        let mut s = self.locked();
        Self::expire(&mut s, now);
        if s.active && connected.is_some() {
            s.record_connection(connected);
        }
        if s.active { Ok(()) } else { Err(s.terminal.unwrap_or(BtNativeFailure::Cancelled)) }
    }

    /// Terminal focus information only. An identical new Device1 path does
    /// not restore the target of this session.
    pub(crate) fn target_retired(&self) -> bool {
        self.locked().target_retired
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn retire_target(&self) { self.retire_target_with(BtNativeFailure::TargetChanged); }

    #[cfg(any(target_os = "linux", test))]
    fn retire_target_with(&self, reason: BtNativeFailure) {
        let mut s = self.locked();
        s.target_retired = true;
        s.cancel_with(reason);
    }

    #[cfg(any(target_os = "linux", test))]
    fn record_native_error(&self, reason: BtNativeFailure) -> BtNativeFailure {
        let mut s = self.locked();
        if matches!(
            reason,
            BtNativeFailure::TargetChanged
                | BtNativeFailure::DaemonNotRunning
                | BtNativeFailure::ControllerMissing
        ) {
            s.target_retired = true;
        }
        s.cancel_with(reason);
        s.terminal.unwrap_or(reason)
    }

    pub(crate) fn failure(&self) -> Option<BtNativeFailure> {
        let mut state = self.locked();
        Self::expire(&mut state, Instant::now());
        state.terminal
    }
    fn fail_with(&self, reason: BtNativeFailure) { self.locked().cancel_with(reason); }
    pub(crate) fn cancel(&self) { self.fail_with(BtNativeFailure::Cancelled); }

    #[cfg(any(test, target_os = "linux"))]
    async fn wait_terminal(&self) -> BtNativeFailure {
        let mut wake = self.locked().terminal_wake.subscribe();
        loop {
            let deadline = {
                let mut state = self.locked();
                Self::expire(&mut state, Instant::now());
                if !state.active {
                    return state.terminal.unwrap_or(BtNativeFailure::Cancelled);
                }
                // UI renewal can move this deadline; recheck under the lock
                // at the old deadline. Never renew it from the worker.
                let mut deadline = state.visible_at + PAIR_VIEW_LEASE;
                if let Some((prompt, _)) = &state.pending {
                    deadline = deadline.min(prompt.requested_at + PAIR_PROMPT_TIMEOUT);
                }
                deadline
            };
            tokio::select! {
                biased;
                _ = wake.changed() => {},
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {},
            }
        }
    }
}

// The operation may be an outstanding Pair or Connect RPC or its exact readback.
// Cancel drops that wait immediately; it is not authority to send Disconnect.
#[cfg(any(test, target_os = "linux"))]
async fn while_live_pair<T>(pair: Option<&BtPairSession>,
    operation: impl std::future::Future<Output = Result<T, BtNativeFailure>>) -> Result<T, BtNativeFailure> {
    let Some(session) = pair else { return operation.await; };
    tokio::select! {
        biased;
        reason = session.wait_terminal() => Err(reason),
        result = operation => {
            session.accept_live_sample(None, Instant::now())?;
            result
        }
    }
}

// Pair waits for its own terminal publication even while the Connected read or
// polling interval is pending. The outer device-scope monitor remains independent.
#[cfg(any(test, target_os = "linux"))]
async fn wait_pair_outcome<F, R>(
    session: &BtPairSession,
    pair: impl std::future::Future<Output = Result<(), BtNativeFailure>>,
    mut read_connected: F,
) -> Result<(), BtNativeFailure>
where
    F: FnMut() -> R,
    R: std::future::Future<Output = Result<bool, BtNativeFailure>>,
{
    while_live_pair(Some(session), async {
        let poll_connection = async {
            loop {
                session.accept_live_sample(None, Instant::now())?;
                let read = tokio::time::timeout(Duration::from_secs(1), read_connected())
                    .await.unwrap_or(Err(BtNativeFailure::TimedOut));
                session.accept_live_sample(None, Instant::now())?;
                let connected = read.map_err(|reason| session.record_native_error(reason))?;
                session.accept_live_sample(Some(connected), Instant::now())?;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        };
        tokio::select! {
            biased;
            result = pair => result,
            result = poll_connection => result,
            _ = tokio::time::sleep(Duration::from_secs(35)) => Err(BtNativeFailure::TimedOut),
        }
    }).await
}

// A terminal session cannot use require_live_action_target. Recheck the exact
// object without granting write authority on error or retiring it on a transient
// read failure. A real lifecycle loss still retires the parked focus.
#[cfg(any(test, target_os = "linux"))]
async fn claim_pair_cancel(
    dispatch: &mut PairDispatch,
    expected: &BtDeviceWitness,
    session: &BtPairSession,
    read_target: impl std::future::Future<Output = Result<BtDeviceWitness, BtNativeFailure>>,
) -> bool {
    if !dispatch.outstanding || session.target_retired() { return false; }
    let current = tokio::time::timeout(Duration::from_secs(1), read_target)
        .await.unwrap_or(Err(BtNativeFailure::TimedOut))
        .map_err(|reason| session.record_native_error(reason)).ok();
    let claimed = dispatch.claim_cancel(expected, current.as_ref());
    claimed && !session.target_retired()
}

/// Cancellation belongs to this outstanding Pair, not just to its Device1 path.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct PairDispatch {
    outstanding: bool,
}

#[cfg(any(target_os = "linux", test))]
impl PairDispatch {
    fn begin(&mut self) {
        self.outstanding = true;
    }

    fn reply(&mut self) {
        self.outstanding = false;
    }

    fn claim_cancel(
        &mut self,
        expected: &BtDeviceWitness,
        current: Option<&BtDeviceWitness>,
    ) -> bool {
        std::mem::take(&mut self.outstanding)
            && current.is_some_and(|now| !now.paired && expected.same_object(now))
    }
}

/// Fixed when the dedicated, non-default agent is registered for a selected device.
#[cfg(any(target_os = "linux", test))]
struct PairBinding { owner: String, device: String }

#[cfg(any(target_os = "linux", test))]
impl PairBinding {
    fn is_owner(&self, sender: Option<&str>) -> bool { sender == Some(self.owner.as_str()) }

    fn selected(&self, sender: Option<&str>, device: &str) -> bool {
        self.is_owner(sender) && device == self.device.as_str()
    }

    fn matches_session(&self, session: &BtPairSession) -> bool {
        is_valid_mac(&session.mac)
            && self.device == format!("/org/bluez/{}/dev_{}", DEFAULT_ADAPTER, session.mac.replace(':', "_"))
    }

    fn request(&self, sender: Option<&str>, device: &str, session: &BtPairSession, kind: BtPairPromptKind) -> Option<PairResponse> {
        if !self.selected(sender, device) || !self.matches_session(session) { return None; }
        session.request(kind)
    }

    fn display(&self, sender: Option<&str>, device: &str, session: &BtPairSession, passkey: u32, entered: u16) -> bool {
        self.selected(sender, device) && self.matches_session(session) && session.display(passkey, entered)
    }

    fn cancel(&self, sender: Option<&str>, session: &BtPairSession) -> bool {
        if !self.is_owner(sender) || !self.matches_session(session) { return false; }
        session.daemon_cancel();
        true
    }

    fn release(&self, sender: Option<&str>, unregistering: bool, session: &BtPairSession) -> bool {
        if !self.is_owner(sender) || !self.matches_session(session) { return false; }
        if !unregistering {
            session.cancel();
        }
        true
    }
}

/// Native Bluetooth discovery starts only after the dedicated BlueZ call succeeds.
const SCAN_START_LIMIT: Duration = Duration::from_secs(6);
const SCAN_STOP_LIMIT: Duration = Duration::from_secs(3);
const SCAN_TOTAL_LIMIT: Duration = Duration::from_secs(SCAN_TIMEOUT_SECS + 6 + 3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiscoveryOutcome {
    Ended,
    Cancelled,
    Blocked,
    Unavailable,
    StartRejected,
    StartTimedOut,
    AdapterChanged,
    StopUnconfirmed,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiscoveryStatus {
    Starting,
    Started { at: Instant, deadline: Instant },
    Stopping,
    Terminal(DiscoveryOutcome),
}

// Controller evidence is independent of Device1 rows: a verified, empty
// inventory is valid; missing owner/address or ambiguous rfkill is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScanController {
    owner: String,
    path: String,
    address: String,
}

#[cfg(test)]
pub(crate) fn offline_scan_controller(owner: &str, address: &str) -> Option<ScanController> {
    BtForgetObservation { owner: owner.into(), adapter: DEFAULT_ADAPTER.into(),
        adapter_address: Some(address.into()), powered: true, complete: true, target_path_present: false,
        witnesses: Vec::new() }.scan_controller()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScanOrigin {
    controller: ScanController,
    radio: RfkillEntry,
}

impl ScanOrigin {
    pub(crate) fn from_inventory(controller: Option<&ScanController>, rows: &[RfkillEntry]) -> Option<Self> {
        let radio = find_bluetooth_rfkill(rows)?;
        if radio.soft_blocked || radio.hard_blocked { return None; }
        let controller = controller?;
        if controller.path != format!("/org/bluez/{}", radio.name) { return None; }
        Some(Self { controller: controller.clone(), radio: radio.clone() })
    }

    fn bind_worker(&self, rows: &[RfkillEntry], request: &BluetoothDiscovery, binding: DiscoveryBinding)
        -> Result<(), DiscoveryOutcome> {
        let Some(radio) = find_bluetooth_rfkill(rows) else { return Err(DiscoveryOutcome::AdapterChanged); };
        if radio.index != self.radio.index || radio.name != self.radio.name || radio.kind != self.radio.kind
            || self.controller.owner != binding.owner || self.controller.path != binding.adapter
            || self.controller.address != binding.adapter_address {
            return Err(DiscoveryOutcome::AdapterChanged);
        }
        if radio.soft_blocked || radio.hard_blocked { return Err(DiscoveryOutcome::Blocked); }
        request.bind(binding).then_some(()).ok_or(DiscoveryOutcome::Cancelled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiscoveryBinding {
    generation: u64,
    adapter: String,
    adapter_address: String,
    owner: String,
    connection: String,
}

impl DiscoveryBinding {
    fn adapter_removed(&self, path: &str, adapter_interface: bool) -> bool {
        path == self.adapter && adapter_interface
    }

    fn owner_replaced(&self, service: &str, current: &str) -> bool {
        service == "org.bluez" && current != self.owner
    }
}

#[derive(Debug)]
struct DiscoveryState {
    status: DiscoveryStatus,
    binding: Option<DiscoveryBinding>,
    owns_discovery: bool,
    stop_sent: bool,
}

#[derive(Debug)]
pub(crate) struct BluetoothDiscovery {
    generation: u64,
    requested_at: Instant,
    duration: Duration,
    state: std::sync::Mutex<DiscoveryState>,
    wake_stop: tokio::sync::Notify,
}

impl BluetoothDiscovery {
    fn locked(&self) -> std::sync::MutexGuard<'_, DiscoveryState> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub(crate) fn startup_deadline(&self) -> Instant {
        self.requested_at + SCAN_START_LIMIT
    }

    fn total_deadline(&self) -> Instant {
        self.requested_at + SCAN_TOTAL_LIMIT
    }

    fn bind(&self, binding: DiscoveryBinding) -> bool {
        let mut state = self.locked();
        if binding.generation != self.generation
            || binding.adapter != "/org/bluez/hci0"
            || normalize_mac(&binding.adapter_address).ok().as_deref() != Some(binding.adapter_address.as_str())
            || binding.owner.is_empty()
            || binding.connection.is_empty()
            || state.status != DiscoveryStatus::Starting
            || state.binding.is_some()
        {
            return false;
        }
        state.binding = Some(binding);
        true
    }

    fn can_start(&self, binding: &DiscoveryBinding) -> bool {
        let state = self.locked();
        state.status == DiscoveryStatus::Starting && state.binding.as_ref() == Some(binding)
    }

    // Called only after this connection's successful StartDiscovery reply.
    // Even a success arriving during cancellation owns a session to clean up.
    fn accept_started(&self, binding: &DiscoveryBinding, at: Instant) -> Option<Instant> {
        let mut state = self.locked();
        if state.binding.as_ref() != Some(binding) || state.owns_discovery
            || matches!(state.status, DiscoveryStatus::Terminal(_))
        {
            return None;
        }
        state.owns_discovery = true;
        if state.status != DiscoveryStatus::Starting
            || at < self.requested_at || at >= self.startup_deadline()
        {
            return None;
        }
        let deadline = at + self.duration;
        state.status = DiscoveryStatus::Started { at, deadline };
        Some(deadline)
    }

    // No Stop on a foreign connection, a rejection, or a second attempt.
    fn claim_stop(&self, binding: &DiscoveryBinding) -> bool {
        let mut state = self.locked();
        if state.binding.as_ref() != Some(binding) || !state.owns_discovery || state.stop_sent
            || matches!(state.status, DiscoveryStatus::Terminal(_))
        {
            return false;
        }
        state.stop_sent = true;
        state.status = DiscoveryStatus::Stopping;
        true
    }

    pub(crate) fn was_stopped(&self) -> bool {
        self.locked().status == DiscoveryStatus::Stopping
    }

    fn stop(&self) {
        let mut state = self.locked();
        if !matches!(state.status, DiscoveryStatus::Stopping | DiscoveryStatus::Terminal(_)) {
            state.status = DiscoveryStatus::Stopping;
            // Unlike notify_waiters, the permit survives a cancel arriving
            // before the worker has started awaiting its stop signal.
            self.wake_stop.notify_one();
        }
    }

    pub(crate) fn finish(&self, outcome: DiscoveryOutcome) {
        let mut state = self.locked();
        if matches!(state.status, DiscoveryStatus::Terminal(_)) {
            return;
        }
        let outcome = if state.status == DiscoveryStatus::Stopping && !state.owns_discovery {
            DiscoveryOutcome::Cancelled
        } else {
            outcome
        };
        state.status = DiscoveryStatus::Terminal(outcome);
    }

    fn status_at(&self, now: Instant) -> DiscoveryStatus {
        match self.locked().status {
            terminal @ DiscoveryStatus::Terminal(_) => terminal,
            _ if now >= self.total_deadline() => {
                DiscoveryStatus::Terminal(DiscoveryOutcome::TimedOut)
            }
            DiscoveryStatus::Started { deadline, .. } if now >= deadline => DiscoveryStatus::Stopping,
            state => state,
        }
    }
}

/// Per-page handle. The worker owns only its own request and dedicated bus
/// connection; dropping this handle cancels it without publishing to a later page.
#[derive(Debug)]
pub struct BluetoothScanSession(Arc<BluetoothDiscovery>);

impl BluetoothScanSession {
    fn new(duration: Duration) -> Self {
        Self::at(duration, Instant::now())
    }

    fn at(duration: Duration, requested_at: Instant) -> Self {
        static NEXT_GENERATION: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        Self(Arc::new(BluetoothDiscovery {
            generation: NEXT_GENERATION.fetch_add(1, AtomicOrdering::Relaxed),
            requested_at,
            duration: duration.clamp(Duration::from_secs(1), Duration::from_secs(SCAN_TIMEOUT_SECS)),
            state: std::sync::Mutex::new(DiscoveryState {
                status: DiscoveryStatus::Starting,
                binding: None,
                owns_discovery: false,
                stop_sent: false,
            }),
            wake_stop: tokio::sync::Notify::new(),
        }))
    }

    pub fn new_default() -> Self {
        Self::new(Duration::from_secs(SCAN_TIMEOUT_SECS))
    }

    pub(crate) fn worker(&self) -> Arc<BluetoothDiscovery> {
        Arc::clone(&self.0)
    }

    pub(crate) fn status_at(&self, now: Instant) -> DiscoveryStatus {
        self.0.status_at(now)
    }

    pub fn stop(&self) {
        self.0.stop();
    }
}

impl Drop for BluetoothScanSession {
    fn drop(&mut self) { self.stop(); }
}

/// Run the bounded worker sequence against one bound transport. The fake bus
/// uses the same Start/Stop gating and never needs a real system connection.
#[cfg(any(test, target_os = "linux"))]
async fn drive_discovery(
    request: &BluetoothDiscovery,
    binding: &DiscoveryBinding,
    start: impl std::future::Future<Output = bool> + Send,
    stop: impl std::future::Future<Output = bool> + Send,
    changed: impl Fn() + Send,
) -> DiscoveryOutcome {
    if !request.can_start(binding) {
        return DiscoveryOutcome::Cancelled;
    }
    if Instant::now() >= request.startup_deadline() {
        return DiscoveryOutcome::StartTimedOut;
    }
    // Do not cancel an in-flight Start on a user click. A real late OK still
    // needs one Stop on this sender. On timeout, the private connection drops.
    let expiry = tokio::time::Instant::from_std(request.startup_deadline());
    match tokio::time::timeout_at(expiry, start).await {
        Ok(true) => (),
        Ok(false) => return DiscoveryOutcome::StartRejected,
        Err(_) => return DiscoveryOutcome::StartTimedOut,
    }
    let acknowledged_at = Instant::now();
    let until = request.accept_started(binding, acknowledged_at);
    let outcome = if let Some(until) = until {
        changed();
        if request.was_stopped() {
            DiscoveryOutcome::Cancelled
        } else {
            tokio::select! {
                biased;
                _ = request.wake_stop.notified() => DiscoveryOutcome::Cancelled,
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(until)) => DiscoveryOutcome::Ended,
            }
        }
    } else if request.was_stopped() {
        DiscoveryOutcome::Cancelled
    } else {
        DiscoveryOutcome::StartTimedOut
    };
    if !request.claim_stop(binding) {
        return DiscoveryOutcome::StopUnconfirmed;
    }
    changed();
    let close_by = (Instant::now() + SCAN_STOP_LIMIT).min(request.total_deadline());
    match tokio::time::timeout_at(tokio::time::Instant::from_std(close_by), stop).await {
        Ok(true) => outcome,
        _ => DiscoveryOutcome::StopUnconfirmed,
    }
}

// Scope loss, unlike a user Stop, cannot authorize a command on a possibly
// replaced adapter. The owning private D-Bus sender is released by the caller.
#[cfg(any(test, target_os = "linux"))]
async fn drive_scoped_discovery(request: &BluetoothDiscovery, binding: &DiscoveryBinding,
    scope_lost: impl std::future::Future<Output = ()> + Send,
    start: impl std::future::Future<Output = bool> + Send,
    stop: impl std::future::Future<Output = bool> + Send,
    changed: impl Fn() + Send) -> DiscoveryOutcome {
    let overall = tokio::time::Instant::from_std(request.total_deadline());
    tokio::select! {
        biased;
        _ = scope_lost => DiscoveryOutcome::AdapterChanged,
        _ = tokio::time::sleep_until(overall) => DiscoveryOutcome::TimedOut,
        result = drive_discovery(request, binding, start, stop, changed) => result,
    }
}

/// Builds an SSH-safe `rfkill block/unblock` command strictly scoped to Bluetooth.
///
/// If `bt_entry` is provided, it MUST have `kind == RfkillKind::Bluetooth` (Wi-Fi /
/// `phy0` entries are unconditionally rejected), and unblocking a hard-blocked
/// adapter returns [`BluezError::HardBlocked`].
/// Missing or non-onboard entries fail closed; never emit a class-wide command.
pub fn build_rfkill_bluetooth_cmd(
    block: bool,
    bt_entry: Option<&RfkillEntry>,
) -> Result<ArgvCommand, BluezError> {
    let action = if block { "block" } else { "unblock" };
    let entry = bt_entry.ok_or_else(|| BluezError::UnsafeRfkillTarget("rfkill0/hci0 not observed".into()))?;
    let cmd = ArgvCommand::new("rfkill", [action, "0"]);
    validate_safe_radio_command(&cmd, std::slice::from_ref(entry))?;
    Ok(cmd)
}

/// Builds the ordered argv command sequence to power the Bluetooth adapter on or off.
///
/// Every emitted command is verified by [`validate_safe_radio_command`].
pub fn build_set_adapter_power_cmds(
    enable: bool,
    rfkill_entries: &[RfkillEntry],
) -> Result<Vec<ArgvCommand>, BluezError> {
    let mut cmds = Vec::new();
    let entry = find_bluetooth_rfkill(rfkill_entries)
        .ok_or_else(|| BluezError::UnsafeRfkillTarget("rfkill0/hci0 not observed".into()))?;
    if enable {
        if entry.hard_blocked {
            return Err(BluezError::HardBlocked);
        }
        if entry.soft_blocked {
            cmds.push(build_rfkill_bluetooth_cmd(false, Some(entry))?);
        }
        cmds.push(ArgvCommand::new("bluetoothctl", ["power", "on"]));
    } else {
        cmds.push(ArgvCommand::new("bluetoothctl", ["power", "off"]));
    }

    for cmd in &cmds {
        validate_safe_radio_command(cmd, rfkill_entries)?;
    }
    Ok(cmds)
}

// ---------------------------------------------------------------------------
// Game Mode sorting
// ---------------------------------------------------------------------------

#[cfg(any(test, target_os = "linux"))]
fn device_sort_tier(dev: &BluetoothDeviceInfo) -> u8 {
    if dev.connected {
        0
    } else if dev.paired {
        1
    } else {
        2
    }
}

/// Compares devices for the existing quick-connect candidate order:
/// 1. Connected devices first
/// 2. Paired (not connected) devices second
/// 3. Discoverable / unpaired devices third
/// 4. Within the same tier: strongest RSSI first (`Some(-45)` before `Some(-80)` before `None`)
/// 5. Deterministic tie-breaker: case-insensitive `name`, then `mac`.
#[cfg(any(test, target_os = "linux"))]
pub fn cmp_devices_for_game_mode(a: &BluetoothDeviceInfo, b: &BluetoothDeviceInfo) -> Ordering {
    device_sort_tier(a)
        .cmp(&device_sort_tier(b))
        .then_with(|| b.rssi.cmp(&a.rssi))
        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        .then_with(|| a.mac.cmp(&b.mac))
}

/// The Settings page has two list groups: paired/connected and nearby.
/// Keep positions within each group independent of changing RSSI and of a
/// paired device's link toggling. Names are display order only; canonical
/// MACs break same-name ties, and do not replace object witnesses.
#[cfg(any(test, target_os = "linux"))]
fn cmp_devices_for_settings(a: &BluetoothDeviceInfo, b: &BluetoothDeviceInfo) -> Ordering {
    let nearby = |device: &BluetoothDeviceInfo| !(device.paired || device.connected);
    nearby(a)
        .cmp(&nearby(b))
        .then_with(|| {
            a.name.bytes().map(|byte| byte.to_ascii_lowercase())
                .cmp(b.name.bytes().map(|byte| byte.to_ascii_lowercase()))
        })
        .then_with(|| a.mac.cmp(&b.mac))
}

/// A partial observation of an onboard Device1 must not be published as a
/// successful empty inventory: the Settings model cannot represent unknown
/// paired/connected flags. Foreign adapters are not part of this inventory.
#[cfg(any(test, target_os = "linux"))]
fn checked_native_device_state(
    adapter: &str,
    path: &str,
    mac: Option<&str>,
    paired: Option<bool>,
    connected: Option<bool>,
    reported_adapter: Option<&str>,
) -> Result<Option<(String, bool, bool)>, &'static str> {
    if !path.strip_prefix(adapter).is_some_and(|tail| tail.starts_with("/dev_")) {
        return Ok(None);
    }
    let mac = mac.and_then(|value| normalize_mac(value).ok())
        .ok_or("Incomplete Bluetooth device address")?;
    if path != format!("{adapter}/dev_{}", mac.replace(':', "_")) {
        return Err("Bluetooth device address does not match its object");
    }
    if reported_adapter.is_some_and(|value| value != adapter) {
        return Err("Bluetooth device adapter does not match its object");
    }
    let paired = paired.ok_or("Cannot read Bluetooth pairing state")?;
    let connected = connected.ok_or("Cannot read Bluetooth connection state")?;
    Ok(Some((mac, paired, connected)))
}

#[cfg(any(test, target_os = "linux"))]
fn native_device_name(alias: Option<&str>, name: Option<&str>, mac: &str) -> String {
    [alias, name].into_iter().flatten()
        .find(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
        .unwrap_or(mac).to_owned()
}

#[cfg(target_os = "linux")]
pub(crate) mod native {
    use super::*;
    use zbus::{Connection, zvariant::{OwnedObjectPath, OwnedValue, Value}};

    type Properties = HashMap<String, OwnedValue>;
    type Objects = HashMap<OwnedObjectPath, HashMap<String, Properties>>;
    const SERVICE: &str = "org.bluez";
    const ADAPTER: &str = "org.bluez.Adapter1";
    const DEVICE: &str = "org.bluez.Device1";
    const PROPS: &str = "org.freedesktop.DBus.Properties";

    pub(crate) fn native_failure(error: &zbus::Error) -> BtNativeFailure {
        match error {
            zbus::Error::MethodError(name, _, _) => classify_bt_error_name(name.as_str()),
            zbus::Error::FDO(error) => classify_bt_error_name(zbus::DBusError::name(error.as_ref()).as_str()),
            zbus::Error::InputOutput(error) => match error.kind() {
                std::io::ErrorKind::PermissionDenied => BtNativeFailure::PermissionDenied,
                std::io::ErrorKind::TimedOut => BtNativeFailure::TimedOut,
                _ => BtNativeFailure::Failed,
            },
            _ => BtNativeFailure::Failed,
        }
    }

    async fn objects_from(bus: &Connection, owner: &str) -> Result<Objects, BtNativeFailure> {
        let reply = bus.call_method(Some(owner), "/", Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects", &()).await.map_err(|e| native_failure(&e))?;
        reply.body().deserialize().map_err(|_| BtNativeFailure::Failed)
    }

    pub(super) fn hci_path(name: &str) -> Result<String, String> {
        is_valid_hci_adapter(name).then(|| format!("/org/bluez/{name}"))
            .ok_or_else(|| "Invalid Bluetooth controller".to_owned())
    }

    fn device_path(adapter: &str, mac: &str) -> Result<String, String> {
        if adapter != "/org/bluez/hci0" { return Err("Not the onboard Bluetooth controller".into()); }
        let mac = normalize_mac(mac).map_err(|e| e.to_string())?;
        Ok(format!("{adapter}/dev_{}", mac.replace(':', "_")))
    }

    pub(crate) async fn snapshot(name: &str) -> Result<(BluetoothAdapterState, Vec<BluetoothDeviceInfo>), String> {
        let bus = Connection::system().await.map_err(|e| e.to_string())?;
        let (adapter, mut devices, _) = observe_inventory(&bus, name, None).await.map_err(|e| e.to_string())?;
        devices.sort_by(cmp_devices_for_game_mode);
        Ok((adapter, devices))
    }

    pub(crate) async fn bound_snapshot(bus: &Connection, name: &str)
        -> Result<(BluetoothAdapterState, Vec<BluetoothDeviceInfo>, Vec<BtDeviceWitness>, Option<ScanController>), BtNativeFailure>
    {
        let (adapter, mut devices, observations) = observe_inventory(bus, name, None).await?;
        devices.sort_by(cmp_devices_for_settings);
        let controller = observations.scan_controller();
        Ok((adapter, devices, observations.witnesses, controller))
    }

    async fn observe_inventory(bus: &Connection, name: &str, expected: Option<&BtDeviceWitness>)
        -> Result<(BluetoothAdapterState, Vec<BluetoothDeviceInfo>, BtForgetObservation), BtNativeFailure>
    {
        let adapter = hci_path(name).map_err(|_| BtNativeFailure::Failed)?;
        let owner = bluez_owner_typed(bus).await?;
        if expected.is_some_and(|w| w.owner != owner.as_str() || w.adapter != name) {
            return Err(BtNativeFailure::TargetChanged);
        }
        let all = objects_from(bus, owner.as_str()).await?;
        let target_path_present = expected.is_some_and(|w|
            all.keys().any(|path| path.as_str() == w.path.as_str()));
        let adapter_props = all.iter().find(|(path, _)| path.as_str() == adapter.as_str())
            .and_then(|(_, interfaces)| interfaces.get(ADAPTER)).ok_or(BtNativeFailure::ControllerMissing)?;
        let flag = |p: &Properties, k: &str| p.get(k).and_then(|v| bool::try_from(v).ok());
        let powered = flag(adapter_props, "Powered").ok_or(BtNativeFailure::Failed)?;
        let adapter_address = adapter_props.get("Address").and_then(|v| <&str>::try_from(v).ok())
            .and_then(|mac| normalize_mac(mac).ok());
        let mut devices = Vec::new();
        let mut witnesses = Vec::new();
        let mut complete = adapter_address.is_some();
        for (path, interfaces) in &all {
            let Some(p) = interfaces.get(DEVICE) else { continue };
            let reported_adapter = p.get("Adapter").and_then(|v| <&zbus::zvariant::ObjectPath<'_>>::try_from(v).ok())
                .map(|path| path.as_str());
            let Some((mac, paired, connected)) = checked_native_device_state(
                &adapter, path.as_str(), p.get("Address").and_then(|v| <&str>::try_from(v).ok()),
                flag(p, "Paired"), flag(p, "Connected"), reported_adapter,
            )? else {
                // An unexpected Device1 claiming this exact controller (or
                // under its subtree) makes an absence readback inconclusive.
                if reported_adapter == Some(adapter.as_str())
                    || path.as_str().strip_prefix(adapter.as_str()).is_some_and(|tail| tail.starts_with('/'))
                {
                    complete = false;
                }
                continue;
            };
            // Preserve read-only device visibility even if identity metadata is
            // incomplete, but don't issue a write ticket for that device.
            let address_type = p.get("AddressType").and_then(|v| <&str>::try_from(v).ok())
                .filter(|kind| matches!(*kind, "public" | "random"));
            let on_adapter = reported_adapter == Some(adapter.as_str());
            if let (Some(adapter_address), Some(address_type), true) = (&adapter_address, address_type, on_adapter) {
                witnesses.push(BtDeviceWitness { owner: owner.as_str().into(), adapter: name.into(),
                    adapter_address: adapter_address.clone(), path: path.as_str().into(),
                    mac: mac.to_ascii_uppercase(), address_type: address_type.into(), paired, connected });
            } else {
                complete = false;
            }
            let text = |key| p.get(key).and_then(|v| <&str>::try_from(v).ok());
            let name = native_device_name(text("Alias"), text("Name"), &mac);
            let battery_pct = interfaces.get("org.bluez.Battery1").and_then(|b| b.get("Percentage"))
                .and_then(|v| u8::try_from(v).ok()).filter(|n| *n <= 100);
            let kind = bluetooth_device_kind(text("Icon"),
                p.get("Class").and_then(|v| u32::try_from(v).ok()),
                p.get("Appearance").and_then(|v| u16::try_from(v).ok()));
            devices.push(BluetoothDeviceInfo { mac: mac.to_ascii_uppercase(), name, kind, paired, connected,
                rssi: p.get("RSSI").and_then(|v| i16::try_from(v).ok()), battery_pct });
        }
        if bluez_owner_typed(bus).await? != owner {
            return Err(BtNativeFailure::TargetChanged);
        }
        let observation = BtForgetObservation {
            owner: owner.as_str().into(), adapter: name.into(), adapter_address, powered,
            complete, target_path_present, witnesses,
        };
        Ok((BluetoothAdapterState { powered, ..Default::default() }, devices, observation))
    }

    async fn check_prop(bus: &Connection, path: &str, intf: &str, key: &str, want: bool) -> Result<(), String> {
        check_prop_from(bus, SERVICE, path, intf, key, want).await
    }

    async fn check_prop_from(bus: &Connection, service: &str, path: &str, intf: &str, key: &str, want: bool) -> Result<(), String> {
        for n in 0..4 {
            let reply = bus.call_method(Some(service), path, Some(PROPS), "Get", &(intf, key)).await.map_err(|e| e.to_string())?;
            let v: OwnedValue = reply.body().deserialize().map_err(|e| e.to_string())?;
            if bool::try_from(&v).ok() == Some(want) { return Ok(()); }
            if n != 3 { tokio::time::sleep(Duration::from_millis(120)).await; }
        }
        Err(format!("BlueZ did not confirm {key}={want}"))
    }

    #[derive(Debug, zbus::DBusError)]
    #[zbus(prefix = "org.bluez.Error")]
    enum AgentError {
        Rejected(String),
        Canceled(String),
        #[zbus(error)]
        ZBus(zbus::Error),
    }

    struct PairAgent {
        binding: PairBinding,
        unregistering: Arc<AtomicBool>,
        session: Arc<BtPairSession>,
        ctx: egui::Context,
    }

    impl PairAgent {
        fn sender(&self, header: &zbus::message::Header<'_>) -> Result<(), AgentError> {
            if self.binding.is_owner(header.sender().map(|name| name.as_str())) { Ok(()) }
            else { Err(AgentError::Rejected("Not the active BlueZ daemon".into())) }
        }

        async fn ask(&self, header: &zbus::message::Header<'_>, device: &OwnedObjectPath, kind: BtPairPromptKind) -> Result<BtPairDecision, AgentError> {
            let rx = self.binding.request(header.sender().map(|n| n.as_str()), device.as_str(), &self.session, kind)
                .ok_or_else(|| AgentError::Rejected("Not an available request for the selected device".into()))?;
            self.ctx.request_repaint();
            match tokio::time::timeout(PAIR_PROMPT_TIMEOUT, rx).await {
                Ok(Ok(choice)) if !matches!(choice, BtPairDecision::Reject | BtPairDecision::Cancel)
                    && kind.accepts(&choice) && self.session.active() => Ok(choice),
                Ok(Ok(BtPairDecision::Reject)) => Err(AgentError::Rejected("User declined pairing".into())),
                Err(_) => { self.session.fail_with(BtNativeFailure::PromptExpired); self.ctx.request_repaint();
                    Err(AgentError::Canceled("Pairing prompt expired".into())) }
                _ => { self.session.fail_with(BtNativeFailure::Cancelled); self.ctx.request_repaint();
                    Err(AgentError::Canceled("Pairing canceled".into())) }
            }
        }
    }

    #[zbus::interface(name = "org.bluez.Agent1")]
    impl PairAgent {
        #[zbus(name = "RequestPasskey")]
        async fn request_passkey(&self, device: OwnedObjectPath,
            #[zbus(header)] header: zbus::message::Header<'_>) -> Result<u32, AgentError> {
            match self.ask(&header, &device, BtPairPromptKind::RequestPasskey).await? {
                BtPairDecision::SubmitPasskey(key) => Ok(key),
                _ => Err(AgentError::Rejected("Pairing input was not submitted".into())),
            }
        }
        #[zbus(name = "RequestPinCode")]
        async fn request_pin_code(&self, device: OwnedObjectPath,
            #[zbus(header)] header: zbus::message::Header<'_>) -> Result<String, AgentError> {
            match self.ask(&header, &device, BtPairPromptKind::RequestPinCode).await? {
                BtPairDecision::SubmitPin(pin) => Ok(pin),
                _ => Err(AgentError::Rejected("Pairing input was not submitted".into())),
            }
        }
        async fn request_confirmation(&self, device: OwnedObjectPath, passkey: u32,
            #[zbus(header)] header: zbus::message::Header<'_>) -> Result<(), AgentError> {
            self.ask(&header, &device, BtPairPromptKind::ConfirmPasskey(passkey)).await.map(|_| ())
        }
        async fn request_authorization(&self, device: OwnedObjectPath,
            #[zbus(header)] header: zbus::message::Header<'_>) -> Result<(), AgentError> {
            self.ask(&header, &device, BtPairPromptKind::AuthorizeJustWorks).await.map(|_| ())
        }
        async fn display_passkey(&self, device: OwnedObjectPath, passkey: u32, entered: u16,
            #[zbus(header)] header: zbus::message::Header<'_>) -> Result<(), AgentError> {
            if !self.binding.display(header.sender().map(|n| n.as_str()), device.as_str(), &self.session, passkey, entered) {
                return Err(AgentError::Rejected("Not an active keyboard display for the selected device".into()));
            }
            self.ctx.request_repaint();
            Ok(())
        }
        async fn cancel(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> Result<(), AgentError> {
            if !self.binding.cancel(header.sender().map(|n| n.as_str()), &self.session) {
                return Err(AgentError::Rejected("Not the active BlueZ daemon".into()));
            }
            self.ctx.request_repaint(); Ok(())
        }
        async fn release(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> Result<(), AgentError> {
            let unregistering = self.unregistering.load(AtomicOrdering::Acquire);
            if !self.binding.release(header.sender().map(|n| n.as_str()), unregistering, &self.session) {
                return Err(AgentError::Rejected("Not the active BlueZ daemon".into()));
            }
            if !unregistering {
                self.ctx.request_repaint();
            }
            Ok(())
        }
        // Pairing does not authorize any service on this or another device.
        async fn authorize_service(&self, device: OwnedObjectPath, uuid: &str,
            #[zbus(header)] header: zbus::message::Header<'_>) -> Result<(), AgentError> {
            self.sender(&header)?;
            let _ = (device, uuid);
            Err(AgentError::Rejected("Service authorization is not granted by pairing".into()))
        }
    }

    pub(super) struct DeviceScopeMonitor {
        adapter: String,
        removed: zbus::proxy::SignalStream<'static>,
        power: zbus::proxy::SignalStream<'static>,
        owners: zbus::proxy::SignalStream<'static>,
        _connection: Connection,
    }

    impl DeviceScopeMonitor {
        async fn arm(bus: &Connection, name: &str, expected: &BtDeviceWitness) -> Result<Self, BtNativeFailure> {
            use zbus::Proxy;

            let adapter = hci_path(name)?;
            let subscribe = async {
                let manager = Proxy::new(bus, expected.owner.as_str(), "/",
                    "org.freedesktop.DBus.ObjectManager").await?;
                let props = Proxy::new(bus, expected.owner.as_str(), adapter.as_str(), PROPS).await?;
                let dbus = Proxy::new(bus, "org.freedesktop.DBus", "/org/freedesktop/DBus",
                    "org.freedesktop.DBus").await?;
                let removed = manager.receive_signal("InterfacesRemoved").await?;
                let power = props.receive_signal_with_args("PropertiesChanged", &[(0, ADAPTER)]).await?;
                let owners = dbus.receive_signal_with_args("NameOwnerChanged", &[(0, SERVICE)]).await?;
                Ok::<_, zbus::Error>((removed, power, owners))
            };
            let (removed, power, owners) = subscribe.await
                .map_err(|e| native_failure(&e))?;
            // The first require_device observation happens after subscriptions.
            Ok(Self { adapter, removed, power, owners, _connection: bus.clone() })
        }

        async fn lost(&mut self, expected: &BtDeviceWitness) {
            self.lost_with_forget_ack(expected, None).await;
        }

        async fn lost_forget(&mut self, expected: &BtDeviceWitness, acknowledged: &AtomicBool) {
            self.lost_with_forget_ack(expected, Some(acknowledged)).await;
        }

        async fn lost_with_forget_ack(&mut self, expected: &BtDeviceWitness,
            acknowledged: Option<&AtomicBool>) {
            use futures_util::StreamExt;

            loop {
                use BtDeviceScopeEvent::*;
                let gone = tokio::select! {
                    msg = self.removed.next() => {
                        match msg.and_then(|msg| msg.body().deserialize::<(OwnedObjectPath, Vec<String>)>().ok()) {
                            Some((path, interfaces)) => ends_bt_forget_scope(expected, &self.adapter, Removed {
                                path: path.as_str(),
                                adapter: interfaces.iter().any(|name| name == ADAPTER),
                                device: interfaces.iter().any(|name| name == DEVICE),
                            }, acknowledged.is_some_and(|ack| ack.load(AtomicOrdering::Acquire))),
                            None => ends_bt_device_scope(expected, &self.adapter, Unreadable),
                        }
                    }
                    msg = self.power.next() => {
                        match msg.and_then(|msg| msg.body().deserialize::<(String, Properties, Vec<String>)>().ok()) {
                            Some((interface, changed, invalidated)) => interface == ADAPTER
                                && adapter_scope_changed(&expected.adapter_address,
                                    changed.get("Powered").map(|v| bool::try_from(v).ok()),
                                    changed.get("Address").map(|v| <&str>::try_from(v).ok()),
                                    &invalidated)
                                && ends_bt_device_scope(expected, &self.adapter, AdapterPowerUnavailable),
                            None => ends_bt_device_scope(expected, &self.adapter, Unreadable),
                        }
                    }
                    msg = self.owners.next() => {
                        match msg.and_then(|msg| msg.body().deserialize::<(String, String, String)>().ok()) {
                            Some((service, _, current)) => ends_bt_device_scope(expected, &self.adapter, OwnerChanged {
                                service: &service, current: &current,
                            }),
                            None => ends_bt_device_scope(expected, &self.adapter, Unreadable),
                        }
                    }
                };
                if gone { return; }
            }
        }
    }

    pub(crate) async fn pair_device_with_agent(name: &str, session: Arc<BtPairSession>, ctx: egui::Context,
        expected: &BtDeviceWitness) -> Result<BtDeviceWitness, BtNativeFailure> {
        static NEXT_AGENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let agent = format!("/org/aurora/bluez_agent/{}_{}", std::process::id(), NEXT_AGENT.fetch_add(1, AtomicOrdering::Relaxed));
        // A dropped future (caller timeout, suspend, adapter loss) must also
        // tear down the UI draft. On success the caller still needs the
        // session for its separately verified connect operation.
        struct OnFailure<'a> { session: &'a BtPairSession, armed: bool }
        impl Drop for OnFailure<'_> {
            fn drop(&mut self) { if self.armed { self.session.fail_with(BtNativeFailure::Failed); } }
        }
        let mut cleanup = OnFailure { session: session.as_ref(), armed: true };
        let unregistering = Arc::new(AtomicBool::new(false));
        const MGR: &str = "org.bluez.AgentManager1";
        let device = device_path(&hci_path(name)?, &session.mac)?;
        // Before dispatch there is no Pair RPC to cancel. Drop a stalled
        // private setup on Back instead of holding the writer until job timeout.
        let (bus, owner, mut scope) = while_live_pair(Some(session.as_ref()), async {
            // Dedicated sender: dropping the future cannot leave a process-wide agent registered.
            let bus = Connection::system().await.map_err(|e| native_failure(&e))
                .map_err(|reason| session.record_native_error(reason))?;
            let owner = bluez_owner_typed(&bus).await
                .map_err(|reason| session.record_native_error(reason))?;
            if owner.as_str() != expected.owner || device != expected.path || expected.paired || expected.connected {
                session.retire_target();
                return Err(BtNativeFailure::TargetChanged);
            }
            // Do not keep the dedicated Agent1 sender's object server alive through
            // the session it serves. Its scope watcher has a separate read-only sender.
            let watch_bus = Connection::system().await.map_err(|e| native_failure(&e))
                .map_err(|reason| session.record_native_error(reason))?;
            let scope = DeviceScopeMonitor::arm(&watch_bus, name, expected).await
                .map_err(|reason| session.record_native_error(reason))?;
            Ok((bus, owner, scope))
        }).await?;
        let notifier = ctx.clone();
        let result = while_bt_device_scope(scope.lost(expected), async {
            // If registration was in flight, dropping this dedicated sender
            // releases only our Agent1; never send CancelPairing before Pair.
            let path = while_live_pair(Some(session.as_ref()), async {
                require_action_target(&bus, name, expected, true, Some(session.as_ref())).await?;
                let path = OwnedObjectPath::try_from(agent.as_str()).map_err(|_| BtNativeFailure::Failed)?;
                bus.object_server().at(agent.as_str(), PairAgent { unregistering: unregistering.clone(), binding: PairBinding { owner: owner.as_str().into(), device: device.clone() },
                    session: session.clone(), ctx }).await.map_err(|e| session.record_native_error(native_failure(&e)))?;
                if !session.active() { return Err(session.failure().unwrap_or(BtNativeFailure::Cancelled)); }
                bus.call_method(Some(owner.as_str()), "/org/bluez", Some(MGR), "RegisterAgent",
                    &(&path, "KeyboardDisplay")).await.map_err(|e| session.record_native_error(native_failure(&e)))?;
                Ok(path)
            }).await?;
            let mut dispatch = PairDispatch::default();
            let pair = async {
                require_action_target(&bus, name, expected, true, Some(session.as_ref())).await?;
                if !session.active() { return Err(session.failure().unwrap_or(BtNativeFailure::Cancelled)); }
                dispatch.begin();
                let reply = bus.call_method(Some(owner.as_str()), device.as_str(), Some(DEVICE), "Pair", &()).await;
                // A completed call, including BlueZ declining to start it, is not
                // authority to cancel whatever may now be running on that path.
                dispatch.reply();
                reply.map_err(|e| session.record_native_error(native_failure(&e)))?;
                if !session.finish_pair() { return Err(session.failure().unwrap_or(BtNativeFailure::Failed)); }
                Ok(())
            };
            // The same exact-owner, exact-device read remains in use; only
            // the wait is interruptible by the owning session's terminal event.
            let (pair_bus, pair_owner, pair_device) = (&bus, owner.as_str(), device.as_str());
            let mut result = wait_pair_outcome(session.as_ref(), pair, move || async move {
                let r = pair_bus.call_method(Some(pair_owner), pair_device, Some(PROPS),
                    "Get", &(DEVICE, "Connected")).await.map_err(|e| native_failure(&e))?;
                let v: OwnedValue = r.body().deserialize().map_err(|_| BtNativeFailure::Failed)?;
                bool::try_from(&v).map_err(|_| BtNativeFailure::Failed)
            }).await;
            if let Err(reason) = &mut result {
                *reason = session.record_native_error(*reason);
                if claim_pair_cancel(&mut dispatch, expected, session.as_ref(),
                    require_device(&bus, name, expected, false)).await {
                    // A disappearing object at the actual cancel call also
                    // retires its focus; a failed/late cancellation never does.
                    let cancelled = tokio::time::timeout(Duration::from_secs(1), bus.call_method(Some(owner.as_str()),
                        device.as_str(), Some(DEVICE), "CancelPairing", &())).await;
                    match cancelled {
                        Ok(Err(error)) => { session.record_native_error(native_failure(&error)); }
                        Err(_) => { session.record_native_error(BtNativeFailure::TimedOut); }
                        Ok(Ok(_)) => {}
                    }
                }
            }
            unregistering.store(true, AtomicOrdering::Release);
            let unregister = tokio::time::timeout(Duration::from_secs(1), bus.call_method(Some(owner.as_str()), "/org/bluez",
                Some(MGR), "UnregisterAgent", &(&path,))).await;
            result?;
            unregister.map_err(|_| session.record_native_error(BtNativeFailure::TimedOut))?
                .map_err(|e| session.record_native_error(native_failure(&e)))?;
            session.confirm_paired(expected, ||
                require_live_action_target(&bus, name, expected, false, Some(session.as_ref()))
            ).await
        }).await;
        let Some(current) = result else {
            // On lifecycle loss, release only our dedicated connection.
            // Never send CancelPairing to a replacement at the old path.
            session.retire_target();
            notifier.request_repaint();
            return Err(session.failure().unwrap_or(BtNativeFailure::TargetChanged));
        };
        let current = current?;
        session.accept_live_sample(Some(current.connected), Instant::now())?;
        // Retain the armed streams, including loss signals queued before the
        // next command. A new observation cannot resurrect the old lifetime.
        *session.scope_for_connect.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((current.clone(), scope));
        cleanup.armed = false;
        Ok(current)
    }

    async fn require_device(bus: &Connection, name: &str, expected: &BtDeviceWitness,
        exact_state: bool) -> Result<BtDeviceWitness, BtNativeFailure> {
        let (adapter, _, observation) = observe_inventory(bus, name, Some(expected)).await?;
        if !adapter.powered { return Err(BtNativeFailure::TargetChanged); }
        expected.select_current(observation.witnesses, exact_state)
            .ok_or(BtNativeFailure::TargetChanged)
    }

    async fn require_action_target(bus: &Connection, name: &str, expected: &BtDeviceWitness,
        exact_state: bool, pair: Option<&BtPairSession>) -> Result<BtDeviceWitness, BtNativeFailure> {
        require_device(bus, name, expected, exact_state).await.map_err(|reason| {
            pair.map_or(reason, |session| session.record_native_error(reason))
        })
    }

    async fn require_live_action_target(bus: &Connection, name: &str, expected: &BtDeviceWitness,
        exact_state: bool, pair: Option<&BtPairSession>) -> Result<BtDeviceWitness, BtNativeFailure> {
        if let Some(session) = pair {
            session.accept_live_sample(None, Instant::now())?;
        }
        let observed = require_action_target(bus, name, expected, exact_state, pair).await?;
        if let Some(session) = pair {
            session.accept_live_sample(Some(observed.connected), Instant::now())?;
        }
        Ok(observed)
    }

    /// One write and its readback pinned to the observed daemon and object.
    pub(crate) async fn bound_device_action(bus: &Connection, name: &str,
        cmd: &ArgvCommand, expected: &BtDeviceWitness, pair: Option<&BtPairSession>) -> Result<(), BtNativeFailure> {
        validate_safe_radio_command(cmd, &[]).map_err(|e| e.to_string())?;
        if cmd.program != "bluetoothctl" || cmd.args.len() != 2 || cmd.args[1] != expected.mac {
            return Err(BtNativeFailure::TargetChanged);
        }
        let mut scope = if let Some(session) = pair {
            session.accept_live_sample(None, Instant::now())?;
            let prior = session.scope_for_connect.lock().unwrap_or_else(|e| e.into_inner()).take();
            match prior {
                Some((target, scope)) if cmd.args[0] == "connect" && target == *expected => scope,
                _ => {
                    session.retire_target();
                    return Err(session.failure().unwrap_or(BtNativeFailure::TargetChanged));
                }
            }
        } else {
            DeviceScopeMonitor::arm(bus, name, expected).await?
        };
        while_bt_device_scope(scope.lost(expected), while_live_pair(pair, async {
            // Pairing may have established the connection already; confirm the
            // exact returned object once more rather than issue a redundant write.
            if cmd.args[0] == "connect" && expected.paired && expected.connected {
                require_live_action_target(bus, name, expected, true, pair).await?;
                return Ok(());
            }
            let (method, want) = match cmd.args[0].as_str() {
                "connect" if expected.paired && !expected.connected => ("Connect", true),
                "disconnect" if expected.connected => ("Disconnect", false),
                _ => return Err(BtNativeFailure::TargetChanged),
            };
            if method == "Disconnect" {
                // Subscribe to the selected owner/object before the final
                // witness read. Ignore this stream after dispatch: that write
                // is expected to change Connected to false.
                let props = zbus::Proxy::new(bus, expected.owner.as_str(),
                    expected.path.as_str(), PROPS).await.map_err(|e| native_failure(&e))?;
                let mut connected = props.receive_signal_with_args("PropertiesChanged", &[(0, DEVICE)])
                    .await.map_err(|e| native_failure(&e))?;
                let lost = async {
                    use futures_util::StreamExt;
                    loop {
                        let Some((interface, changed, invalidated)) = connected.next().await
                            .and_then(|msg| msg.body().deserialize::<(String, Properties, Vec<String>)>().ok())
                        else { return; };
                        if interface == DEVICE && disconnect_link_lost(
                            changed.get("Connected").map(|value| bool::try_from(value).ok()),
                            &invalidated,
                        ) {
                            return;
                        }
                    }
                };
                while_bt_device_scope(lost, require_live_action_target(bus, name, expected, true, pair))
                    .await.ok_or(BtNativeFailure::TargetChanged)??;
            } else {
                require_live_action_target(bus, name, expected, true, pair).await?;
            }
            bus.call_method(Some(expected.owner.as_str()), expected.path.as_str(), Some(DEVICE), method, &())
                .await.map_err(|e| {
                    let reason = native_failure(&e);
                    pair.map_or(reason, |session| session.record_native_error(reason))
                })?;
            confirm_bound_device_state(expected, BtDeviceReadback::Connection(want),
                || require_live_action_target(bus, name, expected, false, pair)).await?;
            Ok(())
        })).await.ok_or_else(|| {
            if let Some(session) = pair {
                session.retire_target();
                session.failure().unwrap_or(BtNativeFailure::TargetChanged)
            } else { BtNativeFailure::TargetChanged }
        })?
    }

    /// Forget is separate from the compatibility dispatcher: an unbound
    /// command can never reconstruct or redirect the selected object.
    pub(crate) async fn bound_forget(
        bus: &Connection, name: &str, expected: &BtDeviceWitness, expires: Instant,
    ) -> Result<(), BtNativeFailure> {
        let adapter = hci_path(name).map_err(|_| BtNativeFailure::TargetChanged)?;
        let target = OwnedObjectPath::try_from(expected.path.as_str()).map_err(|_| BtNativeFailure::TargetChanged)?;
        // Subscribe before preflight so a buffered loss cannot be hidden by
        // a later superficially identical inventory. After a successful RPC
        // only expected selected Device1 removal is non-terminal.
        let mut scope = DeviceScopeMonitor::arm(bus, name, expected).await?;
        let acknowledged = AtomicBool::new(false);
        drive_scoped_forget(expected, expires, &acknowledged,
            scope.lost_forget(expected, &acknowledged),
            || async move {
                let (_, _, readback) = observe_inventory(bus, name, Some(expected)).await?;
                Ok(readback)
            },
            || async move {
                bus.call_method(Some(expected.owner.as_str()), adapter.as_str(), Some(ADAPTER),
                    "RemoveDevice", &(target,)).await.map_err(|e| native_failure(&e))?;
                Ok(())
            },
        ).await
    }

    // Strictly one validated write. Never fall back to a second writer on a D-Bus error.
    pub(crate) async fn device_action(bus: &Connection, name: &str, cmd: &ArgvCommand) -> Result<(), String> {
        validate_safe_radio_command(cmd, &[]).map_err(|e| e.to_string())?;
        let adapter = hci_path(name)?;
        if cmd.program != "bluetoothctl" || cmd.args.len() != 2 { return Err("Invalid Bluetooth operation".into()); }
        let verb = cmd.args[0].as_str(); let arg = cmd.args[1].as_str();
        if verb == "power" {
            let enabled = arg == "on";
            bus.call_method(Some(SERVICE), adapter.as_str(), Some(PROPS), "Set", &(ADAPTER, "Powered", Value::from(enabled)))
                .await.map_err(|e| e.to_string())?;
            return check_prop(bus, &adapter, ADAPTER, "Powered", enabled).await;
        }
        if verb == "remove" { return Err("Bluetooth forget requires a current confirmation".into()); }
        let path = device_path(&adapter, arg)?;
        let (method, property, want) = match verb {
            "connect" => ("Connect", "Connected", true),
            "disconnect" => ("Disconnect", "Connected", false),
            _ => return Err("Unsupported Bluetooth operation".into()),
        };
        bus.call_method(Some(SERVICE), path.as_str(), Some(DEVICE), method, &()).await.map_err(|e| e.to_string())?;
        check_prop(bus, &path, DEVICE, property, want).await
    }

    async fn bluez_owner_typed(bus: &Connection) -> Result<zbus::names::OwnedUniqueName, BtNativeFailure> {
        let reply = bus.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"), "GetNameOwner", &(SERVICE,)).await.map_err(|e| native_failure(&e))?;
        reply.body().deserialize().map_err(|_| BtNativeFailure::Failed)
    }
    async fn bluez_owner(bus: &Connection) -> Result<zbus::names::OwnedUniqueName, ()> {
        bluez_owner_typed(bus).await.map_err(|_| ())
    }

    pub(crate) async fn scan(
        origin: &ScanOrigin,
        rfkill: impl std::future::Future<Output = Vec<RfkillEntry>> + Send,
        request: &BluetoothDiscovery,
        changed: impl Fn() + Send,
    ) -> DiscoveryOutcome {
        use futures_util::StreamExt;
        use zbus::Proxy;

        if request.was_stopped() { return DiscoveryOutcome::Cancelled; }
        let Ok(adapter) = hci_path(&origin.radio.name) else { return DiscoveryOutcome::Unavailable };
        let expiry = tokio::time::Instant::from_std(request.startup_deadline());
        let setup = tokio::time::timeout_at(expiry, async {
            // A unique client connection for this request only. Scope loss or
            // a missing Stop reply drops it to release only its own discovery.
            let bus = Connection::system().await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let owner = bluez_owner(&bus).await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            if owner.as_str() != origin.controller.owner { return Err(DiscoveryOutcome::AdapterChanged); }
            let object_manager = Proxy::new(&bus, owner.as_str(), "/",
                "org.freedesktop.DBus.ObjectManager").await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let props = Proxy::new(&bus, owner.as_str(), adapter.as_str(), PROPS)
                .await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let dbus = Proxy::new(&bus, "org.freedesktop.DBus", "/org/freedesktop/DBus",
                "org.freedesktop.DBus").await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let removed = object_manager.receive_signal("InterfacesRemoved").await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let power = props.receive_signal_with_args("PropertiesChanged", &[(0, ADAPTER)])
                .await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let owners = dbus.receive_signal_with_args("NameOwnerChanged", &[(0, SERVICE)])
                .await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let reply = bus.call_method(Some(owner.as_str()), adapter.as_str(), Some(PROPS),
                "GetAll", &(ADAPTER,)).await.map_err(|_| DiscoveryOutcome::Unavailable)?;
            let values: Properties = reply.body().deserialize().map_err(|_| DiscoveryOutcome::Unavailable)?;
            if values.get("Powered").and_then(|v| bool::try_from(v).ok()) != Some(true) {
                return Err(DiscoveryOutcome::Unavailable);
            }
            let adapter_address = values.get("Address").and_then(|v| <&str>::try_from(v).ok())
                .and_then(|mac| normalize_mac(mac).ok()).ok_or(DiscoveryOutcome::Unavailable)?;
            if adapter_address != origin.controller.address { return Err(DiscoveryOutcome::AdapterChanged); }
            let rows = rfkill.await;
            if bluez_owner(&bus).await.map_err(|_| DiscoveryOutcome::Unavailable)? != owner {
                return Err(DiscoveryOutcome::AdapterChanged);
            }
            Ok((bus, owner, adapter_address, rows, removed, power, owners))
        }).await;
        let (bus, owner, adapter_address, rows, mut removed, mut power, mut owners) = match setup {
            Ok(Ok(bound)) => bound,
            Ok(Err(reason)) => return reason,
            Err(_) => return DiscoveryOutcome::StartTimedOut,
        };
        let Some(connection) = bus.unique_name() else { return DiscoveryOutcome::Unavailable };
        let binding = DiscoveryBinding {
            generation: request.generation,
            adapter: adapter.clone(),
            adapter_address,
            owner: owner.as_str().to_owned(),
            connection: connection.as_str().to_owned(),
        };
        if let Err(outcome) = origin.bind_worker(&rows, request, binding.clone()) { return outcome; }
        let scope_lost = async {
            loop {
                tokio::select! {
                    msg = removed.next() => {
                        let Some(msg) = msg else { break };
                        let Ok((path, interfaces)) = msg.body().deserialize::<(OwnedObjectPath, Vec<String>)>() else { break };
                        if binding.adapter_removed(path.as_str(), interfaces.iter().any(|i| i == ADAPTER)) { break; }
                    }
                    msg = power.next() => {
                        let Some(msg) = msg else { break };
                        let Ok((interface, changed, invalidated)) = msg.body().deserialize::<(String, Properties, Vec<String>)>() else { break };
                        if interface == ADAPTER && adapter_scope_changed(&binding.adapter_address,
                            changed.get("Powered").map(|v| bool::try_from(v).ok()),
                            changed.get("Address").map(|v| <&str>::try_from(v).ok()),
                            &invalidated)
                        { break; }
                    }
                    msg = owners.next() => {
                        let Some(msg) = msg else { break };
                        let Ok((service, _, current)) = msg.body().deserialize::<(String, String, String)>() else { break };
                        if binding.owner_replaced(&service, &current) { break; }
                    }
                }
            }
        };
        let start = async {
            bus.call_method(Some(owner.as_str()), adapter.as_str(), Some(ADAPTER),
                "StartDiscovery", &()).await.is_ok()
        };
        let stop = async {
            bus.call_method(Some(owner.as_str()), adapter.as_str(), Some(ADAPTER),
                "StopDiscovery", &()).await.is_ok()
        };
        // A vanished adapter/daemon is no longer our target. Drop the old
        // private sender rather than calling Stop on a replacement adapter.
        let overall = tokio::time::Instant::from_std(request.total_deadline());
        let outcome = drive_scoped_discovery(request, &binding, scope_lost, start, stop, changed).await;
        // Close the dedicated connection explicitly when possible (including
        // after an unconfirmed Stop); dropping it is the bounded fallback.
        let _ = tokio::time::timeout_at(overall, bus.close()).await;
        outcome
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn only_hci_scoped_device_paths() {
            assert_eq!(hci_path("hci0").unwrap(), "/org/bluez/hci0");
            assert!(hci_path("hci1").is_err());
            assert!(hci_path("phy0").is_err());
            assert!(hci_path("hci0/other").is_err());
            assert_eq!(device_path("/org/bluez/hci0","aa:bb:cc:dd:ee:ff").unwrap(),
                "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF");
            assert!(device_path("/org/bluez/hci0","bad").is_err());
            for foreign in ["/org/bluez/hci1", "/org/bluez/phy0", "/org/bluez/hci0/other"] {
                assert!(device_path(foreign, "aa:bb:cc:dd:ee:ff").is_err());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn sample_rfkill() -> Vec<RfkillEntry> {
        parse_rfkill_list(
            "\
0: hci0: Bluetooth
\tSoft blocked: yes
\tHard blocked: no
1: phy0: Wireless LAN
\tSoft blocked: no
\tHard blocked: no
",
        )
    }

    #[test]
    fn w37_native_inventory_rejects_incomplete_onboard_device_instead_of_empty_success() {
        let adapter = "/org/bluez/hci0";
        let mac = "02:00:00:00:00:02";
        let path = "/org/bluez/hci0/dev_02_00_00_00_00_02";
        assert_eq!(checked_native_device_state(adapter, path, Some(mac), Some(false),
            Some(true), Some(adapter)), Ok(Some((mac.into(), false, true))));
        for (address, paired, connected, owner) in [
            (None, Some(false), Some(false), Some(adapter)),
            (Some(mac), None, Some(false), Some(adapter)),
            (Some(mac), Some(false), None, Some(adapter)),
            (Some("02:00:00:00:00:03"), Some(false), Some(false), Some(adapter)),
            (Some(mac), Some(false), Some(false), Some("/org/bluez/hci1")),
        ] {
            assert!(checked_native_device_state(adapter, path, address, paired, connected, owner).is_err());
        }
        // Missing optional identity metadata preserves read-only visibility;
        // the caller still withholds the write witness.
        assert!(checked_native_device_state(adapter, path, Some(mac), Some(true),
            Some(false), None).unwrap().is_some());
        assert_eq!(checked_native_device_state(adapter, "/org/bluez/hci1/dev_02_00_00_00_00_02",
            None, None, None, None), Ok(None));
    }

    #[test]
    fn w37_native_inventory_preserves_long_audio_names_and_uses_nonblank_safe_fallback() {
        let mac = "02:00:00:00:00:02";
        let full = "Synthetic audio headset with a long display name 耳机 repeated words";
        assert_eq!(native_device_name(Some(full), Some("fallback"), mac), full);
        assert_eq!(native_device_name(Some("  "), Some(full), mac), full);
        assert_eq!(native_device_name(Some("bad\u{001b}name"), Some(full), mac), full);
        assert_eq!(native_device_name(Some(" "), Some(""), mac), mac);
    }

    #[test]
    fn rfkill_reports_only_complete_nonconflicting_radio_samples() {
        let input = concat!(
            "0: hci0: Bluetooth\n Soft blocked: yes\n", // interrupted
            "1: hci1: Wireless LAN\n Soft blocked: no\n Hard blocked: no\n",
            "2: hci2: Bluetooth\n Soft blocked: no\n Hard blocked: yes\n",
            "3: hci3: Bluetooth\n Soft blocked: no\n Hard blocked: yes\n Hard blocked: no\n",
            "4: hci4: Bluetooth\n Soft blocked: no\n Hard blocked: unknown\n",
            "5: hci5: Bluetooth\n Soft blocked: yes\n Hard blocked: no\n",
            "5: phy5: Wireless LAN\n Soft blocked: no\n Hard blocked: no\n",
        );
        let rows = parse_rfkill_list(input);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, RfkillKind::Wifi);
        let mut adapter = BluetoothAdapterState { powered: true, ..Default::default() };
        apply_bluetooth_rfkill(&mut adapter, &rows);
        // hci2 is not a replacement for the interrupted onboard sample.
        assert!(!adapter.hard_blocked && !adapter.soft_blocked && adapter.powered);
        assert!(matches!(build_set_adapter_power_cmds(true, &rows), Err(BluezError::UnsafeRfkillTarget(_))));
    }

    #[test]
    fn dropped_daemon_waiter_retires_old_pin_or_passkey_and_draft() {
        for kind in [BtPairPromptKind::RequestPasskey, BtPairPromptKind::RequestPinCode] {
            let (_, session) = super::wave8_pair_tests::selected_fixture();
            let waiter = session.request(kind).unwrap();
            let id = session.visible_prompt().unwrap().id;
            let mut draft = session.take_entry(id).unwrap();
            draft.text.push_str("123456");
            drop(waiter);
            assert!(session.visible_prompt().is_none());
            assert!(!session.return_entry(id, draft));
            assert!(!session.answer(id, BtPairDecision::Confirm));
            assert!(!session.active() && !session.finish_pair());
        }
    }

    #[test]
    fn reconnect_inventory_retires_deleted_device_and_reranks_fresh_events() {
        let list = concat!(
            "Device 00:00:00:00:00:01 Headphones\nDevice 00:00:00:00:00:02 Controller\n",
            "[CHG] Device 00:00:00:00:00:01 Connected: yes\n",
            "[DEL] Device 00:00:00:00:00:01 Headphones\n",
            "[CHG] Device 00:00:00:00:00:01 Connected: yes\n",
            "[CHG] Device 00:00:00:00:00:02 Connected: yes\n",
            "[NEW] Device 00:00:00:00:00:01 Headphones\n"
        );
        let mut rows = parse_bluetoothctl_devices(list);
        rows.sort_by(cmp_devices_for_game_mode);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].connected && rows[0].name == "Controller");
        assert!(!rows[1].connected && rows[1].name == "Headphones");
    }

    #[test]
    fn mac_and_hci_adapter_validation() {
        assert!(is_valid_mac("aa:bb:cc:dd:ee:ff"));
        assert_eq!(normalize_mac("aa:bb:cc:dd:ee:ff").unwrap(), "AA:BB:CC:DD:EE:FF");
        assert!(!is_valid_mac("AA-BB-CC-DD-EE-FF"));
        assert!(!is_valid_mac("AA:BB:CC:DD:EE:GG"));
        assert!(!is_valid_mac("AA:BB:CC:DD:EE:FF; rm -rf /"));

        assert!(is_valid_hci_adapter("hci0"));
        assert!(!is_valid_hci_adapter("hci12"));
        assert!(!is_valid_hci_adapter("phy0"));
        assert!(!is_valid_hci_adapter("hci"));
        assert!(!is_valid_hci_adapter("../hci0"));
    }

    #[test]
    fn parse_bluetoothctl_and_rfkill_outputs() {
        let rfkill = sample_rfkill();
        assert_eq!(rfkill.len(), 2);
        assert_eq!(rfkill[0].kind, RfkillKind::Bluetooth);
        assert_eq!(rfkill[1].kind, RfkillKind::Wifi);

        let mut adapter = parse_bluetoothctl_show(
            "Controller 11:22:33:44:55:66 (public)\n\tPowered: yes\n\tDiscovering: no\n",
        )
        .expect("controller");
        assert!(adapter.powered);
        apply_bluetooth_rfkill(&mut adapter, &rfkill);
        assert!(adapter.soft_blocked);
        assert!(!adapter.powered);

        let devs = parse_bluetoothctl_devices(
            "Device aa:bb:cc:dd:ee:ff DualSense\n[NEW] Device 11:22:33:44:55:66 AirPods\n",
        );
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].mac, "AA:BB:CC:DD:EE:FF");
        assert_eq!(devs[0].name, "DualSense");

        let info = parse_bluetoothctl_info(
            "Device AA:BB:CC:DD:EE:FF (public)\n\tName: DualSense\n\tPaired: yes\n\tConnected: yes\n\tRSSI: 0xffffffc6 (-58)\n\tBattery Percentage: 0x55 (85)\n",
        )
        .expect("info");
        assert!(info.paired && info.connected);
        assert_eq!(info.rssi, Some(-58));
        assert_eq!(info.battery_pct, Some(85));
    }

    #[test]
    fn ssh_safe_radio_guard_blocks_wifi_and_allows_bt_only() {
        let rfkill = sample_rfkill();
        let on_cmds = build_set_adapter_power_cmds(true, &rfkill).expect("power on");
        assert_eq!(on_cmds.len(), 2);
        assert_eq!(on_cmds[0], ArgvCommand::new("rfkill", ["unblock", "0"]));
        assert_eq!(on_cmds[1], ArgvCommand::new("bluetoothctl", ["power", "on"]));

        let off_cmds = build_set_adapter_power_cmds(false, &rfkill).expect("power off");
        assert_eq!(off_cmds, vec![ArgvCommand::new("bluetoothctl", ["power", "off"])]);

        // Reject Wi-Fi / all / unknown rfkill targets.
        assert!(validate_safe_radio_command(&ArgvCommand::new("rfkill", ["block", "1"]), &rfkill).is_err());
        assert!(validate_safe_radio_command(&ArgvCommand::new("rfkill", ["block", "all"]), &rfkill).is_err());
        assert!(validate_safe_radio_command(&ArgvCommand::new("rfkill", ["block", "wifi"]), &rfkill).is_err());
        assert!(build_rfkill_bluetooth_cmd(true, Some(&rfkill[1])).is_err());

        // Device commands.
        assert_eq!(
            build_connect_cmd("aa:bb:cc:dd:ee:ff").unwrap(),
            ArgvCommand::new("bluetoothctl", ["connect", "AA:BB:CC:DD:EE:FF"])
        );
        assert_eq!(
            build_disconnect_cmd("aa:bb:cc:dd:ee:ff").unwrap(),
            ArgvCommand::new("bluetoothctl", ["disconnect", "AA:BB:CC:DD:EE:FF"])
        );
        assert_eq!(
            build_remove_forget_cmd("aa:bb:cc:dd:ee:ff").unwrap(),
            ArgvCommand::new("bluetoothctl", ["remove", "AA:BB:CC:DD:EE:FF"])
        );
    }

    #[test]
    fn w50_bluetooth_type_requires_observed_consistent_properties_not_name() {
        use BluetoothDeviceKind::*;
        assert_eq!(bluetooth_device_kind(None, None, None), Generic);
        assert_eq!(bluetooth_device_kind(Some("input-gaming"), Some(0x0508), Some(0x03c4)), Controller);
        assert_eq!(bluetooth_device_kind(None, Some(0x2540), Some(0x03c1)), Keyboard);
        assert_eq!(bluetooth_device_kind(None, None, Some(0x03c2)), Mouse);
        assert_eq!(bluetooth_device_kind(Some("audio-headset"), Some(0x0404), None), Audio);
        assert_eq!(bluetooth_device_kind(Some("input-gaming"), None, Some(0x03c1)), Generic);
        assert_eq!(bluetooth_device_kind(Some("unknown"), Some(0x05c0), Some(0x03c0)), Generic);
        assert_eq!(bluetooth_device_kind(None, Some(0xff000508), None), Generic);
        assert_eq!(bluetooth_device_kind(None, Some(0x0509), None), Generic);
        let listed = parse_bluetoothctl_devices("Device 02:00:00:00:00:01 Controller Keyboard Headphones");
        assert_eq!(listed[0].kind, Generic);
        let row = parse_bluetoothctl_info("Device 02:00:00:00:00:01 (public)\nName: Fixture\nIcon: input-gaming\nClass: 0x0508\nAppearance: 0x03c4\nPaired: yes\nConnected: yes\nBattery Percentage: 0x55 (85)").unwrap();
        assert_eq!(row.kind, Controller);
        assert!(row.connected && row.paired);
        assert_eq!(row.battery_pct, Some(85));
        let row = parse_bluetoothctl_info("Device 02:00:00:00:00:01 (public)\nName: Headphones\nIcon: input-gaming\nAppearance: 0x03c1").unwrap();
        assert_eq!(row.kind, Generic);
    }

    #[test]
    fn game_mode_sorting_orders_connected_then_paired_then_rssi() {
        let mut devs = vec![
            BluetoothDeviceInfo {
                mac: "00:00:00:00:00:03".into(),
                name: "Nearby".into(),
                kind: BluetoothDeviceKind::Generic,
                paired: false,
                connected: false,
                rssi: Some(-40),
                battery_pct: None,
            },
            BluetoothDeviceInfo {
                mac: "00:00:00:00:00:02".into(),
                name: "PairedWeak".into(),
                kind: BluetoothDeviceKind::Generic,
                paired: true,
                connected: false,
                rssi: Some(-80),
                battery_pct: None,
            },
            BluetoothDeviceInfo {
                mac: "00:00:00:00:00:01".into(),
                name: "ActivePad".into(),
                kind: BluetoothDeviceKind::Generic,
                paired: true,
                connected: true,
                rssi: Some(-60),
                battery_pct: Some(90),
            },
        ];
        devs.sort_by(cmp_devices_for_game_mode);
        assert_eq!(devs[0].name, "ActivePad");
        assert_eq!(devs[1].name, "PairedWeak");
        assert_eq!(devs[2].name, "Nearby");
    }

    #[test]
    fn w52_bluetooth_settings_order_does_not_follow_signal_or_paired_reconnect() {
        let first = "02:00:00:00:00:0A";
        let second = "02:00:00:00:00:0B";
        let nearby_a = "02:00:00:00:00:0C";
        let nearby_b = "02:00:00:00:00:0D";
        let mut devices = parse_bluetoothctl_devices(
            "Device 02:00:00:00:00:0D Aardvark\n\
             Device 02:00:00:00:00:0B same name\n\
             Device 02:00:00:00:00:0C Aardvark\n\
             Device 02:00:00:00:00:0A Same Name\n\
             [NEW] Device 02:00:00:00:00:0a Same Name\n\
             [CHG] Device 02:00:00:00:00:0A Paired: yes\n\
             [CHG] Device 02:00:00:00:00:0B Paired: yes\n",
        );
        assert_eq!(devices.len(), 4);
        let expected = [first, second, nearby_a, nearby_b];
        for (connected, signals) in [
            (false, [Some(-83), Some(-39), None, Some(-42)]),
            (true, [Some(-33), Some(-90), Some(-49), None]),
            (false, [None, Some(-35), Some(-40), Some(-74)]),
        ] {
            devices.reverse();
            for device in &mut devices {
                let index = expected.iter().position(|mac| *mac == device.mac.as_str()).unwrap();
                device.rssi = signals[index];
                device.connected = device.mac == second && connected;
            }
            devices.sort_by(cmp_devices_for_settings);
            assert_eq!(
                devices.iter().map(|device| device.mac.as_str()).collect::<Vec<_>>(),
                expected,
            );
            assert_eq!(devices[1].connected, connected);
            assert_eq!(devices[0].rssi, signals[0]);
        }

        // The separate quick-connect consumer still takes the strongest
        // paired, disconnected candidate and never targets by its label.
        devices.sort_by(cmp_devices_for_game_mode);
        assert_eq!(
            devices.iter().find(|device| device.paired && !device.connected)
                .map(|device| device.mac.as_str()),
            Some(second),
        );
    }

    #[test]
    fn pair_and_connect_builds_validated_sequence_and_rejects_bad_mac() {
        let cmds = build_pair_and_connect_cmds("aa:bb:cc:dd:ee:ff").expect("valid mac");
        assert_eq!(
            cmds,
            vec![
                ArgvCommand::new("bluetoothctl", ["pair", "AA:BB:CC:DD:EE:FF"]),
                ArgvCommand::new("bluetoothctl", ["connect", "AA:BB:CC:DD:EE:FF"]),
            ]
        );
        assert!(build_pair_and_connect_cmds("not-a-mac").is_err());
        assert!(build_pair_and_connect_cmds("AA:BB:CC:DD:EE:FF; id").is_err());

        let scan_on = build_scan_cmd(true);
        let scan_off = build_scan_cmd(false);
        assert!(validate_safe_radio_command(&scan_on, &[]).is_ok());
        assert!(validate_safe_radio_command(&scan_off, &[]).is_ok());
    }

    #[test]
    fn s02_bluez_timeout_and_disconnect_clear_pending_pair_without_touching_wifi_rfkill() {
        for stop in 0..4 {
            let session = BtPairSession::new("AA:BB:CC:DD:EE:FF".into(), "fixture".into());
            let mut waiter = session.request(BtPairPromptKind::RequestPasskey).unwrap();
            let prompt = session.visible_prompt().unwrap();
            let mut draft = session.take_entry(prompt.id).unwrap();
            draft.text.push_str("000001");
            session.observe_connection(Some(false)); // not yet connected is normal
            assert!(session.active());
            match stop {
                0 => session.cancel(),
                1 => {
                    let mut s = session.locked();
                    let deadline = prompt.requested_at + PAIR_PROMPT_TIMEOUT;
                    s.visible_at = deadline;
                    BtPairSession::expire(&mut s, deadline);
                }
                2 => { session.observe_connection(Some(true)); session.observe_connection(Some(false)); }
                _ => session.observe_connection(None), // selected object vanished
            }
            assert_eq!(waiter.try_recv(), Ok(BtPairDecision::Cancel));
            assert!(!session.return_entry(prompt.id, draft));
            assert!(session.visible_prompt().is_none() && !session.active());
            assert!(!session.answer(prompt.id, BtPairDecision::SubmitPasskey(1)));
        }
        let scan = BluetoothScanSession::new_default();
        let worker = scan.worker();
        assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Starting);
        scan.stop();
        worker.finish(DiscoveryOutcome::Cancelled);
        assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Terminal(DiscoveryOutcome::Cancelled));
        assert_eq!(scan.status_at(worker.requested_at), DiscoveryStatus::Terminal(DiscoveryOutcome::Cancelled),
            "retired handle cannot revive");
        let rows = sample_rfkill();
        for action in ["block", "unblock"] {
            for target in ["1", "phy0", "all", "wifi", "bluetooth", "00"] {
                assert!(validate_safe_radio_command(&ArgvCommand::new("rfkill", [action, target]), &rows).is_err());
            }
            assert!(validate_safe_radio_command(&ArgvCommand::new("rfkill", [action, "0"]), &rows).is_ok());
        }
        assert!(build_rfkill_bluetooth_cmd(true, None).is_err());
        let mut other = rows[0].clone(); other.name = "hci1".into();
        assert!(build_rfkill_bluetooth_cmd(false, Some(&other)).is_err());
        assert!(build_set_adapter_power_cmds(true, &[rows[0].clone(), rows[0].clone()]).is_err());
    }

    #[test]
    fn bounded_scan_session_clamps_to_15s_and_stops_on_drop() {
        let now = Instant::now();
        let session = BluetoothScanSession::at(Duration::from_secs(99), now);
        let worker = session.worker();
        assert_eq!(worker.duration, Duration::from_secs(SCAN_TIMEOUT_SECS));
        assert_eq!(session.status_at(now), DiscoveryStatus::Starting);
        assert_eq!(session.status_at(now + SCAN_TOTAL_LIMIT),
            DiscoveryStatus::Terminal(DiscoveryOutcome::TimedOut));
        assert!(!worker.was_stopped());
        drop(session);
        assert!(worker.was_stopped(), "leaving the page cancels just this worker");
    }
}

#[cfg(test)]
mod w22_bluetooth_discovery_tests {
    use super::*;
    use super::tests::sample_rfkill;

    fn binding(request: &BluetoothDiscovery, connection: &str) -> DiscoveryBinding {
        DiscoveryBinding {
            generation: request.generation,
            adapter: "/org/bluez/hci0".into(),
            adapter_address: "02:00:00:00:00:01".into(),
            owner: ":1.100".into(),
            connection: connection.into(),
        }
    }

    #[test]
    fn worker_acknowledgement_is_the_only_origin_of_the_fifteen_second_window() {
        let t0 = Instant::now();
        let scan = BluetoothScanSession::at(Duration::from_secs(99), t0);
        let request = scan.worker();
        let binding = binding(&request, ":1.8");
        assert!(request.bind(binding.clone()));
        assert_eq!(scan.status_at(t0), DiscoveryStatus::Starting);
        assert_eq!(scan.status_at(t0 + Duration::from_secs(2)), DiscoveryStatus::Starting);
        let at = t0 + Duration::from_secs(3);
        let deadline = t0 + Duration::from_secs(18);
        assert_eq!(request.accept_started(&binding, at), Some(deadline));
        assert_eq!(scan.status_at(t0 + Duration::from_secs(5)),
            DiscoveryStatus::Started { at, deadline });
        assert_eq!(deadline.saturating_duration_since(t0 + Duration::from_secs(5)).as_secs(), 13);
        assert_eq!(request.accept_started(&binding, t0 + Duration::from_secs(5)), None);
        assert_eq!(scan.status_at(deadline), DiscoveryStatus::Stopping);
        assert!(request.claim_stop(&binding));
        assert!(!request.claim_stop(&binding));
        request.finish(DiscoveryOutcome::Ended);
        assert_eq!(scan.status_at(deadline), DiscoveryStatus::Terminal(DiscoveryOutcome::Ended));
    }

    #[test]
    fn old_generation_adapter_and_sender_events_cannot_touch_the_new_attempt() {
        let first = BluetoothScanSession::new_default();
        let a = first.worker();
        let old = binding(&a, ":1.8");
        assert!(a.bind(old.clone()));
        let second = BluetoothScanSession::new_default();
        let b = second.worker();
        let current = binding(&b, ":1.9");
        let mut foreign = current.clone();
        foreign.adapter = "/org/bluez/hci1".into();
        assert!(!b.bind(foreign));
        assert!(!b.bind(old.clone()));
        assert!(b.bind(current.clone()));
        let mut foreign_sender = current.clone();
        foreign_sender.connection = old.connection.clone();
        let mut foreign_owner = current.clone();
        foreign_owner.owner = ":1.101".into();
        assert!(old.adapter_removed("/org/bluez/hci0", true));
        assert!(!old.adapter_removed("/org/bluez/hci1", true));
        assert!(!old.adapter_removed("/org/bluez/hci0", false));
        assert!(old.owner_replaced("org.bluez", ":1.101"));
        assert!(!old.owner_replaced("org.bluez", &old.owner));
        a.finish(DiscoveryOutcome::AdapterChanged);
        for foreign in [&old, &foreign_sender, &foreign_owner] {
            assert!(!b.can_start(foreign));
            assert_eq!(b.accept_started(foreign, Instant::now()), None);
            assert!(!b.claim_stop(foreign));
        }
        let at = Instant::now();
        let deadline = b.accept_started(&current, at).unwrap();
        a.finish(DiscoveryOutcome::StopUnconfirmed);
        assert_eq!(first.status_at(Instant::now()), DiscoveryStatus::Terminal(DiscoveryOutcome::AdapterChanged));
        assert_eq!(second.status_at(Instant::now()), DiscoveryStatus::Started { at, deadline });
        assert!(b.claim_stop(&current));
        assert!(!a.claim_stop(&current));
    }

    #[tokio::test]
    async fn fake_bus_aborts_before_submit_and_blocked_rejected_and_expired_are_never_checked() {
        use std::future::{pending, ready};
        for outcome in [DiscoveryOutcome::Blocked, DiscoveryOutcome::Unavailable] {
            let scan = BluetoothScanSession::new_default();
            scan.worker().finish(outcome);
            assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Terminal(outcome));
        }
        let scan = BluetoothScanSession::new_default();
        let request = scan.worker();
        let target = binding(&request, ":1.8");
        assert!(request.bind(target.clone()));
        let result = drive_discovery(&request, &target, ready(false),
            async { panic!("a rejected Start must not send Stop") }, || {}).await;
        assert_eq!(result, DiscoveryOutcome::StartRejected);
        request.finish(result);
        assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Terminal(result));

        let scan = BluetoothScanSession::new_default();
        let request = scan.worker();
        let target = binding(&request, ":1.8");
        assert!(request.bind(target.clone()));
        scan.stop();
        assert_eq!(drive_discovery(&request, &target, async { panic!("already canceled") },
            async { panic!("not owned") }, || {}).await, DiscoveryOutcome::Cancelled);

        let request_time = Instant::now() - SCAN_START_LIMIT;
        let scan = BluetoothScanSession::at(Duration::from_secs(15), request_time);
        let request = scan.worker();
        let target = binding(&request, ":1.8");
        assert!(request.bind(target.clone()));
        assert_eq!(drive_discovery(&request, &target, pending(),
            async { panic!("cannot stop a timeout with no success") }, || {}).await,
            DiscoveryOutcome::StartTimedOut);
        assert_eq!(scan.status_at(request_time + SCAN_TOTAL_LIMIT),
            DiscoveryStatus::Terminal(DiscoveryOutcome::TimedOut));
    }

    fn scan_inventory(owner: &str, address: &str) -> BtForgetObservation {
        BtForgetObservation { owner: owner.into(), adapter: DEFAULT_ADAPTER.into(),
            adapter_address: Some(address.into()), powered: true, complete: true,
            target_path_present: false, witnesses: Vec::new() }
    }

    #[test]
    fn w53_bt_scan_request_requires_click_controller_before_start() {
        let mut rows = sample_rfkill();
        rows[0].soft_blocked = false;
        let a = scan_inventory(":1.100", "02:00:00:00:00:01");
        let b = scan_inventory(":1.101", "02:00:00:00:00:02");
        let origin = |inv: &BtForgetObservation| ScanOrigin::from_inventory(inv.scan_controller().as_ref(), &rows);
        assert!(a.witnesses.is_empty());
        let shown = origin(&a).unwrap();
        let mut unknown = scan_inventory(":1.100", "02:00:00:00:00:01");
        unknown.complete = false;
        assert!(origin(&unknown).is_some(), "device-level attribution is not controller identity");
        unknown.adapter_address = None;
        assert!(origin(&unknown).is_none());
        assert!(ScanOrigin::from_inventory(a.scan_controller().as_ref(), &[]).is_none());
        let mut changed_radio = rows.clone();
        changed_radio[0].index += 1;
        for (owner, address, radio) in [
            (":1.101", "02:00:00:00:00:01", rows.as_slice()),
            (":1.100", "02:00:00:00:00:02", rows.as_slice()),
            (":1.100", "02:00:00:00:00:01", changed_radio.as_slice()),
        ] {
            let visit = BluetoothScanSession::new_default();
            let req = visit.worker();
            let mut found = binding(&req, ":1.42");
            found.owner = owner.into(); found.adapter_address = address.into();
            assert_eq!(shown.bind_worker(radio, &req, found.clone()), Err(DiscoveryOutcome::AdapterChanged));
            assert!(!req.can_start(&found) && !req.claim_stop(&found));
            req.finish(DiscoveryOutcome::AdapterChanged);
            assert_eq!(visit.status_at(Instant::now()), DiscoveryStatus::Terminal(DiscoveryOutcome::AdapterChanged));
        }
        for inv in [a, b] {
            let visit = BluetoothScanSession::new_default();
            let req = visit.worker();
            let mut found = binding(&req, ":1.43");
            found.owner = inv.owner.clone(); found.adapter_address = inv.adapter_address.clone().unwrap();
            let clicked = origin(&inv).unwrap();
            assert_eq!(clicked.bind_worker(&rows, &req, found.clone()), Ok(()));
            assert!(clicked.bind_worker(&rows, &req, found.clone()).is_err());
            assert!(req.can_start(&found));
            assert_eq!(visit.status_at(Instant::now()), DiscoveryStatus::Starting);
            assert!(req.accept_started(&found, Instant::now()).is_some());
            assert!(req.claim_stop(&found));
            assert!(!req.claim_stop(&found));
        }
    }

    #[tokio::test]
    async fn fake_bus_late_start_on_cancel_or_leave_stops_only_its_own_connection_once() {
        use std::sync::atomic::AtomicUsize;
        for leave in [false, true] {
            let scan = BluetoothScanSession::new_default();
            let request = scan.worker();
            let own = binding(&request, ":1.8");
            let mut rows = sample_rfkill();
            rows[0].soft_blocked = false;
            let observed = scan_inventory(&own.owner, &own.adapter_address);
            let click = ScanOrigin::from_inventory(observed.scan_controller().as_ref(), &rows).unwrap();
            assert_eq!(click.bind_worker(&rows, &request, own.clone()), Ok(()));
            let other = BluetoothScanSession::new_default();
            let other_worker = other.worker();
            assert!(other_worker.bind(binding(&other_worker, ":1.9")));
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            let stops = AtomicUsize::new(0);
            let discovered = drive_discovery(&request, &own, async {
                entered_tx.send(()).unwrap();
                ack_rx.await.unwrap()
            }, async {
                assert_eq!(stops.fetch_add(1, AtomicOrdering::Relaxed), 0);
                assert_eq!(own.connection, ":1.8");
                leave
            }, || {});
            let cancel = async {
                entered_rx.await.unwrap();
                assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Starting);
                if leave { drop(scan); } else {
                    scan.stop();
                    assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Stopping);
                }
                ack_tx.send(true).unwrap();
            };
            let (status, ()) = tokio::join!(discovered, cancel);
            assert_eq!(status, if leave { DiscoveryOutcome::Cancelled } else { DiscoveryOutcome::StopUnconfirmed });
            request.finish(status);
            assert_eq!(stops.load(AtomicOrdering::Relaxed), 1);
            assert!(!request.claim_stop(&own));
            assert_eq!(other.status_at(Instant::now()), DiscoveryStatus::Starting);
        }
    }
}

#[cfg(test)]
mod wave8_pair_tests {
    use super::*;

    #[test]
    fn comparison_format_and_one_shot_delivery() {
        assert_eq!(format_passkey_six_digits(42), "000 042");
        assert_eq!(format_passkey_six_digits(123456), "123 456");
        let session = BtPairSession::new("AA:BB:CC:DD:EE:FF".into(), "fixture".into());
        assert!(session.visible_prompt().is_none()); // No prompt until BlueZ requests one.
        assert!(session.request(BtPairPromptKind::ConfirmPasskey(1_000_000)).is_none());
        let mut rx = session.request(BtPairPromptKind::ConfirmPasskey(42)).unwrap();
        let prompt = session.visible_prompt().unwrap();
        assert_eq!(prompt.mac, session.mac); assert_eq!(prompt.kind, BtPairPromptKind::ConfirmPasskey(42));
        assert!(session.request(BtPairPromptKind::ConfirmPasskey(17)).is_none());
        assert!(!session.answer(prompt.id + 1, BtPairDecision::Confirm));
        assert!(session.answer(prompt.id, BtPairDecision::Confirm));
        assert_eq!(rx.try_recv(), Ok(BtPairDecision::Confirm));
        assert!(!session.answer(prompt.id, BtPairDecision::Confirm));
        assert!(session.visible_prompt().is_none());
    }

    #[test]
    fn w52_pair_cancel_requires_our_outstanding_dispatch_and_same_unpaired_device() {
        let expected = BtDeviceWitness {
            owner: ":1.42".into(),
            adapter: "hci0".into(),
            adapter_address: "02:00:00:00:00:01".into(),
            path: "/org/bluez/hci0/dev_02_00_00_00_00_02".into(),
            mac: "02:00:00:00:00:02".into(),
            address_type: "public".into(),
            paired: false,
            connected: false,
        };
        let mut dispatch = PairDispatch::default();
        assert!(!dispatch.claim_cancel(&expected, Some(&expected)));
        dispatch.begin();
        dispatch.reply();
        assert!(!dispatch.claim_cancel(&expected, Some(&expected)));

        let mut foreign = expected.clone();
        foreign.owner = ":1.43".into();
        let mut other = expected.clone();
        other.path.push_str("_DIFFERENT");
        let mut paired = expected.clone();
        paired.paired = true;
        for current in [None, Some(&foreign), Some(&other), Some(&paired)] {
            dispatch.begin();
            assert!(!dispatch.claim_cancel(&expected, current));
            assert!(!dispatch.claim_cancel(&expected, Some(&expected)));
        }

        let mut current = expected.clone();
        current.connected = true;
        dispatch.begin();
        assert!(dispatch.claim_cancel(&expected, Some(&current)));
        assert!(!dispatch.claim_cancel(&expected, Some(&current)));
    }

    #[test]
    fn w52_pair_scope_retirement_clears_prompt_and_cannot_reopen_it() {
        let (_, session) = selected_fixture();
        let mut response = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let prompt = session.visible_prompt().unwrap();
        assert!(!session.target_retired());

        session.retire_target();
        assert!(session.target_retired());
        assert_eq!(response.try_recv(), Ok(BtPairDecision::Cancel));
        assert!(session.visible_prompt().is_none());
        assert!(!session.answer(prompt.id, BtPairDecision::Confirm));
        assert!(!session.finish_pair());
    }

    #[test]
    fn daemon_cancel_and_expiry_do_not_leave_a_confirmable_request() {
        for expired in [false, true] {
            let session = BtPairSession::new("AA:BB:CC:DD:EE:FF".into(), "fixture".into());
            let mut rx = session.request(BtPairPromptKind::ConfirmPasskey(0)).unwrap();
            let id = session.visible_prompt().unwrap().id;
            if expired {
                let mut state = session.locked();
                let now = state.visible_at + PAIR_PROMPT_TIMEOUT;
                state.visible_at = now;
                BtPairSession::expire(&mut state, now);
            } else { session.cancel(); }
            assert_eq!(rx.try_recv(), Ok(BtPairDecision::Cancel));
            assert!(session.visible_prompt().is_none());
            assert!(!session.answer(id, BtPairDecision::Confirm));
        }
    }

    pub(super) fn selected_fixture() -> (PairBinding, Arc<BtPairSession>) {
        (PairBinding { owner: ":1.42".into(), device: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".into() },
         BtPairSession::new("AA:BB:CC:DD:EE:FF".into(), "fixture".into()))
    }

    #[test]
    fn justworks_requires_the_pinned_sender_exact_path_and_explicit_decision() {
        use BtPairPromptKind::AuthorizeJustWorks;
        for choice in [BtPairDecision::Confirm, BtPairDecision::Reject] {
            let (binding, session) = selected_fixture();
            let selected = binding.device.as_str();
            for (sender, device) in [(None, selected), (Some(":1.43"), selected),
                (Some("org.bluez"), selected),
                (Some(":1.42"), "/org/bluez/hci1/dev_AA_BB_CC_DD_EE_FF"),
                (Some(":1.42"), "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_00")] {
                assert!(binding.request(sender, device, &session, AuthorizeJustWorks).is_none());
                assert!(!binding.display(sender, device, &session, 42, 0));
                assert!(session.visible_prompt().is_none());
            }
            let mut rx = binding.request(Some(":1.42"), selected, &session, AuthorizeJustWorks).unwrap();
            assert!(rx.try_recv().is_err()); // No silent success before a user decision.
            let p = session.visible_prompt().unwrap();
            assert_eq!(p.kind, AuthorizeJustWorks);
            assert!(!session.finish_pair()); // A pending decision is not a completed Pair.
            assert!(!binding.display(Some(":1.42"), selected, &session, 42, 0));
            assert!(session.answer(p.id, choice.clone()));
            assert_eq!(rx.try_recv(), Ok(choice.clone()));
            assert_eq!(session.active(), choice == BtPairDecision::Confirm);
            assert!(binding.request(Some(":1.42"), selected, &session, AuthorizeJustWorks).is_none());
        }
    }

    #[test]
    fn w52_native_pair_terminal_reason_is_exact_and_first_wins() {
        use BtNativeFailure::*;
        for (choice, reason) in [(BtPairDecision::Reject, Rejected), (BtPairDecision::Cancel, Cancelled)] {
            let (_, session) = selected_fixture();
            let mut rx = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
            let id = session.visible_prompt().unwrap().id;
            assert!(session.answer(id, choice.clone()));
            assert_eq!(rx.try_recv(), Ok(choice));
            assert_eq!(session.failure(), Some(reason));
            session.retire_target();
            session.cancel();
            assert_eq!(session.failure(), Some(reason));
            assert!(!session.answer(id, BtPairDecision::Confirm));
        }
        for reason in [Cancelled, TargetChanged] {
            let (_, session) = selected_fixture();
            let mut rx = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
            let id = session.visible_prompt().unwrap().id;
            assert!(!session.answer_cancelled(id + 1));
            assert!(session.failure().is_none());
            assert!(if reason == Cancelled { session.answer_cancelled(id) } else { session.answer_unavailable(id) });
            assert_eq!(rx.try_recv(), Ok(BtPairDecision::Reject)); // unchanged native reply
            assert_eq!(session.failure(), Some(reason));
        }
        let (_, session) = selected_fixture();
        let mut rx = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let mut state = session.locked();
        let now = state.pending.as_ref().unwrap().0.requested_at + PAIR_PROMPT_TIMEOUT;
        state.visible_at = now;
        BtPairSession::expire(&mut state, now);
        drop(state);
        assert_eq!(rx.try_recv(), Ok(BtPairDecision::Cancel));
        assert_eq!(session.failure(), Some(PromptExpired));
        session.fail_with(TimedOut);
        assert_eq!(session.failure(), Some(PromptExpired));

        let (_, session) = selected_fixture();
        let mut rx = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
        session.retire_target_with(PermissionDenied);
        assert_eq!(rx.try_recv(), Ok(BtPairDecision::Cancel));
        assert!(session.target_retired());
        assert_eq!(session.failure(), Some(PermissionDenied));
        let (_, session) = selected_fixture();
        session.observe_connection(None);
        assert_eq!(session.failure(), Some(TargetChanged));
    }

    #[test]
    fn w52_native_error_name_preserves_unknown_and_explicit_faults() {
        use BtNativeFailure::*;
        for (name, reason) in [
            ("org.bluez.Error.AuthenticationRejected", Rejected),
            ("org.bluez.Error.AuthenticationCanceled", Cancelled),
            ("org.bluez.Error.AuthenticationTimeout", TimedOut),
            ("org.bluez.Error.NotAuthorized", PermissionDenied),
            ("org.freedesktop.DBus.Error.AccessDenied", PermissionDenied),
            ("org.freedesktop.DBus.Error.NameHasNoOwner", DaemonNotRunning),
            ("org.freedesktop.DBus.Error.UnknownObject", TargetChanged),
            ("org.bluez.Error.Failed", Failed),
            ("Fake.PermissionDenied", Failed),
        ] { assert_eq!(classify_bt_error_name(name), reason); }
        assert_eq!(BtNativeFailure::from("permission denied"), Failed);
    }

    #[test]
    fn input_formats_are_exact_and_never_logged() {
        use BtPairPromptKind::{RequestPasskey, RequestPinCode};
        for (text, expected) in [("000000",0), ("000042",42), ("999999",999999)] {
            assert_eq!(RequestPasskey.submit(text.into()), Some(BtPairDecision::SubmitPasskey(expected)));
        }
        for bad in ["", "12345", "1234567", "１２３４５６", "+12345", "12 345"] {
            assert!(RequestPasskey.submit(bad.into()).is_none());
        }
        for pin in [" ", "A", "qA!9", "1234567890abcdef"] {
            assert_eq!(RequestPinCode.submit(pin.into()), Some(BtPairDecision::SubmitPin(pin.into())));
        }
        for bad in ["", "1234567890abcdef0", "x\n", "x\0", "é"] { assert!(RequestPinCode.submit(bad.into()).is_none()); }
        for (v, raw) in [(format!("{:?}", BtPairDecision::SubmitPin("private-fixture".into())), "private-fixture"),
            (format!("{:?}", BtPairDecision::SubmitPasskey(654321)), "654321"),
            (format!("{:?}", BtPairPromptKind::ConfirmPasskey(654321)), "654321"),
            (format!("{:?}", BtPairPromptKind::DisplayPasskey { passkey: 654321, entered: 3 }), "654321")] {
            assert!(v.contains("redacted") && !v.contains(raw));
        }
    }

    #[test]
    fn input_needs_exact_binding_kind_id_and_explicit_submission() {
        use BtPairPromptKind::{RequestPasskey, RequestPinCode};
        for (kind, code) in [(RequestPasskey, "012345"), (RequestPinCode, "Fixture 1!")] {
            let (binding, session) = selected_fixture();
            assert!(binding.request(Some(":1.999"), &binding.device, &session, kind).is_none());
            assert!(binding.request(Some(":1.42"), "/other", &session, kind).is_none());
            let mut rx = binding.request(Some(":1.42"), &binding.device, &session, kind).unwrap();
            let id = session.visible_prompt().unwrap().id;
            let draft = session.take_entry(id).unwrap();
            assert!(session.return_entry(id, draft));
            assert!(!session.answer(id + 1, kind.submit(code.to_owned()).unwrap()));
            assert!(!session.answer(id, BtPairDecision::Confirm));
            assert!(!session.answer(id, BtPairDecision::SubmitPin("".into())));
            assert!(!session.answer(id, BtPairDecision::SubmitPasskey(1_000_000)));
            let wrong = if kind == RequestPinCode { BtPairDecision::SubmitPasskey(12) } else { BtPairDecision::SubmitPin("012345".into()) };
            assert!(!session.answer(id, wrong));
            assert!(rx.try_recv().is_err());
            assert!(session.answer(id, kind.submit(code.to_owned()).unwrap()));
            assert_eq!(rx.try_recv().ok(), kind.submit(code.to_owned()));
            assert!(session.take_entry(id).is_none());
            assert!(session.finish_pair());
        }
    }

    #[test]
    fn canceled_or_timed_out_input_cannot_restore_draft_or_pair() {
        use BtPairPromptKind::{RequestPasskey,RequestPinCode};
        for kind in [RequestPasskey, RequestPinCode] {
            for timeout in [false, true] {
                let (_, session) = super::wave8_pair_tests::selected_fixture();
                let mut rx = session.request(kind).unwrap();
                let id = session.visible_prompt().unwrap().id;
                let mut draft = session.take_entry(id).unwrap();
                draft.text.push_str("000012"); draft.editing = true;
                if timeout {
                    let mut s = session.locked();
                    let now = Instant::now();
                    s.pending.as_mut().unwrap().0.requested_at = now - PAIR_PROMPT_TIMEOUT;
                    BtPairSession::expire(&mut s, now);
                } else { assert!(session.answer(id, BtPairDecision::Reject)); }
                assert_eq!(rx.try_recv(), Ok(if timeout { BtPairDecision::Cancel } else { BtPairDecision::Reject }));
                assert!(!session.return_entry(id, draft));
                assert!(!session.active() && !session.finish_pair());
            }
        }
    }

    #[test]
    fn keyboard_updates_keep_id_and_deadline_and_cannot_approve_pairing() {
        use BtPairPromptKind::{AuthorizeJustWorks, DisplayPasskey};
        let (binding, session) = selected_fixture();
        let show = |key, entered| binding.display(Some(":1.42"), &binding.device, &session, key, entered);
        assert!(!show(1_000_000, 0)); assert!(!show(42, 7));
        assert!(show(42, 0));
        let first = session.visible_prompt().unwrap();
        for entered in [1, 4, 3, 6, 6] {
            assert!(show(42, entered));
            let updated = session.visible_prompt().unwrap();
            assert_eq!((updated.id, updated.requested_at), (first.id, first.requested_at));
            assert_eq!(updated.kind, DisplayPasskey { passkey: 42, entered });
        }
        assert!(!show(43, 1)); assert!(!show(42, 7));
        assert!(!session.answer(first.id + 1, BtPairDecision::Reject));
        assert!(!session.answer(first.id, BtPairDecision::Confirm));
        assert!(session.request(AuthorizeJustWorks).is_none());
        assert!(session.answer(first.id, BtPairDecision::Reject));
        assert!(!session.active()); assert!(session.visible_prompt().is_none()); assert!(!show(42, 0));
    }

    #[test]
    fn expired_display_or_abandoned_decision_cannot_finish_pairing() {
        let (_, session) = selected_fixture();
        assert!(session.display(42, 0)); assert!(session.display(42, 5));
        let mut state = session.locked();
        let now = state.pending.as_ref().unwrap().0.requested_at + PAIR_PROMPT_TIMEOUT;
        state.visible_at = now;
        BtPairSession::expire(&mut state, now);
        drop(state);
        assert!(!session.finish_pair()); assert!(session.visible_prompt().is_none());

        let (_, session) = selected_fixture();
        let rx = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let id = session.visible_prompt().unwrap().id;
        drop(rx);
        assert!(!session.answer(id, BtPairDecision::Confirm)); assert!(!session.active());
    }

    #[test]
    fn daemon_dismisses_keyboard_but_only_device_pair_can_finish_it() {
        let (binding, session) = selected_fixture();
        assert!(binding.display(Some(":1.42"), &binding.device, &session, 0, 0));
        session.daemon_cancel(); session.daemon_cancel();
        assert!(session.visible_prompt().is_none()); assert!(session.active());
        assert!(!session.display(0, 1)); // Cannot resurrect the original challenge.
        assert!(session.finish_pair());
        session.daemon_cancel(); // Late Cancel after Device1.Pair is only dismissal.
        assert!(session.active()); assert!(session.visible_prompt().is_none());
        session.cancel(); assert!(!session.finish_pair());
    }

    #[test]
    fn cancel_and_view_loss_clear_authorization_or_keyboard_progress() {
        for keyboard in [false, true] {
            let (_, session) = super::wave8_pair_tests::selected_fixture();
            if keyboard { assert!(session.display(42, 0)); }
            let mut response = (!keyboard).then(|| session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap());
            let id = session.visible_prompt().unwrap().id;
            {
                let mut s = session.locked();
                let now = s.visible_at + PAIR_VIEW_LEASE;
                BtPairSession::expire(&mut s, now);
            }
            assert!(!session.active()); assert!(session.visible_prompt().is_none());
            assert!(!session.answer(id, BtPairDecision::Confirm)); assert!(!session.display(42, 3));
            if let Some(rx) = response.as_mut() { assert_eq!(rx.try_recv(), Ok(BtPairDecision::Cancel)); }
        }
        let (_, session) = selected_fixture();
        let mut rx = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
        session.daemon_cancel();
        assert_eq!(rx.try_recv(), Ok(BtPairDecision::Cancel)); assert!(!session.active());
    }

    fn unpaired_witness(owner: &str, mac: &str, path: &str, address_type: &str) -> BtDeviceWitness {
        BtDeviceWitness {
            owner: owner.into(),
            adapter: "hci0".into(),
            adapter_address: "02:00:00:00:00:01".into(),
            path: path.into(),
            mac: mac.into(),
            address_type: address_type.into(),
            paired: false,
            connected: false,
        }
    }

    #[tokio::test]
    async fn m27r_daemon_restart_reused_path_retires_old_prompt_and_recovers_on_new_owner() {
        use std::{cell::Cell, future::ready};
        let mac = "02:00:00:00:00:02";
        let path = "/org/bluez/hci0/dev_02_00_00_00_00_02";
        let old_witness = unpaired_witness(":1.42", mac, path, "public");
        let old_binding = PairBinding { owner: old_witness.owner.clone(), device: old_witness.path.clone() };
        let session1 = BtPairSession::new(mac.into(), "Odin Gamepad".into());
        let mut dispatch = PairDispatch::default();
        dispatch.begin();
        let mut rx1 = old_binding.request(Some(":1.42"), path, &session1, BtPairPromptKind::ConfirmPasskey(424_242)).unwrap();
        let prompt1 = session1.visible_prompt().unwrap();

        // BlueZ restarts and reuses the exact same Device1 path under a new unique owner.
        assert!(ends_bt_device_scope(&old_witness, "/org/bluez/hci0",
            BtDeviceScopeEvent::OwnerChanged { service: "org.bluez", current: "" }));
        let restarted = unpaired_witness(":1.43", mac, path, "public");
        let scope_lost = while_bt_device_scope(async {
            assert!(ends_bt_device_scope(&old_witness, "/org/bluez/hci0",
                BtDeviceScopeEvent::OwnerChanged { service: "org.bluez", current: ":1.43" }));
        }, ready(restarted.clone())).await;
        assert!(scope_lost.is_none());
        session1.retire_target();

        assert!(session1.target_retired());
        assert!(!session1.active());
        assert_eq!(session1.failure(), Some(BtNativeFailure::TargetChanged));
        assert_eq!(rx1.try_recv(), Ok(BtPairDecision::Cancel));
        assert!(session1.visible_prompt().is_none());
        assert!(!session1.answer(prompt1.id, BtPairDecision::Confirm));
        assert!(old_binding.request(Some(":1.43"), path, &session1, BtPairPromptKind::ConfirmPasskey(424_242)).is_none());
        assert!(!dispatch.claim_cancel(&old_witness, Some(&restarted)));
        let probes = Cell::new(0);
        assert_eq!(confirm_bound_device_state(&old_witness, BtDeviceReadback::Pair, || {
            probes.set(probes.get() + 1);
            let mut paired = restarted.clone();
            paired.paired = true;
            ready(Ok(paired))
        }).await, Err(BtNativeFailure::TargetChanged));
        assert_eq!(probes.get(), 1);

        // Recovery: fresh observation on :1.43 opens a new session on the reused path.
        let new_binding = PairBinding { owner: restarted.owner.clone(), device: restarted.path.clone() };
        let session2 = BtPairSession::new(mac.into(), "Odin Gamepad".into());
        let mut rx2 = new_binding.request(Some(":1.43"), path, &session2, BtPairPromptKind::ConfirmPasskey(515_151)).unwrap();
        let prompt2 = session2.visible_prompt().unwrap();
        assert_ne!(prompt1.id, prompt2.id);
        assert!(!session2.answer(prompt1.id, BtPairDecision::Confirm));
        assert!(session2.answer(prompt2.id, BtPairDecision::Confirm));
        assert_eq!(rx2.try_recv(), Ok(BtPairDecision::Confirm));
        assert!(session2.finish_pair());
        let mut paired = restarted.clone();
        paired.paired = true;
        assert_eq!(confirm_bound_device_state(&restarted, BtDeviceReadback::Pair, || ready(Ok(paired.clone()))).await, Ok(paired));
        assert!(!session2.target_retired());
        assert_eq!(session2.failure(), None);
    }

    #[tokio::test]
    async fn m27r_same_name_replacement_isolates_prompt_cancel_and_readback() {
        use std::{cell::Cell, future::ready};
        let dev_a = unpaired_witness(":1.42", "02:00:00:00:00:02", "/org/bluez/hci0/dev_02_00_00_00_00_02", "public");
        let dev_b = unpaired_witness(":1.42", "02:00:00:00:00:03", "/org/bluez/hci0/dev_02_00_00_00_00_03", "public");
        let random_a = unpaired_witness(":1.42", "02:00:00:00:00:02", "/org/bluez/hci0/dev_02_00_00_00_00_02", "random");
        let binding_a = PairBinding { owner: dev_a.owner.clone(), device: dev_a.path.clone() };
        let session_a = BtPairSession::new(dev_a.mac.clone(), "Odin Gamepad".into());

        // Neighbor with the same display name cannot interrupt or inject into A's pairing.
        assert!(!ends_bt_device_scope(&dev_a, "/org/bluez/hci0",
            BtDeviceScopeEvent::Removed { path: &dev_b.path, adapter: false, device: true }));
        assert!(binding_a.request(Some(":1.42"), &dev_b.path, &session_a, BtPairPromptKind::AuthorizeJustWorks).is_none());
        let mut rx_a = binding_a.request(Some(":1.42"), &dev_a.path, &session_a, BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let prompt_a = session_a.visible_prompt().unwrap();

        // Device A is removed and replaced by same-name Device B (or random-address twin).
        assert!(ends_bt_device_scope(&dev_a, "/org/bluez/hci0",
            BtDeviceScopeEvent::Removed { path: &dev_a.path, adapter: false, device: true }));
        session_a.retire_target();
        assert_eq!(rx_a.try_recv(), Ok(BtPairDecision::Cancel));
        assert!(session_a.target_retired());
        assert!(dev_a.select_current(vec![dev_b.clone()], false).is_none());
        assert!(dev_a.select_current(vec![random_a.clone()], false).is_none());

        for replacement in [&dev_b, &random_a] {
            let mut dispatch = PairDispatch::default();
            dispatch.begin();
            assert!(!dispatch.claim_cancel(&dev_a, Some(replacement)));
            let probes = Cell::new(0);
            let mut paired = replacement.clone();
            paired.paired = true;
            assert_eq!(confirm_bound_device_state(&dev_a, BtDeviceReadback::Pair, || {
                probes.set(probes.get() + 1);
                ready(Ok(paired.clone()))
            }).await, Err(BtNativeFailure::TargetChanged));
            assert_eq!(probes.get(), 1);
        }

        // Selecting the same-name replacement B starts an isolated session.
        let binding_b = PairBinding { owner: dev_b.owner.clone(), device: dev_b.path.clone() };
        let session_b = BtPairSession::new(dev_b.mac.clone(), "Odin Gamepad".into());
        let mut rx_b = binding_b.request(Some(":1.42"), &dev_b.path, &session_b, BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let prompt_b = session_b.visible_prompt().unwrap();
        assert!(!session_b.answer(prompt_a.id, BtPairDecision::Confirm));
        assert!(session_b.answer(prompt_b.id, BtPairDecision::Confirm));
        assert_eq!(rx_b.try_recv(), Ok(BtPairDecision::Confirm));
        assert!(session_b.finish_pair());
        assert!(!session_b.target_retired());
    }

    #[tokio::test]
    async fn m27r_mid_pair_disappearance_reports_temporary_error_and_recovers() {
        use std::future::ready;
        let mac = "02:00:00:00:00:04";
        let path = "/org/bluez/hci0/dev_02_00_00_00_00_04";
        let expected = unpaired_witness(":1.42", mac, path, "public");
        let binding = PairBinding { owner: expected.owner.clone(), device: expected.path.clone() };
        let session1 = BtPairSession::new(mac.into(), "Pocket Keyboard".into());
        let mut dispatch = PairDispatch::default();
        dispatch.begin();

        let mut rx1 = binding.request(Some(":1.42"), path, &session1, BtPairPromptKind::RequestPasskey).unwrap();
        let prompt1 = session1.visible_prompt().unwrap();
        let mut draft1 = session1.take_entry(prompt1.id).unwrap();
        draft1.text.push_str("654321");

        // Device disappears mid-pairing: temporary TargetChanged error, no CancelPairing, no revival.
        let reason = classify_bt_error_name("org.freedesktop.DBus.Error.UnknownObject");
        assert_eq!(reason, BtNativeFailure::TargetChanged);
        assert_eq!(classify_bt_error_name("org.bluez.Error.DoesNotExist"), BtNativeFailure::TargetChanged);
        session1.retire_target_with(reason);
        assert_eq!(rx1.try_recv(), Ok(BtPairDecision::Cancel));
        assert!(session1.target_retired());
        assert!(!session1.active());
        assert_eq!(session1.failure(), Some(BtNativeFailure::TargetChanged));
        assert!(!session1.return_entry(prompt1.id, draft1));
        assert!(!dispatch.claim_cancel(&expected, None));
        assert!(!session1.finish_pair());
        assert_eq!(session1.accept_live_sample(Some(true), Instant::now()), Err(BtNativeFailure::TargetChanged));

        // Reappearance clears stale inventory flags and allows a clean recovery session.
        let inventory = parse_bluetoothctl_devices(concat!(
            "Device 02:00:00:00:00:04 Pocket Keyboard\n",
            "[CHG] Device 02:00:00:00:00:04 Paired: yes\n",
            "[DEL] Device 02:00:00:00:00:04 Pocket Keyboard\n",
            "[CHG] Device 02:00:00:00:00:04 Connected: yes\n",
            "[NEW] Device 02:00:00:00:00:04 Pocket Keyboard\n",
        ));
        assert_eq!(inventory.len(), 1);
        assert!(!inventory[0].paired && !inventory[0].connected);

        let session2 = BtPairSession::new(mac.into(), "Pocket Keyboard".into());
        assert!(session2.active() && !session2.target_retired() && session2.failure().is_none());
        let mut rx2 = binding.request(Some(":1.42"), path, &session2, BtPairPromptKind::RequestPasskey).unwrap();
        let prompt2 = session2.visible_prompt().unwrap();
        let mut draft2 = session2.take_entry(prompt2.id).unwrap();
        assert!(draft2.text.is_empty());
        draft2.text.push_str("123456");
        assert!(session2.return_entry(prompt2.id, draft2));
        assert!(session2.answer(prompt2.id, BtPairDecision::SubmitPasskey(123_456)));
        assert_eq!(rx2.try_recv(), Ok(BtPairDecision::SubmitPasskey(123_456)));
        assert!(session2.finish_pair());
        let mut paired = expected.clone();
        paired.paired = true;
        assert_eq!(confirm_bound_device_state(&expected, BtDeviceReadback::Pair, || ready(Ok(paired.clone()))).await, Ok(paired));
        assert_eq!(session2.accept_live_sample(Some(false), Instant::now()), Ok(()));
        assert!(!session2.target_retired());
    }

    #[test]
    fn m27r_cancelled_authorization_never_replays_and_returns_to_current_device() {
        let expected = unpaired_witness(":1.42", "AA:BB:CC:DD:EE:FF", "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF", "public");
        for kind in [BtPairPromptKind::AuthorizeJustWorks, BtPairPromptKind::ConfirmPasskey(135_790)] {
            // User-cancelled authorization does not retire the current device row and cannot replay.
            let (binding, session) = selected_fixture();
            let mut dispatch = PairDispatch::default();
            dispatch.begin();
            let mut rx = binding.request(Some(":1.42"), &binding.device, &session, kind).unwrap();
            let id = session.visible_prompt().unwrap().id;
            assert!(session.answer_cancelled(id));
            assert_eq!(rx.try_recv(), Ok(BtPairDecision::Reject));
            assert!(!session.active());
            assert!(!session.target_retired());
            assert_eq!(session.failure(), Some(BtNativeFailure::Cancelled));
            assert!(!session.answer(id, BtPairDecision::Confirm));
            assert!(binding.request(Some(":1.42"), &binding.device, &session, kind).is_none());
            assert!(!session.finish_pair());
            assert_eq!(session.accept_live_sample(Some(true), Instant::now()), Err(BtNativeFailure::Cancelled));
            assert!(dispatch.claim_cancel(&expected, Some(&expected)));
            assert!(!dispatch.claim_cancel(&expected, Some(&expected)));

            // Pre-prompt cancel also blocks any late authorization request while keeping current device.
            let (binding, pre_cancelled) = selected_fixture();
            pre_cancelled.cancel();
            assert!(!pre_cancelled.target_retired());
            assert_eq!(pre_cancelled.failure(), Some(BtNativeFailure::Cancelled));
            assert!(binding.request(Some(":1.42"), &binding.device, &pre_cancelled, kind).is_none());

            // Confirming keeps the session on the current device (not retired).
            let (binding, confirmed) = selected_fixture();
            let mut rx = binding.request(Some(":1.42"), &binding.device, &confirmed, kind).unwrap();
            let id = confirmed.visible_prompt().unwrap().id;
            assert!(confirmed.answer(id, BtPairDecision::Confirm));
            assert_eq!(rx.try_recv(), Ok(BtPairDecision::Confirm));
            assert!(confirmed.visible_prompt().is_none());
            assert!(confirmed.active() && !confirmed.target_retired() && confirmed.failure().is_none());
            assert!(confirmed.finish_pair());
        }
    }

    #[test]
    fn m27r_replaced_display_code_and_prompt_never_reuse_old_input() {
        use BtPairPromptKind::{DisplayPasskey, RequestPasskey, RequestPinCode};
        // Active DisplayPasskey cannot be replaced in-place or answered as text input.
        let (binding, display_old) = selected_fixture();
        assert!(binding.display(Some(":1.42"), &binding.device, &display_old, 111_111, 0));
        assert!(binding.display(Some(":1.42"), &binding.device, &display_old, 111_111, 4));
        let old_display_id = display_old.visible_prompt().unwrap().id;
        assert!(!binding.display(Some(":1.42"), &binding.device, &display_old, 222_222, 0));
        assert!(display_old.take_entry(old_display_id).is_none());
        assert!(!display_old.answer(old_display_id, BtPairDecision::SubmitPasskey(111_111)));
        assert!(!display_old.answer(old_display_id, BtPairDecision::Confirm));
        assert!(display_old.answer_cancelled(old_display_id));
        assert!(!display_old.target_retired());

        // Replacement DisplayPasskey session starts at 0 entered digits and ignores old prompt ID.
        let (binding, display_new) = selected_fixture();
        assert!(binding.display(Some(":1.42"), &binding.device, &display_new, 222_222, 0));
        let new_display = display_new.visible_prompt().unwrap();
        assert_ne!(new_display.id, old_display_id);
        assert_eq!(new_display.kind, DisplayPasskey { passkey: 222_222, entered: 0 });
        assert!(!display_new.answer_cancelled(old_display_id));
        assert!(display_new.active());

        // Replaced input prompts never carry over an old draft or accept the previous prompt ID.
        for kind in [RequestPasskey, RequestPinCode] {
            let (binding, first) = selected_fixture();
            let mut rx1 = binding.request(Some(":1.42"), &binding.device, &first, kind).unwrap();
            let id1 = first.visible_prompt().unwrap().id;
            let mut old_draft = first.take_entry(id1).unwrap();
            old_draft.text.push_str("111111");
            old_draft.editing = true;
            assert!(first.answer_cancelled(id1));
            assert_eq!(rx1.try_recv(), Ok(BtPairDecision::Reject));
            assert!(!first.return_entry(id1, old_draft));

            let (binding, second) = selected_fixture();
            let mut rx2 = binding.request(Some(":1.42"), &binding.device, &second, kind).unwrap();
            let id2 = second.visible_prompt().unwrap().id;
            assert_ne!(id1, id2);
            let mut stale = PairEntry { text: "111111".into(), editing: true };
            assert!(!second.return_entry(id1, stale));
            stale = PairEntry { text: "111111".into(), editing: true };
            assert!(!second.return_entry(id2, stale));
            let fresh_draft = second.take_entry(id2).unwrap();
            assert!(fresh_draft.text.is_empty() && !fresh_draft.editing);
            assert!(second.return_entry(id2, fresh_draft));
            let payload = kind.submit("222222".into()).unwrap();
            assert!(!second.answer(id1, payload.clone()));
            assert!(second.answer(id2, payload.clone()));
            assert_eq!(rx2.try_recv(), Ok(payload));
            assert!(!second.target_retired());
        }
    }

    #[test]
    fn m27v_out_of_order_cancel_and_new_request_reflect_current_device() {
        use BtPairPromptKind::{AuthorizeJustWorks, ConfirmPasskey, DisplayPasskey, RequestPasskey, RequestPinCode};
        let mac_a = "02:00:00:00:00:0a";
        let canonical_a = "02:00:00:00:00:0A";
        let path_a = "/org/bluez/hci0/dev_02_00_00_00_00_0A";
        let mac_b = "02:00:00:00:00:0B";
        let path_b = "/org/bluez/hci0/dev_02_00_00_00_00_0B";

        // Session normalizes lowercase MAC and strips control chars / blank names to current identity.
        let sanitized = BtPairSession::new(mac_a.into(), " \u{001b}\n ".into());
        assert_eq!(sanitized.mac, canonical_a);
        let binding_a_old = PairBinding { owner: ":1.42".into(), device: path_a.into() };
        let mut rx_san = binding_a_old.request(Some(":1.42"), path_a, &sanitized, AuthorizeJustWorks).unwrap();
        let prompt_san = sanitized.visible_prompt().unwrap();
        assert_eq!(prompt_san.mac, canonical_a);
        assert_eq!(prompt_san.device_name, canonical_a);
        assert!(sanitized.answer_cancelled(prompt_san.id));
        assert_eq!(rx_san.try_recv(), Ok(BtPairDecision::Reject));

        // Out-of-order daemon cancel before any prompt arrives fails closed and blocks late prompts/displays.
        for kind in [AuthorizeJustWorks, ConfirmPasskey(123_456), RequestPasskey, RequestPinCode] {
            let early = BtPairSession::new(canonical_a.into(), "#1 · Odin Gamepad".into());
            assert!(!binding_a_old.cancel(Some(":1.43"), &early));
            assert!(!binding_a_old.cancel(Some("org.bluez"), &early));
            assert!(!binding_a_old.cancel(None, &early));
            assert!(early.active());
            assert!(binding_a_old.cancel(Some(":1.42"), &early));
            assert!(!early.active());
            assert!(!early.target_retired());
            assert_eq!(early.failure(), Some(BtNativeFailure::Cancelled));
            assert!(binding_a_old.request(Some(":1.42"), path_a, &early, kind).is_none());
            assert!(!binding_a_old.display(Some(":1.42"), path_a, &early, 123_456, 0));
        }

        // DisplayPasskey user Cancel racing after daemon_cancel (or finish_pair) still cancels
        // this exact session while rejecting stale/wrong IDs and Confirm.
        for finish_first in [false, true] {
            let session = BtPairSession::new(canonical_a.into(), "#1 · Odin Gamepad".into());
            assert!(binding_a_old.display(Some(":1.42"), path_a, &session, 654_321, 2));
            let prompt = session.visible_prompt().unwrap();
            assert_eq!(prompt.mac, canonical_a);
            assert_eq!(prompt.device_name, "#1 · Odin Gamepad");
            assert_eq!(prompt.kind, DisplayPasskey { passkey: 654_321, entered: 2 });
            if finish_first {
                assert!(session.finish_pair());
            } else {
                assert!(binding_a_old.cancel(Some(":1.42"), &session));
            }
            assert!(session.visible_prompt().is_none());
            assert!(session.active());
            assert!(!session.answer_cancelled(prompt.id + 1));
            assert!(!session.answer(prompt.id, BtPairDecision::Confirm));
            assert!(session.active());
            assert!(session.answer_cancelled(prompt.id));
            assert!(!session.active());
            assert!(!session.target_retired());
            assert_eq!(session.failure(), Some(BtNativeFailure::Cancelled));
            assert!(!session.answer_cancelled(prompt.id));
            assert!(!session.finish_pair());
        }

        // Same-name sibling & daemon-restarted new session reject cross-binding requests/cancels/releases.
        let session_b = BtPairSession::new(mac_b.into(), "#2 · Odin Gamepad".into());
        let binding_b_new = PairBinding { owner: ":1.43".into(), device: path_b.into() };
        assert!(binding_a_old.request(Some(":1.42"), path_a, &session_b, ConfirmPasskey(777_777)).is_none());
        assert!(!binding_a_old.display(Some(":1.42"), path_a, &session_b, 777_777, 0));
        assert!(!binding_a_old.cancel(Some(":1.42"), &session_b));
        assert!(!binding_a_old.release(Some(":1.42"), false, &session_b));
        assert!(!binding_b_new.cancel(Some(":1.42"), &session_b));
        assert!(!binding_b_new.release(Some(":1.42"), false, &session_b));
        assert!(binding_b_new.release(Some(":1.43"), true, &session_b));
        assert!(session_b.active());

        let mut rx_b = binding_b_new.request(Some(":1.43"), path_b, &session_b, ConfirmPasskey(777_777)).unwrap();
        let prompt_b = session_b.visible_prompt().unwrap();
        assert_eq!(prompt_b.mac, mac_b);
        assert_eq!(prompt_b.device_name, "#2 · Odin Gamepad");
        assert_ne!(prompt_b.id, prompt_san.id);
        assert!(!session_b.answer_cancelled(prompt_san.id));
        assert!(session_b.active());
        assert!(binding_b_new.release(Some(":1.43"), false, &session_b));
        assert!(!session_b.active());
        assert_eq!(session_b.failure(), Some(BtNativeFailure::Cancelled));
        assert_eq!(rx_b.try_recv(), Ok(BtPairDecision::Cancel));
    }

    #[tokio::test]
    async fn m52n_scan_same_path_incarnation_loss_old_error_and_new_connection_are_disjoint() {
        use BtNativeFailure::{TargetChanged, TimedOut};
        use std::{cell::Cell, future::ready};
        let now=Instant::now();
        let scan=BluetoothScanSession::new_default();
        let scan_worker=scan.worker();
        let scan_binding=DiscoveryBinding {generation:scan_worker.generation, adapter:"/org/bluez/hci0".into(), adapter_address:"02:00:00:00:00:01".into(), owner:":1.100".into(), connection:":1.111".into()};
        assert!(scan_worker.bind(scan_binding.clone()));
        let at=Instant::now();
        let deadline=scan_worker.accept_started(&scan_binding,at).unwrap();
        let old_witness=unpaired_witness(&scan_binding.owner,
            "02:00:00:00:00:02","/org/bluez/hci0/dev_02_00_00_00_00_02","public");
        let old=BtPairSession::new(old_witness.mac.clone(),"Twin".into());
        let bind=PairBinding {owner:old_witness.owner.clone(),device:old_witness.path.clone()};
        let mut old_reply=bind.request(Some(&bind.owner),&bind.device,&old,BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let old_prompt=old.visible_prompt().unwrap().id;
        let mut dispatch=PairDispatch::default();
        dispatch.begin();

        // Removal and recreate have the same owner, MAC, adapter and path:
        // the old signal scope, not the snapshot fields, proves retirement.
        let replacement=old_witness.clone();
        let mut paired=replacement.clone();
        paired.paired=true;
        assert!(old_witness.same_object(&replacement));
        assert!(!scan_binding.adapter_removed(&old_witness.path,false));
        let (events,mut incoming)=tokio::sync::mpsc::unbounded_channel();
        events.send(BtDeviceScopeEvent::Removed {path:&old_witness.path,adapter:false,device:false}).unwrap();
        events.send(BtDeviceScopeEvent::Removed {path:&old_witness.path,adapter:false,device:true}).unwrap();
        let reads=Cell::new(0);
        let retired=while_bt_device_scope(async {
            while let Some(event)=incoming.recv().await {
                if ends_bt_device_scope(&old_witness,&scan_binding.adapter,event) {return;}
            }
        },confirm_bound_device_state(&old_witness,BtDeviceReadback::Pair,||{
            reads.set(reads.get()+1);ready(Ok(paired.clone()))
        })).await;
        assert_eq!(retired,None,"selected Device1 removal dominates equally ready same-path readback");
        assert_eq!(reads.get(),0);
        old.retire_target(); // The production outer device-scope retirement boundary.
        assert!(old.target_retired()&&!old.active());
        assert_eq!(old.failure(),Some(TargetChanged));
        assert_eq!(old_reply.try_recv(),Ok(BtPairDecision::Cancel));
        let cancellation_reads=Cell::new(0);
        assert!(!claim_pair_cancel(&mut dispatch,&old_witness,&old,async {
            cancellation_reads.set(cancellation_reads.get()+1);Ok(replacement.clone())
        }).await);
        assert_eq!(cancellation_reads.get(),0,"old cancellation must not target the recreated path");
        assert_eq!(scan.status_at(now.max(at)),DiscoveryStatus::Started {at,deadline});

        // A genuinely new explicit selection can authorize the same visible
        // identity, but neither the removed row's prompt nor its late error.
        let current=BtPairSession::new(replacement.mac.clone(),"Twin".into());
        let mut current_reply=bind.request(Some(&bind.owner),&bind.device,&current,
            BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let current_prompt=current.visible_prompt().unwrap().id;
        assert_ne!(current_prompt,old_prompt);
        assert!(!current.answer(old_prompt,BtPairDecision::Confirm));
        assert!(current.answer(current_prompt,BtPairDecision::Confirm));
        assert_eq!(current_reply.try_recv(),Ok(BtPairDecision::Confirm));
        assert!(current.finish_pair());
        assert_eq!(current.confirm_paired(&replacement,||ready(Ok(paired.clone()))).await,Ok(paired.clone()));
        let mut connected=paired.clone();connected.connected=true;
        let neighbor=unpaired_witness(&bind.owner,"02:00:00:00:00:03",
            "/org/bluez/hci0/dev_02_00_00_00_00_03","public");
        let mut neighbor_link=neighbor.clone();neighbor_link.paired=true;neighbor_link.connected=true;
        let verified=while_bt_device_scope(std::future::pending(),while_live_pair(Some(&current),
            confirm_bound_device_state(&paired,BtDeviceReadback::Connection(true),||{
                // The old RPC's error arrives during the fresh readback; only
                // the original session receives it, with its first terminal intact.
                assert_eq!(old.record_native_error(TimedOut),TargetChanged);
                ready(paired.select_current(vec![neighbor_link.clone(),connected.clone()],false).ok_or(TargetChanged))
            }))).await.unwrap();
        assert_eq!(verified,Ok(connected.clone()));
        assert_eq!(current.accept_live_sample(Some(true),Instant::now()),Ok(()));
        assert_eq!(current.failure(),None);
        assert!(!current.target_retired());
        assert_eq!(while_live_pair(Some(&old),ready(Ok(connected.clone()))).await,Err(TargetChanged));

        // The actual Settings ranking does not move equal-name paired peers
        // merely because the recreated selected one became connected or stronger.
        let row=|w:&BtDeviceWitness,rssi|BluetoothDeviceInfo {mac:w.mac.clone(),name:"Twin".into(),
            kind:BluetoothDeviceKind::Controller,paired:w.paired,connected:w.connected,rssi,battery_pct:None};
        let mut rows=vec![row(&neighbor_link,Some(-40)),row(&paired,Some(-90))];
        rows.sort_by(cmp_devices_for_settings);
        let before:Vec<_>=rows.iter().map(|r|r.mac.clone()).collect();
        rows=vec![row(&connected,Some(-35)),row(&neighbor_link,Some(-95))];
        rows.sort_by(cmp_devices_for_settings);
        assert_eq!(rows.iter().map(|r|r.mac.clone()).collect::<Vec<_>>(),before);
        assert_eq!(rows[0].mac,connected.mac);
        assert_eq!(scan.status_at(Instant::now()),DiscoveryStatus::Started {at,deadline});
        assert!(scan_worker.claim_stop(&scan_binding));
        assert!(!scan_worker.claim_stop(&scan_binding));
        scan_worker.finish(DiscoveryOutcome::Ended);
        assert_eq!(scan.status_at(Instant::now()),DiscoveryStatus::Terminal(DiscoveryOutcome::Ended));
    }


    #[tokio::test]
    async fn m53l_cancelled_pin_twin_reselect_and_scan_restart_keep_exact_ownership() {
        use BtNativeFailure::{Cancelled, TargetChanged, TimedOut};
        use std::{future::ready, sync::atomic::AtomicUsize};
        let a = unpaired_witness(":1.82", "02:00:00:00:00:02",
            "/org/bluez/hci0/dev_02_00_00_00_00_02", "public");
        let b = unpaired_witness(":1.82", "02:00:00:00:00:03",
            "/org/bluez/hci0/dev_02_00_00_00_00_03", "public");
        let bind_a = PairBinding { owner: a.owner.clone(), device: a.path.clone() };
        let bind_b = PairBinding { owner: b.owner.clone(), device: b.path.clone() };
        let row = |w: &BtDeviceWitness, rssi| BluetoothDeviceInfo {
            mac: w.mac.clone(), name: "Synthetic twin".into(), kind: BluetoothDeviceKind::Controller,
            paired: w.paired, connected: w.connected, rssi, battery_pct: None,
        };
        let mut before = vec![row(&b, Some(-25)), row(&a, Some(-80))];
        before.sort_by(cmp_devices_for_settings);
        assert_eq!(before.iter().map(|device| device.mac.as_str()).collect::<Vec<_>>(),
            [a.mac.as_str(), b.mac.as_str()]);

        let old_scan = BluetoothScanSession::new_default();
        let old_worker = old_scan.worker();
        let old_binding = DiscoveryBinding { generation: old_worker.generation,
            adapter: "/org/bluez/hci0".into(), adapter_address: a.adapter_address.clone(),
            owner: a.owner.clone(), connection: ":1.91".into() };
        let mut radios = super::tests::sample_rfkill();
        radios[0].soft_blocked = false;
        let controller = offline_scan_controller(&a.owner, &a.adapter_address).unwrap();
        let origin = ScanOrigin::from_inventory(Some(&controller), &radios).unwrap();
        assert_eq!(origin.bind_worker(&radios, &old_worker, old_binding.clone()), Ok(()));
        let (old_entered, old_entering) = tokio::sync::oneshot::channel();
        let (old_ack, old_reply) = tokio::sync::oneshot::channel();
        let old_stops = AtomicUsize::new(0);
        let old_drive = drive_scoped_discovery(&old_worker, &old_binding, std::future::pending(),
            async { old_entered.send(()).unwrap(); old_reply.await.unwrap() },
            async {
                assert_eq!(old_stops.fetch_add(1, AtomicOrdering::Relaxed), 0);
                assert_eq!(old_binding.connection, ":1.91");
                true
            }, || {});
        let user = async {
            old_entering.await.unwrap();
            assert_eq!(old_scan.status_at(Instant::now()), DiscoveryStatus::Starting);
            old_scan.stop();
            assert_eq!(old_scan.status_at(Instant::now()), DiscoveryStatus::Stopping);

            let first = BtPairSession::new(a.mac.clone(), "Synthetic twin".into());
            let mut first_receiver = bind_a.request(Some(&a.owner), &a.path, &first,
                BtPairPromptKind::RequestPasskey).unwrap();
            let first_prompt = first.visible_prompt().unwrap();
            let mut draft = first.take_entry(first_prompt.id).unwrap();
            draft.text.push('0'); // dummy offline draft, never a real credential
            draft.editing = true;
            let mut old_dispatch = PairDispatch::default();
            old_dispatch.begin();
            assert!(first.answer_cancelled(first_prompt.id));
            assert_eq!(first_receiver.try_recv(), Ok(BtPairDecision::Reject));
            assert_eq!(first.failure(), Some(Cancelled));
            assert!(!first.target_retired());
            assert!(!first.return_entry(first_prompt.id, draft));
            assert!(first.visible_prompt().is_none());

            // The same alias and same daemon sender are insufficient: only the
            // exact Device1 path and a fresh explicit request may own this row.
            let second = BtPairSession::new(b.mac.clone(), "Synthetic twin".into());
            let mut second_receiver = bind_b.request(Some(&b.owner), &b.path, &second,
                BtPairPromptKind::AuthorizeJustWorks).unwrap();
            let second_prompt = second.visible_prompt().unwrap();
            assert_eq!(first_prompt.device_name, second_prompt.device_name);
            assert_ne!(first_prompt.mac, second_prompt.mac);
            assert_ne!(first_prompt.id, second_prompt.id);
            assert!(!bind_a.cancel(Some(&a.owner), &second));
            assert!(!bind_a.release(Some(&a.owner), false, &second));
            assert!(bind_a.request(Some(&a.owner), &a.path, &second, BtPairPromptKind::AuthorizeJustWorks).is_none());
            assert!(!bind_b.cancel(Some(":1.83"), &second));
            assert!(!second.answer(first_prompt.id, BtPairDecision::Confirm));
            assert!(second_receiver.try_recv().is_err());
            assert!(!second.finish_pair());

            // A late read of the sibling cannot grant CancelPairing for A.
            assert!(!claim_pair_cancel(&mut old_dispatch, &a, &first, ready(Ok(b.clone()))).await);
            assert!(!old_dispatch.claim_cancel(&a, Some(&a)));
            assert_eq!(first.record_native_error(TimedOut), Cancelled);
            let mut a_late = a.clone(); a_late.paired = true; a_late.connected = true;
            assert_eq!(first.accept_live_sample(Some(true), Instant::now()), Err(Cancelled));
            assert_eq!(while_live_pair(Some(&first), ready(Ok(a_late.clone()))).await, Err(Cancelled));
            assert_eq!(confirm_bound_device_state(&b, BtDeviceReadback::Pair, || ready(Ok(a_late.clone()))).await,
                Err(TargetChanged));
            assert_eq!(second.failure(), None);
            assert_eq!(second.visible_prompt().unwrap().id, second_prompt.id);

            // Scan resume uses a fresh worker, click proof and sender. Its
            // outstanding Start must be unaffected by the retired Scan reply.
            let scan = BluetoothScanSession::new_default();
            let worker = scan.worker();
            let binding = DiscoveryBinding { generation: worker.generation,
                connection: ":1.92".into(), ..old_binding.clone() };
            assert_ne!(binding.generation, old_binding.generation);
            assert_eq!(origin.bind_worker(&radios, &worker, binding.clone()), Ok(()));
            let at = Instant::now();
            let deadline = worker.accept_started(&binding, at).unwrap();
            assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Started { at, deadline });
            assert!(!worker.claim_stop(&old_binding));
            assert!(!old_worker.claim_stop(&binding));
            assert!(old_worker.accept_started(&binding, at).is_none());
            old_ack.send(true).unwrap();
            // A valid fresh comparison still must be explicitly accepted, and
            // only the selected B's own Paired and Connected readback succeeds.
            assert!(second.answer(second_prompt.id, BtPairDecision::Confirm));
            assert_eq!(second_receiver.try_recv(), Ok(BtPairDecision::Confirm));
            assert!(second.finish_pair());
            let mut paired = b.clone(); paired.paired = true;
            assert_eq!(second.confirm_paired(&b, || ready(Ok(paired.clone()))).await, Ok(paired.clone()));
            let mut connected = paired.clone(); connected.connected = true;
            let selected = paired.select_current(vec![a_late, connected.clone()], false).unwrap();
            assert_eq!(confirm_bound_device_state(&paired, BtDeviceReadback::Connection(true), || ready(Ok(selected.clone()))).await,
                Ok(connected.clone()));
            assert_eq!(second.accept_live_sample(Some(true), Instant::now()), Ok(()));
            let mut after = vec![row(&a, Some(-15)), row(&connected, Some(-95))];
            after.sort_by(cmp_devices_for_settings);
            assert_eq!(after[0].mac, b.mac);
            assert!(after[0].paired && after[0].connected && !after[1].connected);
            (scan, worker, binding, at, deadline, second)
        };
        let (retired, (scan, worker, binding, at, deadline, current)) =
            tokio::join!(old_drive, user);
        assert_eq!(retired, DiscoveryOutcome::Cancelled);
        old_worker.finish(retired);
        assert_eq!(old_stops.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(old_scan.status_at(Instant::now()), DiscoveryStatus::Terminal(DiscoveryOutcome::Cancelled));
        assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Started { at, deadline });
        assert!(!old_worker.claim_stop(&old_binding));
        assert!(current.active() && current.failure().is_none() && !current.target_retired());
        scan.stop();
        assert!(worker.claim_stop(&binding));
        assert!(!worker.claim_stop(&binding));
        worker.finish(DiscoveryOutcome::Ended);
        assert_eq!(scan.status_at(Instant::now()), DiscoveryStatus::Terminal(DiscoveryOutcome::Ended));
    }

    #[test]
    fn m27v_native_error_retirement_retry_and_case_path_witness_conflict() {
        use BtNativeFailure::*;
        let mac = "02:00:00:00:00:0C";
        let path = "/org/bluez/hci0/dev_02_00_00_00_00_0C";
        let witness = unpaired_witness(":1.42", mac, path, "public");

        // Case-variant duplicate MAC or same-path witness conflict must fail closed.
        let mut lower_dup = witness.clone();
        lower_dup.mac = mac.to_ascii_lowercase();
        assert!(witness.select_current(vec![witness.clone(), lower_dup], false).is_none());
        let mut same_path_other_mac = witness.clone();
        same_path_other_mac.mac = "02:00:00:00:00:0D".into();
        assert!(witness.select_current(vec![witness.clone(), same_path_other_mac], false).is_none());

        // Retryable errors keep !target_retired(); target/daemon loss retires immediately.
        for retryable in [Rejected, TimedOut, Failed, PermissionDenied, Cancelled] {
            let session = BtPairSession::new(mac.into(), "Retry Gamepad".into());
            let mut rx = session.request(BtPairPromptKind::AuthorizeJustWorks).unwrap();
            assert_eq!(session.record_native_error(retryable), retryable);
            assert!(!session.active());
            assert!(!session.target_retired());
            assert_eq!(session.failure(), Some(retryable));
            assert_eq!(rx.try_recv(), Ok(BtPairDecision::Cancel));
        }
        for fatal in [TargetChanged, DaemonNotRunning, ControllerMissing] {
            let session = BtPairSession::new(mac.into(), "Retry Gamepad".into());
            let mut rx = session.request(BtPairPromptKind::ConfirmPasskey(999_999)).unwrap();
            assert_eq!(session.record_native_error(fatal), fatal);
            assert!(!session.active());
            assert!(session.target_retired());
            assert_eq!(session.failure(), Some(fatal));
            assert_eq!(rx.try_recv(), Ok(BtPairDecision::Cancel));
        }

        // User cancel followed by daemon disappearance preserves Cancelled (first-wins) while retiring target.
        let session = BtPairSession::new(mac.into(), "Retry Gamepad".into());
        let mut rx = session.request(BtPairPromptKind::RequestPinCode).unwrap();
        let prompt = session.visible_prompt().unwrap();
        assert!(session.answer_cancelled(prompt.id));
        assert_eq!(rx.try_recv(), Ok(BtPairDecision::Reject));
        assert!(!session.target_retired());
        assert_eq!(session.record_native_error(DaemonNotRunning), Cancelled);
        assert!(session.target_retired());
        assert_eq!(session.failure(), Some(Cancelled));

        // Fresh retry session on current device reflects clean state and new prompt ID.
        let retry = BtPairSession::new(mac.into(), "Retry Gamepad".into());
        let binding = PairBinding { owner: ":1.44".into(), device: path.into() };
        let mut rx_retry = binding.request(Some(":1.44"), path, &retry, BtPairPromptKind::RequestPinCode).unwrap();
        let retry_prompt = retry.visible_prompt().unwrap();
        assert_ne!(retry_prompt.id, prompt.id);
        assert_eq!(retry_prompt.mac, mac);
        assert_eq!(retry_prompt.device_name, "Retry Gamepad");
        let draft = retry.take_entry(retry_prompt.id).unwrap();
        assert!(draft.text.is_empty() && !draft.editing);
        assert!(retry.return_entry(retry_prompt.id, draft));
        assert!(retry.answer(retry_prompt.id, BtPairDecision::SubmitPin("9876".into())));
        assert_eq!(rx_retry.try_recv(), Ok(BtPairDecision::SubmitPin("9876".into())));
        assert!(retry.finish_pair());
        assert!(!retry.target_retired());
    }

    #[tokio::test]
    async fn m56c_device_tree_adapter_address_cut_does_not_poison_other_device() {
        use BtNativeFailure::{TargetChanged, TimedOut};
        use std::{cell::Cell, future::{pending, ready}};

        // The fake tree projects the same typed properties that BlueZ
        // inventory supplies to checked_native_device_state. Both controllers
        // report an identical device MAC and alias; only hci0's exact canonical
        // path and reported Adapter can be observed on this list.
        let adapter = "/org/bluez/hci0";
        let headset_path = "/org/bluez/hci0/dev_02_00_00_00_00_21";
        let controller_path = "/org/bluez/hci0/dev_02_00_00_00_00_22";
        let old_address = "02:00:00:00:00:01";
        let new_address = "02:00:00:00:00:02";
        let owner = ":1.88";
        let inventory = |headset_connected, controller_paired, controller_connected, address: &str| {
            [
                (headset_path, "02:00:00:00:00:21", true, headset_connected, adapter),
                (controller_path, "02:00:00:00:00:22", controller_paired, controller_connected, adapter),
                ("/org/bluez/hci1/dev_02_00_00_00_00_22", "02:00:00:00:00:22", true, true, "/org/bluez/hci1"),
            ].into_iter().filter_map(|(path, mac, paired, connected, reported_adapter)| {
                checked_native_device_state(adapter, path, Some(mac), Some(paired), Some(connected),
                    Some(reported_adapter)).expect("typed synthetic Device1 properties").map(|(mac, paired, connected)| BtDeviceWitness {
                        owner: owner.into(), adapter: "hci0".into(), adapter_address: address.into(),
                        path: path.into(), mac, address_type: "public".into(), paired, connected,
                    })
            }).collect::<Vec<_>>()
        };
        let initial = inventory(true, false, false, old_address);
        assert_eq!(initial.len(), 2);
        let headset = initial[0].clone();
        let controller = initial[1].clone();
        assert_eq!(headset.select_current(initial.clone(), true), Some(headset.clone()));
        assert_eq!(controller.select_current(initial, true), Some(controller.clone()));
        assert_ne!(headset.path, controller.path);
        assert_eq!(native_device_name(Some("Same alias"), None, &headset.mac),
            native_device_name(Some("Same alias"), None, &controller.mac));

        // Headset Disconnect observes its own false state while the
        // neighboring controller reports Pair/Connect success first.
        // A foreign adapter's identical MAC cannot satisfy this readback.
        let after = inventory(false, true, true, old_address);
        assert!(!ends_bt_device_scope(&headset, adapter, BtDeviceScopeEvent::Removed {
            path: controller_path, adapter: false, device: false,
        })); // Battery1 or another irrelevant interface event.
        assert_eq!(confirm_bound_device_state(&headset, BtDeviceReadback::Connection(false), ||
            ready(headset.select_current(after.clone(), false).ok_or(TargetChanged))).await,
            Ok(after[0].clone()));
        assert!(controller.select_current(after.clone(), true).is_none());
        assert_eq!(confirm_bound_device_state(&controller, BtDeviceReadback::Pair, ||
            ready(controller.select_current(after.clone(), false).ok_or(TargetChanged))).await,
            Ok(after[1].clone()));

        // An old Pair is still awaiting its answer. Even if the object path,
        // address type, peer address and daemon sender are reused, a changed
        // controller address terminates this exact operation's observation.
        let old = BtPairSession::new(controller.mac.clone(), "Same alias".into());
        let old_binding = PairBinding { owner: owner.into(), device: controller_path.into() };
        let mut old_reply = old_binding.request(Some(owner), controller_path, &old,
            BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let old_prompt = old.visible_prompt().unwrap().id;
        let swapped = inventory(false, false, false, new_address);
        let current = swapped[1].clone();
        assert!(!controller.same_object(&current));
        assert!(controller.select_current(swapped.clone(), false).is_none());
        assert!(!adapter_scope_changed(old_address, Some(Some(true)), Some(Some(old_address)), &["Discovering".into()]));
        assert!(adapter_scope_changed(old_address, Some(Some(true)), Some(Some(new_address)), &[]));
        let reads = Cell::new(0);
        let result = while_bt_device_scope(async {
            assert!(ends_bt_device_scope(&controller, adapter, BtDeviceScopeEvent::AdapterPowerUnavailable));
        }, confirm_bound_device_state(&controller, BtDeviceReadback::Pair, || {
            reads.set(reads.get() + 1);
            ready(Ok(after[1].clone())) // equally ready old RPC/readback
        })).await;
        assert_eq!(result, None);
        assert_eq!(reads.get(), 0);
        old.retire_target(); // outer production monitor's terminal boundary
        assert_eq!(old_reply.try_recv(), Ok(BtPairDecision::Cancel));
        assert_eq!(old.failure(), Some(TargetChanged));

        // Explicit re-selection creates an independent session on the now
        // current adapter. A late error AND late positive from the old
        // controller cannot become the new session's result.
        let fresh = BtPairSession::new(current.mac.clone(), "Same alias".into());
        let current_binding = PairBinding { owner: owner.into(), device: controller_path.into() };
        let mut fresh_reply = current_binding.request(Some(owner), controller_path, &fresh,
            BtPairPromptKind::AuthorizeJustWorks).unwrap();
        let prompt = fresh.visible_prompt().unwrap().id;
        assert_ne!(old_prompt, prompt);
        assert!(!fresh.answer(old_prompt, BtPairDecision::Confirm));
        assert_eq!(old.record_native_error(TimedOut), TargetChanged);
        assert_eq!(confirm_bound_device_state(&current, BtDeviceReadback::Pair,
            || ready(Ok(after[1].clone()))).await, Err(TargetChanged));
        assert_eq!(fresh.failure(), None);
        assert_eq!(fresh.visible_prompt().unwrap().id, prompt);
        assert!(fresh.answer(prompt, BtPairDecision::Confirm));
        assert_eq!(fresh_reply.try_recv(), Ok(BtPairDecision::Confirm));
        assert!(fresh.finish_pair());
        let new_paired = inventory(false, true, false, new_address);
        let paired = fresh.confirm_paired(&current,
            || ready(current.select_current(new_paired.clone(), false).ok_or(TargetChanged))).await.unwrap();
        let new_link = inventory(true, true, true, new_address);
        let verified = while_bt_device_scope(pending(), while_live_pair(Some(&fresh),
            confirm_bound_device_state(&paired, BtDeviceReadback::Connection(true), || {
                assert_eq!(old.record_native_error(TimedOut), TargetChanged);
                ready(paired.select_current(new_link.clone(), false).ok_or(TargetChanged))
            }))).await.unwrap().unwrap();
        assert_eq!(verified, new_link[1]);
        assert_ne!(verified.mac, new_link[0].mac);
        assert_eq!(fresh.failure(), None);
        assert!(!fresh.target_retired());
        assert_eq!(while_live_pair(Some(&old), ready(Ok(verified))).await, Err(TargetChanged));
    }
}
