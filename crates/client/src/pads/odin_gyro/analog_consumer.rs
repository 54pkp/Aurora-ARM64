//! Final read fences for an existing native game controller. No I/O or authority.
use std::time::{Duration, Instant};

/// Raw Deck coordinates are diagnostic source data, not a calibrated game
/// frame. The caller already checked this exact input report's framing.
pub(super) fn packet_right(bytes: &[u8]) -> Option<[i16; 2]> {
    let [a,b,c,d]: [u8;4] = bytes.get(52..56)?.try_into().ok()?;
    let axes = [i16::from_le_bytes([a,b]), i16::from_le_bytes([c,d])];
    (!axes.contains(&i16::MIN)).then_some(axes)
}

/// Never follow a new reader, source focus grant, or calibration revision on an old arm.
pub(super) fn same_source_arm(
    bound: &mut Option<(u64, u64, u64)>,
    reader: u64,
    grant: u64,
    revision: u64,
) -> bool {
    if reader == 0 || grant == 0 || revision == 0 { return false; }
    let observed = (reader, grant, revision);
    *bound.get_or_insert(observed) == observed
}

/// A real source grant must still be the same after looking up/reducing the
/// packet. A focus loss or an intervening regrant discards the candidate.
pub(super) fn on_same_grant<T>(
    mut live: impl FnMut() -> Option<u64>, read: impl FnOnce(u64) -> Option<T>,
) -> Option<T> {
    let epoch = live().filter(|epoch| *epoch != 0)?;
    let result = read(epoch)?;
    (live() == Some(epoch)).then_some(result)
}

/// The real calibrated pair wins as a unit. None means no current projection,
/// not a neutral physical sample. Even a physical read may have expired while
/// the consumer was checking the independent source and foreground.
pub(super) fn finish_read(
    physical: [i16; 2], observed: Instant, now: Instant, max_age: Duration, projection: Option<[i16; 2]>,
) -> Option<[i16; 2]> {
    let age = now.checked_duration_since(observed)?;
    if age >= max_age { return None; }
    Some(if physical == [0, 0] { projection.unwrap_or(physical) } else { physical })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_packet_axes_are_not_the_calibrated_read() {
        let mut packet = [0u8;64];
        packet[..4].copy_from_slice(&[1,0,9,64]);
        packet[20..22].copy_from_slice(&(-1234i16).to_le_bytes());
        packet[52..54].copy_from_slice(&927i16.to_le_bytes());
        packet[54..56].copy_from_slice(&(-1600i16).to_le_bytes());
        assert_eq!(packet_right(&packet),Some([927,-1600]));
        let at = Instant::now();
        let actual_calibrated = [0,-144];
        assert_eq!(finish_read(actual_calibrated,at,at,Duration::from_millis(20),Some([91,17])),Some(actual_calibrated));
        assert_eq!(packet_right(&packet[..55]),None);
        packet[54..56].copy_from_slice(&i16::MIN.to_le_bytes());
        assert_eq!(packet_right(&packet),None);
    }
    #[test]
    fn source_generation_grant_and_calibration_cannot_be_relabelled() {
        let mut bound = None;
        assert!(!same_source_arm(&mut bound, 0, 8, 9));
        assert_eq!(bound, None);
        assert!(same_source_arm(&mut bound, 7, 8, 9));
        assert!(same_source_arm(&mut bound, 7, 8, 9));
        for (r,g,c) in [(6,8,9),(7,2,9),(7,8,3),(7,0,9),(7,8,0)] {
            assert!(!same_source_arm(&mut bound, r, g, c));
            assert_eq!(bound, Some((7,8,9)));
        }
    }
    #[test]
    fn nonzero_calibrated_axis_always_returns_the_whole_manual_pair() {
        let at = Instant::now();
        let budget = Duration::from_millis(20);
        for held in [[0,1],[-1,0],[i16::MIN,i16::MAX]] {
            assert_eq!(finish_read(held,at,at,budget,Some([97,-38])),Some(held));
        }
        assert_eq!(finish_read([0,0],at,at,budget,Some([97,-38])), Some([97,-38]));
    }
    #[test]
    fn loss_or_regrant_during_the_packet_reduction_discards_the_projection() {
        use std::cell::Cell;
        for next in [None, Some(12), Some(11)] {
            let live = Cell::new(Some(11));
            let result = on_same_grant(|| live.get(), |expected| {
                assert_eq!(expected,11);
                live.set(next);
                Some([-100,44])
            });
            assert_eq!(result, if next == Some(11) { Some([-100,44]) } else { None });
        }
        assert_eq!(on_same_grant(|| None, |_| -> Option<u8> { panic!("no focus") }),None);
    }
    #[test]
    fn focus_loss_and_expiry_are_not_new_neutral_observations() {
        let at=Instant::now();
        let d=Duration::from_millis(20);
        assert_eq!(finish_read([0,0],at,at,d,None), Some([0,0]));
        assert_eq!(finish_read([0,-41],at,at,d,None), Some([0,-41]));
        assert_eq!(finish_read([1,-1],at,at+d,d,Some([9,2])),None);
        assert_eq!(finish_read([0,0],at+d,at,d,None),None);
    }
}
