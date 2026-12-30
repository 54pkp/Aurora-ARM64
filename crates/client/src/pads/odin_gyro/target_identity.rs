//! Opaque, local evidence only. A same-target identity never grants a
//! controller route, an analog output, permission to open, or a guest binding.
use std::{collections::HashSet, time::Instant};

/// Both source events are distinguished from the actual managed Deck raw
/// target. Keep kernel identity objects in memory only, never Debug/serialize.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Topology<R,E> {
    pub(super) raw: R,
    pub(super) gamepad: E,
    pub(super) paddles: E,
}

fn supports_motion_right_stick(value: &str) -> bool {
    let mut fields=value.split_ascii_whitespace();
    if fields.next()!=Some("as") {return false;}
    let Some(count)=fields.next().and_then(|n|n.parse::<usize>().ok())
        .filter(|n|(1..=512).contains(n)) else{return false;};
    let mut seen=HashSet::new();
    for field in fields {
        let Some(cap)=field.strip_prefix('"').and_then(|v|v.strip_suffix('"'))
            .filter(|v|!v.is_empty()&&v.bytes().all(|b|b.is_ascii_graphic()
                && b!=b'"'&&b!=b'\\')) else{return false;};
        if seen.len()>=count||!seen.insert(cap){return false;}
    }
    seen.len()==count&&seen.contains("Gyroscope:Center")&&seen.contains("Gamepad:Axis:RightStick")
}

pub(super) fn verified<R:Eq,E:Eq>(
    before:Topology<R,E>,after:&Topology<R,E>,same_target:bool,
    source_caps:&str,target_caps:&str,
)->Option<Topology<R,E>> {
    (same_target&&before==*after&&before.gamepad!=before.paddles
        &&supports_motion_right_stick(source_caps)&&supports_motion_right_stick(target_caps))
        .then_some(before)
}

pub(super) fn current(expected:u64,generation:Option<u64>,checked:Instant,expires:Instant,now:Instant)->bool {
    expected!=0&&generation==Some(expected)&&checked<=now&&now<expires
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    const CAPS:&str=r#"as 3 "Gyroscope:Center" "Gamepad:Axis:RightStick" "Accelerometer:Center""#;
    fn fixture()->Topology<(u64,u64),(u64,u64)> {
        Topology{raw:(1,2),gamepad:(3,4),paddles:(5,6)}
    }

    #[test]
    fn w52_odin_pad_identity_rejects_mixed_target_reused_nodes_and_capabilities() {
        let a=fixture();
        assert!(verified(a.clone(),&a,true,CAPS,CAPS).is_some());
        // A reused path/number is not the same device or sysfs parent.
        for b in [
            Topology{raw:(1,7),..a.clone()},
            Topology{gamepad:(3,7),..a.clone()},
            Topology{paddles:(5,7),..a.clone()},
        ] {assert!(verified(a.clone(),&b,true,CAPS,CAPS).is_none());}
        assert!(verified(a.clone(),&a,false,CAPS,CAPS).is_none());
        let alias=Topology{paddles:a.gamepad,..a.clone()};
        assert!(verified(alias.clone(),&alias,true,CAPS,CAPS).is_none());
        for caps in [
            r#"as 1 "Gyroscope:Center""#,
            r#"as 2 "Gyroscope:Center" "Gamepad:Axis:LeftStick""#,
            r#"as 3 "Gyroscope:Center" "Gamepad:Axis:RightStick""#,
            r#"as 3 "Gyroscope:Center" "Gamepad:Axis:RightStick" "Gyroscope:Center""#,
            r#"s "Gamepad:Axis:RightStick""#,
        ] {
            assert!(verified(a.clone(),&a,true,caps,CAPS).is_none());
            assert!(verified(a.clone(),&a,true,CAPS,caps).is_none());
        }
    }

    #[test]
    fn w52_odin_pad_identity_lease_never_matches_old_or_future_reader() {
        let at=Instant::now();let end=at+Duration::from_millis(200);
        assert!(current(7,Some(7),at,end,at));
        assert!(!current(7,Some(8),at,end,at));
        assert!(!current(7,None,at,end,at));
        assert!(!current(0,Some(0),at,end,at));
        assert!(!current(7,Some(7),at,end,end));
        assert!(!current(7,Some(7),at,end,at-Duration::from_millis(1)));
    }
}
